//! Background worker threads for session loading, solo-locked calibration, waveform rendering, and export.

use crate::audio::{StreamSeekControl, StreamingAudioSource};
use crate::state::RecentSessionMeta;
use roughcut_core::config::{
    ConfigStore, CutDefinition, MetadataOverrides, ResolvedConfig, ResolvedTrackConfig,
    RuntimeOverrides,
};
use roughcut_core::dsp::analysis::SILENCE_THRESHOLD_DBFS;
use roughcut_core::dsp::{
    compute_live_calibration, compute_live_calibration_from_reader,
    compute_processed_waveform_overview_from_reader_streaming,
    compute_processed_waveform_overview_streaming, compute_raw_waveform_overview, BypassMode,
    LiveCalibrationTable, ProgressiveWaveformBuilder, SessionAnalysis, StreamingSessionAnalyzer,
    WaveformBin, WaveformOverview,
};
use roughcut_core::export::{
    export_cuts_from_reader_with_analysis, export_cuts_streaming_with_analysis,
    export_session_with_analysis, export_stream_with_analysis, ExportOptions, ExportRange,
    ExportReport,
};
use roughcut_core::flavors::create_flavor;
use roughcut_core::ingest::{
    open_stream, probe_session, AudioChunk, IngestOptions, MultitrackSession, SessionProbe,
    StemChannels, StemTrack,
};
use roughcut_core::progress::{ProgressCallback, ProgressEvent};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Number of visual bins computed for dual-layer waveform overviews.
pub const OVERVIEW_BINS: usize = 1200;

/// Sessions up to 15 minutes are promoted into a zero-latency RAM slab after streaming startup.
pub const RAM_PROMOTION_MAX_SEC: f64 = 15.0 * 60.0;

/// Chunk size (frames) used by background streaming analysis & RAM promotion.
const STREAM_ANALYSIS_CHUNK_FRAMES: usize = 16_384;

/// Chunk size (frames) used by the Disk Streamer thread to top up `rtrb` rings.
const STREAM_DISK_CHUNK_FRAMES: usize = 4_096;

/// Target ring capacity (seconds) per active channel on the Disk Streamer thread.
const STREAM_RING_SECONDS: usize = 8;

/// Pre-fill duration (seconds) before emitting `WorkerEvent::StreamReady`.
const STREAM_PREFILL_SECONDS: f64 = 0.5;

/// Default debounce delay for background auto-calibration recalculations.
pub const CALIBRATION_DEBOUNCE_MS: u64 = 150;

/// Default debounce delay for cancellable processed-waveform rendering.
pub const WAVEFORM_DEBOUNCE_MS: u64 = 300;

/// Typed events emitted from background worker threads back to the UI controller.
#[derive(Debug)]
pub enum WorkerEvent {
    SessionProbed {
        generation: u64,
        probe: Box<SessionProbe>,
        size_bytes: u64,
        sidecar_path: PathBuf,
        has_sidecar: bool,
        sidecar_metadata: MetadataOverrides,
        sidecar_cuts: Vec<CutDefinition>,
        resolved_config: Box<ResolvedConfig>,
        provisional_auto_trims: Vec<f32>,
        provisional_tames: Vec<bool>,
        explicit_user_touched: Vec<bool>,
        supports_direct_seek: bool,
    },
    StreamReady {
        generation: u64,
        streaming_source: StreamingAudioSource,
    },
    StreamReopened {
        generation: u64,
        streaming_source: StreamingAudioSource,
        initial_frame: usize,
        was_playing: bool,
    },
    WaveformProgress {
        generation: u64,
        overview: WaveformOverview,
        scanned_frames: usize,
    },
    RamPromoted {
        generation: u64,
        session: Arc<MultitrackSession>,
    },
    AnalysisReady {
        generation: u64,
        analysis: SessionAnalysis,
        total_frames: usize,
    },
    StreamOpenFailed {
        generation: u64,
        error: String,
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
        bypass: BypassMode,
        result: Result<ExportReport, String>,
    },
}

/// Parameters for a background single-pass multi-Cut export job.
pub struct CutsExportRequest {
    pub session: Option<Arc<MultitrackSession>>,
    pub source_path: PathBuf,
    pub ingest_options: IngestOptions,
    pub analysis: Option<SessionAnalysis>,
    pub config: ResolvedConfig,
    pub cuts: Vec<CutDefinition>,
    pub bypass: BypassMode,
}

/// Shared DSP parameters passed to background processed-waveform renderers.
pub struct WaveformRenderParams {
    pub calibration: LiveCalibrationTable,
    pub config: ResolvedConfig,
    pub ceiling_dbtp: f32,
}

/// Debounced background calibration scheduler that freezes recalculation while `Solo` is active.
#[derive(Debug)]
pub struct CalibrationScheduler {
    generation: u64,
    dirty: bool,
    due_at: Option<Instant>,
    cancel_flag: Arc<AtomicBool>,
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

    /// Returns `true` when a calibration pass is queued or currently executing.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.dirty || self.in_flight
    }

    /// Returns `true` when calibration is actively running, or queued while Solo Lock is inactive.
    #[must_use]
    pub const fn is_active(&self, solo_active: bool) -> bool {
        self.in_flight || (self.dirty && !solo_active)
    }

    /// Schedules a debounced calibration recalculation after `delay_ms` milliseconds.
    pub fn schedule(&mut self, delay_ms: u64) {
        self.cancel_flag.store(true, Ordering::Relaxed);
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.generation = self.generation.wrapping_add(1);
        self.dirty = true;
        self.due_at = Some(Instant::now() + Duration::from_millis(delay_ms));
        self.in_flight = false;
    }

    /// Cancels any pending or in-flight calibration results.
    pub fn cancel(&mut self) {
        self.cancel_flag.store(true, Ordering::Relaxed);
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.generation = self.generation.wrapping_add(1);
        self.dirty = false;
        self.due_at = None;
        self.in_flight = false;
    }

    /// Checks whether a debounced pass should spawn; freezes cleanly while `solo_active` is `true`.
    fn poll_ready(&mut self, solo_active: bool, ctx: &egui::Context) -> Option<(u64, Arc<AtomicBool>)> {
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
        Some((self.generation, Arc::clone(&self.cancel_flag)))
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
    active_load_gen_atomic: Arc<AtomicU64>,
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
            active_load_gen_atomic: Arc::new(AtomicU64::new(0)),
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
                WorkerEvent::SessionProbed { generation, .. }
                | WorkerEvent::StreamReady { generation, .. }
                | WorkerEvent::StreamReopened { generation, .. }
                | WorkerEvent::WaveformProgress { generation, .. }
                | WorkerEvent::RamPromoted { generation, .. }
                | WorkerEvent::AnalysisReady { generation, .. }
                | WorkerEvent::StreamOpenFailed { generation, .. } => {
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

    /// Opens a session immediately via `probe_session` + `rtrb` Disk Streamer (`< 250 ms` to
    /// `Paused (Ready)`) and runs progressive waveform scanning, Pass 1 analysis, and optional
    /// `<= 15 min` RAM promotion in the background.
    pub fn spawn_open_session_streaming(
        &mut self,
        path: PathBuf,
        store: ConfigStore,
        setup_override: Option<String>,
        ctx: egui::Context,
    ) -> u64 {
        self.cancel_background_jobs();
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        self.active_load_gen_atomic
            .store(generation, Ordering::Release);
        let active_gen = Arc::clone(&self.active_load_gen_atomic);
        let tx = self.tx.clone();

        std::thread::spawn(move || {
            let size_bytes = compute_path_size_bytes(&path);
            let sidecar_path = ConfigStore::sidecar_path_for_source(&path);
            let sidecar = match ConfigStore::load_sidecar(&sidecar_path) {
                Ok(sc) => sc,
                Err(e) => {
                    let _ = tx.send(WorkerEvent::StreamOpenFailed {
                        generation,
                        error: e.to_string(),
                    });
                    ctx.request_repaint();
                    return;
                }
            };
            let has_sidecar = sidecar.is_some();
            let runtime = RuntimeOverrides {
                setup: setup_override,
                ..RuntimeOverrides::default()
            };
            let resolved_config = match store.resolve_effective(sidecar.as_ref(), &runtime) {
                Ok(cfg) => cfg,
                Err(e) => {
                    let _ = tx.send(WorkerEvent::StreamOpenFailed {
                        generation,
                        error: e.to_string(),
                    });
                    ctx.request_repaint();
                    return;
                }
            };
            let setup = resolved_config
                .setup_name
                .as_deref()
                .and_then(|name| store.load_setup(name).ok());

            let ingest_opts = IngestOptions {
                include_silent: resolved_config.include_silent_tracks,
                ..IngestOptions::default()
            };
            let probe = match probe_session(&path, &ingest_opts) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(WorkerEvent::StreamOpenFailed {
                        generation,
                        error: e.to_string(),
                    });
                    ctx.request_repaint();
                    return;
                }
            };
            if active_gen.load(Ordering::Acquire) != generation {
                return;
            }

            // Compute `.tp7/` provisional `TRIM` & `TAME` from header metrics, and track which
            // tracks were explicitly set by Setup Profile or session sidecar (`user_touched`).
            let mut provisional_auto_trims = Vec::with_capacity(probe.tracks.len());
            let mut provisional_tames = Vec::with_capacity(probe.tracks.len());
            let mut explicit_user_touched = Vec::with_capacity(probe.tracks.len());
            let auto_trim_mode = resolved_config.auto_trim_mode;
            let linked_prov_trim = match auto_trim_mode {
                roughcut_core::config::AutoTrimMode::Linked => {
                    roughcut_core::dsp::linked_auto_trim_db_from_rms(
                        probe
                            .tracks
                            .iter()
                            .filter(|tp| !tp.is_silent.unwrap_or(false))
                            .filter_map(|tp| tp.rms_dbfs)
                            .filter(|rms| *rms > SILENCE_THRESHOLD_DBFS),
                        resolved_config.auto_gain_target_dbfs,
                    )
                }
                _ => 0.0,
            };
            for tp in &probe.tracks {
                let is_silent = tp.is_silent.unwrap_or(false);
                let (prov_trim, prov_tame) = if is_silent {
                    (0.0, false)
                } else {
                    match tp.rms_dbfs {
                        Some(rms) if rms.is_finite() && rms > SILENCE_THRESHOLD_DBFS => {
                            let trim = match auto_trim_mode {
                                roughcut_core::config::AutoTrimMode::Linked => linked_prov_trim,
                                roughcut_core::config::AutoTrimMode::Independent => {
                                    roughcut_core::dsp::compute_independent_auto_trim_db(
                                        rms,
                                        resolved_config.auto_gain_target_dbfs,
                                        false,
                                    )
                                }
                                roughcut_core::config::AutoTrimMode::Off => 0.0,
                            };
                            let tame = tp.peak_dbfs.filter(|p| p.is_finite()).is_some_and(|p| {
                                roughcut_core::dsp::should_auto_tame(
                                    false,
                                    p,
                                    trim,
                                    p - rms,
                                    resolved_config.tame_crest_threshold_db,
                                )
                            });
                            (trim, tame)
                        }
                        _ => (0.0, false),
                    }
                };
                provisional_auto_trims.push(prov_trim);
                provisional_tames.push(prov_tame);

                let setup_touched = setup.as_ref().is_some_and(|s| {
                    s.tracks
                        .iter()
                        .any(|ov| ov.track_index == tp.track_index && (ov.trim_db.is_some() || ov.tame.is_some()))
                });
                let sidecar_touched = sidecar.as_ref().is_some_and(|sc| {
                    sc.tracks
                        .iter()
                        .any(|ov| ov.track_index == tp.track_index && (ov.trim_db.is_some() || ov.tame.is_some()))
                });
                explicit_user_touched.push(setup_touched || sidecar_touched);
            }

            let mut reader = match open_stream(&path, &ingest_opts) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(WorkerEvent::StreamOpenFailed {
                        generation,
                        error: e.to_string(),
                    });
                    ctx.request_repaint();
                    return;
                }
            };
            let supports_direct_seek = reader.supports_direct_seek();
            let sidecar_metadata = sidecar
                .as_ref()
                .map(|sc| sc.metadata.clone())
                .unwrap_or_default();
            let sidecar_cuts = sidecar
                .as_ref()
                .map(|sc| sc.cuts.clone())
                .unwrap_or_default();
            let ag_target_dbfs = resolved_config.auto_gain_target_dbfs;
            let auto_trim_mode = resolved_config.auto_trim_mode;
            let tame_threshold_db = resolved_config.tame_crest_threshold_db;

            let _ = tx.send(WorkerEvent::SessionProbed {
                generation,
                probe: Box::new(probe.clone()),
                size_bytes,
                sidecar_path,
                has_sidecar,
                sidecar_metadata,
                sidecar_cuts,
                resolved_config: Box::new(resolved_config),
                provisional_auto_trims,
                provisional_tames,
                explicit_user_touched,
                supports_direct_seek,
            });
            ctx.request_repaint();

            // If the container was already decoded into memory (e.g. `.mka`), share it directly
            // with Pass 1 analysis and RAM promotion without a second decode or ring overhead.
            if let Some(predecoded) = reader.predecoded_session() {
                let analysis = roughcut_core::dsp::analyze_session_with_mode(
                    &predecoded,
                    ag_target_dbfs,
                    tame_threshold_db,
                    auto_trim_mode,
                );
                let overview = compute_raw_waveform_overview(&predecoded, OVERVIEW_BINS);
                let total_frames = predecoded
                    .tracks
                    .iter()
                    .map(|t| t.audio.len())
                    .max()
                    .unwrap_or(predecoded.metadata.num_frames);
                if active_gen.load(Ordering::Acquire) != generation {
                    return;
                }
                let _ = tx.send(WorkerEvent::WaveformProgress {
                    generation,
                    overview,
                    scanned_frames: total_frames,
                });
                let _ = tx.send(WorkerEvent::RamPromoted {
                    generation,
                    session: predecoded,
                });
                let _ = tx.send(WorkerEvent::AnalysisReady {
                    generation,
                    analysis,
                    total_frames,
                });
                ctx.request_repaint();
                return;
            }

            let sr = probe.metadata.sample_rate.max(1);
            let total_frames = probe.metadata.num_frames;
            let duration_sec = total_frames as f64 / f64::from(sr);
            let promote_to_ram = total_frames > 0 && duration_sec <= RAM_PROMOTION_MAX_SEC;
            let ring_cap = (sr as usize)
                .saturating_mul(STREAM_RING_SECONDS)
                .max(STREAM_DISK_CHUNK_FRAMES * 2);
            let prefill_frames = if total_frames > 0 {
                ((f64::from(sr) * STREAM_PREFILL_SECONDS).round() as usize)
                    .min(total_frames)
                    .max(1)
            } else {
                ((f64::from(sr) * STREAM_PREFILL_SECONDS).round() as usize).max(1)
            };

            let mut producers = Vec::with_capacity(probe.tracks.len());
            let mut consumers = Vec::with_capacity(probe.tracks.len());
            for tp in &probe.tracks {
                let (pl, cl) = rtrb::RingBuffer::<f32>::new(ring_cap);
                if tp.is_stereo {
                    let (pr, cr) = rtrb::RingBuffer::<f32>::new(ring_cap);
                    producers.push((pl, Some(pr)));
                    consumers.push((cl, Some(cr)));
                } else {
                    producers.push((pl, None));
                    consumers.push((cl, None));
                }
            }
            let seek_ctrl = Arc::new(StreamSeekControl::new(supports_direct_seek));
            let mut pending_streaming_source =
                Some(StreamingAudioSource::new(consumers, Arc::clone(&seek_ctrl), sr));

            // Always run Pass 1 / progressive waveform / optional RAM promotion on an independent
            // reader so user seeks or full `rtrb` rings while Paused never truncate or stall analysis.
            {
                let analysis_path = path.clone();
                let analysis_opts = ingest_opts.clone();
                let analysis_probe = probe.clone();
                let analysis_tx = tx.clone();
                let analysis_ctx = ctx.clone();
                let analysis_gen = Arc::clone(&active_gen);
                let analysis_seek = Arc::clone(&seek_ctrl);
                std::thread::spawn(move || {
                    run_analysis_from_stream(
                        generation,
                        analysis_gen,
                        analysis_path,
                        analysis_opts,
                        analysis_probe,
                        ag_target_dbfs,
                        auto_trim_mode,
                        tame_threshold_db,
                        analysis_seek,
                        promote_to_ram,
                        analysis_tx,
                        analysis_ctx,
                    );
                });
            }

            // Pre-fill `~0.5 s` before emitting `StreamReady`, then keep rings filled until shutdown.
            let mut prefilled = 0usize;
            let mut last_seek_gen = seek_ctrl.seek_generation.load(Ordering::Acquire);

            while active_gen.load(Ordering::Acquire) == generation
                && !seek_ctrl.shutdown.load(Ordering::Acquire)
            {
                let cur_seek_gen = seek_ctrl.seek_generation.load(Ordering::Acquire);
                if cur_seek_gen != last_seek_gen {
                    last_seek_gen = cur_seek_gen;
                    let mut target = seek_ctrl.seek_target.load(Ordering::Relaxed) as usize;
                    if !supports_direct_seek && promote_to_ram {
                        let wm = seek_ctrl.watermark_frame.load(Ordering::Acquire) as usize;
                        target = target.min(wm);
                    }
                    let _ = reader.seek_frame(target);
                    seek_ctrl.eof_reached.store(false, Ordering::Relaxed);
                }

                let min_slots = producers
                    .iter()
                    .map(|(pl, pr)| {
                        let l_free = pl.slots();
                        pr.as_ref().map_or(l_free, |r| l_free.min(r.slots()))
                    })
                    .min()
                    .unwrap_or(0);

                if min_slots < STREAM_DISK_CHUNK_FRAMES && pending_streaming_source.is_none() {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }

                let want = min_slots.min(STREAM_DISK_CHUNK_FRAMES);
                if want == 0 {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }

                match reader.read_chunk(want) {
                    Ok(Some(chunk)) => {
                        let n = chunk.num_frames;
                        if !supports_direct_seek {
                            let end = chunk.start_frame.saturating_add(n) as u64;
                            seek_ctrl.watermark_frame.fetch_max(end, Ordering::Release);
                        }
                        for (t_idx, stem) in chunk.tracks.iter().enumerate() {
                            let Some((pl, pr)) = producers.get_mut(t_idx) else {
                                continue;
                            };
                            match stem {
                                StemChannels::Mono(ch) => {
                                    for &s in ch {
                                        let _ = pl.push(s);
                                    }
                                }
                                StemChannels::Stereo([l, r]) => {
                                    for (&sl, &sr_s) in l.iter().zip(r.iter()) {
                                        let _ = pl.push(sl);
                                        if let Some(r_tx) = pr.as_mut() {
                                            let _ = r_tx.push(sr_s);
                                        }
                                    }
                                }
                            }
                        }
                        prefilled = prefilled.saturating_add(n);
                        if prefilled >= prefill_frames {
                            if let Some(src) = pending_streaming_source.take() {
                                let _ = tx.send(WorkerEvent::StreamReady {
                                    generation,
                                    streaming_source: src,
                                });
                                ctx.request_repaint();
                            }
                        }
                    }
                    Ok(None) => {
                        seek_ctrl.eof_reached.store(true, Ordering::Release);
                        if let Some(src) = pending_streaming_source.take() {
                            let _ = tx.send(WorkerEvent::StreamReady {
                                generation,
                                streaming_source: src,
                            });
                            ctx.request_repaint();
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    Err(e) => {
                        if pending_streaming_source.is_some() {
                            let _ = tx.send(WorkerEvent::StreamOpenFailed {
                                generation,
                                error: e.to_string(),
                            });
                            ctx.request_repaint();
                        }
                        return;
                    }
                }
            }
        });

        generation
    }

    /// Reopens only the playback `rtrb` Disk Streamer thread at `initial_frame` (used when
    /// switching audio output devices during a streaming session without re-running Pass 1).
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_reopen_playback_stream(
        &mut self,
        path: PathBuf,
        ingest_opts: IngestOptions,
        probe: SessionProbe,
        initial_frame: usize,
        was_playing: bool,
        ctx: egui::Context,
    ) {
        let generation = self.load_generation;
        let active_gen = Arc::clone(&self.active_load_gen_atomic);
        let tx = self.tx.clone();

        std::thread::spawn(move || {
            let mut reader = match open_stream(&path, &ingest_opts) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(WorkerEvent::StreamOpenFailed {
                        generation,
                        error: e.to_string(),
                    });
                    ctx.request_repaint();
                    return;
                }
            };
            let supports_direct_seek = reader.supports_direct_seek();
            let _ = reader.seek_frame(initial_frame);
            let sr = probe.metadata.sample_rate.max(1);
            let total_frames = probe.metadata.num_frames;
            let ring_cap = (sr as usize)
                .saturating_mul(STREAM_RING_SECONDS)
                .max(STREAM_DISK_CHUNK_FRAMES * 2);
            let prefill_frames = if total_frames > 0 {
                ((f64::from(sr) * STREAM_PREFILL_SECONDS).round() as usize)
                    .min(total_frames)
                    .max(1)
            } else {
                ((f64::from(sr) * STREAM_PREFILL_SECONDS).round() as usize).max(1)
            };

            let mut producers = Vec::with_capacity(probe.tracks.len());
            let mut consumers = Vec::with_capacity(probe.tracks.len());
            for tp in &probe.tracks {
                let (pl, cl) = rtrb::RingBuffer::<f32>::new(ring_cap);
                if tp.is_stereo {
                    let (pr, cr) = rtrb::RingBuffer::<f32>::new(ring_cap);
                    producers.push((pl, Some(pr)));
                    consumers.push((cl, Some(cr)));
                } else {
                    producers.push((pl, None));
                    consumers.push((cl, None));
                }
            }
            let seek_ctrl = Arc::new(StreamSeekControl::new(supports_direct_seek));
            let mut pending = Some(StreamingAudioSource::new(
                consumers,
                Arc::clone(&seek_ctrl),
                sr,
            ));
            let mut prefilled = 0usize;
            let mut last_seek_gen = seek_ctrl.seek_generation.load(Ordering::Acquire);

            while active_gen.load(Ordering::Acquire) == generation
                && !seek_ctrl.shutdown.load(Ordering::Acquire)
            {
                let cur_seek_gen = seek_ctrl.seek_generation.load(Ordering::Acquire);
                if cur_seek_gen != last_seek_gen {
                    last_seek_gen = cur_seek_gen;
                    let target = seek_ctrl.seek_target.load(Ordering::Relaxed) as usize;
                    let _ = reader.seek_frame(target);
                    seek_ctrl.eof_reached.store(false, Ordering::Relaxed);
                }

                let min_slots = producers
                    .iter()
                    .map(|(pl, pr)| {
                        let l_free = pl.slots();
                        pr.as_ref().map_or(l_free, |r| l_free.min(r.slots()))
                    })
                    .min()
                    .unwrap_or(0);
                if min_slots < STREAM_DISK_CHUNK_FRAMES && pending.is_none() {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                let want = min_slots.min(STREAM_DISK_CHUNK_FRAMES);
                if want == 0 {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                match reader.read_chunk(want) {
                    Ok(Some(chunk)) => {
                        let n = chunk.num_frames;
                        for (t_idx, stem) in chunk.tracks.iter().enumerate() {
                            let Some((pl, pr)) = producers.get_mut(t_idx) else {
                                continue;
                            };
                            match stem {
                                StemChannels::Mono(ch) => {
                                    for &s in ch {
                                        let _ = pl.push(s);
                                    }
                                }
                                StemChannels::Stereo([l, r]) => {
                                    for (&sl, &sr_s) in l.iter().zip(r.iter()) {
                                        let _ = pl.push(sl);
                                        if let Some(r_tx) = pr.as_mut() {
                                            let _ = r_tx.push(sr_s);
                                        }
                                    }
                                }
                            }
                        }
                        prefilled = prefilled.saturating_add(n);
                        if prefilled >= prefill_frames {
                            if let Some(src) = pending.take() {
                                let _ = tx.send(WorkerEvent::StreamReopened {
                                    generation,
                                    streaming_source: src,
                                    initial_frame,
                                    was_playing,
                                });
                                ctx.request_repaint();
                            }
                        }
                    }
                    Ok(None) => {
                        seek_ctrl.eof_reached.store(true, Ordering::Release);
                        if let Some(src) = pending.take() {
                            let _ = tx.send(WorkerEvent::StreamReopened {
                                generation,
                                streaming_source: src,
                                initial_frame,
                                was_playing,
                            });
                            ctx.request_repaint();
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    Err(e) => {
                        if pending.is_some() {
                            let _ = tx.send(WorkerEvent::StreamOpenFailed {
                                generation,
                                error: e.to_string(),
                            });
                            ctx.request_repaint();
                        }
                        return;
                    }
                }
            }
        });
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
        let Some((generation, _cancel)) = self.calibration.poll_ready(solo_active, ctx) else {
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

    /// Advances the calibration scheduler for `> 15 min` streaming-only sessions without a RAM slab.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_calibration_streaming(
        &mut self,
        solo_active: bool,
        source_path: PathBuf,
        ingest_options: IngestOptions,
        analysis: &SessionAnalysis,
        track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
        subsonic_hpf_hz: f32,
        target_lufs: f32,
        ctx: &egui::Context,
    ) {
        let Some((generation, cancel)) = self.calibration.poll_ready(solo_active, ctx) else {
            return;
        };

        let analysis = analysis.clone();
        let track_configs = track_configs.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let Ok(mut reader) = open_stream(&source_path, &ingest_options) else {
                return;
            };
            if let Some(calibration) = compute_live_calibration_from_reader(
                &mut *reader,
                &analysis,
                &track_configs,
                subsonic_hpf_hz,
                target_lufs,
                true,
                &cancel,
            ) {
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(WorkerEvent::CalibrationReady {
                        generation,
                        calibration,
                    });
                    ctx.request_repaint();
                }
            }
        });
    }

    /// Immediately cancels any in-flight processed-waveform pass and resets the `300 ms` timer.
    pub fn schedule_processed_waveform(&mut self) {
        self.waveform.schedule_with_delay(WAVEFORM_DEBOUNCE_MS);
    }

    /// Immediately cancels any in-flight processed-waveform pass and queues an immediate (`0 ms`) pass.
    pub fn schedule_processed_waveform_immediate(&mut self) {
        self.waveform.schedule_with_delay(0);
    }

    /// Spawns the processed-waveform background pass once its debounce timer elapses
    /// and no auto-calibration pass is actively running (unless `solo_active` freezes calibration).
    pub fn tick_processed_waveform(
        &mut self,
        solo_active: bool,
        session: &Arc<MultitrackSession>,
        analysis: &SessionAnalysis,
        params: WaveformRenderParams,
        ctx: &egui::Context,
    ) {
        if self.calibration.is_active(solo_active) {
            return;
        }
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
                &params.calibration,
                &params.config,
                params.ceiling_dbtp,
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

    /// Spawns a streaming processed-waveform pass from disk for `> 15 min` sessions without a RAM slab,
    /// deferring while auto-calibration is actively running (unless `solo_active` freezes calibration).
    #[allow(clippy::too_many_arguments)]
    pub fn tick_processed_waveform_streaming(
        &mut self,
        solo_active: bool,
        source_path: PathBuf,
        ingest_options: IngestOptions,
        analysis: &SessionAnalysis,
        calibration: LiveCalibrationTable,
        config: ResolvedConfig,
        ceiling_dbtp: f32,
        known_total_frames: Option<usize>,
        ctx: &egui::Context,
    ) {
        if self.calibration.is_active(solo_active) {
            return;
        }
        let Some((generation, cancel)) = self.waveform.poll_ready(ctx) else {
            return;
        };

        let analysis = analysis.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let Ok(mut reader) = open_stream(&source_path, &ingest_options) else {
                return;
            };
            let chunk_tx = tx.clone();
            let chunk_ctx = ctx.clone();
            if let Some(overview) = compute_processed_waveform_overview_from_reader_streaming(
                &mut *reader,
                &analysis,
                &calibration,
                &config,
                ceiling_dbtp,
                OVERVIEW_BINS,
                known_total_frames,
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

    /// Cancels any pending or active processed-waveform job without touching calibration or export.
    pub fn cancel_processed_waveform(&mut self) {
        self.waveform.cancel();
    }

    /// Returns `true` if an auto-calibration pass is queued or running.
    #[must_use]
    pub const fn is_calibration_pending(&self) -> bool {
        self.calibration.is_pending()
    }

    /// Returns `true` if an auto-calibration pass is actively running, or queued while Solo is inactive.
    #[must_use]
    pub const fn is_calibration_active(&self, solo_active: bool) -> bool {
        self.calibration.is_active(solo_active)
    }

    #[cfg(test)]
    pub(crate) fn test_tx(&self) -> mpsc::Sender<WorkerEvent> {
        self.tx.clone()
    }

    #[cfg(test)]
    pub(crate) const fn test_load_generation(&self) -> u64 {
        self.load_generation
    }

    #[cfg(test)]
    pub(crate) const fn test_waveform_in_flight(&self) -> bool {
        self.waveform.in_flight
    }

    /// Cancels pending and active background calibration, processed-waveform, and export jobs.
    pub fn cancel_background_jobs(&mut self) {
        self.calibration.cancel();
        self.waveform.cancel();
        self.export_generation = self.export_generation.wrapping_add(1);
    }

    /// Spawns a multi-format export pass on a background thread with progress reporting.
    /// Reuses `session` in RAM when available (`<= 15 min`), or streams chunk-by-chunk via
    /// `export_stream_with_analysis` for `> 15 min` marathon sessions.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_export(
        &mut self,
        session: Option<Arc<MultitrackSession>>,
        source_path: PathBuf,
        ingest_options: IngestOptions,
        analysis: Option<SessionAnalysis>,
        config: ResolvedConfig,
        bypass: BypassMode,
        range: Option<ExportRange>,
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
                range,
                progress: Some(progress_cb),
            };
            let mut flavor = create_flavor(config.flavor_engine);
            let result = match (session, analysis) {
                (Some(session), analysis_opt) => export_session_with_analysis(
                    &session,
                    analysis_opt.as_ref(),
                    flavor.as_mut(),
                    &config,
                    &export_opts,
                )
                .map_err(|err| err.to_string()),
                (None, Some(analysis)) => match open_stream(&source_path, &ingest_options) {
                    Ok(mut reader) => export_stream_with_analysis(
                        &mut *reader,
                        &analysis,
                        flavor.as_mut(),
                        &config,
                        &export_opts,
                    )
                    .map_err(|err| err.to_string()),
                    Err(err) => Err(err.to_string()),
                },
                (None, None) => Err("Pass 1 analysis must finish before streaming export".to_owned()),
            };
            let _ = tx.send(WorkerEvent::ExportFinished { generation, bypass, result });
            ctx.request_repaint();
        });

        generation
    }

    /// Spawns a single-pass multi-Cut export pass on a background thread with per-Cut progress.
    /// Uses `export_cuts_streaming_with_analysis` for RAM sessions and
    /// `export_cuts_from_reader_with_analysis` for streaming sessions.
    pub fn spawn_cuts_export(&mut self, req: CutsExportRequest, ctx: egui::Context) -> u64 {
        let CutsExportRequest {
            session,
            source_path,
            ingest_options,
            analysis,
            config,
            cuts,
            bypass,
        } = req;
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
                range: None,
                progress: Some(progress_cb),
            };
            let flavor_engine = config.flavor_engine;
            let mut make_flavor = move || create_flavor(flavor_engine);
            let multi_res = match (session, analysis) {
                (Some(session), analysis_opt) => export_cuts_streaming_with_analysis(
                    &session,
                    analysis_opt.as_ref(),
                    &mut make_flavor,
                    &config,
                    &cuts,
                    &export_opts,
                )
                .map_err(|err| err.to_string()),
                (None, Some(analysis)) => match open_stream(&source_path, &ingest_options) {
                    Ok(mut reader) => export_cuts_from_reader_with_analysis(
                        &mut *reader,
                        &analysis,
                        &mut make_flavor,
                        &config,
                        &cuts,
                        &export_opts,
                    )
                    .map_err(|err| err.to_string()),
                    Err(err) => Err(err.to_string()),
                },
                (None, None) => {
                    Err("Pass 1 analysis must finish before streaming multi-Cut export".to_owned())
                }
            };
            let result = multi_res.map(|multi| {
                let artifacts = multi
                    .cuts
                    .iter()
                    .flat_map(|c| c.artifacts.iter().cloned())
                    .collect();
                let (sum_metrics, auto_calibrate_gain_db, max_flavor_gr_db, avg_flavor_gr_db) =
                    multi.cuts.first().map_or(
                        (
                            roughcut_core::dsp::StereoSumMetrics {
                                integrated_lufs: -120.0,
                                gated_rms_dbfs: -120.0,
                                peak_dbfs: -120.0,
                                crest_factor_db: 0.0,
                            },
                            0.0,
                            0.0,
                            0.0,
                        ),
                        |c| {
                            (
                                c.sum_metrics,
                                c.auto_calibrate_gain_db,
                                c.max_flavor_gr_db,
                                c.avg_flavor_gr_db,
                            )
                        },
                    );
                ExportReport {
                    output_dir: multi.output_dir,
                    artifacts,
                    analysis: multi.analysis,
                    sum_metrics,
                    auto_calibrate_gain_db,
                    max_flavor_gr_db,
                    avg_flavor_gr_db,
                }
            });
            let _ = tx.send(WorkerEvent::ExportFinished { generation, bypass, result });
            ctx.request_repaint();
        });

        generation
    }
}

struct StreamingAnalysisLoop {
    generation: u64,
    active_gen: Arc<AtomicU64>,
    probe: SessionProbe,
    analyzer: StreamingSessionAnalyzer,
    waveform: ProgressiveWaveformBuilder,
    ram_tracks: Option<Vec<StemChannels>>,
    seek_ctrl: Arc<StreamSeekControl>,
    tx: mpsc::Sender<WorkerEvent>,
    ctx: egui::Context,
    last_emit: Instant,
    scanned_frames: usize,
}

impl StreamingAnalysisLoop {
    #[allow(clippy::too_many_arguments)]
    fn new(
        generation: u64,
        active_gen: Arc<AtomicU64>,
        probe: SessionProbe,
        ag_target_dbfs: f32,
        auto_trim_mode: roughcut_core::config::AutoTrimMode,
        tame_threshold_db: f32,
        seek_ctrl: Arc<StreamSeekControl>,
        promote_to_ram: bool,
        tx: mpsc::Sender<WorkerEvent>,
        ctx: egui::Context,
    ) -> Self {
        let total_frames = probe.metadata.num_frames;
        let sr = probe.metadata.sample_rate.max(1);
        let ram_tracks = promote_to_ram.then(|| {
            probe
                .tracks
                .iter()
                .map(|tp| {
                    let cap = total_frames.min(sr as usize * 120);
                    if tp.is_stereo {
                        StemChannels::Stereo([Vec::with_capacity(cap), Vec::with_capacity(cap)])
                    } else {
                        StemChannels::Mono(Vec::with_capacity(cap))
                    }
                })
                .collect()
        });
        Self {
            generation,
            active_gen,
            analyzer: StreamingSessionAnalyzer::with_mode(
                &probe,
                ag_target_dbfs,
                tame_threshold_db,
                auto_trim_mode,
            ),
            waveform: ProgressiveWaveformBuilder::new(total_frames, sr, OVERVIEW_BINS),
            probe,
            ram_tracks,
            seek_ctrl,
            tx,
            ctx,
            last_emit: Instant::now(),
            scanned_frames: 0,
        }
    }

    fn is_cancelled(&self) -> bool {
        self.active_gen.load(Ordering::Acquire) != self.generation
    }

    fn push_chunk(&mut self, chunk: AudioChunk) {
        let end = chunk.start_frame.saturating_add(chunk.num_frames);
        self.scanned_frames = self.scanned_frames.max(end);
        self.seek_ctrl
            .watermark_frame
            .fetch_max(self.scanned_frames as u64, Ordering::Release);

        self.analyzer.push_chunk(&chunk);
        self.waveform.push_chunk(&chunk);

        if let Some(ref mut ram) = self.ram_tracks {
            for (dst, src) in ram.iter_mut().zip(chunk.tracks) {
                match (dst, src) {
                    (StemChannels::Mono(d), StemChannels::Mono(s)) => d.extend_from_slice(&s),
                    (StemChannels::Stereo([dl, dr]), StemChannels::Stereo([sl, sr])) => {
                        dl.extend_from_slice(&sl);
                        dr.extend_from_slice(&sr);
                    }
                    _ => {}
                }
            }
        }

        if self.last_emit.elapsed() >= Duration::from_millis(60) {
            let overview = self.waveform.snapshot();
            let _ = self.tx.send(WorkerEvent::WaveformProgress {
                generation: self.generation,
                overview,
                scanned_frames: self.scanned_frames,
            });
            self.ctx.request_repaint();
            self.last_emit = Instant::now();
        }
    }

    fn finish(mut self) {
        if self.is_cancelled() {
            return;
        }
        let mut overview = self.waveform.finish();
        let analysis = self.analyzer.finish();

        if let Some(mut ram_tracks) = self.ram_tracks.take() {
            let mut tracks = Vec::with_capacity(ram_tracks.len());
            for (idx, (tp, mut audio)) in self
                .probe
                .tracks
                .iter()
                .zip(ram_tracks.drain(..))
                .enumerate()
            {
                match &mut audio {
                    StemChannels::Mono(v) => v.shrink_to_fit(),
                    StemChannels::Stereo([l, r]) => {
                        l.shrink_to_fit();
                        r.shrink_to_fit();
                    }
                }
                let is_silent = analysis
                    .stems
                    .get(idx)
                    .map_or(tp.is_silent.unwrap_or(false), |s| s.is_silent);
                tracks.push(StemTrack {
                    track_index: tp.track_index,
                    source_channels: tp.source_channels,
                    name: tp.name.clone(),
                    audio,
                    is_silent,
                });
            }
            let actual_frames = tracks
                .iter()
                .map(|t| t.audio.len())
                .max()
                .unwrap_or(self.scanned_frames);
            let mut metadata = self.probe.metadata.clone();
            if metadata.num_frames == 0 && actual_frames > 0 {
                metadata.num_frames = actual_frames;
            }
            let session = Arc::new(MultitrackSession {
                source_path: self.probe.source_path.clone(),
                source_kind: self.probe.source_kind,
                name: self.probe.name.clone(),
                metadata,
                tracks,
            });
            if overview.bins.is_empty() && actual_frames > 0 {
                overview = compute_raw_waveform_overview(&session, OVERVIEW_BINS);
            }
            let _ = self.tx.send(WorkerEvent::WaveformProgress {
                generation: self.generation,
                overview,
                scanned_frames: self.scanned_frames.max(actual_frames),
            });
            let _ = self.tx.send(WorkerEvent::RamPromoted {
                generation: self.generation,
                session,
            });
        } else {
            let _ = self.tx.send(WorkerEvent::WaveformProgress {
                generation: self.generation,
                overview,
                scanned_frames: self.scanned_frames,
            });
        }

        let _ = self.tx.send(WorkerEvent::AnalysisReady {
            generation: self.generation,
            analysis,
            total_frames: self.scanned_frames,
        });
        self.ctx.request_repaint();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_analysis_from_stream(
    generation: u64,
    active_gen: Arc<AtomicU64>,
    path: PathBuf,
    opts: IngestOptions,
    probe: SessionProbe,
    ag_target_dbfs: f32,
    auto_trim_mode: roughcut_core::config::AutoTrimMode,
    tame_threshold_db: f32,
    seek_ctrl: Arc<StreamSeekControl>,
    promote_to_ram: bool,
    tx: mpsc::Sender<WorkerEvent>,
    ctx: egui::Context,
) {
    let Ok(mut reader) = open_stream(&path, &opts) else {
        return;
    };
    let mut state = StreamingAnalysisLoop::new(
        generation,
        active_gen,
        probe,
        ag_target_dbfs,
        auto_trim_mode,
        tame_threshold_db,
        seek_ctrl,
        promote_to_ram,
        tx,
        ctx,
    );
    loop {
        if state.is_cancelled() {
            return;
        }
        match reader.read_chunk(STREAM_ANALYSIS_CHUNK_FRAMES) {
            Ok(Some(chunk)) => state.push_chunk(chunk),
            Ok(None) => break,
            Err(_) => return,
        }
    }
    state.finish();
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
    use roughcut_core::progress::ProgressStage;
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
        let analysis = roughcut_core::dsp::analyze_session(&session, -18.0, 16.0);
        let config = ResolvedConfig {
            flavor_name: FlavorEngine::Swiss71.id().to_owned(),
            flavor_engine: FlavorEngine::Swiss71,
            setup_name: None,
            macros: MacroSettings::default(),
            auto_gain_target_dbfs: -18.0,
            auto_trim_mode: roughcut_core::config::AutoTrimMode::Linked,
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
    fn worker_manager_drops_stale_stream_and_analysis_events() {
        let mut mgr = WorkerManager::new();
        mgr.load_generation = 3;
        let (_sess, analysis, _) = make_test_session();

        mgr.tx
            .send(WorkerEvent::AnalysisReady {
                generation: 2,
                analysis: analysis.clone(),
                total_frames: 128,
            })
            .expect("send stale analysis");
        mgr.tx
            .send(WorkerEvent::StreamOpenFailed {
                generation: 2,
                error: "stale".to_owned(),
            })
            .expect("send stale open error");
        mgr.tx
            .send(WorkerEvent::AnalysisReady {
                generation: 3,
                analysis,
                total_frames: 256,
            })
            .expect("send current analysis");

        let events = mgr.poll_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            WorkerEvent::AnalysisReady {
                generation: 3,
                total_frames: 256,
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
                bypass: BypassMode::Off,
                result: Err("stale error".to_owned()),
            })
            .expect("send stale export finished");

        // Cancelling background jobs bumps export_generation, dropping in-flight gen-1 events.
        mgr.cancel_background_jobs();
        let gen_after_cancel = mgr.export_generation;
        assert_eq!(gen_after_cancel, 2);
        assert!(mgr.poll_events().is_empty());

        // Emitting events at the current generation delivers them; spawn_open_session_streaming bumps it again.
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
                bypass: BypassMode::Raw,
                result: Err("pre-load finished".to_owned()),
            })
            .expect("send gen-2 finished");

        let _ = mgr.spawn_open_session_streaming(root.join("missing.wav"), store, None, ctx);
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

    #[test]
    fn streaming_open_completes_waveform_ram_promotion_and_analysis_while_paused() {
        let dir = std::env::temp_dir().join(format!(
            "roughcut_stream_open_wf_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Write a 2-second 48 kHz stereo 16-bit WAV file.
        let wav_path = dir.join("paused_open.wav");
        let sr = 48_000_u32;
        let frames = sr as usize * 2;
        let mut wav_bytes = Vec::new();
        let data_bytes = (frames * 2 * 2) as u32;
        wav_bytes.extend_from_slice(b"RIFF");
        wav_bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav_bytes.extend_from_slice(b"WAVE");
        wav_bytes.extend_from_slice(b"fmt ");
        wav_bytes.extend_from_slice(&16u32.to_le_bytes());
        wav_bytes.extend_from_slice(&1u16.to_le_bytes());
        wav_bytes.extend_from_slice(&2u16.to_le_bytes());
        wav_bytes.extend_from_slice(&sr.to_le_bytes());
        wav_bytes.extend_from_slice(&(sr * 4).to_le_bytes());
        wav_bytes.extend_from_slice(&4u16.to_le_bytes());
        wav_bytes.extend_from_slice(&16u16.to_le_bytes());
        wav_bytes.extend_from_slice(b"data");
        wav_bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let s = ((0.4 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / sr as f32).sin())
                * 32767.0) as i16;
            wav_bytes.extend_from_slice(&s.to_le_bytes());
            wav_bytes.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(&wav_path, wav_bytes).unwrap();

        let store = ConfigStore::resolve(Some(&dir.join("cfg"))).unwrap();
        let ctx = egui::Context::default();
        let mut mgr = WorkerManager::new();
        mgr.spawn_open_session_streaming(wav_path, store, None, ctx);

        let mut saw_probed = false;
        let mut saw_stream_ready = false;
        let mut saw_waveform = false;
        let mut saw_ram = false;
        let mut saw_analysis = false;

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !(saw_stream_ready && saw_ram && saw_analysis) {
            for ev in mgr.poll_events() {
                match ev {
                    WorkerEvent::SessionProbed { .. } => saw_probed = true,
                    WorkerEvent::StreamReady { streaming_source, .. } => {
                        // Never pop rings (simulates Paused state); shutdown cleanly on drop.
                        streaming_source.seek_ctrl.shutdown.store(true, Ordering::Release);
                        saw_stream_ready = true;
                    }
                    WorkerEvent::WaveformProgress { overview, .. } => {
                        if !overview.bins.is_empty() {
                            saw_waveform = true;
                        }
                    }
                    WorkerEvent::RamPromoted { .. } => saw_ram = true,
                    WorkerEvent::AnalysisReady { .. } => saw_analysis = true,
                    WorkerEvent::StreamOpenFailed { error, .. } => panic!("open failed: {error}"),
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(saw_probed, "expected SessionProbed");
        assert!(saw_stream_ready, "expected StreamReady");
        assert!(saw_waveform, "expected non-empty WaveformProgress");
        assert!(saw_ram, "expected RamPromoted");
        assert!(saw_analysis, "expected AnalysisReady");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
