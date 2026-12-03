//! Lock-free atomic parameter bridge, telemetry snapshots, and zero-allocation
//! real-time callback processor for `roughcut-ui` (`AGENTS.md` §3.3 & §3.6).

use portable_atomic::AtomicF32;
use roughcut_core::config::{FlavorEngine, MacroSettings};
use roughcut_core::dsp::limiter::LOSSLESS_CEILING_DBTP;
use roughcut_core::dsp::preview::{
    flavor_engine_from_index, flavor_engine_index, LiveCalibrationTable, LivePreviewFrameParams,
    LiveTrackParams, PreviewDspGraph, PreviewTelemetrySnapshot, StereoCubicResampler,
};
use roughcut_core::ingest::MultitrackSession;
use rtrb::{Consumer, Producer, PushError};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

/// Maximum number of stems supported in the lock-free real-time mixer table.
pub const MAX_LIVE_TRACKS: usize = 32;

const RETIRE_OVERFLOW_CAP: usize = 8;

/// Lock-free atomic mirror of [`LiveTrackParams`] for a single stem strip.
#[derive(Debug)]
pub struct AtomicTrackParams {
    trim_db: AtomicF32,
    pan: AtomicF32,
    tame: AtomicBool,
    mute: AtomicBool,
    solo: AtomicBool,
}

impl AtomicTrackParams {
    /// Creates a new atomic track slot initialized from `initial`.
    #[must_use]
    pub fn new(initial: LiveTrackParams) -> Self {
        Self {
            trim_db: AtomicF32::new(initial.trim_db),
            pan: AtomicF32::new(initial.pan),
            tame: AtomicBool::new(initial.tame),
            mute: AtomicBool::new(initial.mute),
            solo: AtomicBool::new(initial.solo),
        }
    }

    /// Reads the track parameters with `Ordering::Relaxed`.
    #[inline]
    #[must_use]
    pub fn load(&self) -> LiveTrackParams {
        LiveTrackParams {
            trim_db: self.trim_db.load(Ordering::Relaxed),
            pan: self.pan.load(Ordering::Relaxed),
            tame: self.tame.load(Ordering::Relaxed),
            mute: self.mute.load(Ordering::Relaxed),
            solo: self.solo.load(Ordering::Relaxed),
        }
    }

    /// Stores updated track parameters with `Ordering::Relaxed`.
    #[inline]
    pub fn store(&self, params: &LiveTrackParams) {
        self.trim_db.store(params.trim_db, Ordering::Relaxed);
        self.pan.store(params.pan, Ordering::Relaxed);
        self.tame.store(params.tame, Ordering::Relaxed);
        self.mute.store(params.mute, Ordering::Relaxed);
        self.solo.store(params.solo, Ordering::Relaxed);
    }
}

impl Default for AtomicTrackParams {
    fn default() -> Self {
        Self::new(LiveTrackParams::default())
    }
}

/// Lock-free shared parameter block written by the UI thread and read on the audio thread.
#[derive(Debug)]
pub struct AudioSharedParams {
    flavor_idx: AtomicU8,
    drive: AtomicF32,
    glue: AtomicF32,
    tone: AtomicF32,
    width: AtomicF32,
    ceiling_dbtp: AtomicF32,
    monitor_gain_db: AtomicF32,
    bypass: AtomicBool,
    track_count: AtomicUsize,
    tracks: [AtomicTrackParams; MAX_LIVE_TRACKS],
}

impl AudioSharedParams {
    /// Creates a new shared parameter block initialized to neutral mastering defaults.
    #[must_use]
    pub fn new() -> Self {
        let macros = MacroSettings::default();
        Self {
            flavor_idx: AtomicU8::new(flavor_engine_index(FlavorEngine::Swiss71) as u8),
            drive: AtomicF32::new(macros.drive),
            glue: AtomicF32::new(macros.glue),
            tone: AtomicF32::new(macros.tone),
            width: AtomicF32::new(macros.width),
            ceiling_dbtp: AtomicF32::new(LOSSLESS_CEILING_DBTP),
            monitor_gain_db: AtomicF32::new(0.0),
            bypass: AtomicBool::new(false),
            track_count: AtomicUsize::new(0),
            tracks: std::array::from_fn(|_| AtomicTrackParams::default()),
        }
    }

    /// Sets the active mastering flavor engine (`0..=4`).
    #[inline]
    pub fn set_flavor(&self, flavor: FlavorEngine) {
        self.flavor_idx
            .store(flavor_engine_index(flavor) as u8, Ordering::Relaxed);
    }

    /// Sets all four master macro values (`DRIVE`, `GLUE`, `TONE`, `WIDTH`).
    #[inline]
    pub fn set_macros(&self, macros: MacroSettings) {
        self.drive.store(macros.drive, Ordering::Relaxed);
        self.glue.store(macros.glue, Ordering::Relaxed);
        self.tone.store(macros.tone, Ordering::Relaxed);
        self.width.store(macros.width, Ordering::Relaxed);
    }

    /// Sets the level-matched `A/B BYPASS` state.
    #[inline]
    pub fn set_bypass(&self, bypass: bool) {
        self.bypass.store(bypass, Ordering::Relaxed);
    }

    /// Sets the active True-Peak limiter ceiling in `dBTP`.
    #[inline]
    pub fn set_ceiling_dbtp(&self, ceiling_dbtp: f32) {
        self.ceiling_dbtp.store(ceiling_dbtp, Ordering::Relaxed);
    }

    /// Sets the post-limiter monitor gain in `dB`.
    #[inline]
    pub fn set_monitor_gain_db(&self, monitor_gain_db: f32) {
        self.monitor_gain_db
            .store(monitor_gain_db, Ordering::Relaxed);
    }

    /// Replaces the entire live track list (up to [`MAX_LIVE_TRACKS`]).
    pub fn set_tracks(&self, tracks: &[LiveTrackParams]) {
        let count = tracks.len().min(MAX_LIVE_TRACKS);
        self.track_count.store(count, Ordering::Relaxed);
        for (slot, params) in self.tracks.iter().zip(tracks.iter()).take(count) {
            slot.store(params);
        }
        let default_track = LiveTrackParams::default();
        for slot in self.tracks.iter().skip(count) {
            slot.store(&default_track);
        }
    }

    /// Updates a single track slot by index if within [`MAX_LIVE_TRACKS`].
    #[inline]
    pub fn set_track(&self, index: usize, params: LiveTrackParams) {
        if let Some(slot) = self.tracks.get(index) {
            slot.store(&params);
        }
    }

    /// Returns the active live track count (clamped to [`MAX_LIVE_TRACKS`]).
    #[inline]
    #[must_use]
    pub fn track_count(&self) -> usize {
        self.track_count
            .load(Ordering::Relaxed)
            .min(MAX_LIVE_TRACKS)
    }

    /// Snapshots all shared parameters into a pre-allocated stack buffer with zero heap allocations.
    #[inline]
    pub fn read_into<'a>(
        &self,
        track_buf: &'a mut [LiveTrackParams; MAX_LIVE_TRACKS],
    ) -> LivePreviewFrameParams<'a> {
        let flavor = flavor_engine_from_index(self.flavor_idx.load(Ordering::Relaxed) as usize);
        let macros = MacroSettings {
            drive: self.drive.load(Ordering::Relaxed),
            glue: self.glue.load(Ordering::Relaxed),
            tone: self.tone.load(Ordering::Relaxed),
            width: self.width.load(Ordering::Relaxed),
        };
        let bypass = self.bypass.load(Ordering::Relaxed);
        let ceiling_dbtp = self.ceiling_dbtp.load(Ordering::Relaxed);
        let monitor_gain_db = self.monitor_gain_db.load(Ordering::Relaxed);
        let count = self.track_count();

        for (dst, src) in track_buf[..count].iter_mut().zip(self.tracks[..count].iter()) {
            *dst = src.load();
        }

        LivePreviewFrameParams {
            flavor,
            macros,
            bypass,
            ceiling_dbtp,
            monitor_gain_db,
            tracks: &track_buf[..count],
        }
    }
}

impl Default for AudioSharedParams {
    fn default() -> Self {
        Self::new()
    }
}

/// Immutable telemetry snapshot polled at 60 Hz by the UI thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TelemetrySnapshot {
    pub playhead_frame: usize,
    pub is_playing: bool,
    pub vu_gr_db: f32,
    pub limiter_gr_db: f32,
    pub out_peak_l: f32,
    pub out_peak_r: f32,
    pub stem_peaks: [f32; MAX_LIVE_TRACKS],
    pub stem_peaks_l: [f32; MAX_LIVE_TRACKS],
    pub stem_peaks_r: [f32; MAX_LIVE_TRACKS],
    pub device_sample_rate: u32,
    pub session_sample_rate: u32,
    pub is_resampling: bool,
    pub stream_error: bool,
}

impl Default for TelemetrySnapshot {
    fn default() -> Self {
        Self {
            playhead_frame: 0,
            is_playing: false,
            vu_gr_db: 0.0,
            limiter_gr_db: 0.0,
            out_peak_l: 0.0,
            out_peak_r: 0.0,
            stem_peaks: [0.0; MAX_LIVE_TRACKS],
            stem_peaks_l: [0.0; MAX_LIVE_TRACKS],
            stem_peaks_r: [0.0; MAX_LIVE_TRACKS],
            device_sample_rate: 0,
            session_sample_rate: 0,
            is_resampling: false,
            stream_error: false,
        }
    }
}

/// Lock-free telemetry block written by the audio callback and read by the UI thread.
#[derive(Debug)]
pub struct AudioTelemetry {
    playhead_frame: AtomicU64,
    is_playing: AtomicBool,
    vu_gr_db: AtomicF32,
    limiter_gr_db: AtomicF32,
    out_peak_l: AtomicF32,
    out_peak_r: AtomicF32,
    stem_peaks: [AtomicF32; MAX_LIVE_TRACKS],
    stem_peaks_l: [AtomicF32; MAX_LIVE_TRACKS],
    stem_peaks_r: [AtomicF32; MAX_LIVE_TRACKS],
    device_sample_rate: AtomicU32,
    session_sample_rate: AtomicU32,
    is_resampling: AtomicBool,
    stream_error: AtomicBool,
}

impl AudioTelemetry {
    /// Creates zeroed telemetry counters.
    #[must_use]
    pub fn new() -> Self {
        Self {
            playhead_frame: AtomicU64::new(0),
            is_playing: AtomicBool::new(false),
            vu_gr_db: AtomicF32::new(0.0),
            limiter_gr_db: AtomicF32::new(0.0),
            out_peak_l: AtomicF32::new(0.0),
            out_peak_r: AtomicF32::new(0.0),
            stem_peaks: std::array::from_fn(|_| AtomicF32::new(0.0)),
            stem_peaks_l: std::array::from_fn(|_| AtomicF32::new(0.0)),
            stem_peaks_r: std::array::from_fn(|_| AtomicF32::new(0.0)),
            device_sample_rate: AtomicU32::new(0),
            session_sample_rate: AtomicU32::new(0),
            is_resampling: AtomicBool::new(false),
            stream_error: AtomicBool::new(false),
        }
    }

    fn load_stem_array(src: &[AtomicF32; MAX_LIVE_TRACKS]) -> [f32; MAX_LIVE_TRACKS] {
        let mut out = [0.0_f32; MAX_LIVE_TRACKS];
        for (dst, atom) in out.iter_mut().zip(src.iter()) {
            *dst = atom.load(Ordering::Relaxed);
        }
        out
    }

    #[inline]
    fn store_stem_array(dst: &[AtomicF32; MAX_LIVE_TRACKS], src: &[f32]) {
        let count = src.len().min(MAX_LIVE_TRACKS);
        for (atom, &val) in dst[..count].iter().zip(src[..count].iter()) {
            atom.store(val, Ordering::Relaxed);
        }
        for atom in &dst[count..] {
            atom.store(0.0, Ordering::Relaxed);
        }
    }

    #[inline]
    fn clear_stem_array(dst: &[AtomicF32; MAX_LIVE_TRACKS]) {
        for atom in dst {
            atom.store(0.0, Ordering::Relaxed);
        }
    }

    /// Reads an atomic snapshot of all live meters and transport state.
    #[must_use]
    pub fn snapshot(&self) -> TelemetrySnapshot {
        TelemetrySnapshot {
            playhead_frame: self.playhead_frame.load(Ordering::Relaxed) as usize,
            is_playing: self.is_playing.load(Ordering::Relaxed),
            vu_gr_db: self.vu_gr_db.load(Ordering::Relaxed),
            limiter_gr_db: self.limiter_gr_db.load(Ordering::Relaxed),
            out_peak_l: self.out_peak_l.load(Ordering::Relaxed),
            out_peak_r: self.out_peak_r.load(Ordering::Relaxed),
            stem_peaks: Self::load_stem_array(&self.stem_peaks),
            stem_peaks_l: Self::load_stem_array(&self.stem_peaks_l),
            stem_peaks_r: Self::load_stem_array(&self.stem_peaks_r),
            device_sample_rate: self.device_sample_rate.load(Ordering::Relaxed),
            session_sample_rate: self.session_sample_rate.load(Ordering::Relaxed),
            is_resampling: self.is_resampling.load(Ordering::Relaxed),
            stream_error: self.stream_error.load(Ordering::Relaxed),
        }
    }

    /// Publishes DSP graph meters from the audio thread with zero allocations.
    #[inline]
    pub(crate) fn publish_graph_snapshot(&self, snap: &PreviewTelemetrySnapshot<'_>) {
        self.playhead_frame
            .store(snap.playhead_frame as u64, Ordering::Relaxed);
        self.is_playing.store(snap.is_playing, Ordering::Relaxed);
        self.vu_gr_db.store(snap.vu_gr_db, Ordering::Relaxed);
        self.limiter_gr_db
            .store(snap.limiter_gr_db, Ordering::Relaxed);
        self.out_peak_l.store(snap.out_peak_l, Ordering::Relaxed);
        self.out_peak_r.store(snap.out_peak_r, Ordering::Relaxed);

        Self::store_stem_array(&self.stem_peaks, snap.stem_peaks);
        Self::store_stem_array(&self.stem_peaks_l, snap.stem_peaks_l);
        Self::store_stem_array(&self.stem_peaks_r, snap.stem_peaks_r);
    }

    /// Clears playback meters and playhead state when no session is loaded.
    #[inline]
    pub(crate) fn clear_playback_meters(&self) {
        self.playhead_frame.store(0, Ordering::Relaxed);
        self.is_playing.store(false, Ordering::Relaxed);
        self.vu_gr_db.store(0.0, Ordering::Relaxed);
        self.limiter_gr_db.store(0.0, Ordering::Relaxed);
        self.out_peak_l.store(0.0, Ordering::Relaxed);
        self.out_peak_r.store(0.0, Ordering::Relaxed);
        Self::clear_stem_array(&self.stem_peaks);
        Self::clear_stem_array(&self.stem_peaks_l);
        Self::clear_stem_array(&self.stem_peaks_r);
    }

    /// Updates sample-rate and resampling telemetry fields.
    #[inline]
    pub(crate) fn set_stream_info(&self, session_sr: u32, device_sr: u32, is_resampling: bool) {
        self.session_sample_rate
            .store(session_sr, Ordering::Relaxed);
        self.device_sample_rate.store(device_sr, Ordering::Relaxed);
        self.is_resampling.store(is_resampling, Ordering::Relaxed);
    }

    /// Updates the hardware stream error indicator flag.
    #[inline]
    pub(crate) fn set_stream_error(&self, has_error: bool) {
        self.stream_error.store(has_error, Ordering::Relaxed);
    }
}

impl Default for AudioTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

/// Pre-allocated live audio bundle transferred over the SPSC command ring.
pub struct LoadedAudioSlot {
    pub session: Arc<MultitrackSession>,
    pub graph: Box<PreviewDspGraph>,
    pub resampler: StereoCubicResampler,
}

/// Control commands sent from the UI/control thread to the real-time audio callback.
pub enum AudioCommand {
    LoadSession(Box<LoadedAudioSlot>),
    UnloadSession,
    SetPlaying(bool),
    Seek(usize),
    SetLoop(Option<(usize, usize)>),
    UpdateCalibration(LiveCalibrationTable),
}

/// Zero-allocation, zero-deallocation callback processor executed on the audio thread.
///
/// Any replaced [`LoadedAudioSlot`] is returned through `retired_tx` so `Drop`/`free`
/// never executes on the real-time audio thread.
pub(crate) struct AudioCallbackProcessor {
    shared: Arc<AudioSharedParams>,
    telemetry: Arc<AudioTelemetry>,
    cmd_rx: Consumer<AudioCommand>,
    retired_tx: Producer<Box<LoadedAudioSlot>>,
    active: Option<Box<LoadedAudioSlot>>,
    overflow_retire: [Option<Box<LoadedAudioSlot>>; RETIRE_OVERFLOW_CAP],
    track_buf: [LiveTrackParams; MAX_LIVE_TRACKS],
}

impl AudioCallbackProcessor {
    pub(crate) fn new(
        shared: Arc<AudioSharedParams>,
        telemetry: Arc<AudioTelemetry>,
        cmd_rx: Consumer<AudioCommand>,
        retired_tx: Producer<Box<LoadedAudioSlot>>,
    ) -> Self {
        Self {
            shared,
            telemetry,
            cmd_rx,
            retired_tx,
            active: None,
            overflow_retire: std::array::from_fn(|_| None),
            track_buf: [LiveTrackParams::default(); MAX_LIVE_TRACKS],
        }
    }

    fn flush_overflow_retire(&mut self) {
        for slot_opt in &mut self.overflow_retire {
            if let Some(slot) = slot_opt.take() {
                if let Err(PushError::Full(returned)) = self.retired_tx.push(slot) {
                    *slot_opt = Some(returned);
                    break;
                }
            }
        }
    }

    fn has_retire_capacity(&self) -> bool {
        !self.retired_tx.is_full() || self.overflow_retire.iter().any(Option::is_none)
    }

    fn retire_slot(&mut self, slot: Box<LoadedAudioSlot>) {
        if let Err(PushError::Full(returned)) = self.retired_tx.push(slot) {
            if let Some(dst) = self.overflow_retire.iter_mut().find(|s| s.is_none()) {
                *dst = Some(returned);
            } else {
                // `process_commands` checks `has_retire_capacity()` before popping slot-replacing commands.
                debug_assert!(false, "retire overflow buffer exhausted");
                if let Some(slot) = self.active.as_mut() {
                    let _ = slot;
                }
                std::mem::forget(returned);
            }
        }
    }

    fn process_commands(&mut self) {
        self.flush_overflow_retire();

        while let Ok(peeked) = self.cmd_rx.peek() {
            let needs_retire = matches!(
                peeked,
                AudioCommand::LoadSession(_) | AudioCommand::UnloadSession
            );
            if needs_retire && self.active.is_some() && !self.has_retire_capacity() {
                break;
            }

            let Ok(cmd) = self.cmd_rx.pop() else {
                break;
            };

            match cmd {
                AudioCommand::LoadSession(new_slot) => {
                    let session_sr = new_slot.resampler.session_sample_rate();
                    let device_sr = new_slot.resampler.device_sample_rate();
                    let is_resampling = !new_slot.resampler.is_bypassed();
                    self.telemetry
                        .set_stream_info(session_sr, device_sr, is_resampling);

                    if let Some(old_slot) = self.active.replace(new_slot) {
                        self.retire_slot(old_slot);
                    }
                }
                AudioCommand::UnloadSession => {
                    if let Some(old_slot) = self.active.take() {
                        self.retire_slot(old_slot);
                    }
                    self.telemetry.set_stream_info(
                        0,
                        self.telemetry.snapshot().device_sample_rate,
                        false,
                    );
                    self.telemetry.clear_playback_meters();
                }
                AudioCommand::SetPlaying(playing) => {
                    if let Some(slot) = self.active.as_deref_mut() {
                        slot.graph.set_playing(playing);
                    }
                }
                AudioCommand::Seek(frame) => {
                    if let Some(slot) = self.active.as_deref_mut() {
                        let was_playing = slot.graph.is_playing();
                        slot.graph.request_seek(frame);
                        if !was_playing {
                            slot.resampler.reset();
                        }
                    }
                }
                AudioCommand::SetLoop(range) => {
                    if let Some(slot) = self.active.as_deref_mut() {
                        slot.graph.set_loop_range(range);
                    }
                }
                AudioCommand::UpdateCalibration(calibration) => {
                    if let Some(slot) = self.active.as_deref_mut() {
                        slot.graph.set_calibration(calibration);
                    }
                }
            }
        }
    }

    /// Renders `frame_count` stereo frames via `write_frame(frame_idx, left, right)` with zero
    /// heap allocations, locks, or drops.
    pub(crate) fn render_stereo_frames(
        &mut self,
        frame_count: usize,
        mut write_frame: impl FnMut(usize, f32, f32),
    ) {
        self.process_commands();

        if frame_count == 0 {
            if let Some(slot) = self.active.as_deref() {
                let snap = slot.graph.telemetry_snapshot();
                self.telemetry.publish_graph_snapshot(&snap);
            }
            return;
        }

        if let Some(slot) = self.active.as_deref_mut() {
            let frame_params = self.shared.read_into(&mut self.track_buf);
            let session = &slot.session;
            let graph = &mut *slot.graph;
            let resampler = &mut slot.resampler;

            for frame_idx in 0..frame_count {
                let (l_raw, r_raw) =
                    resampler.next_frame(|| graph.process_session_frame(session, &frame_params));
                write_frame(
                    frame_idx,
                    sanitize_output_sample(l_raw),
                    sanitize_output_sample(r_raw),
                );
            }

            let snap = graph.telemetry_snapshot();
            self.telemetry.publish_graph_snapshot(&snap);
        } else {
            for frame_idx in 0..frame_count {
                write_frame(frame_idx, 0.0, 0.0);
            }
            self.telemetry.clear_playback_meters();
        }
    }

}

#[cfg(test)]
fn render_stereo_f32_buf(processor: &mut AudioCallbackProcessor, out: &mut [f32]) {
    let frame_count = out.len() / 2;
    processor.render_stereo_frames(frame_count, |frame_idx, left, right| {
        out[frame_idx * 2] = left;
        out[frame_idx * 2 + 1] = right;
    });
}

#[inline]
pub(crate) fn sanitize_output_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roughcut_core::config::{
        ExportConfig, ResolvedConfig, ResolvedMetadataConfig, ResolvedTrackConfig, UiConfig,
    };
    use roughcut_core::dsp::{
        analyze_session, compute_live_calibration, DEFAULT_TARGET_LUFS, LOSSY_CEILING_DBTP,
    };
    use roughcut_core::ingest::{SessionMetadata, SourceKind, StemChannels, StemTrack};
    use rtrb::RingBuffer;
    use std::collections::BTreeMap;
    use std::f64::consts::PI;
    use std::path::PathBuf;

    fn make_test_session(sr: u32, seconds: usize) -> Arc<MultitrackSession> {
        let frames = sr as usize * seconds;
        let fs = f64::from(sr);
        let mut mono = Vec::with_capacity(frames);
        let mut st_l = Vec::with_capacity(frames);
        let mut st_r = Vec::with_capacity(frames);

        for i in 0..frames {
            let t = i as f64 / fs;
            mono.push((0.35 * (2.0 * PI * 110.0 * t).sin()) as f32);
            st_l.push((0.30 * (2.0 * PI * 440.0 * t).sin()) as f32);
            st_r.push((0.28 * (2.0 * PI * 660.0 * t).sin()) as f32);
        }

        Arc::new(MultitrackSession {
            source_path: PathBuf::from("test_audio_engine"),
            source_kind: SourceKind::StemDirectory,
            name: "test_audio_engine".to_owned(),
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
                    audio: StemChannels::Mono(mono),
                    is_silent: false,
                },
                StemTrack {
                    track_index: 2,
                    source_channels: (2, 3),
                    name: "Keys".to_owned(),
                    audio: StemChannels::Stereo([st_l, st_r]),
                    is_silent: false,
                },
            ],
        })
    }

    fn make_test_config(flavor: FlavorEngine) -> ResolvedConfig {
        ResolvedConfig {
            flavor_name: flavor.id().to_owned(),
            flavor_engine: flavor,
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
        }
    }

    fn make_loaded_slot(
        session: Arc<MultitrackSession>,
        device_sr: u32,
        initial_frame: usize,
    ) -> Box<LoadedAudioSlot> {
        let analysis = analyze_session(&session, -18.0, 16.0);
        let cal = compute_live_calibration(
            &session,
            &analysis,
            &BTreeMap::new(),
            35.0,
            DEFAULT_TARGET_LUFS,
            true,
        );
        let cfg = make_test_config(FlavorEngine::Swiss71);
        let graph = PreviewDspGraph::from_resolved_config(
            &session,
            &analysis,
            cal,
            &cfg,
            LOSSLESS_CEILING_DBTP,
            initial_frame,
        );
        let resampler = StereoCubicResampler::new(session.metadata.sample_rate, device_sr);
        Box::new(LoadedAudioSlot {
            session,
            graph: Box::new(graph),
            resampler,
        })
    }

    #[test]
    fn audio_shared_params_roundtrip_and_strict_solo() {
        let shared = AudioSharedParams::new();
        let macros = MacroSettings {
            drive: 0.72,
            glue: 0.35,
            tone: -0.25,
            width: 1.40,
        };
        shared.set_flavor(FlavorEngine::Tube60);
        shared.set_macros(macros);
        shared.set_bypass(true);
        shared.set_ceiling_dbtp(LOSSY_CEILING_DBTP);
        shared.set_monitor_gain_db(-6.5);

        let initial_tracks = [
            LiveTrackParams {
                trim_db: 1.5,
                pan: -0.4,
                tame: true,
                mute: false,
                solo: true,
            },
            LiveTrackParams {
                trim_db: -3.0,
                pan: 0.25,
                tame: false,
                mute: false,
                solo: false,
            },
        ];
        shared.set_tracks(&initial_tracks);
        shared.set_track(
            0,
            LiveTrackParams {
                mute: true,
                ..initial_tracks[0]
            },
        );

        let mut buf = [LiveTrackParams::default(); MAX_LIVE_TRACKS];
        let frame_params = shared.read_into(&mut buf);
        assert_eq!(frame_params.flavor, FlavorEngine::Tube60);
        assert_eq!(frame_params.macros, macros);
        assert!(frame_params.bypass);
        assert!((frame_params.ceiling_dbtp - LOSSY_CEILING_DBTP).abs() < 1e-6);
        assert!((frame_params.monitor_gain_db - (-6.5)).abs() < 1e-6);
        assert_eq!(frame_params.tracks.len(), 2);
        assert!(frame_params.tracks[0].solo && frame_params.tracks[0].mute);
        assert!(!frame_params.tracks[1].solo && !frame_params.tracks[1].mute);

        // Verify strict solo+mute silence through PreviewDspGraph: muting the only soloed
        // stem must produce exact silence rather than unmuting non-soloed track 2.
        let sr = 48_000_u32;
        let session = make_test_session(sr, 2);
        let analysis = analyze_session(&session, -18.0, 16.0);
        let cal = compute_live_calibration(
            &session,
            &analysis,
            &BTreeMap::new(),
            35.0,
            DEFAULT_TARGET_LUFS,
            true,
        );
        let mut graph = PreviewDspGraph::new(
            &session,
            &analysis,
            cal,
            35.0,
            FlavorEngine::Tube60,
            macros,
            frame_params.tracks,
            LOSSY_CEILING_DBTP,
            0,
        );
        graph.set_playing(true);

        let mut last = (1.0_f32, 1.0_f32);
        for _ in 0..8_000 {
            let p = shared.read_into(&mut buf);
            last = graph.process_session_frame(&session, &p);
        }
        assert_eq!(last.0.to_bits(), 0.0_f32.to_bits());
        assert_eq!(last.1.to_bits(), 0.0_f32.to_bits());
    }

    #[test]
    fn audio_callback_processor_zero_alloc_command_and_retire_lifecycle() {
        let shared = Arc::new(AudioSharedParams::new());
        let telemetry = Arc::new(AudioTelemetry::new());
        let (mut cmd_tx, cmd_rx) = RingBuffer::new(16);
        let (retired_tx, mut retired_rx) = RingBuffer::new(16);

        let mut processor = AudioCallbackProcessor::new(
            Arc::clone(&shared),
            Arc::clone(&telemetry),
            cmd_rx,
            retired_tx,
        );

        let session1 = make_test_session(48_000, 3);
        shared.set_tracks(&[LiveTrackParams::default(); 2]);

        // Unloaded render produces exact silence.
        let mut out = [1.0_f32; 512];
        render_stereo_f32_buf(&mut processor, &mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        assert!(!telemetry.snapshot().is_playing);

        // Load session 1 and start playback.
        cmd_tx
            .push(AudioCommand::LoadSession(make_loaded_slot(
                Arc::clone(&session1),
                48_000,
                0,
            )))
            .unwrap();
        cmd_tx.push(AudioCommand::SetPlaying(true)).unwrap();

        for _ in 0..10 {
            render_stereo_f32_buf(&mut processor, &mut out);
        }
        let snap_playing = telemetry.snapshot();
        assert!(snap_playing.is_playing);
        assert_eq!(snap_playing.session_sample_rate, 48_000);
        assert_eq!(snap_playing.device_sample_rate, 48_000);
        assert!(!snap_playing.is_resampling);
        assert!(snap_playing.playhead_frame > 2_000);
        assert!(out.iter().any(|&s| s.abs() > 1e-4));
        assert!(snap_playing.out_peak_l > 0.0 && snap_playing.vu_gr_db >= 0.0);
        assert!(snap_playing.stem_peaks_l[0] > 0.0 && snap_playing.stem_peaks_r[0] > 0.0);
        assert!(snap_playing.stem_peaks_l[1] > 0.0 && snap_playing.stem_peaks_r[1] > 0.0);
        assert_eq!(snap_playing.stem_peaks[2], 0.0);
        assert_eq!(snap_playing.stem_peaks_l[2], 0.0);
        assert_eq!(snap_playing.stem_peaks_r[2], 0.0);

        // Seek forward and render past fade-out to observe jump.
        cmd_tx.push(AudioCommand::Seek(96_000)).unwrap();
        for _ in 0..4 {
            render_stereo_f32_buf(&mut processor, &mut out);
        }
        let snap_seek = telemetry.snapshot();
        assert!(
            snap_seek.playhead_frame >= 96_000 && snap_seek.playhead_frame < 100_000,
            "unexpected playhead after seek: {}",
            snap_seek.playhead_frame
        );

        // Set a short loop and render past loop_end to verify wraparound.
        cmd_tx
            .push(AudioCommand::SetLoop(Some((24_000, 26_000))))
            .unwrap();
        cmd_tx.push(AudioCommand::Seek(25_200)).unwrap();
        for _ in 0..12 {
            render_stereo_f32_buf(&mut processor, &mut out);
        }
        let snap_loop = telemetry.snapshot();
        assert!(
            (24_000..26_000).contains(&snap_loop.playhead_frame),
            "playhead escaped loop range: {}",
            snap_loop.playhead_frame
        );

        // Update calibration live without errors.
        let updated_cal = LiveCalibrationTable {
            auto_cal_db: [-1.5; 5],
            preview_makeup_db: [2.0; 5],
            ..Default::default()
        };
        cmd_tx
            .push(AudioCommand::UpdateCalibration(updated_cal))
            .unwrap();
        render_stereo_f32_buf(&mut processor, &mut out);
        assert!(out.iter().all(|s| s.is_finite()));

        // Load a second session (with resampling 44.1 -> 48 kHz) and verify the first slot
        // is retired back via `retired_rx` instead of dropped on the callback thread.
        let session2 = make_test_session(44_100, 2);
        cmd_tx
            .push(AudioCommand::LoadSession(make_loaded_slot(
                session2,
                48_000,
                0,
            )))
            .unwrap();
        render_stereo_f32_buf(&mut processor, &mut out);

        let retired_first = retired_rx
            .pop()
            .expect("first loaded slot should be returned via retired_rx");
        assert!(Arc::ptr_eq(&retired_first.session, &session1));
        drop(retired_first);

        let snap_rs = telemetry.snapshot();
        assert_eq!(snap_rs.session_sample_rate, 44_100);
        assert_eq!(snap_rs.device_sample_rate, 48_000);
        assert!(snap_rs.is_resampling);

        // Unload session 2 and assert it is also returned via retired_rx + output goes silent.
        cmd_tx.push(AudioCommand::UnloadSession).unwrap();
        render_stereo_f32_buf(&mut processor, &mut out);
        assert!(retired_rx.pop().is_ok());
        assert!(out.iter().all(|&s| s == 0.0));
        assert!(!telemetry.snapshot().is_playing);
        assert_eq!(telemetry.snapshot().playhead_frame, 0);
        assert_eq!(telemetry.snapshot().stem_peaks_l[0], 0.0);
        assert_eq!(telemetry.snapshot().stem_peaks_r[0], 0.0);

        // Verify unused helper sanity (`ResolvedTrackConfig` import check not needed outside tests).
        let _ = ResolvedTrackConfig::new(1);
    }
}
