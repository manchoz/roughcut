//! Native GPU-accelerated GUI controller (`eframe::App`) for Rough/Cut.
//!
//! Submodules:
//! - `top_bar`: header bar, menus, and profile save modals
//! - `stems_drawer`: collapsible MASTER `STEMS` drawer & Auto-Trim bar
//! - `cuts_drawer`: collapsible `CUTS (N)` drawer & `+ From Loop` promotion
//! - `center_well`: central panel dispatch, banners, empty state & MASTER waveform/RTA well
//! - `player_body`: stacked `PLAYER` workspace
//! - `overlays`: loading, info & keyboard shortcuts overlays
//! - `bottom_bar`: bottom mastering console bar & render cluster

mod bottom_bar;
mod center_well;
mod cuts_drawer;
mod overlays;
mod player_body;
mod stems_drawer;
mod top_bar;

#[cfg(test)]
mod tests;

use crate::audio::{AudioEngine, AudioOutputDeviceInfo, TelemetrySnapshot};
use crate::platform::{
    copy_files_to_clipboard, normalize_session_open_path, request_save_cuts_toml_async,
    reveal_in_file_manager, supports_unified_session_picker, FileOpenHub,
};
use crate::readout::{
    draw_pill_badge, draw_session_readout_card, format_khz, format_recent_dropdown_meta,
    format_recent_meta_summary, paint_hardware_progress_bar, recent_display_label,
    truncate_label,
};
use crate::state::{
    AppState, ExportScope, ExportUiState, RecentSessionMeta, SetupApplyEffect, TrackUiState,
};
use crate::theme::{
    blend_color, embossed_label, flavor_accent, flavor_text_accent, paint_dark_anodized_panel,
    paint_embossed_galley, paint_embossed_text, paint_focus_ring, paint_recessed_groove_h,
    paint_recessed_groove_v, subtle_embossed_layout_job, with_alpha, AMBER_LED, BG_CHASSIS,
    BG_HEADER, BG_PANEL, BG_RECESS, BORDER_DARK, BORDER_SUBTLE, CLIP_RED, KNOB_GLUE,
    STEM_EDGE_ACTIVE, TEXT_ENGRAVED, TEXT_MUTED, TEXT_PRIMARY,
};
use crate::widgets::{
    draw_ab_bypass_switch, draw_empty_oscilloscope_grid, draw_flavor_toggle_pill,
    draw_gr_vu_meter, draw_hardware_fader, draw_hardware_menu_button, draw_horizontal_meter_trough,
    draw_metallic_render_button, draw_spectrum_analyzer, draw_spectrum_toggle_button,
    draw_stem_horizontal_stereo_meter,
    draw_waveform_overview, format_pan_readout, format_trim_readout, HardwareFader, RotaryKnob,
    SpectrumAction, SpectrumAnalyzer, SpectrumViewProps, VuMeterInput, WaveformAction,
    WaveformViewProps, AB_SWITCH_HEIGHT,
};
use crate::workers::{WorkerEvent, WorkerManager, CALIBRATION_DEBOUNCE_MS};
use roughcut_core::config::{ConfigStore, ExportFormat, FlavorEngine};
use roughcut_core::dsp::{flavor_engine_index, BypassMode};
use roughcut_core::progress::{ProgressEvent, ProgressStage};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DEFAULT_LOOP_SECONDS: f64 = 12.0;
const STEMS_DEFAULT_WIDTH: f32 = 316.0;

/// Deterministic geometry for a single horizontal stem strip inside `draw_stems_drawer`.
/// Centers `[ M ]` / `[ S ]` + `PAN` visually between the stereo VU meter and the `TRIM` dial,
/// and aligns the `TRK {:02}` / `TAME` header row on the exact vertical centerline of `[ M ]` / `[ S ]`.
#[derive(Debug, Clone, Copy)]
struct TrackStripLayout {
    left_col_w: f32,
    gap_left: f32,
    mid_col_w: f32,
    gap_right: f32,
    right_col_w: f32,
    top_row_h: f32,
    shared_top_pad: f32,
}

impl TrackStripLayout {
    const MID_COL_W: f32 = 52.0; // `[ M ]` (24) + 4 + `[ S ]` (24) == `RotaryKnob::pan` width (52)
    const RIGHT_COL_W: f32 = 66.0; // `RotaryKnob::trim` width (dial left edge sits +15.9 px inside)
    const GAP_LEFT: f32 = 18.0; // VU meter right edge -> `[ M ]` left edge
    const GAP_RIGHT: f32 = 2.0; // `[ S ]` right edge -> `TRIM` column (2.0 + 15.9 = 17.9 px visual gap)
    const TOP_ROW_H: f32 = 20.0; // Matches `[ M ]` / `[ S ]` button height
    const LEFT_METER_TOP_GAP: f32 = 6.0; // Gap between `TRK {:02}` row and `28 px` VU meter slot
    const LEFT_PILL_TOP_GAP: f32 = 7.0; // Gap between VU meter slot and `16 px` switch bank
    const LEFT_PILL_H: f32 = 16.0; // Exact height of recessed `Ø | HPF | TAME` switch bank
    const LEFT_INFO_TOP_GAP: f32 = 5.0; // Gap between switch bank and quick info line
    const LEFT_INFO_H: f32 = 12.0; // Quick track info band (`20 + 6 + 28 + 7 + 16 + 5 + 12 == 94.0`)
    const MID_KNOB_TOP_GAP: f32 = 14.0; // Balanced vertical gap between `M`/`S` and `PAN` knob
    const MID_STACK_H: f32 = 94.0; // 20 (`M`/`S`) + 14 (gap) + 60 (`PAN` knob)

    fn compute(content_size: egui::Vec2) -> Self {
        let left_col_w = (content_size.x
            - Self::GAP_LEFT
            - Self::MID_COL_W
            - Self::GAP_RIGHT
            - Self::RIGHT_COL_W)
            .max(108.0);
        let shared_top_pad = ((content_size.y - Self::MID_STACK_H) * 0.5).max(0.0);
        Self {
            left_col_w,
            gap_left: Self::GAP_LEFT,
            mid_col_w: Self::MID_COL_W,
            gap_right: Self::GAP_RIGHT,
            right_col_w: Self::RIGHT_COL_W,
            top_row_h: Self::TOP_ROW_H,
            shared_top_pad,
        }
    }

    #[cfg(test)]
    fn left_stack_height() -> f32 {
        Self::TOP_ROW_H
            + Self::LEFT_METER_TOP_GAP
            + crate::widgets::STEM_METER_SLOT_HEIGHT
            + Self::LEFT_PILL_TOP_GAP
            + Self::LEFT_PILL_H
            + Self::LEFT_INFO_TOP_GAP
            + Self::LEFT_INFO_H
    }
}

/// Formats a compact, width-adaptive single-line Pass 1 telemetry readout for the space
/// beneath each track's horizontal VU meter.
fn format_track_quick_info(track: &TrackUiState, avail_w: f32) -> String {
    let ch = if track.is_stereo { "ST" } else { "MONO" };
    if track.is_silent || !track.gated_rms_dbfs.is_finite() {
        return format!("{ch} · SILENT");
    }
    if avail_w >= 205.0 {
        format!(
            "{ch} · {:.1} dB · CF {:.1} · AUTO {:+.1}",
            track.gated_rms_dbfs, track.crest_factor_db, track.auto_trim_db
        )
    } else if avail_w >= 145.0 {
        format!(
            "{ch} · {:.1} dB · CF {:.1}",
            track.gated_rms_dbfs, track.crest_factor_db
        )
    } else {
        format!(
            "{ch} · {:.0} dB · CF {:.0}",
            track.gated_rms_dbfs, track.crest_factor_db
        )
    }
}
const STEMS_MIN_WIDTH: f32 = 296.0;
const STEMS_MAX_WIDTH: f32 = 360.0;
const PEAK_HOLD_SECONDS: f32 = 0.45;
const PEAK_RELEASE_DECAY_RATE: f32 = 4.5;
const PLAYER_MIN_WINDOW_WIDTH: f32 = 640.0;
const PLAYER_MIN_WINDOW_HEIGHT: f32 = 480.0;
const MASTER_MIN_WINDOW_WIDTH: f32 = 1020.0;
const MASTER_MIN_WINDOW_HEIGHT: f32 = 640.0;
const ACTION_STACK_W: f32 = 224.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingCutReplace {
    Detect,
    CueMarkers,
}

/// Primary native application controller integrating live `cpal` playback, background workers,
/// and the anodized dark hardware-rack `egui` interface.
pub struct RoughCutApp {
    state: AppState,
    audio_engine: AudioEngine,
    workers: WorkerManager,
    file_open_hub: FileOpenHub,
    cached_devices: Vec<AudioOutputDeviceInfo>,
    audio_menu_was_open: bool,
    setup_save_open: bool,
    setup_save_name: String,
    flavor_save_open: bool,
    flavor_save_name: String,
    focus_save_input: bool,
    last_viewport_size: Option<egui::Vec2>,
    stems_panel_width: f32,
    stem_peak_holds: Vec<(f32, f32)>,
    stem_peak_hold_timers: Vec<(f32, f32)>,
    last_frame_instant: Instant,
    info_overlay_open: bool,
    shortcuts_overlay_open: bool,
    recent_probe_requested: bool,
    show_raw_outline: bool,
    spectrum: SpectrumAnalyzer,
    rta_show_match_ref: bool,
    pending_stream_init: Option<(
        roughcut_core::ingest::SessionProbe,
        Vec<f32>,
        roughcut_core::config::ResolvedConfig,
    )>,
    cuts_toml_save_rx: Option<std::sync::mpsc::Receiver<Option<Result<PathBuf, String>>>>,
    cut_detect_threshold_dbfs: f32,
    cut_detect_min_gap_sec: f64,
    pending_cut_replace: Option<PendingCutReplace>,
    ffmpeg_available: bool,
    mp4_popover_open: bool,
}

impl RoughCutApp {
    /// Creates a new [`RoughCutApp`] wired to `store` and `file_open_hub`.
    #[must_use]
    pub fn new(store: ConfigStore, file_open_hub: FileOpenHub) -> Self {
        Self::new_with_audio_engine(store, file_open_hub, AudioEngine::new())
    }

    /// Creates a new [`RoughCutApp`] with a headless audio engine for integration tests.
    #[must_use]
    pub fn new_headless(store: ConfigStore, file_open_hub: FileOpenHub) -> Self {
        Self::new_with_audio_engine(store, file_open_hub, AudioEngine::new_headless())
    }

    #[cfg(test)]
    #[must_use]
    fn new_for_test(store: ConfigStore, file_open_hub: FileOpenHub) -> Self {
        Self::new_headless(store, file_open_hub)
    }

    fn new_with_audio_engine(
        store: ConfigStore,
        file_open_hub: FileOpenHub,
        audio_engine: AudioEngine,
    ) -> Self {
        let state = AppState::new(store);
        {
            let shared = audio_engine.shared();
            shared.set_mode(state.ui_mode);
            shared.set_flavor(state.flavor_engine);
            shared.set_macros(state.macros);
            shared.set_bypass(state.bypass);
            shared.set_ceiling_dbtp(state.active_preview_ceiling_dbtp());
            shared.set_monitor_gain_db(state.monitor_gain_db);
            shared.set_monitor_mono(state.monitor_mono);
        }
        Self {
            state,
            audio_engine,
            workers: WorkerManager::new(),
            file_open_hub,
            cached_devices: Vec::new(),
            audio_menu_was_open: false,
            setup_save_open: false,
            setup_save_name: String::new(),
            flavor_save_open: false,
            flavor_save_name: String::new(),
            focus_save_input: false,
            last_viewport_size: None,
            stems_panel_width: STEMS_DEFAULT_WIDTH,
            stem_peak_holds: Vec::new(),
            stem_peak_hold_timers: Vec::new(),
            last_frame_instant: Instant::now(),
            info_overlay_open: false,
            shortcuts_overlay_open: false,
            recent_probe_requested: false,
            show_raw_outline: true,
            spectrum: SpectrumAnalyzer::default(),
            rta_show_match_ref: true,
            pending_stream_init: None,
            cuts_toml_save_rx: None,
            cut_detect_threshold_dbfs: roughcut_core::dsp::DEFAULT_GAP_THRESHOLD_DBFS,
            cut_detect_min_gap_sec: roughcut_core::dsp::DEFAULT_MIN_GAP_SEC,
            pending_cut_replace: None,
            ffmpeg_available: roughcut_core::export::find_ffmpeg_executable().is_some(),
            mp4_popover_open: false,
        }
    }

    fn flush_spectrum(&mut self) {
        self.audio_engine.clear_spectrum_samples();
        self.spectrum.flush_buffers();
    }

    fn open_session_path(&mut self, path: PathBuf, ctx: &egui::Context) {
        // Reset ephemeral monitor-only Mono Check strictly on new Session open (not setup reloads).
        self.state.monitor_mono = false;
        self.pending_cut_replace = None;
        self.audio_engine.shared().set_monitor_mono(false);
        self.flush_spectrum();
        self.open_session_path_with_setup(path, None, ctx);
    }

    fn toggle_monitor_mono(&mut self) {
        self.state.monitor_mono = !self.state.monitor_mono;
        self.audio_engine
            .shared()
            .set_monitor_mono(self.state.monitor_mono);
    }

    fn sync_shared_monitor_state(&self) {
        let shared = self.audio_engine.shared();
        shared.set_mode(self.state.ui_mode);
        shared.set_bypass(self.state.bypass);
        shared.set_monitor_gain_db(self.state.monitor_gain_db);
        shared.set_monitor_mono(self.state.monitor_mono);
    }

    fn open_session_path_with_setup(
        &mut self,
        path: PathBuf,
        setup_override: Option<String>,
        ctx: &egui::Context,
    ) {
        let path = normalize_session_open_path(path);
        self.audio_engine.set_playing(false);
        self.audio_engine.unload_session();
        self.state.session = None;
        self.state.status_toast = None;
        self.state.loading_path = Some(path.clone());
        self.state.loading_progress = Some(ProgressEvent::indeterminate(
            ProgressStage::Ingest,
            "Loading session",
        ));
        self.info_overlay_open = false;
        self.pending_stream_init = None;
        self.workers.spawn_open_session_streaming(
            path,
            self.state.store.clone(),
            setup_override,
            ctx.clone(),
        );
    }

    fn open_session_dialog(&mut self, ctx: &egui::Context) {
        self.file_open_hub.request_session_dialog(ctx);
    }

    fn open_folder_dialog(&mut self, ctx: &egui::Context) {
        self.file_open_hub.request_folder_dialog(ctx);
    }

    fn set_ui_mode(&mut self, ctx: &egui::Context, mode: roughcut_core::config::UiMode) {
        if self.state.ui_mode == mode {
            return;
        }
        self.state.ui_mode = mode;
        self.state.global_config.ui.mode = mode;
        self.audio_engine.shared().set_mode(mode);
        self.state.save_global_config();

        match mode {
            roughcut_core::config::UiMode::Player => {
                ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(
                    PLAYER_MIN_WINDOW_WIDTH,
                    PLAYER_MIN_WINDOW_HEIGHT,
                )));
            }
            roughcut_core::config::UiMode::Master => {
                ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(
                    MASTER_MIN_WINDOW_WIDTH,
                    MASTER_MIN_WINDOW_HEIGHT,
                )));
                if let Some(size) = self.last_viewport_size {
                    if size.x < MASTER_MIN_WINDOW_WIDTH || size.y < MASTER_MIN_WINDOW_HEIGHT {
                        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                            size.x.max(MASTER_MIN_WINDOW_WIDTH),
                            size.y.max(MASTER_MIN_WINDOW_HEIGHT),
                        )));
                    }
                }
                if self.state.session.as_ref().is_some_and(crate::state::LoadedSessionState::is_analysis_ready) {
                    self.schedule_processed_waveform();
                }
            }
        }
    }

    fn seek_clamped(&mut self, target_frame: usize) {
        let clamped = if let Some(sess) = &self.state.session {
            let total = sess.total_frames().max(1);
            let max_frame = if !sess.supports_direct_seek && !sess.is_ram_promoted {
                sess.decoded_watermark_frames.min(total.saturating_sub(1))
            } else {
                total.saturating_sub(1)
            };
            target_frame.min(max_frame)
        } else {
            return;
        };
        self.flush_spectrum();
        self.audio_engine.seek(clamped);
    }

    fn schedule_processed_waveform(&mut self) {
        if let Some(sess) = &mut self.state.session {
            sess.processed_waveform_ready_bins = 0;
        }
        self.workers.schedule_processed_waveform();
    }

    fn schedule_processed_waveform_immediate(&mut self) {
        if let Some(sess) = &mut self.state.session {
            sess.processed_waveform_ready_bins = 0;
        }
        self.workers.schedule_processed_waveform_immediate();
    }

    fn select_flavor_engine(&mut self, engine: FlavorEngine) {
        if self.state.flavor_engine == engine && self.state.active_flavor_preset.is_none() {
            return;
        }
        self.state.select_flavor_engine(engine);
        self.audio_engine.shared().set_flavor(engine);
        self.reset_done_export_state();
        if self.state.session.is_some() {
            self.schedule_processed_waveform();
        }
    }

    fn apply_flavor_preset(&mut self, name: &str) {
        match self.state.apply_flavor_preset(name) {
            Ok(()) => {
                let shared = self.audio_engine.shared();
                shared.set_flavor(self.state.flavor_engine);
                shared.set_macros(self.state.macros);
                self.reset_done_export_state();
                if self.state.session.is_some() {
                    self.schedule_processed_waveform();
                }
            }
            Err(err) => {
                self.state.status_toast = Some((format!("Flavor preset error: {err}"), true));
            }
        }
    }

    fn apply_setup_profile(
        &mut self,
        name: Option<&str>,
        telemetry: &TelemetrySnapshot,
        ctx: &egui::Context,
    ) {
        match self.state.apply_setup_profile(name) {
            Ok(SetupApplyEffect::ReloadSession) => {
                if let Some(source_path) = self
                    .state
                    .session
                    .as_ref()
                    .map(|s| s.source_path().to_path_buf())
                {
                    self.open_session_path_with_setup(
                        source_path,
                        self.state.active_setup.clone(),
                        ctx,
                    );
                }
            }
            Ok(SetupApplyEffect::ReanalyzePass1) => {
                let resolved = match self.state.build_resolved_config(false) {
                    Ok(cfg) => cfg,
                    Err(err) => {
                        self.state.status_toast =
                            Some((format!("Setup profile config error: {err}"), true));
                        return;
                    }
                };
                if let Some(sess) = &self.state.session {
                    if let (Some(arc), Some(an)) = (&sess.session, &sess.analysis) {
                        let ceiling = self.state.active_preview_ceiling_dbtp();
                        let loop_range = sess.loop_range.filter(|_| sess.loop_enabled);
                        if let Err(err) = self.audio_engine.load_session(
                            Arc::clone(arc),
                            an,
                            sess.calibration,
                            &resolved,
                            ceiling,
                            telemetry.playhead_frame,
                        ) {
                            self.state.status_toast = Some((format!("Audio engine: {err}"), true));
                        } else {
                            if let Some(range) = loop_range {
                                self.audio_engine.set_loop(Some(range));
                            }
                            if telemetry.is_playing {
                                self.audio_engine.set_playing(true);
                            }
                        }
                    }
                    self.sync_shared_monitor_state();
                }
                self.reset_done_export_state();
                if self.state.session.is_some() {
                    self.schedule_processed_waveform();
                }
            }
            Ok(SetupApplyEffect::ControlsOnly) => {
                let tracks = self.state.live_track_params();
                self.audio_engine.shared().set_tracks(&tracks);
                self.reset_done_export_state();
                if self.state.session.is_some() {
                    self.workers.schedule_calibration(CALIBRATION_DEBOUNCE_MS);
                    self.schedule_processed_waveform();
                }
            }
            Err(err) => {
                self.state.status_toast = Some((format!("Setup profile error: {err}"), true));
            }
        }
    }

    fn save_sidecar(&mut self) {
        match self.state.save_sidecar() {
            Ok(path) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("sidecar");
                self.state.status_toast = Some((format!("Saved sidecar {name}"), false));
            }
            Err(err) => {
                self.state.status_toast = Some((format!("Save sidecar failed: {err}"), true));
            }
        }
    }

    fn select_output_device(&mut self, device_name: Option<String>, ctx: &egui::Context) {
        let resolved_res = if self.state.session.is_some() {
            Some(self.state.build_resolved_config(false))
        } else {
            None
        };
        let ceiling = self.state.active_preview_ceiling_dbtp();
        let prev_tel = self.audio_engine.telemetry().snapshot();
        let mut streaming_reopen: Option<(PathBuf, roughcut_core::ingest::IngestOptions, roughcut_core::ingest::SessionProbe)> = None;

        let res = match (&self.state.session, resolved_res) {
            (Some(sess), Some(Ok(ref resolved))) => {
                if let (Some(arc), Some(an)) = (&sess.session, &sess.analysis) {
                    self.audio_engine.select_output_device(
                        device_name,
                        Some((arc, an, sess.calibration, resolved, ceiling)),
                    )
                } else {
                    let ingest_opts = roughcut_core::ingest::IngestOptions {
                        include_silent: self.state.include_silent_tracks,
                        ..roughcut_core::ingest::IngestOptions::default()
                    };
                    streaming_reopen = Some((
                        sess.source_path().to_path_buf(),
                        ingest_opts,
                        sess.probe.clone(),
                    ));
                    self.audio_engine.select_output_device(device_name, None)
                }
            }
            (Some(_), Some(Err(err))) => {
                self.state.status_toast = Some((format!("Audio config error: {err}"), true));
                return;
            }
            _ => self.audio_engine.select_output_device(device_name, None),
        };

        if let Err(err) = res {
            self.state.status_toast = Some((format!("Audio device error: {err}"), true));
            return;
        }
        if let Some((path, ingest_opts, probe)) = streaming_reopen {
            self.workers.spawn_reopen_playback_stream(
                path,
                ingest_opts,
                probe,
                prev_tel.playhead_frame,
                prev_tel.is_playing,
                ctx.clone(),
            );
        }
    }

    fn toggle_loop(&mut self, playhead_frame: usize) {
        let Some(sess) = &mut self.state.session else {
            return;
        };
        let total_frames = sess.raw_waveform.total_frames;
        if total_frames == 0 {
            return;
        }

        if sess.loop_enabled {
            sess.loop_enabled = false;
            self.audio_engine.set_loop(None);
        } else {
            if sess.loop_range.is_none() {
                let sr = sess.sample_rate();
                let half_len = ((DEFAULT_LOOP_SECONDS * 0.5) * f64::from(sr)).round() as usize;
                let anchor = if playhead_frame > 0 {
                    playhead_frame
                } else {
                    sess.peak1_frame
                }
                .min(total_frames.saturating_sub(1));
                let full_len = (half_len * 2).max(1).min(total_frames);
                let start = anchor
                    .saturating_sub(half_len)
                    .min(total_frames.saturating_sub(full_len));
                let end = (start + full_len).min(total_frames);
                if start < end {
                    sess.loop_range = Some((start, end));
                }
            }
            if let Some(range) = sess.loop_range {
                sess.loop_enabled = true;
                self.audio_engine.set_loop(Some(range));
            }
        }
    }

    fn apply_waveform_actions(&mut self, actions: Vec<WaveformAction>) {
        for act in actions {
            match act {
                WaveformAction::Seek(frame) => {
                    self.seek_clamped(frame);
                }
                WaveformAction::SetLoop(range_opt) => {
                    self.set_loop_range(range_opt);
                }
                WaveformAction::SelectCut(idx) => {
                    if let Some((start_frame, end_frame)) = self.state.audition_cut(idx) {
                        self.set_loop_range(Some((start_frame, end_frame)));
                        self.seek_clamped(start_frame);
                    }
                }
                WaveformAction::UpdateCutBounds {
                    index,
                    start_sec,
                    end_sec,
                } => {
                    if self
                        .state
                        .update_cut_bounds(index, start_sec, end_sec)
                        .is_some()
                    {
                        self.reset_done_export_state();
                    }
                }
            }
        }
    }

    fn set_mp4_default_loop(&mut self) {
        let playhead_frame = self.audio_engine.telemetry().snapshot().playhead_frame;
        let range = self.state.session.as_ref().and_then(|sess| {
            let total_frames = sess.total_frames();
            if total_frames == 0 {
                return None;
            }
            let sr = sess.sample_rate();
            let target_len = (roughcut_core::export::MAX_DEFAULT_VIDEO_DURATION_SEC
                * f64::from(sr))
            .round() as usize;
            let full_len = target_len.max(1).min(total_frames);
            let half_len = full_len / 2;
            let anchor = if playhead_frame > 0 {
                playhead_frame
            } else {
                sess.peak1_frame
            }
            .min(total_frames.saturating_sub(1));
            let start = anchor
                .saturating_sub(half_len)
                .min(total_frames.saturating_sub(full_len));
            let end = (start + full_len).min(total_frames);
            (start < end).then_some((start, end))
        });
        if let Some(r) = range {
            self.set_loop_range(Some(r));
            self.state.set_export_scope(ExportScope::Loop);
            self.reset_done_export_state();
        }
    }

    fn set_loop_range(&mut self, range_opt: Option<(usize, usize)>) {
        if let Some(sess) = &mut self.state.session {
            sess.loop_range = range_opt;
            sess.loop_enabled = range_opt.is_some();
        }
        self.audio_engine.set_loop(range_opt);
        if range_opt.is_none()
            && self.state.export_scope == ExportScope::Loop
            && self.state.set_export_scope(ExportScope::Full)
        {
            self.reset_done_export_state();
        }
    }

    fn clear_loop(&mut self) {
        self.set_loop_range(None);
    }

    fn start_export(&mut self, clear_solo: bool, ctx: &egui::Context) {
        self.audio_engine.set_playing(false);
        if clear_solo {
            if let Some(sess) = &mut self.state.session {
                for track in &mut sess.tracks {
                    track.solo = false;
                }
            }
            let tracks = self.state.live_track_params();
            self.audio_engine.shared().set_tracks(&tracks);
            self.schedule_processed_waveform();
        }

        let Some((session_opt, source_path, analysis_opt)) = self.state.session.as_ref().map(|s| {
            (
                s.session.clone(),
                s.source_path().to_path_buf(),
                s.analysis.clone(),
            )
        }) else {
            return;
        };
        if session_opt.is_none() && analysis_opt.is_none() {
            self.state.status_toast =
                Some(("Waiting for Pass 1 analysis before export".to_owned(), true));
            return;
        }
        let ingest_opts = roughcut_core::ingest::IngestOptions {
            include_silent: self.state.include_silent_tracks,
            ..roughcut_core::ingest::IngestOptions::default()
        };
        let resolved = match self.state.build_resolved_config(clear_solo) {
            Ok(cfg) => cfg,
            Err(err) => {
                self.state.export_state = ExportUiState::Failed(err.clone());
                self.state.status_toast = Some((format!("Export config invalid: {err}"), true));
                return;
            }
        };

        if resolved.export.formats.contains(&ExportFormat::Mp4) {
            if !self.ffmpeg_available {
                self.ffmpeg_available = roughcut_core::export::find_ffmpeg_executable().is_some();
            }
            if let Err(err) = mp4_export_guard(
                self.ffmpeg_available,
                self.state.mp4_scope_duration_exceeds_limit(),
            ) {
                self.state.export_state = ExportUiState::Failed(err.clone());
                self.state.status_toast = Some((err, true));
                return;
            }
        }

        self.state.export_state = ExportUiState::Rendering(ProgressEvent::indeterminate(
            ProgressStage::Precondition,
            "Preparing export",
        ));
        if self.state.effective_export_scope() == ExportScope::Cuts {
            let cuts = self.state.enabled_cuts();
            if cuts.is_empty() {
                self.state.export_state =
                    ExportUiState::Failed("no enabled Cuts to export".to_owned());
                return;
            }
            self.workers.spawn_cuts_export(
                crate::workers::CutsExportRequest {
                    session: session_opt,
                    source_path,
                    ingest_options: ingest_opts,
                    analysis: analysis_opt,
                    config: resolved,
                    cuts,
                    bypass: self.state.bypass,
                },
                ctx.clone(),
            );
        } else {
            let range = self.state.active_export_range();
            self.workers.spawn_export(
                session_opt,
                source_path,
                ingest_opts,
                analysis_opt,
                resolved,
                self.state.bypass,
                range,
                ctx.clone(),
            );
        }
    }

    fn set_bypass_mode(&mut self, mode: BypassMode) {
        if self.state.bypass == mode {
            return;
        }
        self.state.bypass = mode;
        self.audio_engine.shared().set_bypass(mode);
        self.reset_done_export_state();
    }

    fn finish_export(
        &mut self,
        bypass: BypassMode,
        result: Result<roughcut_core::export::ExportReport, String>,
    ) {
        if bypass != self.state.bypass {
            // Keep the completed files, but don't offer them as the current mix.
            self.state.export_state = ExportUiState::Idle;
            let mode = match bypass {
                BypassMode::Off => "FLAVOR",
                BypassMode::Matched => "MATCH",
                BypassMode::Raw => "RAW",
            };
            self.state.status_toast = Some(match result {
                Ok(_) => (format!("{mode} export complete"), false),
                Err(err) => (format!("{mode} export failed: {err}"), true),
            });
            return;
        }
        self.state.export_state = match result {
            Ok(report) => ExportUiState::Done(report),
            Err(err) => {
                self.state.status_toast = Some((format!("Export failed: {err}"), true));
                ExportUiState::Failed(err)
            }
        };
    }

    fn reset_done_export_state(&mut self) {
        if matches!(
            self.state.export_state,
            ExportUiState::Done(_) | ExportUiState::Failed(_) | ExportUiState::ConfirmSolo
        ) {
            self.state.export_state = ExportUiState::Idle;
        }
    }

    fn update_stem_peak_holds(&mut self, telemetry: &TelemetrySnapshot) {
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.last_frame_instant)
            .as_secs_f32()
            .clamp(0.0, 0.1);
        self.last_frame_instant = now;

        let track_count = self.state.session.as_ref().map_or(0, |s| s.tracks.len());
        if track_count == 0 {
            self.stem_peak_holds.clear();
            self.stem_peak_hold_timers.clear();
            return;
        }

        self.stem_peak_holds.resize(track_count, (0.0, 0.0));
        self.stem_peak_hold_timers.resize(track_count, (0.0, 0.0));
        let decay_factor = (-dt * PEAK_RELEASE_DECAY_RATE).exp();

        for idx in 0..track_count {
            let raw_l = telemetry
                .stem_peaks_l
                .get(idx)
                .copied()
                .unwrap_or(0.0)
                .max(0.0);
            let raw_r = telemetry
                .stem_peaks_r
                .get(idx)
                .copied()
                .unwrap_or(0.0)
                .max(0.0);
            let (hold_l, hold_r) = &mut self.stem_peak_holds[idx];
            let (timer_l, timer_r) = &mut self.stem_peak_hold_timers[idx];
            step_peak_hold(hold_l, timer_l, raw_l, dt, decay_factor);
            step_peak_hold(hold_r, timer_r, raw_r, dt, decay_factor);
        }
    }

    fn process_worker_events(&mut self) {
        if let Some(rx) = &self.cuts_toml_save_rx {
            match rx.try_recv() {
                Ok(Some(Ok(path))) => {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("cuts.toml");
                    self.state.status_toast = Some((format!("Exported {name}"), false));
                    self.cuts_toml_save_rx = None;
                }
                Ok(Some(Err(err))) => {
                    self.state.status_toast = Some((format!("Export TOML failed: {err}"), true));
                    self.cuts_toml_save_rx = None;
                }
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.cuts_toml_save_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let events = self.workers.poll_events();
        for ev in events {
            match ev {
                WorkerEvent::SessionProbed {
                    probe,
                    size_bytes,
                    sidecar_path,
                    has_sidecar,
                    sidecar_metadata,
                    sidecar_cuts,
                    resolved_config,
                    provisional_auto_trims,
                    provisional_tames,
                    explicit_user_touched,
                    supports_direct_seek,
                    ..
                } => {
                    let source_path = probe.source_path.clone();
                    let duration_sec = if probe.metadata.sample_rate > 0 {
                        Some(
                            probe.metadata.num_frames as f64
                                / f64::from(probe.metadata.sample_rate),
                        )
                    } else {
                        None
                    };
                    self.state.recent_meta.insert(
                        source_path,
                        RecentSessionMeta {
                            exists: true,
                            size_bytes,
                            has_sidecar,
                            source_kind: Some(probe.source_kind),
                            sample_rate: Some(probe.metadata.sample_rate),
                            bit_depth: Some(probe.metadata.bit_depth),
                            duration_sec,
                            track_count: Some(probe.tracks.len()),
                            bpm: probe.metadata.bpm_acid.or(probe.metadata.bpm_detected),
                        },
                    );
                    let probe_owned = *probe;
                    let resolved_config = *resolved_config;
                    self.state.apply_probed_session(
                        probe_owned.clone(),
                        size_bytes,
                        sidecar_path,
                        has_sidecar,
                        sidecar_metadata,
                        &provisional_auto_trims,
                        &provisional_tames,
                        resolved_config.clone(),
                        supports_direct_seek,
                        &explicit_user_touched,
                    );
                    self.state.set_session_cuts(sidecar_cuts);
                    self.stem_peak_holds.clear();
                    self.stem_peak_hold_timers.clear();
                    self.pending_stream_init =
                        Some((probe_owned, provisional_auto_trims, resolved_config));
                }
                WorkerEvent::StreamReady {
                    streaming_source, ..
                } => {
                    if let Some((probe, provisional_auto_trims, resolved_config)) =
                        self.pending_stream_init.take()
                    {
                        self.state.record_recent_session(probe.source_path.clone());
                        let initial_tracks = self.state.live_track_params();
                        let ceiling = self.state.active_preview_ceiling_dbtp();
                        if let Err(err) = self.audio_engine.load_streaming_session(
                            &probe,
                            &provisional_auto_trims,
                            streaming_source,
                            &resolved_config,
                            &initial_tracks,
                            ceiling,
                            0,
                            self.state.ui_mode,
                        ) {
                            self.state.status_toast = Some((format!("Audio engine: {err}"), true));
                        }
                        self.sync_shared_monitor_state();
                    }
                }
                WorkerEvent::StreamReopened {
                    streaming_source,
                    initial_frame,
                    was_playing,
                    ..
                } => {
                    if let Ok(resolved) = self.state.build_resolved_config(false) {
                        let initial_tracks = self.state.live_track_params();
                        let ceiling = self.state.active_preview_ceiling_dbtp();
                        if let Some(sess) = &self.state.session {
                            let auto_trims: Vec<f32> =
                                sess.tracks.iter().map(|t| t.auto_trim_db).collect();
                            let cal = sess.calibration;
                            let loop_range = sess.loop_range.filter(|_| sess.loop_enabled);
                            if let Err(err) = self.audio_engine.load_streaming_session(
                                &sess.probe,
                                &auto_trims,
                                streaming_source,
                                &resolved,
                                &initial_tracks,
                                ceiling,
                                initial_frame,
                                self.state.ui_mode,
                            ) {
                                self.state.status_toast =
                                    Some((format!("Audio engine: {err}"), true));
                            } else {
                                self.audio_engine.update_calibration_with_ramp(cal, 0.0);
                                if let Some(range) = loop_range {
                                    self.audio_engine.set_loop(Some(range));
                                }
                                if was_playing {
                                    self.audio_engine.set_playing(true);
                                }
                            }
                            self.sync_shared_monitor_state();
                        }
                    }
                }
                WorkerEvent::WaveformProgress {
                    overview,
                    scanned_frames,
                    ..
                } => {
                    if let Some(sess) = &mut self.state.session {
                        let total = overview.total_frames.max(scanned_frames);
                        if sess.probe.metadata.num_frames == 0 && total > 0 {
                            sess.probe.metadata.num_frames = total;
                            self.audio_engine.update_total_frames(total);
                        }
                        sess.raw_waveform = overview;
                        sess.decoded_watermark_frames =
                            sess.decoded_watermark_frames.max(scanned_frames);
                    }
                }
                WorkerEvent::RamPromoted { session, .. } => {
                    self.state.record_recent_session(session.source_path.clone());
                    if let Some(sess) = &mut self.state.session {
                        if sess.probe.metadata.num_frames == 0 && session.metadata.num_frames > 0 {
                            sess.probe.metadata.num_frames = session.metadata.num_frames;
                            self.audio_engine
                                .update_total_frames(session.metadata.num_frames);
                        }
                        sess.session = Some(Arc::clone(&session));
                        sess.is_ram_promoted = true;
                        sess.decoded_watermark_frames = sess.total_frames();
                    }
                    if self.pending_stream_init.is_none() {
                        self.audio_engine.promote_to_ram(session);
                    }
                }
                WorkerEvent::AnalysisReady {
                    mut analysis,
                    total_frames,
                    ..
                } => {
                    roughcut_core::dsp::apply_auto_trim_policy(
                        &mut analysis.stems,
                        self.state.auto_gain_target_dbfs,
                        self.state.tame_crest_threshold_db,
                        self.state.auto_trim_mode,
                    );
                    let is_playing = self.audio_engine.telemetry().snapshot().is_playing;
                    let ramp_ms = if is_playing { 300.0 } else { 0.0 };
                    let mut auto_trim_states = Vec::new();
                    let mut calib_opt = None;
                    let mut has_ram = false;
                    let track_map = self.state.resolved_track_map(false);
                    let subsonic_hpf_hz = self.state.subsonic_hpf_hz;
                    let target_lufs = self.state.export_config.target_lufs;

                    if let Some(sess) = &mut self.state.session {
                        if sess.probe.metadata.num_frames == 0 && total_frames > 0 {
                            sess.probe.metadata.num_frames = total_frames;
                            self.audio_engine.update_total_frames(total_frames);
                        }
                        let total_frames = sess.total_frames();
                        let sr = sess.sample_rate();
                        sess.peak1_frame = if total_frames == 0 {
                            0
                        } else {
                            analysis
                                .top_energy_timestamps_sec
                                .first()
                                .copied()
                                .filter(|s| s.is_finite() && *s >= 0.0)
                                .map_or(0, |sec| {
                                    ((sec * f64::from(sr)).round() as usize)
                                        .min(total_frames.saturating_sub(1))
                                })
                        };

                        for (idx, track) in sess.tracks.iter_mut().enumerate() {
                            if let Some(sa) = roughcut_core::dsp::find_stem_analysis(
                                &analysis,
                                idx,
                                track.track_index,
                            ) {
                                track.is_silent = sa.is_silent;
                                track.crest_factor_db = sa.crest_factor_db;
                                track.gated_rms_dbfs = sa.gated_rms_dbfs;
                                track.auto_tame_recommended = sa.auto_tame_recommended;
                                track.auto_trim_db = if sa.is_silent { 0.0 } else { sa.auto_trim_db };
                                if !track.user_touched {
                                    track.tame = !sa.is_silent && sa.auto_tame_recommended;
                                }
                            }
                            auto_trim_states.push(roughcut_core::dsp::AutoTrimState {
                                auto_trim_db: track.auto_trim_db,
                                is_silent: track.is_silent,
                            });
                        }

                        if let Some(ram) = &sess.session {
                            let cal = roughcut_core::dsp::compute_live_calibration(
                                ram,
                                &analysis,
                                &track_map,
                                subsonic_hpf_hz,
                                target_lufs,
                                true,
                            );
                            sess.calibration = cal;
                            calib_opt = Some(cal);
                            has_ram = true;
                        }
                        sess.analysis = Some(analysis);
                    }

                    let mut queued_calibration = false;
                    if let Some((_probe, _prov_trims, resolved_config)) =
                        self.pending_stream_init.take()
                    {
                        if let Some(sess) = &self.state.session {
                            if let (Some(ram), Some(an)) = (&sess.session, &sess.analysis) {
                                let ceiling = self.state.active_preview_ceiling_dbtp();
                                if let Err(err) = self.audio_engine.load_session(
                                    Arc::clone(ram),
                                    an,
                                    sess.calibration,
                                    &resolved_config,
                                    ceiling,
                                    0,
                                ) {
                                    self.state.status_toast =
                                        Some((format!("Audio engine: {err}"), true));
                                }
                                self.sync_shared_monitor_state();
                            }
                        }
                        let tracks = self.state.live_track_params();
                        self.audio_engine.shared().set_tracks(&tracks);
                    } else {
                        let tracks = self.state.live_track_params();
                        self.audio_engine.shared().set_tracks(&tracks);
                        if !auto_trim_states.is_empty() {
                            self.audio_engine
                                .update_auto_trim_states(&auto_trim_states, ramp_ms);
                        }
                        if let Some(cal) = calib_opt {
                            let cal_ramp =
                                if self.state.ui_mode == roughcut_core::config::UiMode::Master
                                    && is_playing
                                {
                                    300.0
                                } else {
                                    0.0
                                };
                            self.audio_engine.update_calibration_with_ramp(cal, cal_ramp);
                        } else if !has_ram {
                            self.workers.schedule_calibration(0);
                            queued_calibration = true;
                        }
                    }
                    // When streaming calibration is queued, wait for CalibrationReady to start
                    // one single processed waveform pass instead of starting at stale 0.0 dB and restarting.
                    if self.state.ui_mode == roughcut_core::config::UiMode::Master
                        && !queued_calibration
                    {
                        self.schedule_processed_waveform();
                    }
                }
                WorkerEvent::StreamOpenFailed { error, .. } => {
                    self.pending_stream_init = None;
                    self.state.session = None;
                    self.audio_engine.unload_session();
                    self.state.loading_path = None;
                    self.state.loading_progress = None;
                    self.state.status_toast =
                        Some((format!("Failed to load session: {error}"), true));
                }
                WorkerEvent::RecentMetaReady { path, meta } => {
                    self.state.recent_meta.insert(path, meta);
                }
                WorkerEvent::CalibrationReady { calibration, .. } => {
                    let mut should_schedule = false;
                    if let Some(sess) = &mut self.state.session {
                        sess.calibration = calibration;
                        self.audio_engine.update_calibration(calibration);
                        should_schedule = true;
                    }
                    if should_schedule {
                        self.schedule_processed_waveform_immediate();
                    }
                }
                WorkerEvent::ProcessedWaveformChunk {
                    start_bin,
                    bins,
                    left_bins,
                    right_bins,
                    ..
                } => {
                    if let Some(sess) = &mut self.state.session {
                        let min_bins = (start_bin + bins.len()).max(crate::workers::OVERVIEW_BINS);
                        if sess.processed_waveform.is_none() {
                            if sess.raw_waveform.bins.len() >= start_bin + bins.len() {
                                sess.processed_waveform = Some(sess.raw_waveform.clone());
                            } else {
                                sess.processed_waveform = Some(roughcut_core::dsp::WaveformOverview {
                                    bins: vec![roughcut_core::dsp::WaveformBin::default(); min_bins],
                                    left_bins: vec![roughcut_core::dsp::WaveformBin::default(); min_bins],
                                    right_bins: vec![roughcut_core::dsp::WaveformBin::default(); min_bins],
                                    total_frames: sess.total_frames(),
                                    sample_rate: sess.sample_rate(),
                                });
                            }
                        }
                        if let Some(proc_wf) = &mut sess.processed_waveform {
                            let max_bins = proc_wf.bins.len();
                            if start_bin < max_bins {
                                let count = bins.len().min(max_bins - start_bin);
                                proc_wf.bins[start_bin..start_bin + count]
                                    .copy_from_slice(&bins[..count]);
                                let l_avail = proc_wf
                                    .left_bins
                                    .len()
                                    .saturating_sub(start_bin)
                                    .min(left_bins.len())
                                    .min(count);
                                if l_avail > 0 {
                                    proc_wf.left_bins[start_bin..start_bin + l_avail]
                                        .copy_from_slice(&left_bins[..l_avail]);
                                }
                                let r_avail = proc_wf
                                    .right_bins
                                    .len()
                                    .saturating_sub(start_bin)
                                    .min(right_bins.len())
                                    .min(count);
                                if r_avail > 0 {
                                    proc_wf.right_bins[start_bin..start_bin + r_avail]
                                        .copy_from_slice(&right_bins[..r_avail]);
                                }
                                sess.processed_waveform_ready_bins =
                                    (start_bin + count).min(max_bins);
                            }
                        }
                    }
                }
                WorkerEvent::ProcessedWaveformReady { overview, .. } => {
                    if let Some(sess) = &mut self.state.session {
                        sess.processed_waveform_ready_bins = overview.bins.len();
                        sess.processed_waveform = Some(overview);
                    }
                }
                WorkerEvent::ExportProgress { event, .. } => {
                    self.state.export_state = ExportUiState::Rendering(event);
                }
                WorkerEvent::ExportFinished { bypass, result, .. } => {
                    self.finish_export(bypass, result);
                }
            }
        }
    }

    fn tick_background_schedulers(&mut self, ctx: &egui::Context) {
        let any_solo = self.state.any_solo_active();
        let track_map = self.state.resolved_track_map(false);
        let subsonic_hpf_hz = self.state.subsonic_hpf_hz;
        let target_lufs = self.state.export_config.target_lufs;

        if let Some(sess) = &self.state.session {
            if let (Some(arc), Some(an)) = (&sess.session, &sess.analysis) {
                self.workers.tick_calibration(
                    any_solo,
                    arc,
                    an,
                    &track_map,
                    subsonic_hpf_hz,
                    target_lufs,
                    ctx,
                );
            } else if let Some(an) = &sess.analysis {
                let ingest_opts = roughcut_core::ingest::IngestOptions {
                    include_silent: self.state.include_silent_tracks,
                    ..roughcut_core::ingest::IngestOptions::default()
                };
                self.workers.tick_calibration_streaming(
                    any_solo,
                    sess.source_path().to_path_buf(),
                    ingest_opts,
                    an,
                    &track_map,
                    subsonic_hpf_hz,
                    target_lufs,
                    ctx,
                );
            }
        }

        if self.workers.is_waveform_updating() && self.state.session.is_some() {
            if let Ok(resolved) = self.state.build_resolved_config(false) {
                let ceiling = self.state.active_preview_ceiling_dbtp();
                if let Some(sess) = &self.state.session {
                    if let (Some(arc), Some(an)) = (&sess.session, &sess.analysis) {
                        self.workers.tick_processed_waveform(
                            any_solo,
                            arc,
                            an,
                            crate::workers::WaveformRenderParams {
                                calibration: sess.calibration,
                                config: resolved,
                                ceiling_dbtp: ceiling,
                            },
                            ctx,
                        );
                    } else if let Some(an) = &sess.analysis {
                        let ingest_opts = roughcut_core::ingest::IngestOptions {
                            include_silent: self.state.include_silent_tracks,
                            ..roughcut_core::ingest::IngestOptions::default()
                        };
                        self.workers.tick_processed_waveform_streaming(
                            any_solo,
                            sess.source_path().to_path_buf(),
                            ingest_opts,
                            an,
                            sess.calibration,
                            resolved,
                            ceiling,
                            Some(sess.total_frames()),
                            ctx,
                        );
                    }
                }
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
        if ctx.wants_keyboard_input() {
            return;
        }

        let is_player = self.state.ui_mode == roughcut_core::config::UiMode::Player;
        let (
            open_pressed,
            save_pressed,
            export_pressed,
            space_pressed,
            b_pressed,
            shift_b_pressed,
            loop_pressed,
            t_pressed,
            a_pressed,
            m_pressed,
            esc_pressed,
            help_pressed,
            seek_delta_sec,
            digit_key,
        ) = ctx.input(|i| {
            let cmd = i.modifiers.command;
            let shift = i.modifiers.shift;
            let any_non_shift = i.modifiers.command || i.modifiers.ctrl || i.modifiers.alt;

            let open_pressed = cmd && i.key_pressed(egui::Key::O);
            let save_pressed = cmd && i.key_pressed(egui::Key::S);
            let export_pressed = cmd && i.key_pressed(egui::Key::E);
            let space_pressed = !any_non_shift && !shift && i.key_pressed(egui::Key::Space);
            let b_pressed = !any_non_shift && !shift && i.key_pressed(egui::Key::B);
            let shift_b_pressed = !any_non_shift && shift && i.key_pressed(egui::Key::B);
            let loop_pressed = !any_non_shift && !shift && i.key_pressed(egui::Key::L);
            let t_pressed = !any_non_shift && !shift && i.key_pressed(egui::Key::T);
            let a_pressed = !any_non_shift && !shift && i.key_pressed(egui::Key::A);
            let m_pressed = !any_non_shift && !shift && i.key_pressed(egui::Key::M);
            let esc_pressed = !any_non_shift && !shift && i.key_pressed(egui::Key::Escape);
            let help_pressed = !any_non_shift
                && (i.key_pressed(egui::Key::Questionmark)
                    || (shift && i.key_pressed(egui::Key::Slash)));

            let seek_step = if shift { 15.0_f64 } else { 5.0_f64 };
            let seek_delta_sec = if any_non_shift {
                0.0
            } else if i.key_pressed(egui::Key::ArrowLeft) {
                -seek_step
            } else if i.key_pressed(egui::Key::ArrowRight) {
                seek_step
            } else {
                0.0
            };

            let digit_key = if any_non_shift {
                None
            } else {
                let keys = [
                    egui::Key::Num1,
                    egui::Key::Num2,
                    egui::Key::Num3,
                    egui::Key::Num4,
                    egui::Key::Num5,
                    egui::Key::Num6,
                    egui::Key::Num7,
                    egui::Key::Num8,
                ];
                keys.iter()
                    .position(|&k| i.key_pressed(k))
                    .map(|idx| (idx, shift))
            };

            (
                open_pressed,
                save_pressed,
                export_pressed,
                space_pressed,
                b_pressed,
                shift_b_pressed,
                loop_pressed,
                t_pressed,
                a_pressed,
                m_pressed,
                esc_pressed,
                help_pressed,
                seek_delta_sec,
                digit_key,
            )
        });

        if help_pressed {
            self.toggle_shortcuts_overlay();
        }
        if esc_pressed {
            if self.shortcuts_overlay_open {
                self.shortcuts_overlay_open = false;
            } else if self.info_overlay_open {
                self.info_overlay_open = false;
            } else if self
                .state
                .session
                .as_ref()
                .is_some_and(|s| s.loop_range.is_some())
            {
                self.clear_loop();
            }
        }
        if open_pressed {
            self.open_session_dialog(ctx);
        }
        if save_pressed && self.state.session.is_some() {
            self.save_sidecar();
        }
        if export_pressed
            && !is_player
            && self
                .state
                .session
                .as_ref()
                .is_some_and(crate::state::LoadedSessionState::is_analysis_ready)
            && matches!(
                self.state.export_state,
                ExportUiState::Idle | ExportUiState::Failed(_)
            )
        {
            self.audio_engine.set_playing(false);
            if self.state.any_solo_active() {
                self.state.export_state = ExportUiState::ConfirmSolo;
            } else {
                self.start_export(false, ctx);
            }
        }
        if t_pressed && !is_player && self.state.session.is_some() {
            self.state.stems_drawer_open = !self.state.stems_drawer_open;
        }
        if a_pressed && !is_player && self.state.session.is_some() {
            self.state.rta_open = !self.state.rta_open;
        }
        if m_pressed {
            self.toggle_monitor_mono();
        }
        if space_pressed && self.state.session.is_some() {
            self.audio_engine.set_playing(!telemetry.is_playing);
        }
        if loop_pressed && self.state.session.is_some() {
            self.toggle_loop(telemetry.playhead_frame);
        }
        if seek_delta_sec != 0.0 {
            if let Some(sess) = &self.state.session {
                let sr = f64::from(sess.sample_rate());
                let delta_frames = (seek_delta_sec * sr).round() as isize;
                let cur = telemetry.playhead_frame as isize;
                let target = (cur + delta_frames).max(0) as usize;
                self.seek_clamped(target);
            }
        }

        if is_player {
            // `PLAYER` only: `Num1..Num8` toggles Mute, `Shift+Num1..Num8` toggles Solo; `B` ignored.
            if let Some((idx, is_solo)) = digit_key {
                let mut changed = false;
                if let Some(sess) = &mut self.state.session {
                    let hide_silent = !self.state.include_silent_tracks
                        && sess.tracks.iter().any(|t| !t.is_silent);
                    if let Some(track) = sess
                        .tracks
                        .iter_mut()
                        .filter(|t| !hide_silent || !t.is_silent)
                        .nth(idx)
                    {
                        if is_solo {
                            track.solo = !track.solo;
                        } else {
                            track.mute = !track.mute;
                        }
                        changed = true;
                    }
                }
                if changed {
                    let tracks = self.state.live_track_params();
                    self.audio_engine.shared().set_tracks(&tracks);
                    if !is_solo {
                        self.workers.schedule_calibration(CALIBRATION_DEBOUNCE_MS);
                        self.reset_done_export_state();
                    }
                }
            }
        } else {
            // `MASTER` only: `B` toggles `MATCH`/`FLAVOR`, `Shift+B` toggles `RAW`/`FLAVOR`, `Num1..Num5` selects Flavor.
            if self.state.session.is_some() && (b_pressed || shift_b_pressed) {
                let target = if shift_b_pressed {
                    BypassMode::Raw
                } else {
                    BypassMode::Matched
                };
                self.set_bypass_mode(if self.state.bypass == target {
                    BypassMode::Off
                } else {
                    target
                });
            }
            if let Some((idx, false)) = digit_key {
                let engine = match idx {
                    0 => Some(FlavorEngine::Swiss71),
                    1 => Some(FlavorEngine::Tube60),
                    2 => Some(FlavorEngine::Brit70),
                    3 => Some(FlavorEngine::Us2520),
                    4 => Some(FlavorEngine::VcaBus),
                    _ => None,
                };
                if let Some(e) = engine {
                    self.select_flavor_engine(e);
                }
            }
        }
    }

}

impl RoughCutApp {
    /// Executes one full UI frame against `ctx` (shared between `eframe::App::update` and tests).
    pub fn update_ui(&mut self, ctx: &egui::Context) {
        if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
            let size = rect.size();
            if size.x.is_finite() && size.y.is_finite() && size.x > 0.0 && size.y > 0.0 {
                self.last_viewport_size = Some(size);
            }
        }

        self.audio_engine.drain_retired();

        if !self.recent_probe_requested {
            self.recent_probe_requested = true;
            let recent = self.state.global_config.ui.recent_sessions.clone();
            if !recent.is_empty() {
                self.workers.spawn_probe_recent_sessions(recent, ctx.clone());
            }
        }

        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            self.file_open_hub.push_dropped_files(&dropped);
        }
        if let Some(latest_path) = self.file_open_hub.drain().into_iter().last() {
            self.open_session_path(latest_path, ctx);
        }

        self.process_worker_events();
        self.tick_background_schedulers(ctx);

        let telemetry = self.audio_engine.telemetry().snapshot();
        self.update_stem_peak_holds(&telemetry);
        self.handle_shortcuts(ctx, &telemetry);

        let rta_tap_enabled = self.state.ui_mode == roughcut_core::config::UiMode::Master
            && self.state.rta_open
            && self.state.session.is_some();
        self.audio_engine.set_spectrum_enabled(rta_tap_enabled);
        if rta_tap_enabled {
            if let Some(sess) = &self.state.session {
                self.spectrum.set_sample_rate(sess.sample_rate());
            }
            let spectrum = &mut self.spectrum;
            self.audio_engine.drain_spectrum_samples(|tap| {
                spectrum.push_sample(tap);
            });
            let dt = ctx.input(|i| i.predicted_dt).clamp(0.0, 0.2);
            let compute_match_ref =
                self.rta_show_match_ref && !self.state.bypass.is_bypassed();
            self.spectrum
                .update(dt, telemetry.is_playing, compute_match_ref);
        } else {
            self.audio_engine.clear_spectrum_samples();
            if self.spectrum.is_active() {
                let dt = ctx.input(|i| i.predicted_dt).clamp(0.0, 0.2);
                self.spectrum.update(dt, false, false);
            }
        }

        self.draw_top_bar(ctx, &telemetry);
        if self.state.ui_mode == roughcut_core::config::UiMode::Master {
            self.draw_bottom_bar(ctx, &telemetry);
            self.draw_stems_drawer(ctx, &telemetry);
            self.draw_cuts_drawer(ctx);
        }
        self.draw_central_panel(ctx, &telemetry);

        let meters_active = telemetry.vu_gr_db.abs() > 1e-4
            || telemetry.limiter_gr_db.abs() > 1e-4
            || telemetry.out_peak_l > 1e-4
            || telemetry.out_peak_r > 1e-4
            || telemetry.stem_peaks.iter().any(|&p| p > 1e-4)
            || self
                .stem_peak_holds
                .iter()
                .any(|&(l, r)| l > 1e-4 || r > 1e-4)
            || (self.state.rta_open && self.spectrum.is_active());

        let needs_active_repaint = telemetry.is_playing
            || self.state.loading_path.is_some()
            || matches!(self.state.export_state, ExportUiState::Rendering(_))
            || self.workers.is_waveform_updating()
            || self
                .workers
                .is_calibration_active(self.state.any_solo_active())
            || meters_active;

        if needs_active_repaint {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}

impl eframe::App for RoughCutApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.update_ui(ctx);
    }

    fn on_exit(&mut self) {
        self.audio_engine.set_playing(false);
        if let Some(size) = self.last_viewport_size {
            self.state.persist_ui_prefs(size.x, size.y);
        } else {
            let w = self.state.global_config.ui.window_width.unwrap_or(1360.0);
            let h = self.state.global_config.ui.window_height.unwrap_or(760.0);
            self.state.persist_ui_prefs(w, h);
        }
    }
}

fn step_peak_hold(hold: &mut f32, timer: &mut f32, peak: f32, dt: f32, decay_factor: f32) {
    if !peak.is_finite() {
        return;
    }
    if peak >= *hold {
        *hold = peak;
        *timer = if peak > 1e-4 { PEAK_HOLD_SECONDS } else { 0.0 };
    } else if *timer > 0.0 {
        *timer = (*timer - dt).max(0.0);
    } else {
        *hold *= decay_factor;
        if *hold < 1e-4 {
            *hold = 0.0;
        }
    }
}

fn draw_mode_segmented_toggle(
    ui: &mut egui::Ui,
    current: roughcut_core::config::UiMode,
    accent: egui::Color32,
    compact: bool,
) -> Option<roughcut_core::config::UiMode> {
    let mut clicked = None;
    let is_player = current == roughcut_core::config::UiMode::Player;
    let btn_w = if compact { 34.0 } else { 54.0 };
    let btn_h = if compact { 22.0 } else { 24.0 };
    let font_size = if compact { 9.0 } else { 10.0 };
    let (player_lbl, master_lbl) = if compact {
        ("PLR", "MST")
    } else {
        ("PLAYER", "MASTER")
    };
    let make_btn = |label: &str, active: bool| {
        egui::Button::new(
            egui::RichText::new(label)
                .size(font_size)
                .strong()
                .color(if active { accent } else { TEXT_MUTED }),
        )
        .min_size(egui::vec2(btn_w, btn_h))
        .fill(if active {
            with_alpha(accent, 34)
        } else {
            BG_RECESS
        })
        .stroke(egui::Stroke::new(
            1.0_f32,
            if active {
                with_alpha(accent, 150)
            } else {
                BORDER_SUBTLE
            },
        ))
        .rounding(egui::Rounding::same(2.0))
    };

    let old_spacing = ui.spacing().item_spacing.x;
    ui.spacing_mut().item_spacing.x = 2.0;
    if ui
        .add(make_btn(player_lbl, is_player))
        .on_hover_text("PLAYER mode")
        .clicked()
        && !is_player
    {
        clicked = Some(roughcut_core::config::UiMode::Player);
    }
    if ui
        .add(make_btn(master_lbl, !is_player))
        .on_hover_text("MASTER mode")
        .clicked()
        && is_player
    {
        clicked = Some(roughcut_core::config::UiMode::Master);
    }
    ui.spacing_mut().item_spacing.x = old_spacing;
    clicked
}

struct StemConditionerBank {
    track_index: usize,
    polarity_invert: bool,
    rumble_cut: bool,
    tame: bool,
    disabled: bool,
    accent: egui::Color32,
    width: f32,
    height: f32,
}

struct StemConditionerClicks {
    polarity: bool,
    hpf: bool,
    tame: bool,
}

/// Recessed exact-height segmented micro-switch bank for per-stem `Ø | HPF | TAME`.
/// Uses custom painting so allocated height never inflates past `cfg.height` (`16.0 px`).
fn draw_stem_conditioner_bank(
    ui: &mut egui::Ui,
    cfg: StemConditionerBank,
) -> StemConditionerClicks {
    let bank_w = cfg.width.max(92.0);
    let (bank_rect, _) =
        ui.allocate_exact_size(egui::vec2(bank_w, cfg.height), egui::Sense::hover());
    if !ui.is_rect_visible(bank_rect) {
        return StemConditionerClicks {
            polarity: false,
            hpf: false,
            tame: false,
        };
    }

    let painter = ui.painter();
    painter.rect(
        bank_rect,
        egui::Rounding::same(2.0),
        BG_RECESS,
        egui::Stroke::new(1.0_f32, BORDER_DARK),
    );

    let w_pol = (bank_w / 3.0).round();
    let w_hpf = (bank_w / 3.0).round();
    let w_tame = bank_w - w_pol - w_hpf;
    let segments = [
        (
            "Ø",
            w_pol,
            cfg.polarity_invert,
            AMBER_LED,
            "Polarity Invert (Ø) — flips all channels before summing",
        ),
        (
            "HPF",
            w_hpf,
            cfg.rumble_cut,
            cfg.accent,
            "100 Hz Rumble Cut (HPF) — replaces default subsonic filter",
        ),
        (
            "TAME",
            w_tame,
            cfg.tame,
            AMBER_LED,
            "Auto Peak Tamer — soft-knee transient control",
        ),
    ];

    let mut clicks = [false; 3];
    let mut x = bank_rect.left();
    let sense = if cfg.disabled {
        egui::Sense::hover()
    } else {
        egui::Sense::click()
    };

    for (i, &(label, seg_w, active, seg_accent, tip)) in segments.iter().enumerate() {
        let seg_rect = egui::Rect::from_min_size(
            egui::pos2(x, bank_rect.top()),
            egui::vec2(seg_w, bank_rect.height()),
        );
        let resp = ui
            .interact(
                seg_rect,
                ui.id().with(("cond_seg", cfg.track_index, i)),
                sense,
            )
            .on_hover_text(tip);
        let inner = seg_rect.shrink(1.0);
        if active && !cfg.disabled {
            painter.rect_filled(inner, egui::Rounding::same(1.0), with_alpha(seg_accent, 44));
            // Crisp backlit top indicator hairline
            painter.line_segment(
                [
                    egui::pos2(inner.left() + 2.0, inner.top() + 0.75),
                    egui::pos2(inner.right() - 2.0, inner.top() + 0.75),
                ],
                egui::Stroke::new(1.5_f32, seg_accent),
            );
        } else if resp.hovered() && !cfg.disabled {
            painter.rect_filled(
                inner,
                egui::Rounding::same(1.0),
                egui::Color32::from_white_alpha(10),
            );
        }

        if i > 0 {
            painter.line_segment(
                [
                    egui::pos2(x, bank_rect.top() + 2.0),
                    egui::pos2(x, bank_rect.bottom() - 2.0),
                ],
                egui::Stroke::new(1.0_f32, BORDER_DARK),
            );
        }

        let text_col = if cfg.disabled {
            with_alpha(TEXT_MUTED, 100)
        } else if active {
            seg_accent
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        painter.text(
            seg_rect.center() + egui::vec2(0.0, 0.5),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::new(8.5, egui::FontFamily::Proportional),
            text_col,
        );
        clicks[i] = resp.clicked();
        x += seg_w;
    }

    StemConditionerClicks {
        polarity: clicks[0],
        hpf: clicks[1],
        tame: clicks[2],
    }
}

fn draw_stem_conditioner_pill(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    disabled: bool,
    accent: egui::Color32,
    size: egui::Vec2,
    tooltip: &str,
) -> egui::Response {
    let text_col = if disabled {
        with_alpha(TEXT_MUTED, 110)
    } else if active {
        accent
    } else {
        TEXT_MUTED
    };
    let fill = if active && !disabled {
        with_alpha(accent, 36)
    } else {
        BG_RECESS
    };
    let stroke_col = if active && !disabled {
        with_alpha(accent, 175)
    } else {
        BORDER_SUBTLE
    };
    let btn = egui::Button::new(egui::RichText::new(label).size(9.5).strong().color(text_col))
        .min_size(size)
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, stroke_col))
        .rounding(egui::Rounding::same(2.5));
    ui.add_enabled(!disabled, btn).on_hover_text(tooltip)
}

/// Recessed `ST | MONO` rocker switch bank matching the stem drawer's `Ø | HPF | TAME` rail.
/// Returns `Some(new_monitor_mono)` when the user clicks a segment.
fn draw_monitor_mode_bank(
    ui: &mut egui::Ui,
    id_salt: &str,
    monitor_mono: bool,
    accent: egui::Color32,
    width: f32,
    height: f32,
) -> Option<bool> {
    let (bank_rect, _) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    if !ui.is_rect_visible(bank_rect) {
        return None;
    }

    let painter = ui.painter();
    painter.rect(
        bank_rect,
        egui::Rounding::same(2.0),
        BG_RECESS,
        egui::Stroke::new(1.0_f32, BORDER_DARK),
    );

    let w_st = (width * 0.42).round();
    let w_mo = width - w_st;
    let segments = [
        (
            "ST",
            w_st,
            !monitor_mono,
            accent,
            false,
            "Stereo monitor output (M to toggle Mono Check)",
        ),
        (
            "MONO",
            w_mo,
            monitor_mono,
            AMBER_LED,
            true,
            "Monitor-only Mono Check (M) — folds post-limiter stereo to mono without affecting exports",
        ),
    ];

    let mut result = None;
    let mut x = bank_rect.left();
    for (i, &(label, seg_w, active, seg_accent, target_mono, tip)) in segments.iter().enumerate() {
        let seg_rect = egui::Rect::from_min_size(
            egui::pos2(x, bank_rect.top()),
            egui::vec2(seg_w, bank_rect.height()),
        );
        let resp = ui
            .interact(seg_rect, ui.id().with((id_salt, i)), egui::Sense::click())
            .on_hover_text(tip);
        let inner = seg_rect.shrink(1.0);
        if active {
            let fill_alpha = if target_mono { 52 } else { 30 };
            painter.rect_filled(
                inner,
                egui::Rounding::same(1.0),
                with_alpha(seg_accent, fill_alpha),
            );
            painter.line_segment(
                [
                    egui::pos2(inner.left() + 2.0, inner.top() + 0.75),
                    egui::pos2(inner.right() - 2.0, inner.top() + 0.75),
                ],
                egui::Stroke::new(1.5_f32, seg_accent),
            );
        } else if resp.hovered() {
            painter.rect_filled(
                inner,
                egui::Rounding::same(1.0),
                egui::Color32::from_white_alpha(10),
            );
        }

        if i > 0 {
            painter.line_segment(
                [
                    egui::pos2(x, bank_rect.top() + 2.0),
                    egui::pos2(x, bank_rect.bottom() - 2.0),
                ],
                egui::Stroke::new(1.0_f32, BORDER_DARK),
            );
        }

        let text_col = if active {
            seg_accent
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        painter.text(
            seg_rect.center() + egui::vec2(0.0, 0.5),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::new(8.5, egui::FontFamily::Proportional),
            text_col,
        );
        if resp.clicked() && target_mono != monitor_mono {
            result = Some(target_mono);
        }
        x += seg_w;
    }
    result
}


fn draw_peak_jump_pill(ui: &mut egui::Ui, index: usize) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(42.0, 20.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = resp.hovered();
        painter.rect(
            rect,
            egui::Rounding::same(2.5),
            if hovered {
                egui::Color32::from_rgb(0x23, 0x26, 0x2D)
            } else {
                BG_RECESS
            },
            egui::Stroke::new(
                1.0_f32,
                if hovered {
                    with_alpha(AMBER_LED, 180)
                } else {
                    with_alpha(AMBER_LED, 110)
                },
            ),
        );

        let tri_cx = rect.left() + 8.5;
        let tri_cy = rect.center().y;
        let pts = vec![
            egui::pos2(tri_cx - 3.0, tri_cy - 2.0),
            egui::pos2(tri_cx + 3.0, tri_cy - 2.0),
            egui::pos2(tri_cx, tri_cy + 2.8),
        ];
        painter.add(egui::Shape::convex_polygon(pts, AMBER_LED, egui::Stroke::NONE));

        painter.text(
            egui::pos2(rect.left() + 14.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            format!("PK {index}"),
            egui::FontId::new(9.5, egui::FontFamily::Monospace),
            if hovered { TEXT_PRIMARY } else { AMBER_LED },
        );
        if resp.has_focus() {
            paint_focus_ring(painter, rect, 3.5);
        }
    }
    resp
}

fn draw_stem_ms_button(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    is_mute: bool,
    min_size: egui::Vec2,
) -> egui::Response {
    let (fill, text_col, stroke_col) = if !active {
        (BG_RECESS, TEXT_MUTED, BORDER_SUBTLE)
    } else if is_mute {
        (
            egui::Color32::from_rgb(0x8E, 0x2C, 0x2C),
            egui::Color32::from_rgb(0xF0, 0xF2, 0xF5),
            CLIP_RED,
        )
    } else {
        (KNOB_GLUE, BORDER_DARK, AMBER_LED)
    };
    let btn = egui::Button::new(egui::RichText::new(label).size(10.0).strong().color(text_col))
        .min_size(min_size)
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, stroke_col))
        .rounding(egui::Rounding::same(2.5));
    ui.add(btn)
}

const MP4_MISSING_FFMPEG_MSG: &str =
    "ffmpeg is required for MP4 export. Install ffmpeg (macOS: brew install ffmpeg, Linux: apt install ffmpeg, Windows: winget install Gyan.FFmpeg).";

fn format_duration_mmss(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins}:{rem:02}")
}

fn mp4_duration_limit_msg(dur: f64) -> String {
    let limit = roughcut_core::export::MAX_DEFAULT_VIDEO_DURATION_SEC;
    format!(
        "Clip is {} (max {}). Select a shorter Loop or Cut.",
        format_duration_mmss(dur),
        format_duration_mmss(limit),
    )
}

fn mp4_export_guard(ffmpeg_available: bool, duration_over: Option<f64>) -> Result<(), String> {
    if !ffmpeg_available {
        return Err(MP4_MISSING_FFMPEG_MSG.to_owned());
    }
    if let Some(dur) = duration_over {
        return Err(mp4_duration_limit_msg(dur));
    }
    Ok(())
}

struct FormatPillChrome<'a> {
    rect: egui::Rect,
    label_rect: egui::Rect,
    label: &'a str,
    active: bool,
    hovered: bool,
    border_active: bool,
    led_color: egui::Color32,
    accent: egui::Color32,
}

fn paint_format_pill_chrome(painter: &egui::Painter, chrome: FormatPillChrome<'_>) {
    let FormatPillChrome {
        rect,
        label_rect,
        label,
        active,
        hovered,
        border_active,
        led_color,
        accent,
    } = chrome;
    let fill = if active {
        blend_color(egui::Color32::from_rgb(0x1D, 0x20, 0x25), accent, 0.14)
    } else if hovered {
        egui::Color32::from_rgb(0x1A, 0x1D, 0x22)
    } else {
        egui::Color32::from_rgb(0x13, 0x15, 0x19)
    };
    let inner_border = if border_active {
        blend_color(BORDER_SUBTLE, accent, 0.72)
    } else if hovered {
        TEXT_MUTED
    } else {
        with_alpha(BORDER_SUBTLE, 110)
    };

    painter.rect(
        rect,
        egui::Rounding::same(2.5),
        fill,
        egui::Stroke::new(1.0_f32, BORDER_DARK),
    );
    painter.rect_stroke(
        rect.shrink(1.0),
        egui::Rounding::same(1.8),
        egui::Stroke::new(0.9_f32, inner_border),
    );

    let led_rect = egui::Rect::from_center_size(
        egui::pos2(label_rect.center().x, rect.top() + 3.2),
        egui::vec2(14.0, 2.0),
    );
    painter.rect_filled(led_rect, egui::Rounding::same(1.0), led_color);

    painter.text(
        egui::pos2(label_rect.center().x, rect.center().y + 1.5),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::new(9.0, egui::FontFamily::Proportional),
        if active {
            TEXT_PRIMARY
        } else if hovered {
            TEXT_ENGRAVED
        } else {
            TEXT_MUTED
        },
    );
}

fn draw_format_micro_pill(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    accent: egui::Color32,
    width: f32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let led_color = if active {
            accent
        } else {
            egui::Color32::from_rgb(0x28, 0x2B, 0x32)
        };
        paint_format_pill_chrome(
            painter,
            FormatPillChrome {
                rect,
                label_rect: rect,
                label,
                active,
                hovered: resp.hovered(),
                border_active: active,
                led_color,
                accent,
            },
        );
        if resp.has_focus() {
            paint_focus_ring(painter, rect, 3.5);
        }
    }
    resp
}

fn draw_name_save_modal(
    ctx: &egui::Context,
    open: &mut bool,
    name_buf: &mut String,
    focus_input: &mut bool,
    title: &str,
    prompt: &str,
    hint: &str,
) -> Option<String> {
    if !*open {
        return None;
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        *open = false;
        return None;
    }
    let mut keep_open = true;
    let mut cancelled = false;
    let mut submitted = None;
    egui::Window::new(title)
        .open(&mut keep_open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label(prompt);
            let resp = ui.add(
                egui::TextEdit::singleline(name_buf)
                    .desired_width(220.0)
                    .hint_text(hint),
            );
            if *focus_input {
                resp.request_focus();
                *focus_input = false;
            }
            let can_save = !name_buf.trim().is_empty();
            let submit_enter =
                can_save && resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(can_save, egui::Button::new("Save"))
                    .clicked()
                    || submit_enter
                {
                    submitted = Some(name_buf.trim().to_owned());
                }
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
            });
        });
    if !keep_open || cancelled {
        *open = false;
    }
    submitted
}

fn format_sample_rate_status(telemetry: &TelemetrySnapshot) -> (String, egui::Color32) {
    if telemetry.session_sample_rate > 0 {
        let s_khz = format_khz(telemetry.session_sample_rate);
        if telemetry.is_resampling && telemetry.device_sample_rate > 0 {
            let d_khz = format_khz(telemetry.device_sample_rate);
            (format!("{s_khz} -> {d_khz} kHz Resampled"), AMBER_LED)
        } else {
            (format!("{s_khz} kHz Native"), TEXT_PRIMARY)
        }
    } else if telemetry.device_sample_rate > 0 {
        let d_khz = format_khz(telemetry.device_sample_rate);
        (format!("{d_khz} kHz Device Ready"), TEXT_ENGRAVED)
    } else {
        ("No Active Audio Stream".to_owned(), CLIP_RED)
    }
}

fn format_timecode(frame: usize, sample_rate: u32) -> String {
    let sec = frame as f64 / f64::from(sample_rate.max(1));
    let tenths = (sec * 10.0).floor() as u64;
    let mins = tenths / 600;
    let secs = (tenths % 600) / 10;
    let d = tenths % 10;
    format!("{mins:02}:{secs:02}.{d}")
}

