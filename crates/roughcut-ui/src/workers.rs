//! Background worker threads for session loading, solo-locked calibration, waveform rendering, and export.

use crate::state::RecentSessionMeta;
use roughcut_core::config::{
    ConfigStore, MetadataOverrides, ResolvedConfig, ResolvedTrackConfig, RuntimeOverrides,
};
use roughcut_core::dsp::{
    analyze_session, compute_live_calibration, compute_processed_waveform_overview_streaming,
    compute_raw_waveform_overview, LiveCalibrationTable, SessionAnalysis, WaveformBin,
    WaveformOverview,
};
use roughcut_core::export::{export_session_with_analysis, ExportOptions, ExportReport};
use roughcut_core::flavors::create_flavor;
use roughcut_core::ingest::{
    load_session, probe_session, IngestOptions, MultitrackSession, SessionProbe, StemChannels,
    TrackProbe,
};
use roughcut_core::progress::{ProgressCallback, ProgressEvent, ProgressStage};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Number of visual bins computed for dual-layer waveform overviews.
pub const OVERVIEW_BINS: usize = 1200;

/// Default debounce delay for background auto-calibration recalculations.
pub const CALIBRATION_DEBOUNCE_MS: u64 = 150;

/// Default debounce delay for cancellable processed-waveform rendering.
pub const WAVEFORM_DEBOUNCE_MS: u64 = 300;

/// Complete payload produced when loading and analyzing a multitrack session off the UI thread.
#[derive(Debug, Clone)]
pub struct LoadedSessionBundle {
    pub session: Arc<MultitrackSession>,
    pub probe: SessionProbe,
    pub size_bytes: u64,
    pub analysis: SessionAnalysis,
    pub resolved_config: ResolvedConfig,
    pub sidecar_path: PathBuf,
    pub has_sidecar: bool,
    pub sidecar_metadata: MetadataOverrides,
    pub raw_waveform: WaveformOverview,
    pub calibration: LiveCalibrationTable,
}

/// Typed events emitted from background worker threads back to the UI controller.
#[derive(Debug)]
pub enum WorkerEvent {
    LoadProgress {
        generation: u64,
        event: ProgressEvent,
    },
    LoadProbe {
        generation: u64,
        probe: Box<SessionProbe>,
        size_bytes: u64,
    },
    LoadAnalysis {
        generation: u64,
        analysis: SessionAnalysis,
    },
    SessionLoaded {
        generation: u64,
        result: Result<Box<LoadedSessionBundle>, String>,
    },
    RecentMetaReady {
        path: PathBuf,
        meta: RecentSessionMeta,
    },
    CalibrationReady {
        generation: u64,
        calibration: LiveCalibrationTable,
    },
    ProcessedWaveformChunk {
        generation: u64,
        start_bin: usize,
        bins: Vec<WaveformBin>,
        left_bins: Vec<WaveformBin>,
        right_bins: Vec<WaveformBin>,
    },
    ProcessedWaveformReady {
        generation: u64,
        overview: WaveformOverview,
    },
    ExportProgress {
        generation: u64,
        event: ProgressEvent,
    },
    ExportFinished {
        generation: u64,
        result: Result<ExportReport, String>,
    },
}

/// Debounced background calibration scheduler that freezes recalculation while `Solo` is active.
#[derive(Debug)]
pub struct CalibrationScheduler {
    generation: u64,
    dirty: bool,
    due_at: Option<Instant>,
    in_flight: bool,
}

impl Default for CalibrationScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl CalibrationScheduler {
    /// Creates an idle calibration scheduler.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            generation: 0,
            dirty: false,
            due_at: None,
            in_flight: false,
        }
    }

    /// Current monotonic generation counter for dropping stale worker results.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns `true` when a calibration pass is queued or currently executing.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.dirty || self.in_flight
    }

    /// Schedules a debounced calibration recalculation after `delay_ms` milliseconds.
    pub fn schedule(&mut self, delay_ms: u64) {
        self.generation = self.generation.wrapping_add(1);
        self.dirty = true;
        self.due_at = Some(Instant::now() + Duration::from_millis(delay_ms));
        self.in_flight = false;
    }

    /// Cancels any pending or in-flight calibration results.
    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.dirty = false;
        self.due_at = None;
        self.in_flight = false;
    }

    /// Checks whether a debounced pass should spawn; freezes cleanly while `solo_active` is `true`.
    fn poll_ready(&mut self, solo_active: bool, ctx: &egui::Context) -> Option<u64> {
        if !self.dirty || solo_active {
            return None;
        }
        let now = Instant::now();
        if let Some(due) = self.due_at {
            if now < due {
                ctx.request_repaint_after(due.saturating_duration_since(now));
                return None;
            }
        }
        self.dirty = false;
        self.due_at = None;
        self.generation = self.generation.wrapping_add(1);
        self.in_flight = true;
        Some(self.generation)
    }

    fn mark_finished(&mut self, generation: u64) {
        if generation == self.generation {
            self.in_flight = false;
        }
    }
}

/// Debounced, cancellable processed-waveform scheduler (`300 ms` default quiet window).
#[derive(Debug)]
pub struct ProcessedWaveformScheduler {
    generation: u64,
    dirty: bool,
    due_at: Option<Instant>,
    cancel_flag: Arc<AtomicBool>,
    in_flight: bool,
}

impl Default for ProcessedWaveformScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessedWaveformScheduler {
    /// Creates an idle processed-waveform scheduler.
    #[must_use]
    pub fn new() -> Self {
        Self {
            generation: 0,
            dirty: false,
            due_at: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            in_flight: false,
        }
    }

    /// Current monotonic generation counter for dropping stale worker results.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns `true` when a processed-waveform render is debouncing or running in background.
    #[must_use]
    pub const fn is_updating(&self) -> bool {
        self.dirty || self.in_flight
    }

    /// Immediately cancels any in-flight render and schedules a new pass after `delay_ms`.
    pub fn schedule_with_delay(&mut self, delay_ms: u64) {
        self.cancel_flag.store(true, Ordering::Relaxed);
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.generation = self.generation.wrapping_add(1);
        self.dirty = true;
        self.due_at = Some(Instant::now() + Duration::from_millis(delay_ms));
        self.in_flight = false;
    }

    /// Cancels any active or queued processed-waveform job.
    pub fn cancel(&mut self) {
        self.cancel_flag.store(true, Ordering::Relaxed);
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.generation = self.generation.wrapping_add(1);
        self.dirty = false;
        self.due_at = None;
        self.in_flight = false;
    }

    fn poll_ready(&mut self, ctx: &egui::Context) -> Option<(u64, Arc<AtomicBool>)> {
        if !self.dirty {
            return None;
        }
        let now = Instant::now();
        if let Some(due) = self.due_at {
            if now < due {
                ctx.request_repaint_after(due.saturating_duration_since(now));
                return None;
            }
        }
        self.dirty = false;
        self.due_at = None;
        self.generation = self.generation.wrapping_add(1);
        self.in_flight = true;
        Some((self.generation, Arc::clone(&self.cancel_flag)))
    }

    fn mark_finished(&mut self, generation: u64) {
        if generation == self.generation {
            self.in_flight = false;
        }
    }
}

/// Coordinates background threads for session ingest, calibration, waveform rendering, and export.
pub struct WorkerManager {
    tx: mpsc::Sender<WorkerEvent>,
    rx: mpsc::Receiver<WorkerEvent>,
    load_generation: u64,
    export_generation: u64,
    calibration: CalibrationScheduler,
    waveform: ProcessedWaveformScheduler,
}

impl Default for WorkerManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerManager {
    /// Creates a new [`WorkerManager`] with an initialized event channel and idle schedulers.
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            load_generation: 0,
            export_generation: 0,
            calibration: CalibrationScheduler::new(),
            waveform: ProcessedWaveformScheduler::new(),
        }
    }

    /// Drains all non-stale worker events without blocking.
    pub fn poll_events(&mut self) -> Vec<WorkerEvent> {
        let mut events = Vec::new();
        for ev in self.rx.try_iter() {
            match &ev {
                WorkerEvent::LoadProgress { generation, .. }
                | WorkerEvent::LoadProbe { generation, .. }
                | WorkerEvent::LoadAnalysis { generation, .. }
                | WorkerEvent::SessionLoaded { generation, .. } => {
                    if *generation != self.load_generation {
                        continue;
                    }
                }
                WorkerEvent::CalibrationReady { generation, .. } => {
                    if *generation != self.calibration.generation() {
                        continue;
                    }
                    self.calibration.mark_finished(*generation);
                }
                WorkerEvent::ProcessedWaveformChunk { generation, .. } => {
                    if *generation != self.waveform.generation() {
                        continue;
                    }
                }
                WorkerEvent::ProcessedWaveformReady { generation, .. } => {
                    if *generation != self.waveform.generation() {
                        continue;
                    }
                    self.waveform.mark_finished(*generation);
                }
                WorkerEvent::ExportProgress { generation, .. }
                | WorkerEvent::ExportFinished { generation, .. } => {
                    if *generation != self.export_generation {
                        continue;
                    }
                }
                WorkerEvent::RecentMetaReady { .. } => {}
            }
            events.push(ev);
        }
        events
    }

    /// Spawns background session loading, Pass 1 analysis, raw waveform, and initial calibration.
    pub fn spawn_load_session(
        &mut self,
        path: PathBuf,
        store: ConfigStore,
        setup_override: Option<String>,
        ctx: egui::Context,
    ) -> u64 {
        self.cancel_background_jobs();
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        let tx = self.tx.clone();

        std::thread::spawn(move || {
            let result =
                load_session_bundle(path, &store, setup_override, generation, &tx, &ctx);
            let _ = tx.send(WorkerEvent::SessionLoaded { generation, result });
            ctx.request_repaint();
        });

        generation
    }

    /// Spawns a lightweight background thread that probes `paths` (header-only) and emits
    /// [`WorkerEvent::RecentMetaReady`] for each entry without blocking the UI thread.
    pub fn spawn_probe_recent_sessions(&self, paths: Vec<PathBuf>, ctx: egui::Context) {
        if paths.is_empty() {
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for path in paths {
                let meta = probe_recent_session_meta(&path);
                let _ = tx.send(WorkerEvent::RecentMetaReady { path, meta });
                ctx.request_repaint();
            }
        });
    }

    /// Schedules a debounced auto-calibration pass (`delay_ms`, nominally `150 ms`).
    pub fn schedule_calibration(&mut self, delay_ms: u64) {
        self.calibration.schedule(delay_ms);
    }

    /// Advances the calibration scheduler, remaining frozen while `solo_active` is `true`.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_calibration(
        &mut self,
        solo_active: bool,
        session: &Arc<MultitrackSession>,
        analysis: &SessionAnalysis,
        track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
        subsonic_hpf_hz: f32,
        target_lufs: f32,
        ctx: &egui::Context,
    ) {
        let Some(generation) = self.calibration.poll_ready(solo_active, ctx) else {
            return;
        };

        let session = Arc::clone(session);
        let analysis = analysis.clone();
        let track_configs = track_configs.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let calibration = compute_live_calibration(
                &session,
                &analysis,
                &track_configs,
                subsonic_hpf_hz,
                target_lufs,
                true,
            );
            let _ = tx.send(WorkerEvent::CalibrationReady {
                generation,
                calibration,
            });
            ctx.request_repaint();
        });
    }

    /// Immediately cancels any in-flight processed-waveform pass and resets the `300 ms` timer.
    pub fn schedule_processed_waveform(&mut self) {
        self.waveform.schedule_with_delay(WAVEFORM_DEBOUNCE_MS);
    }

    /// Spawns the processed-waveform background pass once its debounce timer elapses.
    pub fn tick_processed_waveform(
        &mut self,
        session: &Arc<MultitrackSession>,
        analysis: &SessionAnalysis,
        calibration: LiveCalibrationTable,
        config: ResolvedConfig,
        ceiling_dbtp: f32,
        ctx: &egui::Context,
    ) {
        let Some((generation, cancel)) = self.waveform.poll_ready(ctx) else {
            return;
        };

        let session = Arc::clone(session);
        let analysis = analysis.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let chunk_tx = tx.clone();
            let chunk_ctx = ctx.clone();
            if let Some(overview) = compute_processed_waveform_overview_streaming(
                &session,
                &analysis,
                &calibration,
                &config,
                ceiling_dbtp,
                OVERVIEW_BINS,
                &cancel,
                |start_bin, b, l, r| {
                    if !cancel.load(Ordering::Relaxed) {
                        let _ = chunk_tx.send(WorkerEvent::ProcessedWaveformChunk {
                            generation,
                            start_bin,
                            bins: b.to_vec(),
                            left_bins: l.to_vec(),
                            right_bins: r.to_vec(),
                        });
                        chunk_ctx.request_repaint();
                    }
                },
            ) {
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(WorkerEvent::ProcessedWaveformReady {
                        generation,
                        overview,
                    });
                    ctx.request_repaint();
                }
            }
        });
    }

    /// Returns `true` if a processed-waveform render is debouncing or running.
    #[must_use]
    pub const fn is_waveform_updating(&self) -> bool {
        self.waveform.is_updating()
    }

    /// Returns `true` if an auto-calibration pass is queued or running.
    #[must_use]
    pub const fn is_calibration_pending(&self) -> bool {
        self.calibration.is_pending()
    }

    /// Cancels pending and active background calibration, processed-waveform, and export jobs.
    pub fn cancel_background_jobs(&mut self) {
        self.calibration.cancel();
        self.waveform.cancel();
        self.export_generation = self.export_generation.wrapping_add(1);
    }

    /// Spawns a multi-format export pass on a background thread with progress reporting.
    pub fn spawn_export(
        &mut self,
        session: Arc<MultitrackSession>,
        analysis: Option<SessionAnalysis>,
        config: ResolvedConfig,
        bypass: bool,
        ctx: egui::Context,
    ) -> u64 {
        self.export_generation = self.export_generation.wrapping_add(1);
        let generation = self.export_generation;
        let tx = self.tx.clone();
        let progress_tx = self.tx.clone();
        let progress_ctx = ctx.clone();

        std::thread::spawn(move || {
            let progress_cb: ProgressCallback = Arc::new(move |ev| {
                let _ = progress_tx.send(WorkerEvent::ExportProgress {
                    generation,
                    event: ev,
                });
                progress_ctx.request_repaint();
            });
            let export_opts = ExportOptions {
                bypass,
                date_override: None,
                progress: Some(progress_cb),
            };
            let mut flavor = create_flavor(config.flavor_engine);
            let result = export_session_with_analysis(
                &session,
                analysis.as_ref(),
                flavor.as_mut(),
                &config,
                &export_opts,
            )
            .map_err(|err| err.to_string());
            let _ = tx.send(WorkerEvent::ExportFinished { generation, result });
            ctx.request_repaint();
        });

        generation
    }
}

fn synthesize_probe_from_session(session: &MultitrackSession) -> SessionProbe {
    let tracks = session
        .tracks
        .iter()
        .map(|track| TrackProbe {
            track_index: track.track_index,
            source_channels: track.source_channels,
            name: track.name.clone(),
            is_stereo: matches!(track.audio, StemChannels::Stereo(_)),
            is_silent: Some(track.is_silent),
            peak_dbfs: None,
            rms_dbfs: None,
        })
        .collect();
    SessionProbe {
        source_path: session.source_path.clone(),
        source_kind: session.source_kind,
        name: session.name.clone(),
        metadata: session.metadata.clone(),
        tracks,
    }
}

fn load_session_bundle(
    path: PathBuf,
    store: &ConfigStore,
    setup_override: Option<String>,
    generation: u64,
    tx: &mpsc::Sender<WorkerEvent>,
    ctx: &egui::Context,
) -> Result<Box<LoadedSessionBundle>, String> {
    let label = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session")
        .to_owned();
    let emit_load = |event: ProgressEvent| {
        let _ = tx.send(WorkerEvent::LoadProgress { generation, event });
        ctx.request_repaint();
    };
    emit_load(ProgressEvent::indeterminate(
        ProgressStage::Ingest,
        format!("Decoding {label}"),
    ));

    let sidecar_path = ConfigStore::sidecar_path_for_source(&path);
    let sidecar_opt = ConfigStore::load_sidecar(&sidecar_path).map_err(|err| err.to_string())?;
    let has_sidecar = sidecar_opt.is_some();
    let sidecar_metadata = sidecar_opt
        .as_ref()
        .map(|s| s.metadata.clone())
        .unwrap_or_default();
    let runtime = RuntimeOverrides {
        setup: setup_override,
        ..RuntimeOverrides::default()
    };
    let resolved_config = store
        .resolve_effective(sidecar_opt.as_ref(), &runtime)
        .map_err(|err| err.to_string())?;

    let ingest_opts = IngestOptions {
        include_silent: resolved_config.include_silent_tracks,
        ..IngestOptions::default()
    };

    let size_bytes = compute_path_size_bytes(&path);
    let probe_opt = probe_session(&path, &ingest_opts).ok();
    if let Some(ref probe_ref) = probe_opt {
        let _ = tx.send(WorkerEvent::LoadProbe {
            generation,
            probe: Box::new(probe_ref.clone()),
            size_bytes,
        });
        ctx.request_repaint();
    }

    let session = Arc::new(load_session(&path, &ingest_opts).map_err(|err| err.to_string())?);
    let probe = probe_opt.unwrap_or_else(|| synthesize_probe_from_session(&session));

    emit_load(ProgressEvent::determinate(
        ProgressStage::Analysis,
        0.62,
        "Analyzing stems",
    ));
    let analysis = analyze_session(
        &session,
        resolved_config.auto_gain_target_dbfs,
        resolved_config.tame_crest_threshold_db,
    );
    let _ = tx.send(WorkerEvent::LoadAnalysis {
        generation,
        analysis: analysis.clone(),
    });
    ctx.request_repaint();

    emit_load(ProgressEvent::determinate(
        ProgressStage::Analysis,
        0.80,
        "Building waveform overview",
    ));
    let raw_waveform = compute_raw_waveform_overview(&session, OVERVIEW_BINS);

    emit_load(ProgressEvent::determinate(
        ProgressStage::Analysis,
        0.92,
        "Calibrating analog bus",
    ));
    let calibration = compute_live_calibration(
        &session,
        &analysis,
        &resolved_config.tracks,
        resolved_config.subsonic_hpf_hz,
        resolved_config.export.target_lufs,
        true,
    );

    Ok(Box::new(LoadedSessionBundle {
        session,
        probe,
        size_bytes,
        analysis,
        resolved_config,
        sidecar_path,
        has_sidecar,
        sidecar_metadata,
        raw_waveform,
        calibration,
    }))
}

/// Computes total on-disk byte size for a single audio file or a `.tp7`/stem directory.
#[must_use]
pub fn compute_path_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }

    let mut total = 0_u64;
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(em) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if em.is_file() {
            total = total.saturating_add(em.len());
        } else if em.is_dir() {
            if let Ok(sub) = std::fs::read_dir(entry.path()) {
                for child in sub.flatten() {
                    if let Ok(cm) = std::fs::symlink_metadata(child.path()) {
                        if cm.is_file() {
                            total = total.saturating_add(cm.len());
                        }
                    }
                }
            }
        }
    }
    total
}

/// Performs a header-only probe and stat summary for a recent session entry.
#[must_use]
pub fn probe_recent_session_meta(path: &Path) -> RecentSessionMeta {
    if !path.exists() {
        return RecentSessionMeta {
            exists: false,
            size_bytes: 0,
            has_sidecar: false,
            source_kind: None,
            sample_rate: None,
            bit_depth: None,
            duration_sec: None,
            track_count: None,
            bpm: None,
        };
    }

    let size_bytes = compute_path_size_bytes(path);
    let has_sidecar = ConfigStore::sidecar_path_for_source(path).is_file();
    let probe = probe_session(path, &IngestOptions::default()).ok();

    if let Some(p) = probe {
        let duration_sec = if p.metadata.sample_rate > 0 {
            Some(p.metadata.num_frames as f64 / f64::from(p.metadata.sample_rate))
        } else {
            None
        };
        RecentSessionMeta {
            exists: true,
            size_bytes,
            has_sidecar,
            source_kind: Some(p.source_kind),
            sample_rate: Some(p.metadata.sample_rate),
            bit_depth: Some(p.metadata.bit_depth),
            duration_sec,
            track_count: Some(p.tracks.len()),
            bpm: p.metadata.bpm_acid.or(p.metadata.bpm_detected),
        }
    } else {
        RecentSessionMeta {
            exists: true,
            size_bytes,
            has_sidecar,
            source_kind: None,
            sample_rate: None,
            bit_depth: None,
            duration_sec: None,
            track_count: None,
            bpm: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roughcut_core::config::{
        ExportConfig, FlavorEngine, MacroSettings, ResolvedMetadataConfig, UiConfig,
    };
    use roughcut_core::dsp::DEFAULT_TARGET_LUFS;
    use roughcut_core::ingest::{SessionMetadata, SourceKind, StemChannels, StemTrack};
    use std::f64::consts::PI;

    fn make_test_session() -> (Arc<MultitrackSession>, SessionAnalysis, ResolvedConfig) {
        let sr = 48_000u32;
        let frames = sr as usize;
        let fs = f64::from(sr);
        let ch1: Vec<f32> = (0..frames)
            .map(|i| (0.25 * (2.0 * PI * 220.0 * (i as f64 / fs)).sin()) as f32)
            .collect();
        let ch2: Vec<f32> = (0..frames)
            .map(|i| (0.30 * (2.0 * PI * 440.0 * (i as f64 / fs)).sin()) as f32)
            .collect();

        let session = Arc::new(MultitrackSession {
            source_path: PathBuf::from("worker_test_session"),
            source_kind: SourceKind::StemDirectory,
            name: "worker_test_session".to_owned(),
            metadata: SessionMetadata {
                sample_rate: sr,
                bit_depth: 24,
                num_frames: frames,
                bpm_acid: None,
                bpm_detected: None,
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks: vec![
                StemTrack {
                    track_index: 1,
                    source_channels: (1, 1),
                    name: "Bass".to_owned(),
                    audio: StemChannels::Mono(ch1),
                    is_silent: false,
                },
                StemTrack {
                    track_index: 2,
                    source_channels: (2, 2),
                    name: "Lead".to_owned(),
                    audio: StemChannels::Mono(ch2),
                    is_silent: false,
                },
            ],
        });
        let analysis = analyze_session(&session, -18.0, 16.0);
        let config = ResolvedConfig {
            flavor_name: FlavorEngine::Swiss71.id().to_owned(),
            flavor_engine: FlavorEngine::Swiss71,
            setup_name: None,
            macros: MacroSettings::default(),
            auto_gain_target_dbfs: -18.0,
            subsonic_hpf_hz: 35.0,
            tame_crest_threshold_db: 16.0,
            include_silent_tracks: false,
            tracks: BTreeMap::new(),
            export: ExportConfig::default(),
            metadata: ResolvedMetadataConfig {
                title: None,
                artist: None,
                album: None,
                bpm: None,
                comment_prefix: None,
                preserve_riff_chunks: true,
            },
            ui: UiConfig::default(),
        };
        (session, analysis, config)
    }

    #[test]
    fn processed_waveform_scheduler_cancels_in_flight_job_on_reschedule() {
        let ctx = egui::Context::default();
        let mut sched = ProcessedWaveformScheduler::new();
        sched.schedule_with_delay(0);
        assert!(sched.is_updating());

        let (gen1, flag1) = sched
            .poll_ready(&ctx)
            .expect("zero-delay waveform pass should start immediately");
        assert!(!flag1.load(Ordering::Relaxed));
        assert!(sched.is_updating());

        // Rescheduling must immediately flip the in-flight job's cancel flag and advance generation.
        sched.schedule_with_delay(300);
        assert!(flag1.load(Ordering::Relaxed));
        assert!(sched.is_updating());
        assert_ne!(sched.generation(), gen1);
    }

    #[test]
    fn calibration_scheduler_freezes_while_solo_active_then_fires_when_cleared() {
        let ctx = egui::Context::default();
        let (session, analysis, config) = make_test_session();
        let mut mgr = WorkerManager::new();

        mgr.schedule_calibration(0);
        assert!(mgr.is_calibration_pending());

        // While Solo is active, tick_calibration must remain frozen and retain dirty state.
        mgr.tick_calibration(
            true,
            &session,
            &analysis,
            &config.tracks,
            config.subsonic_hpf_hz,
            DEFAULT_TARGET_LUFS,
            &ctx,
        );
        assert!(mgr.is_calibration_pending());
        std::thread::sleep(Duration::from_millis(20));
        assert!(mgr.poll_events().is_empty());

        // Clearing Solo lets the pending calibration fire and produce CalibrationReady.
        mgr.tick_calibration(
            false,
            &session,
            &analysis,
            &config.tracks,
            config.subsonic_hpf_hz,
            DEFAULT_TARGET_LUFS,
            &ctx,
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut received = None;
        while Instant::now() < deadline {
            for ev in mgr.poll_events() {
                if let WorkerEvent::CalibrationReady { calibration, .. } = ev {
                    received = Some(calibration);
                }
            }
            if received.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let cal = received.expect("calibration should complete once solo clears");
        assert!(cal.sum_metrics.integrated_lufs.is_finite());
        assert!(!mgr.is_calibration_pending());
    }

    #[test]
    fn worker_manager_drops_stale_load_progress_events() {
        let mut mgr = WorkerManager::new();
        mgr.load_generation = 2;

        mgr.tx
            .send(WorkerEvent::LoadProgress {
                generation: 1,
                event: ProgressEvent::determinate(ProgressStage::Analysis, 0.50, "Stale"),
            })
            .expect("send stale");
        mgr.tx
            .send(WorkerEvent::LoadProgress {
                generation: 2,
                event: ProgressEvent::determinate(ProgressStage::Analysis, 0.80, "Current"),
            })
            .expect("send current");

        let events = mgr.poll_events();
        assert_eq!(events.len(), 1);
        match &events[0] {
            WorkerEvent::LoadProgress { generation, event } => {
                assert_eq!(*generation, 2);
                assert_eq!(event.detail, "Current");
                assert_eq!(event.fraction, Some(0.80));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn worker_manager_drops_stale_probe_and_analysis_events() {
        let mut mgr = WorkerManager::new();
        mgr.load_generation = 3;
        let (_sess, analysis, _) = make_test_session();
        let probe = SessionProbe {
            source_path: PathBuf::from("test.wav"),
            source_kind: roughcut_core::ingest::SourceKind::WavFile,
            name: "test".to_owned(),
            metadata: _sess.metadata.clone(),
            tracks: Vec::new(),
        };

        mgr.tx
            .send(WorkerEvent::LoadProbe {
                generation: 2,
                probe: Box::new(probe.clone()),
                size_bytes: 128,
            })
            .expect("send stale probe");
        mgr.tx
            .send(WorkerEvent::LoadAnalysis {
                generation: 2,
                analysis: analysis.clone(),
            })
            .expect("send stale analysis");
        mgr.tx
            .send(WorkerEvent::LoadProbe {
                generation: 3,
                probe: Box::new(probe),
                size_bytes: 256,
            })
            .expect("send current probe");

        let events = mgr.poll_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            WorkerEvent::LoadProbe {
                generation: 3,
                size_bytes: 256,
                ..
            }
        ));
    }

    #[test]
    fn compute_path_size_and_probe_recent_session_meta_cover_missing_and_real_wav() {
        let root = std::env::temp_dir().join("rc_test_recent_meta");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create root");

        let missing = probe_recent_session_meta(&root.join("does_not_exist.wav"));
        assert!(!missing.exists);
        assert_eq!(missing.size_bytes, 0);
        assert!(missing.source_kind.is_none());

        let wav_path = root.join("probe_test.wav");
        roughcut_core::export::write_preview_wav_24bit(
            &wav_path,
            &vec![0.1_f32; 4800],
            &vec![-0.1_f32; 4800],
            48_000,
        )
        .expect("write wav");

        assert!(compute_path_size_bytes(&wav_path) > 0);
        assert!(compute_path_size_bytes(&root) >= compute_path_size_bytes(&wav_path));

        let meta = probe_recent_session_meta(&wav_path);
        assert!(meta.exists);
        assert!(!meta.has_sidecar);
        assert_eq!(meta.source_kind, Some(roughcut_core::ingest::SourceKind::WavFile));
        assert_eq!(meta.sample_rate, Some(48_000));
        assert_eq!(meta.bit_depth, Some(24));
        assert_eq!(meta.track_count, Some(1));
        assert!(meta.duration_sec.is_some_and(|d| (d - 0.1).abs() < 1e-3));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn worker_manager_drops_stale_waveform_chunks_without_clearing_in_flight() {
        let mut mgr = WorkerManager::new();
        mgr.waveform.generation = 4;
        mgr.waveform.in_flight = true;

        let bin = WaveformBin {
            min: -0.5,
            max: 0.5,
            rms: 0.25,
        };
        mgr.tx
            .send(WorkerEvent::ProcessedWaveformChunk {
                generation: 3,
                start_bin: 0,
                bins: vec![bin],
                left_bins: vec![bin],
                right_bins: vec![bin],
            })
            .expect("send stale chunk");
        mgr.tx
            .send(WorkerEvent::ProcessedWaveformChunk {
                generation: 4,
                start_bin: 20,
                bins: vec![bin],
                left_bins: vec![bin],
                right_bins: vec![bin],
            })
            .expect("send current chunk");

        let events = mgr.poll_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            WorkerEvent::ProcessedWaveformChunk {
                generation: 4,
                start_bin: 20,
                ..
            }
        ));
        assert!(mgr.is_waveform_updating());
    }

    #[test]
    fn worker_manager_drops_stale_export_events_after_cancel_or_load() {
        let mut mgr = WorkerManager::new();
        mgr.export_generation = 1;

        mgr.tx
            .send(WorkerEvent::ExportProgress {
                generation: 1,
                event: ProgressEvent::determinate(ProgressStage::Encode, 0.25, "Stale export"),
            })
            .expect("send stale export progress");
        mgr.tx
            .send(WorkerEvent::ExportFinished {
                generation: 1,
                result: Err("stale error".to_owned()),
            })
            .expect("send stale export finished");

        // Cancelling background jobs bumps export_generation, dropping in-flight gen-1 events.
        mgr.cancel_background_jobs();
        let gen_after_cancel = mgr.export_generation;
        assert_eq!(gen_after_cancel, 2);
        assert!(mgr.poll_events().is_empty());

        // Emitting events at the current generation delivers them; spawn_load_session bumps it again.
        let ctx = egui::Context::default();
        let root = std::env::temp_dir().join("rc_test_export_gen");
        let _ = std::fs::remove_dir_all(&root);
        let store = ConfigStore::from_dir(&root);

        mgr.tx
            .send(WorkerEvent::ExportProgress {
                generation: gen_after_cancel,
                event: ProgressEvent::determinate(ProgressStage::Encode, 0.50, "Pre-load"),
            })
            .expect("send gen-2 progress");
        mgr.tx
            .send(WorkerEvent::ExportFinished {
                generation: gen_after_cancel,
                result: Err("pre-load finished".to_owned()),
            })
            .expect("send gen-2 finished");

        let _ = mgr.spawn_load_session(root.join("missing.wav"), store, None, ctx);
        assert_eq!(mgr.export_generation, 3);

        mgr.tx
            .send(WorkerEvent::ExportProgress {
                generation: mgr.export_generation,
                event: ProgressEvent::determinate(ProgressStage::Encode, 0.90, "Current"),
            })
            .expect("send gen-3 progress");

        let events = mgr.poll_events();
        let export_events: Vec<_> = events
            .into_iter()
            .filter(|ev| {
                matches!(
                    ev,
                    WorkerEvent::ExportProgress { .. } | WorkerEvent::ExportFinished { .. }
                )
            })
            .collect();
        assert_eq!(export_events.len(), 1);
        match &export_events[0] {
            WorkerEvent::ExportProgress { generation, event } => {
                assert_eq!(*generation, 3);
                assert_eq!(event.detail, "Current");
            }
            other => panic!("unexpected export event: {other:?}"),
        }
    }
}
