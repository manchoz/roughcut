//! Native GPU-accelerated GUI controller (`eframe::App`) for Rough/Cut.
//!
//! Section map (approx. line ranges):
//! - Session/dialog orchestration: `open_session_*`
//! - Worker events & schedulers: `process_worker_events`, `tick_background_schedulers`
//! - Keyboard shortcuts: `handle_shortcuts`
//! - Top bar & menus: `draw_top_bar`, `draw_profile_save_modals`
//! - Stems drawer: `draw_auto_trim_bar`, `draw_stems_drawer`
//! - Central panel, player & empty state: `draw_central_panel`, `draw_player_stacked_body`, `draw_empty_state`, `draw_loaded_session_center`
//! - Overlays & bottom transport/export: `draw_*_overlay`, `draw_bottom_bar`, `draw_render_cluster`

use crate::audio::{AudioEngine, AudioOutputDeviceInfo, TelemetrySnapshot};
use crate::platform::{
    copy_files_to_clipboard, normalize_session_open_path, reveal_in_file_manager,
    supports_unified_session_picker, FileOpenHub,
};
use crate::readout::{
    draw_pill_badge, draw_session_readout_card, format_khz, format_recent_dropdown_meta,
    format_recent_meta_summary, paint_hardware_progress_bar, recent_display_label,
    truncate_label,
};
use crate::state::{AppState, ExportUiState, RecentSessionMeta, SetupApplyEffect, TrackUiState};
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
    draw_metallic_render_button, draw_stem_horizontal_stereo_meter, draw_waveform_overview,
    format_pan_readout, format_trim_readout, HardwareFader, RotaryKnob, VuMeterInput,
    WaveformAction, WaveformViewProps, AB_SWITCH_HEIGHT,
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
    pending_stream_init: Option<(
        roughcut_core::ingest::SessionProbe,
        Vec<f32>,
        roughcut_core::config::ResolvedConfig,
    )>,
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
            pending_stream_init: None,
        }
    }

    fn open_session_path(&mut self, path: PathBuf, ctx: &egui::Context) {
        // Reset ephemeral monitor-only Mono Check strictly on new Session open (not setup reloads).
        self.state.monitor_mono = false;
        self.audio_engine.shared().set_monitor_mono(false);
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

    fn clear_loop(&mut self) {
        if let Some(sess) = &mut self.state.session {
            sess.loop_enabled = false;
            sess.loop_range = None;
            self.audio_engine.set_loop(None);
        }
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

        self.state.export_state = ExportUiState::Rendering(ProgressEvent::indeterminate(
            ProgressStage::Precondition,
            "Preparing export",
        ));
        self.workers.spawn_export(
            session_opt,
            source_path,
            ingest_opts,
            analysis_opt,
            resolved,
            self.state.bypass,
            ctx.clone(),
        );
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
        let events = self.workers.poll_events();
        for ev in events {
            match ev {
                WorkerEvent::SessionProbed {
                    probe,
                    size_bytes,
                    sidecar_path,
                    has_sidecar,
                    sidecar_metadata,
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

    fn draw_top_bar(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
        let accent = flavor_accent(self.state.flavor_engine);
        let is_player = self.state.ui_mode == roughcut_core::config::UiMode::Player;
        let drawer_open =
            !is_player && self.state.stems_drawer_open && self.state.session.is_some();
        let left_cell_w = if is_player {
            104.0
        } else if drawer_open {
            self.stems_panel_width
                .clamp(STEMS_MIN_WIDTH, STEMS_MAX_WIDTH)
        } else {
            166.0
        };

        egui::TopBottomPanel::top("top_bar")
            .frame(egui::Frame::none().fill(BG_HEADER).inner_margin(egui::Margin::ZERO))
            .show(ctx, |ui| {
                let bar_h = 62.0;
                let (bar_rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), bar_h),
                    egui::Sense::hover(),
                );

                // Dark brushed anodized faceplate + 2-layer bottom rack seam.
                {
                    let painter = ui.painter();
                    paint_dark_anodized_panel(painter, bar_rect, BG_HEADER, 0.04, 0.28);
                    paint_recessed_groove_h(
                        painter,
                        bar_rect.left(),
                        bar_rect.right(),
                        bar_rect.bottom() - 2.0,
                    );
                }

                // Left seam-aligned header cell (`STEMS · OPEN · INPUTS`), centered symmetrically.
                let left_rect = egui::Rect::from_min_max(
                    bar_rect.min,
                    egui::pos2(
                        (bar_rect.left() + left_cell_w).min(bar_rect.right()),
                        bar_rect.bottom() - 2.0,
                    ),
                );
                let left_inner = egui::Rect::from_min_max(
                    left_rect.min + egui::vec2(14.0, 14.0),
                    left_rect.max - egui::vec2(12.0, 14.0),
                );
                let mut left_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(left_inner)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                left_ui.spacing_mut().item_spacing.x = 10.0;

                if drawer_open {
                    let stems_resp = left_ui
                        .add(
                            egui::Label::new(
                                egui::RichText::new("STEMS")
                                    .size(15.5)
                                    .color(TEXT_PRIMARY),
                            )
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_text("Collapse STEMS rack");
                    if stems_resp.clicked() {
                        self.state.stems_drawer_open = false;
                    }
                } else if !is_player {
                    let stems_pill = egui::Button::new(
                        egui::RichText::new("STEMS")
                            .size(11.5)
                            .strong()
                            .color(if self.state.stems_drawer_open {
                                TEXT_PRIMARY
                            } else {
                                TEXT_ENGRAVED
                            }),
                    )
                    .min_size(egui::vec2(62.0, 28.0))
                    .fill(if self.state.stems_drawer_open {
                        with_alpha(accent, 34)
                    } else {
                        BG_RECESS
                    })
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        if self.state.stems_drawer_open {
                            with_alpha(accent, 140)
                        } else {
                            BORDER_SUBTLE
                        },
                    ))
                    .rounding(egui::Rounding::same(3.0));
                    if left_ui
                        .add(stems_pill)
                        .on_hover_text("Toggle STEMS rack")
                        .clicked()
                    {
                        self.state.stems_drawer_open = !self.state.stems_drawer_open;
                    }
                }

                draw_hardware_menu_button(&mut left_ui, "open_menu", "OPEN", None, |ui| {
                    ui.set_min_width(280.0);
                    if supports_unified_session_picker() {
                        if ui.button("Open Session...").clicked() {
                            ui.close_menu();
                            self.open_session_dialog(ctx);
                        }
                    } else {
                        if ui.button("Open Audio File...").clicked() {
                            ui.close_menu();
                            self.open_session_dialog(ctx);
                        }
                        if ui.button("Open Folder / .tp7 Bundle...").clicked() {
                            ui.close_menu();
                            self.open_folder_dialog(ctx);
                        }
                    }
                    ui.separator();
                    ui.label(egui::RichText::new("RECENT").small().color(TEXT_MUTED));
                    let recent = self.state.global_config.ui.recent_sessions.clone();
                    if recent.is_empty() {
                        ui.label(
                            egui::RichText::new("(no recent sessions)")
                                .small()
                                .color(TEXT_MUTED),
                        );
                    } else {
                        for path in recent.into_iter().take(5) {
                            let label = truncate_label(&recent_display_label(&path), 24);
                            let meta = self.state.recent_meta.get(&path);
                            let right_meta = meta.map_or_else(
                                || "...".to_owned(),
                                format_recent_dropdown_meta,
                            );
                            let row_w = ui.available_width().max(260.0);
                            let (row_rect, resp) = ui.allocate_exact_size(
                                egui::vec2(row_w, 22.0),
                                egui::Sense::click(),
                            );
                            if ui.is_rect_visible(row_rect) {
                                let p = ui.painter();
                                if resp.hovered() {
                                    p.rect_filled(
                                        row_rect,
                                        egui::Rounding::same(2.5),
                                        with_alpha(accent, 34),
                                    );
                                }
                                p.text(
                                    egui::pos2(row_rect.left() + 6.0, row_rect.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    label,
                                    egui::FontId::new(11.0, egui::FontFamily::Proportional),
                                    if resp.hovered() {
                                        TEXT_PRIMARY
                                    } else {
                                        TEXT_ENGRAVED
                                    },
                                );
                                p.text(
                                    egui::pos2(row_rect.right() - 6.0, row_rect.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    right_meta,
                                    egui::FontId::new(9.5, egui::FontFamily::Monospace),
                                    if meta.is_some_and(|m| !m.exists) {
                                        AMBER_LED
                                    } else {
                                        TEXT_MUTED
                                    },
                                );
                            }
                            if resp
                                .on_hover_text(path.display().to_string())
                                .clicked()
                            {
                                ui.close_menu();
                                self.open_session_path(path, ctx);
                            }
                        }
                    }
                });

                if drawer_open {
                    left_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new("INPUTS")
                                .size(10.5)
                                .color(TEXT_MUTED),
                        );
                    });
                }

                // Crisp recessed vertical seam dividing left header from right header.
                let seam_x = left_rect.right();
                paint_recessed_groove_v(
                    ui.painter(),
                    seam_x - 0.5,
                    bar_rect.top() + 2.0,
                    bar_rect.bottom() - 2.0,
                );

                // Right header cell (`Rough/Cut` | `ANALOG FLAVOR` · 5 pills · `PRESETS` · `AUDIO`).
                let right_rect = egui::Rect::from_min_max(
                    egui::pos2(seam_x + 1.5, bar_rect.top()),
                    egui::pos2(bar_rect.right(), bar_rect.bottom() - 2.0),
                );
                let right_inner = egui::Rect::from_min_max(
                    right_rect.min + egui::vec2(14.0, 14.0),
                    right_rect.max - egui::vec2(12.0, 14.0),
                );
                let mut right_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(right_inner)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                let avail_right = right_ui.available_width();
                let compact_header = avail_right < 880.0;
                let short_brand = avail_right < 760.0;
                let show_flavor_caption = avail_right >= 1010.0;
                let base_spacing = if avail_right >= 980.0 {
                    7.0
                } else if !compact_header {
                    5.0
                } else {
                    3.0
                };
                right_ui.spacing_mut().item_spacing.x = base_spacing;

                // `Rough/Cut` branding (abbreviates to `R/C` only when ultra-tight).
                let (left_brand, right_brand) = if short_brand {
                    ("R", "C")
                } else {
                    ("Rough", "Cut")
                };
                let brand_font = egui::FontId::new(
                    if compact_header { 16.5 } else { 18.5 },
                    egui::FontFamily::Proportional,
                );
                let mut brand_job = egui::text::LayoutJob::default();
                brand_job.append(
                    left_brand,
                    0.0,
                    egui::TextFormat {
                        font_id: brand_font.clone(),
                        color: TEXT_PRIMARY,
                        ..Default::default()
                    },
                );
                brand_job.append(
                    "/",
                    0.0,
                    egui::TextFormat {
                        font_id: brand_font.clone(),
                        color: blend_color(accent, AMBER_LED, 0.25),
                        ..Default::default()
                    },
                );
                brand_job.append(
                    right_brand,
                    0.0,
                    egui::TextFormat {
                        font_id: brand_font,
                        color: TEXT_PRIMARY,
                        ..Default::default()
                    },
                );
                subtle_embossed_layout_job(&mut right_ui, brand_job);

                // Distinct separation + vertical anodized divider.
                let div_pad = if compact_header { 3.0 } else { 8.0 };
                right_ui.add_space(div_pad);
                let (div_rect, _) =
                    right_ui.allocate_exact_size(egui::vec2(2.0, 26.0), egui::Sense::hover());
                paint_recessed_groove_v(
                    right_ui.painter(),
                    div_rect.center().x,
                    div_rect.top(),
                    div_rect.bottom(),
                );
                right_ui.add_space(div_pad);

                if let Some(next_mode) = draw_mode_segmented_toggle(
                    &mut right_ui,
                    self.state.ui_mode,
                    flavor_text_accent(self.state.flavor_engine),
                    !is_player && compact_header,
                ) {
                    self.set_ui_mode(ctx, next_mode);
                }

                if is_player {
                    // Compact Setup Profile dropdown directly in the `PLAYER` top bar.
                    right_ui.add_space(6.0);
                    let active_setup_lbl = self
                        .state
                        .active_setup
                        .as_deref()
                        .unwrap_or("Default")
                        .to_owned();
                    let setups = self.state.available_setups.clone();
                    draw_hardware_menu_button(
                        &mut right_ui,
                        "player_setup_menu",
                        &truncate_label(&active_setup_lbl, 12),
                        None,
                        |ui| {
                            ui.set_min_width(180.0);
                            if ui
                                .selectable_label(self.state.active_setup.is_none(), "Default (Auto)")
                                .clicked()
                            {
                                ui.close_menu();
                                self.apply_setup_profile(None, telemetry, ctx);
                            }
                            for name in setups {
                                let sel = self.state.active_setup.as_deref() == Some(name.as_str());
                                if ui.selectable_label(sel, &name).clicked() {
                                    ui.close_menu();
                                    self.apply_setup_profile(Some(&name), telemetry, ctx);
                                }
                            }
                        },
                    );
                } else {
                    right_ui.add_space(div_pad);
                    if show_flavor_caption {
                        embossed_label(
                            &mut right_ui,
                            "ANALOG FLAVOR",
                            egui::FontId::new(10.5, egui::FontFamily::Proportional),
                            TEXT_MUTED,
                        );
                        right_ui.add_space(2.0);
                    }

                    // 5 recessed Flavor toggle pills laid out directly in `right_ui` on the shared centerline.
                    let pill_gap = if avail_right >= 880.0 {
                        5.0
                    } else if !compact_header {
                        4.0
                    } else {
                        3.0
                    };
                    right_ui.spacing_mut().item_spacing.x = pill_gap;
                    for engine in FlavorEngine::all() {
                        let is_selected = self.state.flavor_engine == engine;
                        let eng_accent = flavor_accent(engine);
                        let resp = draw_flavor_toggle_pill(
                            &mut right_ui,
                            engine.display_name(),
                            is_selected,
                            eng_accent,
                            compact_header,
                        );
                        if resp.clicked() {
                            self.select_flavor_engine(engine);
                        }
                    }
                    right_ui.spacing_mut().item_spacing.x = base_spacing;
                }

                // Far-right compact utility buttons (`AUDIO` then `PRESETS`)
                right_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = if avail_right >= 725.0 { 6.0 } else { 4.0 };

                    // `AUDIO` menu button with amber resampling / red error LED dot
                    let audio_dot = if telemetry.stream_error {
                        Some(CLIP_RED)
                    } else if telemetry.is_resampling {
                        Some(AMBER_LED)
                    } else {
                        None
                    };

                    let mut audio_menu_rendered = false;
                    draw_hardware_menu_button(ui, "audio_menu", "AUDIO", audio_dot, |ui| {
                        audio_menu_rendered = true;
                        if !self.audio_menu_was_open {
                            self.cached_devices = self.audio_engine.list_output_devices();
                        }
                            ui.set_min_width(240.0);
                            ui.label(
                                egui::RichText::new("OUTPUT DEVICE")
                                    .small()
                                    .color(TEXT_MUTED),
                            );
                            let is_default_sel = self.audio_engine.selected_device_id().is_none();
                            if ui
                                .selectable_label(is_default_sel, "System Default")
                                .clicked()
                            {
                                ui.close_menu();
                                self.select_output_device(None, ctx);
                            }
                            let devices = self.cached_devices.clone();
                            for dev in devices {
                                let is_sel = self.audio_engine.selected_device_id()
                                    == Some(dev.id.as_str());
                                let label = if dev.is_default {
                                    format!("{} (Default)", dev.name)
                                } else {
                                    dev.name.clone()
                                };
                                if ui.selectable_label(is_sel, label).clicked() {
                                    ui.close_menu();
                                    self.select_output_device(Some(dev.id), ctx);
                                }
                            }

                            ui.separator();
                            let (sr_text, sr_color) = format_sample_rate_status(telemetry);
                            ui.label(
                                egui::RichText::new(format!("RATE: {sr_text}"))
                                    .small()
                                    .color(sr_color),
                            );

                            ui.separator();
                            ui.label(
                                egui::RichText::new("SILENCE TRIM POLICY")
                                    .small()
                                    .color(TEXT_MUTED),
                            );
                            let trim_val = self.state.export_config.trim_silence;
                            for (choice, label) in [
                                (None, "Auto (lossy only)"),
                                (Some(true), "Force Trim"),
                                (Some(false), "Disable Trim"),
                            ] {
                                if ui.selectable_label(trim_val == choice, label).clicked() {
                                    self.state.export_config.trim_silence = choice;
                                    self.reset_done_export_state();
                                    ui.close_menu();
                                }
                            }

                            ui.separator();
                            ui.label(
                                egui::RichText::new("EXTRA FORMAT")
                                    .small()
                                    .color(TEXT_MUTED),
                            );
                            let mp3_light_on = self
                                .state
                                .export_config
                                .formats
                                .contains(&ExportFormat::Mp3Light);
                            if ui
                                .selectable_label(mp3_light_on, "MP3 Light (~128 kbps)")
                                .clicked()
                            {
                                let prev_ceiling = self.state.active_preview_ceiling_dbtp();
                                self.state.toggle_export_format(ExportFormat::Mp3Light);
                                let next_ceiling = self.state.active_preview_ceiling_dbtp();
                                self.audio_engine.shared().set_ceiling_dbtp(next_ceiling);
                                if (next_ceiling - prev_ceiling).abs() > 1e-4
                                    && self.state.session.is_some()
                                {
                                    self.schedule_processed_waveform();
                                }
                                self.reset_done_export_state();
                                ui.close_menu();
                            }
                        });

                    self.audio_menu_was_open = audio_menu_rendered;

                    // `PRESETS` menu button
                    draw_hardware_menu_button(ui, "presets_menu", "PRESETS", None, |ui| {
                        ui.set_min_width(210.0);
                        ui.label(
                            egui::RichText::new("SETUP PROFILE")
                                .small()
                                .color(TEXT_MUTED),
                        );
                        if ui
                            .selectable_label(self.state.active_setup.is_none(), "None")
                            .clicked()
                        {
                            ui.close_menu();
                            self.apply_setup_profile(None, telemetry, ctx);
                        }
                        let setups = self.state.available_setups.clone();
                        for name in setups {
                            let selected = self.state.active_setup.as_deref() == Some(&name);
                            if ui.selectable_label(selected, &name).clicked() {
                                ui.close_menu();
                                self.apply_setup_profile(Some(&name), telemetry, ctx);
                            }
                        }
                        if ui.button("+ Save Setup Profile...").clicked() {
                            ui.close_menu();
                            self.setup_save_open = true;
                            self.flavor_save_open = false;
                            self.setup_save_name =
                                self.state.active_setup.clone().unwrap_or_default();
                            self.focus_save_input = true;
                        }

                        ui.separator();
                        ui.label(
                            egui::RichText::new("FLAVOR PRESET")
                                .small()
                                .color(TEXT_MUTED),
                        );
                        if ui
                            .selectable_label(self.state.active_flavor_preset.is_none(), "None")
                            .clicked()
                        {
                            self.state.active_flavor_preset = None;
                            ui.close_menu();
                        }
                        let presets = self.state.available_flavors.clone();
                        for name in presets {
                            let selected =
                                self.state.active_flavor_preset.as_deref() == Some(&name);
                            if ui.selectable_label(selected, &name).clicked() {
                                ui.close_menu();
                                self.apply_flavor_preset(&name);
                            }
                        }
                        if ui.button("+ Save Flavor Preset...").clicked() {
                            ui.close_menu();
                            self.flavor_save_open = true;
                            self.setup_save_open = false;
                            self.flavor_save_name =
                                self.state.active_flavor_preset.clone().unwrap_or_default();
                            self.focus_save_input = true;
                        }

                        ui.separator();
                        let sidecar_btn = egui::Button::new("Save Session Sidecar (⌘S)");
                        if ui
                            .add_enabled(self.state.session.is_some(), sidecar_btn)
                            .clicked()
                        {
                            ui.close_menu();
                            self.save_sidecar();
                        }
                    });
                });
            });

        self.draw_profile_save_modals(ctx);
    }

    fn draw_profile_save_modals(&mut self, ctx: &egui::Context) {
        if let Some(name) = draw_name_save_modal(
            ctx,
            &mut self.setup_save_open,
            &mut self.setup_save_name,
            &mut self.focus_save_input,
            "Save Setup Profile",
            "Profile name (saved to setups/<name>.toml):",
            "e.g. rehearsal-room",
        ) {
            match self.state.save_setup_profile(&name) {
                Ok(_) => {
                    self.state.status_toast = Some((format!("Saved setup profile '{name}'"), false));
                    self.setup_save_open = false;
                }
                Err(err) => {
                    self.state.status_toast = Some((format!("Save setup failed: {err}"), true));
                }
            }
        }

        if self.flavor_save_open {
            let flavor_prompt = format!(
                "Preset name for {} (flavors/<name>.toml):",
                self.state.flavor_engine.display_name()
            );
            if let Some(name) = draw_name_save_modal(
                ctx,
                &mut self.flavor_save_open,
                &mut self.flavor_save_name,
                &mut self.focus_save_input,
                "Save Flavor Preset",
                &flavor_prompt,
                "e.g. warm-tape",
            ) {
                match self.state.save_flavor_preset(&name) {
                    Ok(_) => {
                        self.state.status_toast =
                            Some((format!("Saved flavor preset '{name}'"), false));
                        self.flavor_save_open = false;
                    }
                    Err(err) => {
                        self.state.status_toast =
                            Some((format!("Save preset failed: {err}"), true));
                    }
                }
            }
        }
    }

    fn draw_auto_trim_bar(
        &mut self,
        ui: &mut egui::Ui,
        accent: egui::Color32,
        is_playing: bool,
    ) -> bool {
        let mut pending_auto_trim_mode = None;
        let current_mode = self.state.auto_trim_mode;
        egui::Frame::none()
            .fill(BG_RECESS)
            .inner_margin(egui::Margin::symmetric(10.0, 9.0))
            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
            .show(ui, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 22.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        embossed_label(
                            ui,
                            "AUTO-TRIM",
                            egui::FontId::new(9.5, egui::FontFamily::Proportional),
                            TEXT_ENGRAVED,
                        );
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for mode in roughcut_core::config::AutoTrimMode::all()
                                    .into_iter()
                                    .rev()
                                {
                                    let active = current_mode == mode;
                                    let pill_w = match mode {
                                        roughcut_core::config::AutoTrimMode::Linked => 48.0,
                                        roughcut_core::config::AutoTrimMode::Independent => 44.0,
                                        roughcut_core::config::AutoTrimMode::Off => 41.0,
                                    };
                                    let tip = match mode {
                                        roughcut_core::config::AutoTrimMode::Linked => {
                                            "Session-linked: shared offset anchored to loudest stem (preserves mix balance)"
                                        }
                                        roughcut_core::config::AutoTrimMode::Independent => {
                                            "Independent: normalize each stem to target RMS"
                                        }
                                        roughcut_core::config::AutoTrimMode::Off => {
                                            "Off: disable automatic Pass 1 trim (0.0 dB)"
                                        }
                                    };
                                    if draw_format_micro_pill(ui, mode.label(), active, accent, pill_w)
                                        .on_hover_text(tip)
                                        .clicked()
                                    {
                                        pending_auto_trim_mode = Some(mode);
                                    }
                                }
                            },
                        );
                    },
                );
            });
        if let Some(mode) = pending_auto_trim_mode {
            if let Some(states) = self.state.set_auto_trim_mode(mode) {
                let ramp_ms = if is_playing { 60.0 } else { 0.0 };
                self.audio_engine.update_auto_trim_states(&states, ramp_ms);
                return true;
            }
        }
        false
    }

    fn draw_stems_drawer(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
        if !self.state.stems_drawer_open || self.state.session.is_none() {
            return;
        }

        let accent = flavor_accent(self.state.flavor_engine);
        let any_solo = self.state.any_solo_active();
        let mut mix_changed = false;
        let mut solo_changed = false;

        let panel_resp = egui::SidePanel::left("stems_drawer")
            .resizable(true)
            .default_width(STEMS_DEFAULT_WIDTH)
            .min_width(STEMS_MIN_WIDTH)
            .max_width(STEMS_MAX_WIDTH)
            .frame(
                egui::Frame::none()
                    .fill(BG_CHASSIS)
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                let panel_rect = ui.max_rect();
                ui.spacing_mut().item_spacing.y = 0.0;

                if self.draw_auto_trim_bar(ui, accent, telemetry.is_playing) {
                    mix_changed = true;
                }

                let avail_h = ui.available_height();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let Some(sess) = &mut self.state.session else {
                            return;
                        };
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let hide_silent = !self.state.include_silent_tracks
                            && sess.tracks.iter().any(|t| !t.is_silent);
                        let track_count = sess
                            .tracks
                            .iter()
                            .filter(|t| !hide_silent || !t.is_silent)
                            .count()
                            .max(1);
                        let strip_h = (avail_h / track_count as f32).clamp(106.0, 156.0);

                        for (idx, track) in sess.tracks.iter_mut().enumerate() {
                            if hide_silent && track.is_silent {
                                continue;
                            }
                            let peak_l = telemetry.stem_peaks_l.get(idx).copied().unwrap_or(0.0);
                            let peak_r = telemetry.stem_peaks_r.get(idx).copied().unwrap_or(0.0);
                            let (hold_l, hold_r) =
                                self.stem_peak_holds.get(idx).copied().unwrap_or((0.0, 0.0));
                            let muted_in_mix = track.mute || (any_solo && !track.solo);

                            let strip_w = ui.available_width().max(264.0);
                            let (strip_rect, strip_hover_resp) = ui.allocate_exact_size(
                                egui::vec2(strip_w, strip_h),
                                egui::Sense::hover(),
                            );

                            // Dark brushed anodized strip faceplate + recessed groove + 6 px edge bar.
                            if ui.is_rect_visible(strip_rect) {
                                let strip_base = if track.solo {
                                    blend_color(BG_PANEL, AMBER_LED, 0.05)
                                } else {
                                    BG_PANEL
                                };
                                let painter = ui.painter();
                                paint_dark_anodized_panel(
                                    painter,
                                    strip_rect,
                                    strip_base,
                                    0.04,
                                    0.24,
                                );

                                let edge_col = if track.solo {
                                    AMBER_LED
                                } else if muted_in_mix || track.is_silent {
                                    egui::Color32::from_rgb(0x36, 0x3A, 0x42)
                                } else {
                                    STEM_EDGE_ACTIVE
                                };
                                let edge_rect = egui::Rect::from_min_max(
                                    strip_rect.min,
                                    egui::pos2(strip_rect.left() + 6.0, strip_rect.bottom() - 2.0),
                                );
                                painter.rect_filled(edge_rect, egui::Rounding::ZERO, edge_col);
                                painter.line_segment(
                                    [
                                        egui::pos2(strip_rect.left() + 6.0, strip_rect.top()),
                                        egui::pos2(
                                            strip_rect.left() + 6.0,
                                            strip_rect.bottom() - 2.0,
                                        ),
                                    ],
                                    egui::Stroke::new(1.0_f32, BORDER_DARK),
                                );

                                // Recessed horizontal groove between strips.
                                paint_recessed_groove_h(
                                    painter,
                                    strip_rect.left(),
                                    strip_rect.right(),
                                    strip_rect.bottom() - 1.5,
                                );
                            }

                            // 3-column strip content layout centered inside `strip_rect` with 14 px clearance
                            // to the right of the 6 px colored edge bar.
                            let content_rect = egui::Rect::from_min_max(
                                egui::pos2(strip_rect.left() + 20.0, strip_rect.top() + 6.0),
                                egui::pos2(strip_rect.right() - 8.0, strip_rect.bottom() - 6.0),
                            );
                            let mut strip_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(content_rect)
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            strip_ui.spacing_mut().item_spacing.x = 0.0;

                            let strip_layout = TrackStripLayout::compute(content_rect.size());

                            // Left column: recessed `TRK {:02}` (16 pt) + deduplicated name aligned on
                            // the exact vertical centerline of `[ M ]` `[ S ]`, over stereo VU meter
                            // and flush recessed `Ø | HPF | TAME` switch bank.
                            strip_ui.allocate_ui_with_layout(
                                egui::vec2(strip_layout.left_col_w, content_rect.height()),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    ui.add_space(strip_layout.shared_top_pad);

                                    let (header_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(strip_layout.left_col_w, strip_layout.top_row_h),
                                        egui::Sense::hover(),
                                    );
                                    if ui.is_rect_visible(header_rect) {
                                        let trk_code = format!("TRK {:02}", track.track_index);
                                        let trk_rect = paint_embossed_text(
                                            ui.painter(),
                                            egui::pos2(header_rect.left(), header_rect.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            &trk_code,
                                            egui::FontId::new(16.0, egui::FontFamily::Proportional),
                                            if muted_in_mix || track.is_silent {
                                                TEXT_MUTED
                                            } else {
                                                TEXT_PRIMARY
                                            },
                                        );
                                        let trimmed_name = track.name.trim();
                                        let display_name = trimmed_name
                                            .strip_prefix(&trk_code)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or(trimmed_name);
                                        let show_name = !display_name.is_empty()
                                            && !display_name.eq_ignore_ascii_case(&trk_code);
                                        if show_name {
                                            let name_left = trk_rect.right() + 6.0;
                                            let name_right = header_rect.right();
                                            let name_w = name_right - name_left;
                                            if name_w >= 24.0 {
                                                let name_font = egui::FontId::new(
                                                    10.5,
                                                    egui::FontFamily::Proportional,
                                                );
                                                let name_col = if muted_in_mix || track.is_silent {
                                                    TEXT_MUTED
                                                } else {
                                                    TEXT_ENGRAVED
                                                };
                                                let mut job = egui::text::LayoutJob::single_section(
                                                    display_name.to_owned(),
                                                    egui::TextFormat::simple(name_font, name_col),
                                                );
                                                job.wrap =
                                                    egui::text::TextWrapping::truncate_at_width(
                                                        name_w,
                                                    );
                                                let galley = ui.painter().layout_job(job);
                                                let is_elided = galley.elided;
                                                let name_pos = egui::pos2(
                                                    name_left,
                                                    header_rect.center().y
                                                        - galley.size().y * 0.5,
                                                );
                                                let name_rect = egui::Rect::from_min_max(
                                                    egui::pos2(name_left, header_rect.top()),
                                                    egui::pos2(name_right, header_rect.bottom()),
                                                );
                                                let name_clip =
                                                    ui.painter().clip_rect().intersect(name_rect);
                                                if name_clip.is_positive() {
                                                    ui.painter()
                                                        .with_clip_rect(name_clip)
                                                        .galley(name_pos, galley, name_col);
                                                    if is_elided {
                                                        ui.interact(
                                                            name_rect,
                                                            ui.id().with(("stem_hdr_tip", idx)),
                                                            egui::Sense::hover(),
                                                        )
                                                        .on_hover_text(trimmed_name);
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    ui.add_space(TrackStripLayout::LEFT_METER_TOP_GAP);
                                    draw_stem_horizontal_stereo_meter(
                                        ui,
                                        peak_l,
                                        peak_r,
                                        hold_l,
                                        hold_r,
                                        track.is_stereo,
                                        muted_in_mix || track.is_silent,
                                    );

                                    ui.add_space(TrackStripLayout::LEFT_PILL_TOP_GAP);
                                    let cond_clicks = draw_stem_conditioner_bank(
                                        ui,
                                        StemConditionerBank {
                                            track_index: track.track_index,
                                            polarity_invert: track.polarity_invert,
                                            rumble_cut: track.rumble_cut,
                                            tame: track.tame,
                                            disabled: track.is_silent,
                                            accent,
                                            width: strip_layout.left_col_w,
                                            height: TrackStripLayout::LEFT_PILL_H,
                                        },
                                    );
                                    if cond_clicks.polarity && !track.is_silent {
                                        track.polarity_invert = !track.polarity_invert;
                                        mix_changed = true;
                                    }
                                    if cond_clicks.hpf && !track.is_silent {
                                        track.rumble_cut = !track.rumble_cut;
                                        mix_changed = true;
                                    }
                                    if cond_clicks.tame && !track.is_silent {
                                        track.tame = !track.tame;
                                        track.user_touched = true;
                                        mix_changed = true;
                                    }

                                    ui.add_space(TrackStripLayout::LEFT_INFO_TOP_GAP);
                                    let (info_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(
                                            strip_layout.left_col_w,
                                            TrackStripLayout::LEFT_INFO_H,
                                        ),
                                        egui::Sense::hover(),
                                    );
                                    if ui.is_rect_visible(info_rect) {
                                        let info_text = format_track_quick_info(
                                            track,
                                            strip_layout.left_col_w,
                                        );
                                        let info_font = egui::FontId::new(
                                            9.5,
                                            egui::FontFamily::Monospace,
                                        );
                                        let info_color = if muted_in_mix || track.is_silent {
                                            with_alpha(TEXT_MUTED, 150)
                                        } else {
                                            TEXT_MUTED
                                        };
                                        let mut job = egui::text::LayoutJob::single_section(
                                            info_text,
                                            egui::TextFormat::simple(info_font, info_color),
                                        );
                                        job.wrap = egui::text::TextWrapping::truncate_at_width(
                                            info_rect.width(),
                                        );
                                        let main_galley = ui.painter().layout_job(job);
                                        let text_y = info_rect.center().y
                                            - main_galley.size().y * 0.5;
                                        let base_pos = egui::pos2(info_rect.left(), text_y);
                                        let clip = ui.painter().clip_rect().intersect(info_rect);
                                        if clip.is_positive() {
                                            paint_embossed_galley(
                                                &ui.painter().with_clip_rect(clip),
                                                base_pos,
                                                main_galley,
                                                1.0,
                                                0.5,
                                                170,
                                                20,
                                            );
                                        }
                                    }
                                },
                            );

                            strip_ui.add_space(strip_layout.gap_left);

                            // Middle column (52 px): tactile `[ M ]` `[ S ]` over centered 36 px `PAN` knob,
                            // visually centered between the VU meter and the `TRIM` knob dial.
                            strip_ui.allocate_ui_with_layout(
                                egui::vec2(strip_layout.mid_col_w, content_rect.height()),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    ui.add_space(strip_layout.shared_top_pad);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let m_resp = draw_stem_ms_button(
                                            ui,
                                            "M",
                                            track.mute,
                                            true,
                                            egui::vec2(24.0, strip_layout.top_row_h),
                                        )
                                        .on_hover_text("Mute stem");
                                        if m_resp.clicked() {
                                            track.mute = !track.mute;
                                            mix_changed = true;
                                        }
                                        ui.painter().line_segment(
                                            [
                                                egui::pos2(m_resp.rect.left() + 2.0, m_resp.rect.top() + 1.0),
                                                egui::pos2(m_resp.rect.right() - 2.0, m_resp.rect.top() + 1.0),
                                            ],
                                            egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(20)),
                                        );

                                        let s_resp = draw_stem_ms_button(
                                            ui,
                                            "S",
                                            track.solo,
                                            false,
                                            egui::vec2(24.0, strip_layout.top_row_h),
                                        )
                                        .on_hover_text("Solo stem");
                                        if s_resp.clicked() {
                                            track.solo = !track.solo;
                                            solo_changed = true;
                                        }
                                        ui.painter().line_segment(
                                            [
                                                egui::pos2(s_resp.rect.left() + 2.0, s_resp.rect.top() + 1.0),
                                                egui::pos2(s_resp.rect.right() - 2.0, s_resp.rect.top() + 1.0),
                                            ],
                                            egui::Stroke::new(
                                                0.8_f32,
                                                egui::Color32::from_white_alpha(if track.solo { 45 } else { 20 }),
                                            ),
                                        );
                                    });

                                    ui.add_space(TrackStripLayout::MID_KNOB_TOP_GAP);
                                    if RotaryKnob::pan(&mut track.pan, accent).show(ui).changed() {
                                        mix_changed = true;
                                    }
                                },
                            );

                            strip_ui.add_space(strip_layout.gap_right);

                            // Right column (66 px): centered 38 px `TRIM` knob with glowing arc & dB readout.
                            strip_ui.allocate_ui_with_layout(
                                egui::vec2(strip_layout.right_col_w, content_rect.height()),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| {
                                    let trim_h = 70.0;
                                    let top_pad = ((content_rect.height() - trim_h) * 0.5).max(4.0);
                                    ui.add_space(top_pad);
                                    if RotaryKnob::trim(&mut track.trim_db, AMBER_LED)
                                        .show(ui)
                                        .changed()
                                    {
                                        track.user_touched = true;
                                        mix_changed = true;
                                    }
                                },
                            );

                            let rms_str = if track.gated_rms_dbfs.is_finite() {
                                format!("{:.1} dBFS", track.gated_rms_dbfs)
                            } else {
                                "-inf dBFS".to_owned()
                            };
                            let chan_str = if track.is_stereo { "Stereo" } else { "Mono" };
                            let silent_str = if track.is_silent { " (Silent)" } else { "" };
                            let tip = format!(
                                "TRK {:02}: {} ({}{})\nGated RMS: {}\nCrest Factor: {:.1} dB\nAuto-Trim: {:+.1} dB{}",
                                track.track_index,
                                track.name,
                                chan_str,
                                silent_str,
                                rms_str,
                                track.crest_factor_db,
                                track.auto_trim_db,
                                if track.auto_tame_recommended {
                                    "\nAuto-Tame recommended"
                                } else {
                                    ""
                                }
                            );
                            strip_hover_resp.on_hover_text(tip);
                        }
                    });

                // Crisp 2-layer recessed vertical rack groove aligned with top header divider.
                let painter = ui.painter();
                painter.line_segment(
                    [
                        egui::pos2(panel_rect.right() - 2.2, panel_rect.top()),
                        egui::pos2(panel_rect.right() - 2.2, panel_rect.bottom()),
                    ],
                    egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 110)),
                );
                painter.line_segment(
                    [
                        egui::pos2(panel_rect.right() - 0.75, panel_rect.top()),
                        egui::pos2(panel_rect.right() - 0.75, panel_rect.bottom()),
                    ],
                    egui::Stroke::new(1.5_f32, BORDER_DARK),
                );
            });

        let actual_w = panel_resp.response.rect.width();
        if actual_w.is_finite() && actual_w >= STEMS_MIN_WIDTH {
            self.stems_panel_width = actual_w;
        }

        if mix_changed || solo_changed {
            let live_tracks = self.state.live_track_params();
            self.audio_engine.shared().set_tracks(&live_tracks);
            self.schedule_processed_waveform();
            if mix_changed {
                self.workers.schedule_calibration(CALIBRATION_DEBOUNCE_MS);
                self.reset_done_export_state();
            }
        }
    }

    fn draw_central_panel(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
        let accent = flavor_accent(self.state.flavor_engine);
        let drawer_open = self.state.stems_drawer_open && self.state.session.is_some();

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG_CHASSIS)
                    .inner_margin(egui::Margin::same(10.0)),
            )
            .show(ctx, |ui| {
                // Subtle anodized bevel edge along the top and left rack seams.
                let outer = ui.max_rect().expand(10.0);
                let painter = ui.painter();
                painter.line_segment(
                    [
                        egui::pos2(outer.left(), outer.top() + 0.5),
                        egui::pos2(outer.right(), outer.top() + 0.5),
                    ],
                    egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 65)),
                );
                if drawer_open {
                    painter.line_segment(
                        [
                            egui::pos2(outer.left() + 0.5, outer.top()),
                            egui::pos2(outer.left() + 0.5, outer.bottom()),
                        ],
                        egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 70)),
                    );
                }

                self.draw_banners(ctx, ui);

                if self.state.session.is_none() {
                    self.draw_empty_state(ctx, ui, accent);
                } else if self.state.ui_mode == roughcut_core::config::UiMode::Player {
                    self.draw_player_stacked_body(ui, telemetry, accent);
                } else {
                    self.draw_loaded_session_center(ui, telemetry, accent);
                }
            });

        if self.state.loading_path.is_some() {
            self.draw_loading_overlay(ctx, accent);
        } else if self.shortcuts_overlay_open {
            self.draw_shortcuts_overlay(ctx, accent);
        } else if self.info_overlay_open && self.state.session.is_some() {
            self.draw_info_overlay(ctx, accent);
        }
    }

    /// Stacked vertical `PLAYER` workspace: compact raw waveform + transport + Master Monitor Gain
    /// on top, full-width `STEMS` mixer filling the primary body below (`640×480` min viewport).
    fn draw_player_stacked_body(
        &mut self,
        ui: &mut egui::Ui,
        telemetry: &TelemetrySnapshot,
        accent: egui::Color32,
    ) {
        let avail_h = ui.available_height();
        let wave_h = (avail_h * 0.28).clamp(88.0, 170.0);
        let transport_h = 46.0;
        let mut seek_target: Option<usize> = None;
        let mut toggle_play = false;
        let mut toggle_loop = false;

        let mut loop_update: Option<Option<(usize, usize)>> = None;

        // Upper region: raw-only waveform scope with sequential buffer watermark overlay.
        egui::Frame::none()
            .fill(BG_RECESS)
            .stroke(egui::Stroke::new(1.0_f32, BORDER_DARK))
            .rounding(egui::Rounding::same(3.0))
            .show(ui, |ui| {
                ui.set_min_height(wave_h);
                ui.set_max_height(wave_h);
                if let Some(sess) = &self.state.session {
                    let props = WaveformViewProps {
                        raw: &sess.raw_waveform,
                        processed: None,
                        processed_updating: false,
                        processed_calibrating: false,
                        processed_sweep_fraction: None,
                        loading_fraction: if sess.analysis.is_none()
                            && sess.total_frames() > 0
                            && sess.decoded_watermark_frames < sess.total_frames()
                        {
                            Some(
                                sess.decoded_watermark_frames as f32
                                    / sess.total_frames() as f32,
                            )
                        } else {
                            None
                        },
                        playhead_frame: telemetry.playhead_frame,
                        loop_range: if sess.loop_enabled {
                            sess.loop_range
                        } else {
                            None
                        },
                        peak_timestamps_sec: sess
                            .analysis
                            .as_ref()
                            .map_or(&[][..], |a| a.top_energy_timestamps_sec.as_slice()),
                        cue_markers: sess
                            .session
                            .as_ref()
                            .map_or(sess.probe.metadata.cue_markers.as_slice(), |s| {
                                s.metadata.cue_markers.as_slice()
                            }),
                        accent,
                        bypassed: false,
                        show_raw_outline: false,
                    };
                    for act in draw_waveform_overview(ui, props) {
                        match act {
                            WaveformAction::Seek(f) => seek_target = Some(f),
                            WaveformAction::SetLoop(r) => loop_update = Some(r),
                        }
                    }
                    // Draw buffer watermark overlay for sequential formats until RAM promotion.
                    if !sess.supports_direct_seek && !sess.is_ram_promoted {
                        let total = sess.total_frames().max(1);
                        let frac = (sess.decoded_watermark_frames as f32 / total as f32)
                            .clamp(0.0, 1.0);
                        let rect = ui.max_rect();
                        let wm_x = rect.left() + rect.width() * frac;
                        if wm_x < rect.right() {
                            let mask = egui::Rect::from_min_max(
                                egui::pos2(wm_x, rect.top()),
                                rect.max,
                            );
                            let clip = ui.painter().clip_rect().intersect(mask);
                            ui.painter()
                                .with_clip_rect(clip)
                                .rect_filled(mask, egui::Rounding::ZERO, with_alpha(BG_CHASSIS, 120));
                            ui.painter().line_segment(
                                [egui::pos2(wm_x, rect.top()), egui::pos2(wm_x, rect.bottom())],
                                egui::Stroke::new(1.0_f32, with_alpha(AMBER_LED, 180)),
                            );
                        }
                    }
                }
            });

        // Transport bar: Play/Pause, Loop, timecode, Monitor Gain knob.
        ui.add_space(4.0);
        let (bar_rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), transport_h),
            egui::Sense::hover(),
        );
        ui.painter().rect(
            bar_rect,
            egui::Rounding::same(3.0),
            BG_PANEL,
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        let mut bar_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bar_rect.shrink2(egui::vec2(8.0, 4.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        bar_ui.spacing_mut().item_spacing.x = 8.0;

        let text_accent = flavor_text_accent(self.state.flavor_engine);
        let play_glyph = if telemetry.is_playing { "⏸" } else { "▶" };
        let play_btn = egui::Button::new(
            egui::RichText::new(play_glyph)
                .size(12.0)
                .strong()
                .color(if telemetry.is_playing {
                    text_accent
                } else {
                    TEXT_PRIMARY
                }),
        )
        .min_size(egui::vec2(34.0, 26.0))
        .fill(if telemetry.is_playing {
            with_alpha(accent, 45)
        } else {
            BG_RECESS
        })
        .stroke(egui::Stroke::new(
            1.0_f32,
            if telemetry.is_playing {
                with_alpha(accent, 175)
            } else {
                BORDER_SUBTLE
            },
        ))
        .rounding(egui::Rounding::same(3.0));
        if bar_ui
            .add(play_btn)
            .on_hover_text("Play / Pause (Space)")
            .clicked()
        {
            toggle_play = true;
        }

        let loop_on = self
            .state
            .session
            .as_ref()
            .is_some_and(|s| s.loop_enabled);
        let loop_btn = egui::Button::new(
            egui::RichText::new("⟳")
                .size(12.0)
                .strong()
                .color(if loop_on { AMBER_LED } else { TEXT_MUTED }),
        )
        .min_size(egui::vec2(32.0, 26.0))
        .fill(if loop_on {
            with_alpha(AMBER_LED, 34)
        } else {
            BG_RECESS
        })
        .stroke(egui::Stroke::new(
            1.0_f32,
            if loop_on {
                with_alpha(AMBER_LED, 165)
            } else {
                BORDER_SUBTLE
            },
        ))
        .rounding(egui::Rounding::same(3.0));
        if bar_ui
            .add(loop_btn)
            .on_hover_text("Toggle loop (L) • Shift+drag waveform to select range")
            .clicked()
        {
            toggle_loop = true;
        }

        if let Some(sess) = &self.state.session {
            let sr = sess.sample_rate();
            let total = sess.total_frames();
            let tc = format!(
                "{} / {}",
                format_timecode(telemetry.playhead_frame.min(total), sr),
                format_timecode(total, sr),
            );
            bar_ui.label(
                egui::RichText::new(tc)
                    .family(egui::FontFamily::Monospace)
                    .size(11.0)
                    .color(TEXT_ENGRAVED),
            );
            if !sess.is_analysis_ready() {
                bar_ui.label(
                    egui::RichText::new("Analyzing…")
                        .size(10.0)
                        .color(with_alpha(AMBER_LED, 200)),
                );
            }
        }

        let mut toggle_shortcuts = false;
        bar_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if self.draw_shortcuts_pill(ui, accent, text_accent) {
                toggle_shortcuts = true;
            }

            ui.allocate_ui_with_layout(
                egui::vec2(48.0, 16.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    ui.label(
                        egui::RichText::new(format_trim_readout(self.state.monitor_gain_db))
                            .family(egui::FontFamily::Monospace)
                            .size(10.0)
                            .color(TEXT_PRIMARY),
                    );
                },
            );
            let mon_resp = draw_hardware_fader(
                ui,
                &mut self.state.monitor_gain_db,
                HardwareFader {
                    range: -48.0..=12.0,
                    default_value: 0.0,
                    bipolar: false,
                    accent,
                    width: 84.0,
                },
            )
            .on_hover_text("Monitor level (double-click to reset to 0.0 dB)");
            if mon_resp.changed() {
                self.audio_engine
                    .shared()
                    .set_monitor_gain_db(self.state.monitor_gain_db);
            }
            ui.label(
                egui::RichText::new("MONITOR")
                    .size(10.0)
                    .strong()
                    .color(TEXT_MUTED),
            );
            if let Some(target_mono) = draw_monitor_mode_bank(
                ui,
                "player_mon_mode",
                self.state.monitor_mono,
                accent,
                64.0,
                18.0,
            ) {
                self.state.monitor_mono = target_mono;
                self.audio_engine.shared().set_monitor_mono(target_mono);
            }
        });
        if toggle_shortcuts {
            self.toggle_shortcuts_overlay();
        }

        if toggle_play {
            self.audio_engine.set_playing(!telemetry.is_playing);
        }
        if toggle_loop {
            self.toggle_loop(telemetry.playhead_frame);
        }
        if let Some(range_opt) = loop_update {
            if let Some(sess) = &mut self.state.session {
                sess.loop_range = range_opt;
                sess.loop_enabled = range_opt.is_some();
            }
            self.audio_engine.set_loop(range_opt);
        }
        if let Some(f) = seek_target {
            self.seek_clamped(f);
        }

        // Lower region (primary body): full-width `STEMS` mixer with deterministic column rects.
        ui.add_space(6.0);
        let any_solo = self.state.any_solo_active();
        let mut mix_changed = false;
        let mut solo_changed = false;
        let player_accent = flavor_accent(self.state.flavor_engine);
        if self.draw_auto_trim_bar(ui, player_accent, telemetry.is_playing) {
            mix_changed = true;
        }
        let row_h = 34.0;
        let header_h = 18.0;

        // Shared fractional column anchors so PLAYER header and rows can never drift.
        const PLAYER_COL_NAME_MAX: f32 = 0.25;
        const PLAYER_COL_METER: f32 = 0.28;
        const PLAYER_COL_METER_END: f32 = 0.42;
        const PLAYER_COL_BTNS: f32 = 0.44;
        const PLAYER_COL_BTNS_END: f32 = 0.67;
        const PLAYER_COL_PAN: f32 = 0.68;
        const PLAYER_COL_TRIM: f32 = 0.82;

        // Column header band
        let (hdr_rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), header_h),
            egui::Sense::hover(),
        );
        let col_x = |frac: f32| hdr_rect.left() + hdr_rect.width() * frac;
        let painter = ui.painter();
        let hdr_font = egui::FontId::new(9.5, egui::FontFamily::Monospace);
        painter.text(
            egui::pos2(hdr_rect.left() + 8.0, hdr_rect.center().y),
            egui::Align2::LEFT_CENTER,
            "TRK / NAME",
            hdr_font.clone(),
            TEXT_MUTED,
        );
        painter.text(
            egui::pos2(col_x(PLAYER_COL_METER), hdr_rect.center().y),
            egui::Align2::LEFT_CENTER,
            "METER",
            hdr_font.clone(),
            TEXT_MUTED,
        );
        painter.text(
            egui::pos2(col_x(PLAYER_COL_BTNS), hdr_rect.center().y),
            egui::Align2::LEFT_CENTER,
            "M / S / Ø / HPF / T",
            hdr_font.clone(),
            TEXT_MUTED,
        );
        painter.text(
            egui::pos2(col_x(PLAYER_COL_PAN), hdr_rect.center().y),
            egui::Align2::LEFT_CENTER,
            "PAN",
            hdr_font.clone(),
            TEXT_MUTED,
        );
        painter.text(
            egui::pos2(col_x(PLAYER_COL_TRIM), hdr_rect.center().y),
            egui::Align2::LEFT_CENTER,
            "TRIM",
            hdr_font,
            TEXT_MUTED,
        );

        egui::ScrollArea::vertical()
            .id_salt("player_stems_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let Some(sess) = &mut self.state.session else {
                    return;
                };
                ui.spacing_mut().item_spacing.y = 2.0;
                let hide_silent = !self.state.include_silent_tracks
                    && sess.tracks.iter().any(|t| !t.is_silent);
                for (idx, track) in sess.tracks.iter_mut().enumerate() {
                    if hide_silent && track.is_silent {
                        continue;
                    }
                    let row_w = ui.available_width();
                    let (row_rect, _) = ui.allocate_exact_size(
                        egui::vec2(row_w, row_h),
                        egui::Sense::hover(),
                    );
                    if !ui.is_rect_visible(row_rect) {
                        continue;
                    }
                    let rx = |frac: f32| row_rect.left() + row_rect.width() * frac;
                    let base = if track.solo {
                        blend_color(BG_PANEL, AMBER_LED, 0.06)
                    } else {
                        BG_PANEL
                    };
                    let clip = ui.painter().clip_rect().intersect(row_rect);
                    let row_painter = ui.painter().with_clip_rect(clip);
                    row_painter.rect(
                        row_rect,
                        egui::Rounding::same(2.0),
                        base,
                        egui::Stroke::new(1.0_f32, BORDER_DARK),
                    );

                    // Col 1: Track index + truncated name with elide tooltip
                    let name_max_w = (row_rect.width() * PLAYER_COL_NAME_MAX).max(52.0);
                    let label = format!("{:02} {}", track.track_index, track.name);
                    let mut job = egui::text::LayoutJob::single_section(
                        label,
                        egui::TextFormat::simple(
                            egui::FontId::new(11.0, egui::FontFamily::Proportional),
                            if track.mute || (any_solo && !track.solo) {
                                TEXT_MUTED
                            } else {
                                TEXT_PRIMARY
                            },
                        ),
                    );
                    job.wrap = egui::text::TextWrapping::truncate_at_width(name_max_w);
                    let galley = row_painter.layout_job(job);
                    let name_elided = galley.elided;
                    let name_pos = egui::pos2(
                        row_rect.left() + 8.0,
                        row_rect.center().y - galley.size().y * 0.5,
                    );
                    row_painter.galley(name_pos, galley, TEXT_PRIMARY);
                    if name_elided {
                        let name_rect = egui::Rect::from_min_size(
                            egui::pos2(row_rect.left() + 8.0, row_rect.top()),
                            egui::vec2(name_max_w, row_rect.height()),
                        );
                        ui.interact(
                            name_rect,
                            ui.id().with(("player_trk_name", track.track_index)),
                            egui::Sense::hover(),
                        )
                        .on_hover_text(&track.name);
                    }

                    // Col 2: Recessed hardware level trough with green->amber gradient + peak-hold tick
                    let meter_rect = egui::Rect::from_min_max(
                        egui::pos2(rx(PLAYER_COL_METER), row_rect.center().y - 6.0),
                        egui::pos2(
                            (rx(PLAYER_COL_METER_END)).max(rx(PLAYER_COL_METER) + 20.0),
                            row_rect.center().y + 6.0,
                        ),
                    );
                    let peak_l = telemetry.stem_peaks_l.get(idx).copied().unwrap_or(0.0);
                    let peak_r = telemetry.stem_peaks_r.get(idx).copied().unwrap_or(0.0);
                    let (hold_l, hold_r) = self
                        .stem_peak_holds
                        .get(idx)
                        .copied()
                        .unwrap_or((0.0, 0.0));
                    let muted_in_mix = track.mute || (any_solo && !track.solo) || track.is_silent;
                    draw_horizontal_meter_trough(
                        &row_painter,
                        meter_rect,
                        peak_l.max(peak_r),
                        hold_l.max(hold_r),
                        muted_in_mix,
                    );

                    // Col 3: Tactile hardware M / S / Ø / HPF / TAME buttons
                    let btn_rect = egui::Rect::from_min_max(
                        egui::pos2(rx(PLAYER_COL_BTNS), row_rect.top() + 5.0),
                        egui::pos2(rx(PLAYER_COL_BTNS_END), row_rect.bottom() - 5.0),
                    );
                    let mut btn_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(btn_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    btn_ui.spacing_mut().item_spacing.x = 3.0;

                    if draw_stem_ms_button(&mut btn_ui, "M", track.mute, true, egui::vec2(20.0, 20.0))
                        .on_hover_text("Mute stem")
                        .clicked()
                    {
                        track.mute = !track.mute;
                        mix_changed = true;
                    }

                    if draw_stem_ms_button(
                        &mut btn_ui,
                        "S",
                        track.solo,
                        false,
                        egui::vec2(20.0, 20.0),
                    )
                    .on_hover_text("Solo stem")
                    .clicked()
                    {
                        track.solo = !track.solo;
                        solo_changed = true;
                    }

                    if draw_stem_conditioner_pill(
                        &mut btn_ui,
                        "Ø",
                        track.polarity_invert,
                        track.is_silent,
                        AMBER_LED,
                        egui::vec2(20.0, 20.0),
                        "Polarity Invert (Ø) — flips all channels of this stem before summing",
                    )
                    .clicked()
                        && !track.is_silent
                    {
                        track.polarity_invert = !track.polarity_invert;
                        mix_changed = true;
                    }

                    if draw_stem_conditioner_pill(
                        &mut btn_ui,
                        "HPF",
                        track.rumble_cut,
                        track.is_silent,
                        accent,
                        egui::vec2(28.0, 20.0),
                        "100 Hz Rumble Cut (HPF) — replaces default subsonic filter",
                    )
                    .clicked()
                        && !track.is_silent
                    {
                        track.rumble_cut = !track.rumble_cut;
                        mix_changed = true;
                    }

                    if draw_stem_conditioner_pill(
                        &mut btn_ui,
                        "T",
                        track.tame,
                        track.is_silent,
                        AMBER_LED,
                        egui::vec2(20.0, 20.0),
                        "Auto Peak Tamer",
                    )
                    .clicked()
                        && !track.is_silent
                    {
                        track.tame = !track.tame;
                        track.user_touched = true;
                        mix_changed = true;
                    }

                    // Col 4: Recessed hardware PAN fader
                    let pan_rect = egui::Rect::from_min_max(
                        egui::pos2(rx(0.68), row_rect.top() + 6.0),
                        egui::pos2(rx(0.81), row_rect.bottom() - 6.0),
                    );
                    let mut pan_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(pan_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    let pan_w = (pan_rect.width() - 4.0).max(32.0);
                    if draw_hardware_fader(
                        &mut pan_ui,
                        &mut track.pan,
                        HardwareFader {
                            range: -1.0..=1.0,
                            default_value: 0.0,
                            bipolar: true,
                            accent,
                            width: pan_w,
                        },
                    )
                    .on_hover_text(format!(
                        "PAN {} (double-click to center)",
                        format_pan_readout(track.pan)
                    ))
                    .changed()
                    {
                        mix_changed = true;
                    }

                    // Col 5: Recessed hardware TRIM fader + monospace dB readout
                    let trim_rect = egui::Rect::from_min_max(
                        egui::pos2(rx(0.82), row_rect.top() + 6.0),
                        egui::pos2(row_rect.right() - 8.0, row_rect.bottom() - 6.0),
                    );
                    let mut trim_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(trim_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    trim_ui.spacing_mut().item_spacing.x = 5.0;
                    let trim_w = (trim_rect.width() - 52.0).max(32.0);
                    if draw_hardware_fader(
                        &mut trim_ui,
                        &mut track.trim_db,
                        HardwareFader {
                            range: -24.0..=24.0,
                            default_value: 0.0,
                            bipolar: true,
                            accent: AMBER_LED,
                            width: trim_w,
                        },
                    )
                    .on_hover_text("Stem trim (double-click to reset to 0.0 dB)")
                    .changed()
                    {
                        track.user_touched = true;
                        mix_changed = true;
                    }
                    trim_ui.allocate_ui_with_layout(
                        egui::vec2(46.0, 16.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            ui.label(
                                egui::RichText::new(format_trim_readout(track.trim_db))
                                    .family(egui::FontFamily::Monospace)
                                    .size(9.5)
                                    .color(TEXT_PRIMARY),
                            );
                        },
                    );
                }
            });

        if mix_changed || solo_changed {
            let tracks = self.state.live_track_params();
            self.audio_engine.shared().set_tracks(&tracks);
            if mix_changed {
                self.workers.schedule_calibration(CALIBRATION_DEBOUNCE_MS);
                self.reset_done_export_state();
            }
        }
    }

    fn draw_banners(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        if let Some(err) = self.audio_engine.last_error().map(str::to_owned) {
            egui::Frame::none()
                .fill(with_alpha(CLIP_RED, 35))
                .stroke(egui::Stroke::new(1.0_f32, CLIP_RED))
                .rounding(egui::Rounding::same(3.0))
                .inner_margin(egui::Margin::symmetric(8.0, 5.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("AUDIO STREAM:").strong().color(CLIP_RED));
                        ui.label(egui::RichText::new(err).small().color(TEXT_PRIMARY));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("RETRY").clicked() {
                                let dev = self.audio_engine.selected_device_id().map(str::to_owned);
                                self.select_output_device(dev, ctx);
                            }
                        });
                    });
                });
            ui.add_space(4.0);
        }

        let mut clear_toast = false;
        if let Some((msg, is_err)) = &self.state.status_toast {
            let stroke_col = if *is_err { CLIP_RED } else { AMBER_LED };
            egui::Frame::none()
                .fill(with_alpha(stroke_col, 28))
                .stroke(egui::Stroke::new(1.0_f32, stroke_col))
                .rounding(egui::Rounding::same(3.0))
                .inner_margin(egui::Margin::symmetric(8.0, 4.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(msg).small().color(TEXT_PRIMARY));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("×").clicked() {
                                clear_toast = true;
                            }
                        });
                    });
                });
            ui.add_space(4.0);
        }
        if clear_toast {
            self.state.status_toast = None;
        }
    }

    fn draw_empty_state(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, accent: egui::Color32) {
        let is_hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let grid_rect = ui.available_rect_before_wrap();
        draw_empty_oscilloscope_grid(ui, accent, is_hovering);

        let mut open_file_clicked = false;
        let mut open_folder_clicked = false;
        let mut open_recent_path: Option<PathBuf> = None;

        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(grid_rect), |ui| {
            ui.centered_and_justified(|ui| {
                egui::Frame::none()
                    .fill(with_alpha(BG_PANEL, 238))
                    .stroke(egui::Stroke::new(
                        1.2_f32,
                        if is_hovering { accent } else { BORDER_SUBTLE },
                    ))
                    .rounding(egui::Rounding::same(4.0))
                    .inner_margin(egui::Margin::same(22.0))
                    .show(ui, |ui| {
                        ui.set_max_width(460.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                egui::RichText::new("DROP .mka / .tp7 / .wv / .wav / STEM FOLDER")
                                    .size(14.0)
                                    .strong()
                                    .color(if is_hovering {
                                        flavor_text_accent(self.state.flavor_engine)
                                    } else {
                                        TEXT_PRIMARY
                                    }),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(
                                    "Zero-temp-file multitrack ingest & real-time analog bus auditioning",
                                )
                                .small()
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(14.0);

                            if supports_unified_session_picker() {
                                let open_btn = egui::Button::new(
                                    egui::RichText::new("OPEN SESSION")
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                )
                                .min_size(egui::vec2(170.0, 28.0))
                                .fill(with_alpha(accent, 55))
                                .stroke(egui::Stroke::new(1.0_f32, accent));
                                if ui.add(open_btn).clicked() {
                                    open_file_clicked = true;
                                }
                            } else {
                                ui.horizontal(|ui| {
                                    let file_btn = egui::Button::new(
                                        egui::RichText::new("OPEN FILE").strong().color(TEXT_PRIMARY),
                                    )
                                    .fill(with_alpha(accent, 55))
                                    .stroke(egui::Stroke::new(1.0_f32, accent));
                                    if ui.add(file_btn).clicked() {
                                        open_file_clicked = true;
                                    }

                                    let folder_btn = egui::Button::new(
                                        egui::RichText::new("OPEN FOLDER / .tp7")
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    )
                                    .fill(BG_RECESS)
                                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE));
                                    if ui.add(folder_btn).clicked() {
                                        open_folder_clicked = true;
                                    }
                                });
                            }

                            let recent = self.state.global_config.ui.recent_sessions.clone();
                            if !recent.is_empty() {
                                ui.add_space(16.0);
                                ui.separator();
                                ui.add_space(6.0);
                                ui.label(egui::RichText::new("RECENT").small().color(TEXT_MUTED));
                                ui.add_space(4.0);
                                for path in recent.into_iter().take(5) {
                                    let label = truncate_label(&recent_display_label(&path), 38);
                                    let meta = self.state.recent_meta.get(&path);
                                    let (card_rect, resp) = ui.allocate_exact_size(
                                        egui::vec2(420.0, 40.0),
                                        egui::Sense::click(),
                                    );
                                    if ui.is_rect_visible(card_rect) {
                                        let p = ui.painter();
                                        let hovered = resp.hovered();
                                        let fill = if hovered {
                                            blend_color(BG_RECESS, accent, 0.08)
                                        } else {
                                            BG_RECESS
                                        };
                                        let stroke = if hovered { accent } else { BORDER_SUBTLE };
                                        p.rect(
                                            card_rect,
                                            egui::Rounding::same(3.5),
                                            fill,
                                            egui::Stroke::new(1.0_f32, BORDER_DARK),
                                        );
                                        p.rect_stroke(
                                            card_rect.shrink(1.0),
                                            egui::Rounding::same(2.8),
                                            egui::Stroke::new(0.8_f32, stroke),
                                        );

                                        p.text(
                                            egui::pos2(card_rect.left() + 10.0, card_rect.top() + 13.0),
                                            egui::Align2::LEFT_CENTER,
                                            label,
                                            egui::FontId::new(11.5, egui::FontFamily::Proportional),
                                            if hovered { TEXT_PRIMARY } else { TEXT_ENGRAVED },
                                        );

                                        if meta.is_some_and(|m| m.has_sidecar) {
                                            let sc_rect = egui::Rect::from_center_size(
                                                egui::pos2(card_rect.right() - 32.0, card_rect.top() + 13.0),
                                                egui::vec2(48.0, 15.0),
                                            );
                                            p.rect(
                                                sc_rect,
                                                egui::Rounding::same(2.0),
                                                BG_PANEL,
                                                egui::Stroke::new(0.8_f32, BORDER_SUBTLE),
                                            );
                                            p.text(
                                                sc_rect.center(),
                                                egui::Align2::CENTER_CENTER,
                                                "SIDECAR",
                                                egui::FontId::new(9.0, egui::FontFamily::Monospace),
                                                TEXT_ENGRAVED,
                                            );
                                        }

                                        let subline = meta.map_or_else(
                                            || "Scanning header...".to_owned(),
                                            format_recent_meta_summary,
                                        );
                                        let sub_col = if meta.is_some_and(|m| !m.exists) {
                                            AMBER_LED
                                        } else {
                                            TEXT_MUTED
                                        };
                                        p.text(
                                            egui::pos2(card_rect.left() + 10.0, card_rect.bottom() - 11.5),
                                            egui::Align2::LEFT_CENTER,
                                            subline,
                                            egui::FontId::new(9.5, egui::FontFamily::Monospace),
                                            sub_col,
                                        );
                                    }
                                    if resp
                                        .on_hover_text(path.display().to_string())
                                        .clicked()
                                    {
                                        open_recent_path = Some(path);
                                    }
                                    ui.add_space(4.0);
                                }
                            }

                            ui.add_space(10.0);
                            ui.label(
                                egui::RichText::new("Press ? for keyboard shortcuts & control legend")
                                    .size(9.5)
                                    .color(TEXT_MUTED),
                            );
                        });
                    });
            });
        });

        if open_file_clicked {
            self.open_session_dialog(ctx);
        } else if open_folder_clicked {
            self.open_folder_dialog(ctx);
        } else if let Some(path) = open_recent_path {
            self.open_session_path(path, ctx);
        }
    }

    fn draw_loaded_session_center(
        &mut self,
        ui: &mut egui::Ui,
        telemetry: &TelemetrySnapshot,
        accent: egui::Color32,
    ) {
        let any_solo = self.state.any_solo_active();
        let f_idx = flavor_engine_index(self.state.flavor_engine);

        let mut wave_actions = Vec::new();
        let mut seek_target: Option<usize> = None;
        let mut toggle_play = false;
        let mut toggle_loop = false;
        let mut clear_loop = false;

        let footer_bg = egui::Color32::from_rgb(0x11, 0x13, 0x17);
        let bezel_frame = egui::Frame::none()
            .fill(footer_bg)
            .stroke(egui::Stroke::new(1.2_f32, BORDER_DARK))
            .rounding(egui::Rounding::same(4.0))
            .inner_margin(egui::Margin::same(1.0));

        bezel_frame.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;

            let wave_h = (ui.available_height() - 31.0).max(150.0);
            ui.allocate_ui(egui::vec2(ui.available_width(), wave_h), |ui| {
                if let Some(sess) = &self.state.session {
                    let total_bins = sess
                        .processed_waveform
                        .as_ref()
                        .map_or(sess.raw_waveform.bins.len(), |w| w.bins.len());
                    let calibration_active = self.workers.is_calibration_active(any_solo);
                    let waveform_or_cal_updating =
                        self.workers.is_waveform_updating() || calibration_active;
                    let processed_sweep_fraction = if self.workers.is_waveform_updating()
                        && !calibration_active
                        && total_bins > 0
                        && sess.processed_waveform_ready_bins > 0
                        && sess.processed_waveform_ready_bins < total_bins
                    {
                        Some(sess.processed_waveform_ready_bins as f32 / total_bins as f32)
                    } else {
                        None
                    };
                    let loading_fraction = if sess.analysis.is_none()
                        && sess.total_frames() > 0
                        && sess.decoded_watermark_frames < sess.total_frames()
                    {
                        Some(sess.decoded_watermark_frames as f32 / sess.total_frames() as f32)
                    } else {
                        None
                    };
                    let props = WaveformViewProps {
                        raw: &sess.raw_waveform,
                        processed: sess.processed_waveform.as_ref(),
                        processed_updating: waveform_or_cal_updating,
                        processed_calibrating: calibration_active,
                        processed_sweep_fraction,
                        loading_fraction,
                        playhead_frame: telemetry.playhead_frame,
                        loop_range: if sess.loop_enabled {
                            sess.loop_range
                        } else {
                            None
                        },
                        peak_timestamps_sec: sess
                            .analysis
                            .as_ref()
                            .map_or(&[][..], |a| a.top_energy_timestamps_sec.as_slice()),
                        cue_markers: sess
                            .session
                            .as_ref()
                            .map_or(sess.probe.metadata.cue_markers.as_slice(), |s| {
                                s.metadata.cue_markers.as_slice()
                            }),
                        accent,
                        bypassed: self.state.bypass.is_bypassed(),
                        show_raw_outline: self.show_raw_outline,
                    };
                    wave_actions = draw_waveform_overview(ui, props);
                }
            });

            // 1 px recessed hairline between oscilloscope glass and integrated transport footer.
            let (sep_rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), 1.0),
                egui::Sense::hover(),
            );
            ui.painter().line_segment(
                [sep_rect.left_center(), sep_rect.right_center()],
                egui::Stroke::new(1.0_f32, BORDER_DARK),
            );

            // Integrated 30 px Recessed Transport Footer.
            let (footer_rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), 30.0),
                egui::Sense::hover(),
            );
            ui.painter()
                .rect_filled(footer_rect, egui::Rounding::ZERO, footer_bg);

            if let Some(sess) = &self.state.session {
                let total_frames = sess.raw_waveform.total_frames;
                let sr = sess.sample_rate();
                let loop_enabled = sess.loop_enabled;
                let has_loop_range = sess.loop_range.is_some();
                let peaks: Vec<f64> = sess
                    .analysis
                    .as_ref()
                    .map(|a| {
                        a.top_energy_timestamps_sec
                            .iter()
                            .take(3)
                            .copied()
                            .collect()
                    })
                    .unwrap_or_default();

                let mut footer_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(footer_rect.shrink2(egui::vec2(8.0, 0.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                footer_ui.spacing_mut().item_spacing.x = 5.0;

                // Left transport: `[ ▶ / ⏸ ]`, `[ ⟳ ]` (+ `×`), `PK 1` `PK 2` `PK 3`
                let play_glyph = if telemetry.is_playing { "⏸" } else { "▶" };
                let play_btn = egui::Button::new(
                    egui::RichText::new(play_glyph)
                        .size(11.0)
                        .color(TEXT_PRIMARY),
                )
                .min_size(egui::vec2(26.0, 21.0))
                .fill(if telemetry.is_playing {
                    with_alpha(accent, 65)
                } else {
                    BG_PANEL
                })
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    if telemetry.is_playing {
                        accent
                    } else {
                        BORDER_SUBTLE
                    },
                ))
                .rounding(egui::Rounding::same(3.0));
                if footer_ui
                    .add(play_btn)
                    .on_hover_text("Play / Pause (Space)")
                    .clicked()
                {
                    toggle_play = true;
                }

                let loop_btn = egui::Button::new(
                    egui::RichText::new("⟳").size(11.5).color(if loop_enabled {
                        TEXT_PRIMARY
                    } else {
                        TEXT_MUTED
                    }),
                )
                .min_size(egui::vec2(26.0, 21.0))
                .fill(if loop_enabled {
                    with_alpha(accent, 50)
                } else {
                    BG_PANEL
                })
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    if loop_enabled { accent } else { BORDER_SUBTLE },
                ))
                .rounding(egui::Rounding::same(3.0));
                if footer_ui
                    .add(loop_btn)
                    .on_hover_text("Toggle loop (L) • Shift+drag waveform to select range")
                    .clicked()
                {
                    toggle_loop = true;
                }

                if has_loop_range {
                    let clr_btn = egui::Button::new(
                        egui::RichText::new("×").size(10.5).color(TEXT_MUTED),
                    )
                    .min_size(egui::vec2(18.0, 21.0))
                    .fill(BG_RECESS)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(egui::Rounding::same(3.0));
                    if footer_ui
                        .add(clr_btn)
                        .on_hover_text("Clear loop region")
                        .clicked()
                    {
                        clear_loop = true;
                    }
                }

                footer_ui.add_space(2.0);
                for (idx, sec) in peaks.iter().enumerate() {
                    let frame = if total_frames == 0 {
                        0
                    } else {
                        ((*sec * f64::from(sr)).round().max(0.0) as usize)
                            .min(total_frames.saturating_sub(1))
                    };
                    if draw_peak_jump_pill(&mut footer_ui, idx + 1)
                        .on_hover_text(format!("Jump to energy peak #{} ({sec:.1}s)", idx + 1))
                        .clicked()
                    {
                        seek_target = Some(frame);
                    }
                }

                // Right-aligned timecode + subtle badges (`SIDECAR`, `SOLO LOCK`), then centered summary.
                let timecode_str = format!(
                    "{} / {}",
                    format_timecode(telemetry.playhead_frame.min(total_frames), sr),
                    format_timecode(total_frames, sr),
                );
                let mut summary_parts = vec![
                    truncate_label(&sess.probe.name, 22),
                    format!("{} kHz", format_khz(sr)),
                ];
                if let Some(bpm) = sess
                    .probe
                    .metadata
                    .bpm_acid
                    .or(sess.probe.metadata.bpm_detected)
                {
                    summary_parts.push(format!("{bpm:.0} BPM"));
                }
                let cal_db = sess.calibration.auto_cal_db[f_idx];
                summary_parts.push(format!("AUTO-CAL {cal_db:+.1} dB"));
                let summary_text = summary_parts.join(" · ");

                let raw_lufs = sess
                    .analysis
                    .as_ref()
                    .filter(|a| a.raw_sum_lufs.is_finite())
                    .map_or_else(|| "-inf".to_owned(), |a| format!("{:.1}", a.raw_sum_lufs));
                let raw_crest = sess
                    .analysis
                    .as_ref()
                    .map_or(0.0, |a| a.raw_sum_crest_factor_db);
                let summary_tip = format!(
                    "{} ({}) | {}-bit | RAW {} LUFS | CREST {:.1} dB | AUTO-CAL {:+.1} dB (bus calibration gain) | MAKEUP {:+.1} dB",
                    sess.probe.name,
                    sess.probe.source_kind.to_string().to_ascii_uppercase(),
                    sess.probe.metadata.bit_depth,
                    raw_lufs,
                    raw_crest,
                    cal_db,
                    sess.calibration.preview_makeup_db[f_idx],
                );

                let mut toggle_info = false;
                let mut toggle_shortcuts = false;
                let mut toggle_raw_outline = false;
                let text_accent = flavor_text_accent(self.state.flavor_engine);
                footer_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        egui::RichText::new(timecode_str)
                            .family(egui::FontFamily::Monospace)
                            .size(10.5)
                            .color(TEXT_ENGRAVED),
                    );

                    if self.draw_shortcuts_pill(ui, accent, text_accent) {
                        toggle_shortcuts = true;
                    }

                    let info_resp = draw_pill_badge(
                        ui,
                        "INFO",
                        if self.info_overlay_open {
                            text_accent
                        } else {
                            TEXT_ENGRAVED
                        },
                        if self.info_overlay_open {
                            accent
                        } else {
                            BORDER_SUBTLE
                        },
                    )
                    .interact(egui::Sense::click())
                    .on_hover_text("Toggle session probe & Pass 1 inspect readout");
                    if info_resp.clicked() {
                        toggle_info = true;
                    }

                    let raw_active = self.show_raw_outline && !self.state.bypass.is_bypassed();
                    let raw_resp = draw_pill_badge(
                        ui,
                        "RAW",
                        if raw_active {
                            TEXT_PRIMARY
                        } else {
                            TEXT_MUTED
                        },
                        if raw_active {
                            with_alpha(AMBER_LED, 165)
                        } else {
                            BORDER_DARK
                        },
                    )
                    .interact(egui::Sense::click())
                    .on_hover_text("Toggle original raw waveform reference outline");
                    if raw_resp.clicked() {
                        toggle_raw_outline = true;
                    }

                    if sess.has_sidecar {
                        draw_pill_badge(ui, "SIDECAR", TEXT_MUTED, BORDER_SUBTLE)
                            .on_hover_text(sess.sidecar_path.display().to_string());
                    }
                    if any_solo {
                        draw_pill_badge(ui, "SOLO LOCK", AMBER_LED, with_alpha(AMBER_LED, 175))
                            .on_hover_text("Auto-calibration is frozen while Solo is active");
                    }
                    if self.state.monitor_mono {
                        draw_pill_badge(ui, "MONO", AMBER_LED, with_alpha(AMBER_LED, 200))
                            .on_hover_text(
                                "Monitor-only Mono Check active (M) — exports remain stereo",
                            );
                    }

                    // Remaining center space: calm muted session summary
                    ui.with_layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(summary_text)
                                    .size(10.5)
                                    .color(TEXT_MUTED),
                            )
                            .truncate(),
                        )
                        .on_hover_text(summary_tip);
                    });
                });
                if toggle_info {
                    self.info_overlay_open = !self.info_overlay_open;
                    if self.info_overlay_open {
                        self.shortcuts_overlay_open = false;
                    }
                }
                if toggle_shortcuts {
                    self.toggle_shortcuts_overlay();
                }
                if toggle_raw_outline {
                    self.show_raw_outline = !self.show_raw_outline;
                }
            }
        });

        for act in wave_actions {
            match act {
                WaveformAction::Seek(frame) => {
                    self.audio_engine.seek(frame);
                }
                WaveformAction::SetLoop(range_opt) => {
                    if let Some(sess) = &mut self.state.session {
                        sess.loop_range = range_opt;
                        sess.loop_enabled = range_opt.is_some();
                    }
                    self.audio_engine.set_loop(range_opt);
                }
            }
        }

        if toggle_play {
            self.audio_engine.set_playing(!telemetry.is_playing);
        }
        if toggle_loop {
            self.toggle_loop(telemetry.playhead_frame);
        }
        if clear_loop {
            self.clear_loop();
        }
        if let Some(frame) = seek_target {
            self.audio_engine.seek(frame);
        }
    }

    fn draw_loading_overlay(&self, ctx: &egui::Context, accent: egui::Color32) {
        let Some(path) = &self.state.loading_path else {
            return;
        };
        let file_label = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("session");
        let title = format!("LOADING {}", truncate_label(file_label, 46));
        let time_sec = ctx.input(|i| i.time);

        egui::Area::new(egui::Id::new("loading_overlay"))
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                draw_session_readout_card(
                    ui,
                    &title,
                    None,
                    None,
                    None,
                    self.state.loading_progress.as_ref(),
                    time_sec,
                    accent,
                    flavor_text_accent(self.state.flavor_engine),
                    false,
                );
            });
    }

    fn draw_info_overlay(&mut self, ctx: &egui::Context, accent: egui::Color32) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.info_overlay_open = false;
            return;
        }
        let Some(sess) = &self.state.session else {
            return;
        };
        let title = format!("SESSION INFO — {}", truncate_label(&sess.probe.name, 42));
        let time_sec = ctx.input(|i| i.time);
        let mut close_clicked = false;

        egui::Area::new(egui::Id::new("session_info_overlay"))
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                close_clicked = draw_session_readout_card(
                    ui,
                    &title,
                    Some(&sess.probe),
                    sess.analysis.as_ref(),
                    Some(sess.size_bytes),
                    None,
                    time_sec,
                    accent,
                    flavor_text_accent(self.state.flavor_engine),
                    true,
                );
            });

        if close_clicked {
            self.info_overlay_open = false;
        }
    }

    fn toggle_shortcuts_overlay(&mut self) {
        self.shortcuts_overlay_open = !self.shortcuts_overlay_open;
        if self.shortcuts_overlay_open {
            self.info_overlay_open = false;
        }
    }

    fn draw_shortcuts_pill(
        &self,
        ui: &mut egui::Ui,
        accent: egui::Color32,
        text_accent: egui::Color32,
    ) -> bool {
        draw_pill_badge(
            ui,
            "?",
            if self.shortcuts_overlay_open {
                text_accent
            } else {
                TEXT_ENGRAVED
            },
            if self.shortcuts_overlay_open {
                accent
            } else {
                BORDER_SUBTLE
            },
        )
        .interact(egui::Sense::click())
        .on_hover_text("Keyboard shortcuts (?)")
        .clicked()
    }

    fn draw_shortcuts_overlay(&mut self, ctx: &egui::Context, accent: egui::Color32) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.shortcuts_overlay_open = false;
            return;
        }
        let mut close_clicked = false;
        egui::Area::new(egui::Id::new("shortcuts_overlay"))
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(with_alpha(BG_PANEL, 248))
                    .stroke(egui::Stroke::new(1.5_f32, accent))
                    .rounding(egui::Rounding::same(4.0))
                    .inner_margin(egui::Margin::same(16.0))
                    .show(ui, |ui| {
                        ui.set_width(380.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("KEYBOARD SHORTCUTS")
                                    .size(13.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let btn = egui::Button::new(
                                        egui::RichText::new("×").size(12.0).color(TEXT_ENGRAVED),
                                    )
                                    .min_size(egui::vec2(22.0, 20.0))
                                    .fill(BG_RECESS)
                                    .stroke(egui::Stroke::new(0.8_f32, BORDER_SUBTLE));
                                    if ui.add(btn).clicked() {
                                        close_clicked = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(6.0);
                        egui::Frame::none()
                            .fill(BG_RECESS)
                            .stroke(egui::Stroke::new(1.0_f32, BORDER_DARK))
                            .rounding(egui::Rounding::same(3.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                const ROWS: &[(&str, &str)] = &[
                                    ("Space", "Play / Pause"),
                                    ("← / →  (+Shift)", "Seek ±5 s  (±15 s)"),
                                    ("L / Shift+Drag", "Toggle loop / select loop range"),
                                    ("Esc", "Close overlay or clear loop"),
                                    ("B / Shift+B", "A/B MATCH / RAW bypass (MASTER)"),
                                    ("M", "Toggle MONO monitor check"),
                                    ("1–5", "Select Analog Flavor (MASTER)"),
                                    ("1–8 / Shift+1–8", "Mute / Solo stem (PLAYER)"),
                                    ("T", "Toggle STEMS rack (MASTER)"),
                                    ("⌘O / ⌘S / ⌘E", "Open / Save Sidecar / Render"),
                                    ("Tab + ↑/↓", "Focus & step hardware controls"),
                                ];
                                for &(keys, desc) in ROWS {
                                    ui.horizontal(|ui| {
                                        ui.allocate_ui(egui::vec2(128.0, 16.0), |ui| {
                                            ui.label(
                                                egui::RichText::new(keys)
                                                    .family(egui::FontFamily::Monospace)
                                                    .size(10.5)
                                                    .color(AMBER_LED),
                                            );
                                        });
                                        ui.label(
                                            egui::RichText::new(desc)
                                                .size(11.0)
                                                .color(TEXT_PRIMARY),
                                        );
                                    });
                                }
                            });
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("CONTROLS LEGEND")
                                .size(10.5)
                                .strong()
                                .color(TEXT_ENGRAVED),
                        );
                        ui.add_space(4.0);
                        egui::Frame::none()
                            .fill(BG_RECESS)
                            .stroke(egui::Stroke::new(1.0_f32, BORDER_DARK))
                            .rounding(egui::Rounding::same(3.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                const LEGEND: &[(&str, &str)] = &[
                                    ("TAME", "Pass 1 Auto-Peak Tamer for high-crest stems"),
                                    ("CAL", "Auto-calibration gain feeding the analog bus"),
                                    ("CHAT", "Compact MP3 export (<= 8 MB) for messaging"),
                                    ("SIDECAR", "Saved per-session mix & flavor overrides"),
                                ];
                                for &(term, meaning) in LEGEND {
                                    ui.horizontal(|ui| {
                                        ui.allocate_ui(egui::vec2(64.0, 15.0), |ui| {
                                            ui.label(
                                                egui::RichText::new(term)
                                                    .family(egui::FontFamily::Monospace)
                                                    .size(10.0)
                                                    .color(TEXT_ENGRAVED),
                                            );
                                        });
                                        ui.label(
                                            egui::RichText::new(meaning)
                                                .size(10.5)
                                                .color(TEXT_MUTED),
                                        );
                                    });
                                }
                            });
                    });
            });
        if close_clicked {
            self.shortcuts_overlay_open = false;
        }
    }

    fn draw_bottom_bar(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
        let accent = flavor_accent(self.state.flavor_engine);

        egui::TopBottomPanel::bottom("bottom_bar")
            .frame(
                egui::Frame::none()
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(16.0, 10.0)),
            )
            .show(ctx, |ui| {
                // Dark brushed anodized deck surface + crisp top 2-layer rack groove.
                let panel_rect = ui.max_rect();
                let full_panel_rect = egui::Rect::from_min_max(
                    egui::pos2(panel_rect.left() - 16.0, panel_rect.top() - 10.0),
                    egui::pos2(panel_rect.right() + 16.0, panel_rect.bottom() + 10.0),
                );
                let painter = ui.painter();
                paint_dark_anodized_panel(painter, full_panel_rect, BG_PANEL, 0.04, 0.28);
                paint_recessed_groove_h(
                    painter,
                    full_panel_rect.left(),
                    full_panel_rect.right(),
                    full_panel_rect.top() + 0.75,
                );

                // Inline Solo safeguard strip across the top of the bottom deck when active.
                if matches!(self.state.export_state, ExportUiState::ConfirmSolo) {
                    let mut solo_action = 0u8; // 1 = soloed, 2 = clear+full, 3 = cancel
                    egui::Frame::none()
                        .fill(with_alpha(AMBER_LED, 24))
                        .stroke(egui::Stroke::new(1.0_f32, AMBER_LED))
                        .rounding(egui::Rounding::same(3.0))
                        .inner_margin(egui::Margin::symmetric(10.0, 5.0))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    egui::RichText::new("SOLO ACTIVE — Choose how to export:")
                                        .small()
                                        .strong()
                                        .color(AMBER_LED),
                                );
                                if ui.button("Render Soloed Only").clicked() {
                                    solo_action = 1;
                                }
                                if ui.button("Clear Solo & Render Full Mix").clicked() {
                                    solo_action = 2;
                                }
                                if ui.button("Cancel").clicked() {
                                    solo_action = 3;
                                }
                            });
                        });
                    ui.add_space(8.0);
                    match solo_action {
                        1 => self.start_export(false, ctx),
                        2 => self.start_export(true, ctx),
                        3 => self.state.export_state = ExportUiState::Idle,
                        _ => {}
                    }
                }

                // Single-row hardware master console deck (height 136 px, 100% window width).
                let avail_w = ui.available_width();
                let knob_gap = ((avail_w - 966.0).max(0.0) * 0.14).clamp(6.0, 22.0);
                let knobs_w = 4.0 * 96.0 + 3.0 * knob_gap;
                let center_w = 260.0 + 14.0 + 66.0;
                let group_gap = ((avail_w - knobs_w - center_w - ACTION_STACK_W) * 0.5).max(8.0);
                let deck_h = 136.0;

                ui.allocate_ui_with_layout(
                    egui::vec2(avail_w, deck_h),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;

                        // Left group: 4 color-coded knurled master knobs, vertically centered in `deck_h`.
                        let mut macros_changed = false;
                        ui.allocate_ui_with_layout(
                            egui::vec2(knobs_w, deck_h),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = knob_gap;
                                macros_changed |=
                                    RotaryKnob::drive(&mut self.state.macros.drive, accent)
                                        .show(ui)
                                        .changed();
                                macros_changed |=
                                    RotaryKnob::glue(&mut self.state.macros.glue, accent)
                                        .show(ui)
                                        .changed();
                                macros_changed |=
                                    RotaryKnob::tone(&mut self.state.macros.tone, accent)
                                        .show(ui)
                                        .changed();
                                macros_changed |=
                                    RotaryKnob::width(&mut self.state.macros.width, accent)
                                        .show(ui)
                                        .changed();
                            },
                        );
                        if macros_changed {
                            self.audio_engine.shared().set_macros(self.state.macros);
                            self.schedule_processed_waveform();
                            self.reset_done_export_state();
                        }

                        ui.add_space(group_gap);

                        // Center group: warm backlit `dB` VU Meter (260x136) + `MON` level knob.
                        ui.allocate_ui_with_layout(
                            egui::vec2(center_w, deck_h),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 14.0;
                                draw_gr_vu_meter(
                                    ui,
                                    VuMeterInput {
                                        vu_gr_db: telemetry.vu_gr_db,
                                        limiter_gr_db: telemetry.limiter_gr_db,
                                        out_peak_l: telemetry.out_peak_l,
                                        out_peak_r: telemetry.out_peak_r,
                                        ceiling_dbtp: self.state.active_preview_ceiling_dbtp(),
                                        accent,
                                        bypass_mode: self.state.bypass,
                                    },
                                );

                                ui.allocate_ui_with_layout(
                                    egui::vec2(66.0, deck_h),
                                    egui::Layout::top_down(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.y = 6.0;
                                        let mon_stack_h = 78.0 + 6.0 + 16.0;
                                        ui.add_space(((deck_h - mon_stack_h) * 0.5).max(0.0));
                                        let mon_resp =
                                            RotaryKnob::mon(&mut self.state.monitor_gain_db, accent)
                                                .show(ui);
                                        if mon_resp.changed() {
                                            self.audio_engine
                                                .shared()
                                                .set_monitor_gain_db(self.state.monitor_gain_db);
                                        }
                                        mon_resp.on_hover_text(
                                            "Post-limiter monitor level (double-click to reset to 0.0 dB)",
                                        );
                                        if let Some(target_mono) = draw_monitor_mode_bank(
                                            ui,
                                            "master_mon_mode",
                                            self.state.monitor_mono,
                                            accent,
                                            66.0,
                                            16.0,
                                        ) {
                                            self.state.monitor_mono = target_mono;
                                            self.audio_engine
                                                .shared()
                                                .set_monitor_mono(target_mono);
                                        }
                                    },
                                );
                            },
                        );

                        ui.add_space(group_gap);

                        // Right action stack (exact `224 px` wide): `A/B BYPASS`, format micro-pills, `RENDER`.
                        ui.allocate_ui_with_layout(
                            egui::vec2(ACTION_STACK_W, deck_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                let stack_h = AB_SWITCH_HEIGHT + 12.0 + 22.0 + 12.0 + 40.0;
                                ui.add_space(((deck_h - stack_h) * 0.5).max(0.0));

                                let mut bypass = self.state.bypass;
                                let bypass_resp =
                                    draw_ab_bypass_switch(ui, &mut bypass, accent)
                                        .on_hover_text(
                                            "A/B monitor: MATCH (B) | FLAVOR | RAW (Shift+B) — click, drag, or double-click to reset",
                                        );
                                if bypass_resp.changed() {
                                    self.set_bypass_mode(bypass);
                                }

                                ui.add_space(12.0);

                                // Single-line engraved 1-click export format micro-pills (exact 224 px total).
                                const FORMAT_PILLS: &[(ExportFormat, &str, &str)] = &[
                                    (ExportFormat::Wav, "WAV", "24-bit Stereo WAV (-1.0 dBTP)"),
                                    (ExportFormat::Flac, "FLAC", "24-bit Lossless FLAC (-1.0 dBTP)"),
                                    (
                                        ExportFormat::Mp3Hq,
                                        "320",
                                        "MP3 320 kbps High Quality (-1.5 dBTP if lossy-only)",
                                    ),
                                    (
                                        ExportFormat::Mp3Chat,
                                        "CHAT",
                                        "Compact MP3 export <= 8 MB for messaging (-1.5 dBTP if lossy-only)",
                                    ),
                                    (
                                        ExportFormat::Aac,
                                        "AAC",
                                        "AAC 256 kbps M4A (-1.5 dBTP if lossy-only)",
                                    ),
                                ];
                                const PILL_WIDTHS: [f32; 5] = [41.0, 42.0, 42.0, 42.0, 41.0];
                                let prev_ceiling = self.state.active_preview_ceiling_dbtp();
                                let mut formats_changed = false;
                                ui.allocate_ui_with_layout(
                                    egui::vec2(ACTION_STACK_W, 22.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        for (&(fmt, label, tip), &pill_w) in
                                            FORMAT_PILLS.iter().zip(PILL_WIDTHS.iter())
                                        {
                                            let active =
                                                self.state.export_config.formats.contains(&fmt);
                                            if draw_format_micro_pill(
                                                ui, label, active, accent, pill_w,
                                            )
                                            .on_hover_text(tip)
                                            .clicked()
                                            {
                                                self.state.toggle_export_format(fmt);
                                                formats_changed = true;
                                            }
                                        }
                                    },
                                );
                                if formats_changed {
                                    let next_ceiling = self.state.active_preview_ceiling_dbtp();
                                    self.audio_engine.shared().set_ceiling_dbtp(next_ceiling);
                                    if (next_ceiling - prev_ceiling).abs() > 1e-4
                                        && self.state.session.is_some()
                                    {
                                        self.schedule_processed_waveform();
                                    }
                                    self.reset_done_export_state();
                                }

                                ui.add_space(12.0);

                                self.draw_render_cluster(ctx, ui, accent);
                            },
                        );
                    },
                );
            });
    }

    fn draw_render_cluster(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        accent: egui::Color32,
    ) {
        enum RenderAction {
            None,
            TriggerRender,
            CancelSoloConfirm,
            Reveal(Vec<PathBuf>, PathBuf),
            Copy(Vec<PathBuf>),
            Reset,
        }

        let mut action = RenderAction::None;
        let has_session = self.state.session.is_some();
        let analysis_ready = self
            .state
            .session
            .as_ref()
            .is_some_and(crate::state::LoadedSessionState::is_analysis_ready);

        match &self.state.export_state {
            ExportUiState::Idle => {
                let can_render = has_session && analysis_ready;
                let btn_label = if has_session && !analysis_ready {
                    "Analyzing…"
                } else {
                    "RENDER"
                };
                let resp = draw_metallic_render_button(ui, btn_label, None, can_render);
                let resp = if has_session && !analysis_ready {
                    resp.on_hover_text("Waiting for background Pass 1 analysis to finish")
                } else {
                    resp.on_hover_text("Render selected formats (⌘E)")
                };
                if can_render && resp.clicked() {
                    action = RenderAction::TriggerRender;
                }
            }
            ExportUiState::Failed(err) => {
                let can_render = has_session && analysis_ready;
                let resp = draw_metallic_render_button(
                    ui,
                    "RETRY RENDER",
                    Some(CLIP_RED),
                    can_render,
                )
                .on_hover_text(format!("Last export failed: {err}\nClick to retry (⌘E)"));
                if can_render && resp.clicked() {
                    action = RenderAction::TriggerRender;
                }
            }
            ExportUiState::ConfirmSolo => {
                if draw_metallic_render_button(ui, "SOLO PROMPT", Some(AMBER_LED), true)
                    .on_hover_text("Click to cancel solo export prompt")
                    .clicked()
                {
                    action = RenderAction::CancelSoloConfirm;
                }
            }
            ExportUiState::Rendering(prog) => {
                let slot_size = egui::vec2(ACTION_STACK_W, 40.0);
                let (rect, _) = ui.allocate_exact_size(slot_size, egui::Sense::hover());
                if ui.is_rect_visible(rect) {
                    let painter = ui.painter();
                    painter.rect(
                        rect,
                        egui::Rounding::same(4.0),
                        BG_RECESS,
                        egui::Stroke::new(1.0_f32, BORDER_DARK),
                    );
                    painter.rect_stroke(
                        rect.shrink(1.0),
                        egui::Rounding::same(3.0),
                        egui::Stroke::new(0.8_f32, BORDER_SUBTLE),
                    );

                    let bar_rect = egui::Rect::from_min_max(
                        egui::pos2(rect.left() + 6.0, rect.bottom() - 12.0),
                        egui::pos2(rect.right() - 6.0, rect.bottom() - 6.0),
                    );
                    paint_hardware_progress_bar(
                        painter,
                        bar_rect,
                        prog.fraction,
                        ctx.input(|i| i.time),
                        accent,
                    );

                    let stage_txt =
                        truncate_label(&format!("{}: {}", prog.stage.label(), prog.detail), 28);
                    painter.text(
                        egui::pos2(rect.left() + 8.0, rect.top() + 13.0),
                        egui::Align2::LEFT_CENTER,
                        stage_txt,
                        egui::FontId::new(10.0, egui::FontFamily::Monospace),
                        TEXT_PRIMARY,
                    );
                }
            }
            ExportUiState::Done(report) => {
                let paths: Vec<PathBuf> = report.artifacts.iter().map(|a| a.path.clone()).collect();
                let out_dir = report.output_dir.clone();

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.allocate_ui(egui::vec2(150.0, 40.0), |ui| {
                        if draw_metallic_render_button(ui, "DONE — REVEAL", Some(accent), true)
                            .on_hover_text(format!("Reveal in {}", out_dir.display()))
                            .clicked()
                        {
                            action = RenderAction::Reveal(paths.clone(), out_dir);
                        }
                    });

                    let copy_btn = egui::Button::new(
                        egui::RichText::new("COPY")
                            .size(10.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    )
                    .min_size(egui::vec2(42.0, 38.0))
                    .fill(BG_RECESS)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(egui::Rounding::same(4.0));
                    if ui
                        .add(copy_btn)
                        .on_hover_text("Copy exported files to OS clipboard")
                        .clicked()
                    {
                        action = RenderAction::Copy(paths);
                    }

                    let reset_btn = egui::Button::new(
                        egui::RichText::new("↻")
                            .size(12.0)
                            .strong()
                            .color(TEXT_MUTED),
                    )
                    .min_size(egui::vec2(24.0, 38.0))
                    .fill(BG_RECESS)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(egui::Rounding::same(4.0));
                    if ui
                        .add(reset_btn)
                        .on_hover_text("Reset render status")
                        .clicked()
                    {
                        action = RenderAction::Reset;
                    }
                });
            }
        }

        match action {
            RenderAction::None => {}
            RenderAction::TriggerRender => {
                if self.state.session.is_some() {
                    self.audio_engine.set_playing(false);
                    if self.state.any_solo_active() {
                        self.state.export_state = ExportUiState::ConfirmSolo;
                    } else {
                        self.start_export(false, ctx);
                    }
                }
            }
            RenderAction::CancelSoloConfirm => {
                self.state.export_state = ExportUiState::Idle;
            }
            RenderAction::Reveal(paths, out_dir) => {
                if let Err(err) = reveal_in_file_manager(&paths, &out_dir) {
                    self.state.status_toast = Some((format!("Reveal failed: {err}"), true));
                }
            }
            RenderAction::Copy(paths) => match copy_files_to_clipboard(&paths) {
                Ok(()) => {
                    self.state.status_toast =
                        Some((format!("Copied {} file(s) to clipboard", paths.len()), false));
                }
                Err(err) => {
                    self.state.status_toast = Some((format!("Clipboard copy failed: {err}"), true));
                }
            },
            RenderAction::Reset => {
                self.state.export_state = ExportUiState::Idle;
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

        self.draw_top_bar(ctx, &telemetry);
        if self.state.ui_mode == roughcut_core::config::UiMode::Master {
            self.draw_bottom_bar(ctx, &telemetry);
            self.draw_stems_drawer(ctx, &telemetry);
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
                .any(|&(l, r)| l > 1e-4 || r > 1e-4);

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
        let hovered = resp.hovered();

        let fill = if active {
            blend_color(egui::Color32::from_rgb(0x1D, 0x20, 0x25), accent, 0.14)
        } else if hovered {
            egui::Color32::from_rgb(0x1A, 0x1D, 0x22)
        } else {
            egui::Color32::from_rgb(0x13, 0x15, 0x19)
        };
        let inner_border = if active {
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

        // Top micro-LED bar indicating active export target.
        let led_rect = egui::Rect::from_center_size(
            egui::pos2(rect.center().x, rect.top() + 3.2),
            egui::vec2(14.0, 2.0),
        );
        painter.rect_filled(
            led_rect,
            egui::Rounding::same(1.0),
            if active {
                accent
            } else {
                egui::Color32::from_rgb(0x28, 0x2B, 0x32)
            },
        );

        painter.text(
            egui::pos2(rect.center().x, rect.center().y + 1.5),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::TrackUiState;
    use roughcut_core::config::{MacroSettings, MetadataOverrides};
    use roughcut_core::dsp::{WaveformBin, WaveformOverview};
    use roughcut_core::ingest::{
        MultitrackSession, SessionMetadata, SessionProbe, SourceKind, StemChannels, StemTrack,
        TrackProbe,
    };
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_config_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "roughcut_ui_app_test_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn attach_dummy_session(app: &mut RoughCutApp) {
        let sr = 48_000_u32;
        let frames = 48_000 * 20;
        let session = Arc::new(MultitrackSession {
            source_path: PathBuf::from("/tmp/app_test.wav"),
            source_kind: SourceKind::WavFile,
            name: "app_test".to_owned(),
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
            tracks: vec![StemTrack {
                track_index: 1,
                source_channels: (1, 1),
                name: "Bass".to_owned(),
                audio: StemChannels::Mono(vec![0.1; frames]),
                is_silent: false,
            }],
        });
        let probe = SessionProbe {
            source_path: session.source_path.clone(),
            source_kind: session.source_kind,
            name: session.name.clone(),
            metadata: session.metadata.clone(),
            tracks: session
                .tracks
                .iter()
                .map(|t| TrackProbe {
                    track_index: t.track_index,
                    source_channels: t.source_channels,
                    name: t.name.clone(),
                    is_stereo: matches!(t.audio, StemChannels::Stereo(_)),
                    is_silent: Some(t.is_silent),
                    peak_dbfs: None,
                    rms_dbfs: None,
                })
                .collect(),
        };
        let analysis = roughcut_core::dsp::analyze_session(&session, -18.0, 16.0);
        let resolved = app.state.build_resolved_config(false).expect("resolved");
        let raw_wf = WaveformOverview {
            bins: vec![WaveformBin::default(); 16],
            left_bins: vec![WaveformBin::default(); 16],
            right_bins: vec![WaveformBin::default(); 16],
            total_frames: frames,
            sample_rate: sr,
        };
        let n_tracks = probe.tracks.len();
        app.state.apply_probed_session(
            probe,
            1024 * 1024,
            PathBuf::from("/tmp/app_test.roughcut.toml"),
            false,
            MetadataOverrides::default(),
            &vec![0.0; n_tracks],
            &vec![false; n_tracks],
            resolved,
            true,
            &vec![false; n_tracks],
        );
        if let Some(s) = &mut app.state.session {
            s.session = Some(session);
            s.analysis = Some(analysis);
            s.raw_waveform = raw_wf;
            s.is_ram_promoted = true;
        }
    }

    #[test]
    fn app_flavor_switch_and_loop_toggle_semantics() {
        let dir = temp_config_dir("flavor_loop");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new_for_test(store, hub);
        app.state.macros = MacroSettings {
            drive: 0.85,
            glue: 0.65,
            tone: -0.20,
            width: 1.30,
        };
        app.select_flavor_engine(FlavorEngine::VcaBus);
        assert_eq!(app.state.flavor_engine, FlavorEngine::VcaBus);
        assert!((app.state.macros.drive - 0.85).abs() < 1e-6);

        attach_dummy_session(&mut app);
        app.toggle_loop(48_000 * 10);
        let sess = app.state.session.as_ref().expect("session");
        assert!(sess.loop_enabled);
        let (ls, le) = sess.loop_range.expect("12s loop created");
        assert_eq!(le - ls, 48_000 * 12);

        app.toggle_loop(48_000 * 10);
        assert!(!app.state.session.as_ref().expect("session").loop_enabled);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_headless_update_renders_empty_and_loaded_frames() {
        let dir = temp_config_dir("headless_frame");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new_for_test(store, hub);
        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);

        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1360.0, 760.0),
            )),
            ..Default::default()
        };

        // Render empty state frame without panicking.
        let _ = ctx.run(raw_input.clone(), |ctx| {
            app.update_ui(ctx);
        });

        // Attach a loaded session with an active solo track and render ConfirmSolo + loaded + INFO UI.
        attach_dummy_session(&mut app);
        if let Some(sess) = &mut app.state.session {
            sess.tracks[0] = TrackUiState {
                solo: true,
                ..sess.tracks[0].clone()
            };
        }
        assert!(app.state.any_solo_active());
        app.state.export_state = ExportUiState::ConfirmSolo;
        app.info_overlay_open = true;

        let _ = ctx.run(raw_input.clone(), |ctx| {
            app.update_ui(ctx);
        });

        // Also exercise the live loading readout overlay with probe + analysis populated.
        app.info_overlay_open = false;
        app.state.loading_path = Some(PathBuf::from("/tmp/jam.tp7"));
        app.state.loading_progress = Some(ProgressEvent::determinate(
            ProgressStage::Analysis,
            0.75,
            "Analyzing stems",
        ));
        let _ = ctx.run(raw_input, |ctx| {
            app.update_ui(ctx);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_peak_hold_decay_and_min_viewport_states() {
        let dir = temp_config_dir("peak_hold_min");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new_for_test(store, hub);
        attach_dummy_session(&mut app);

        let mut tel = TelemetrySnapshot::default();
        tel.stem_peaks_l[0] = 0.8;
        tel.stem_peaks_r[0] = 0.6;
        app.update_stem_peak_holds(&tel);
        assert_eq!(app.stem_peak_holds.len(), 1);
        assert!((app.stem_peak_holds[0].0 - 0.8).abs() < 1e-6);
        assert!((app.stem_peak_holds[0].1 - 0.6).abs() < 1e-6);

        // Within hold window (< 450 ms), peak-hold stays latched when input drops.
        tel.stem_peaks_l[0] = 0.0;
        tel.stem_peaks_r[0] = 0.0;
        app.last_frame_instant = Instant::now() - Duration::from_millis(100);
        app.update_stem_peak_holds(&tel);
        assert!((app.stem_peak_holds[0].0 - 0.8).abs() < 1e-6);

        // Exhaust hold timer and decay over several steps.
        for _ in 0..8 {
            app.last_frame_instant = Instant::now() - Duration::from_millis(100);
            app.update_stem_peak_holds(&tel);
        }
        assert!(app.stem_peak_holds[0].0 < 0.8);

        // Verify min viewport (1020 x 640) renders Rendering state and collapsed drawer cleanly.
        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);
        let min_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1020.0, 640.0),
            )),
            ..Default::default()
        };
        app.state.export_state = ExportUiState::Rendering(ProgressEvent::determinate(
            ProgressStage::Precondition,
            0.5,
            "Encoding WAV",
        ));
        let _ = ctx.run(min_input.clone(), |ctx| {
            app.update_ui(ctx);
        });
        app.state.stems_drawer_open = false;
        let _ = ctx.run(min_input, |ctx| {
            app.update_ui(ctx);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_polish_pass_full_width_bottom_bar_and_rack_geometry() {
        let dir = temp_config_dir("polish_geometry");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new_for_test(store, hub);
        attach_dummy_session(&mut app);
        app.state.stems_drawer_open = true;

        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1360.0, 760.0),
            )),
            ..Default::default()
        };

        // Run 2 frames so egui panel sizes settle.
        let mut last_output = None;
        let mut center_rect = egui::Rect::NOTHING;
        for _ in 0..2 {
            last_output = Some(ctx.run(input.clone(), |ctx| {
                app.update_ui(ctx);
                center_rect = ctx.available_rect();
            }));
        }
        let output = last_output.expect("frame output");

        let bottom_bar_rect = output.shapes.iter().find_map(|clipped| {
            if let egui::epaint::Shape::Rect(r) = &clipped.shape {
                if r.fill == BG_PANEL
                    && (r.rect.width() - 1360.0).abs() < 1.0
                    && r.rect.bottom() >= 759.0
                {
                    return Some(r.rect);
                }
            }
            None
        });
        let bottom_rect = bottom_bar_rect.expect("full-width bottom_bar BG_PANEL rect");
        assert!(
            bottom_rect.height() >= 152.0,
            "bottom_bar height expected >= 152.0, got {bottom_rect:?}"
        );
        assert!(
            (center_rect.left() - STEMS_DEFAULT_WIDTH).abs() < 1.0,
            "stems_drawer width expected {STEMS_DEFAULT_WIDTH}, got {}",
            center_rect.left()
        );
        assert!(
            (center_rect.top() - 62.0).abs() < 1.0,
            "top_bar height expected 62.0, got {}",
            center_rect.top()
        );
        assert!(
            (center_rect.bottom() - bottom_rect.top()).abs() < 1.0,
            "center bottom {} should meet bottom_bar top {}",
            center_rect.bottom(),
            bottom_rect.top()
        );

        // Verify 6-track STEMS drawer never clips/paints past `bottom_bar.top()`.
        if let Some(sess) = &mut app.state.session {
            while sess.tracks.len() < 6 {
                let mut cloned = sess.tracks[0].clone();
                cloned.track_index = sess.tracks.len() + 1;
                sess.tracks.push(cloned);
            }
        }
        let multi_output = ctx.run(input.clone(), |ctx| {
            app.update_ui(ctx);
        });
        for clipped in &multi_output.shapes {
            if clipped.clip_rect.left() < center_rect.left() - 1.0
                && clipped.clip_rect.top() >= center_rect.top() - 1.0
                && clipped.clip_rect.right() <= center_rect.left() + 1.0
            {
                assert!(
                    clipped.clip_rect.bottom() <= bottom_rect.top() + 0.5,
                    "stems_drawer clip_rect {:?} overflowed bottom_bar top {}",
                    clipped.clip_rect,
                    bottom_rect.top()
                );
            }
        }

        // Exercise minimum 1020x640 viewport for clean layout without overflow.
        let min_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1020.0, 640.0),
            )),
            ..Default::default()
        };
        let min_output = ctx.run(min_input, |ctx| {
            app.update_ui(ctx);
        });
        assert!(!min_output.shapes.is_empty());

        // Exercise bypassed and looped Option 1 waveform frames.
        app.state.bypass = BypassMode::Matched;
        app.toggle_loop(48_000 * 10);
        let _ = ctx.run(input, |ctx| {
            app.update_ui(ctx);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn top_bar_never_overlaps_flavor_pills_and_presets_at_min_width() {
        let dir = temp_config_dir("top_bar_overlap");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new_for_test(store, hub);
        attach_dummy_session(&mut app);
        app.state.stems_drawer_open = true;

        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);

        for (w, h, stems_w) in [
            (1020.0_f32, 640.0_f32, STEMS_DEFAULT_WIDTH),
            (1020.0_f32, 640.0_f32, STEMS_MAX_WIDTH),
            (1060.0_f32, 680.0_f32, STEMS_DEFAULT_WIDTH),
            (1120.0_f32, 700.0_f32, STEMS_DEFAULT_WIDTH),
            (1180.0_f32, 720.0_f32, STEMS_DEFAULT_WIDTH),
        ] {
            app.stems_panel_width = stems_w;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w, h),
                )),
                ..Default::default()
            };

            let mut last_output = None;
            for _ in 0..2 {
                last_output = Some(ctx.run(input.clone(), |ctx| {
                    app.update_ui(ctx);
                }));
            }
            let output = last_output.expect("frame output");

            let mut vca_max_x: Option<f32> = None;
            let mut presets_min_x: Option<f32> = None;
            for clipped in &output.shapes {
                if let egui::epaint::Shape::Text(text_shape) = &clipped.shape {
                    if text_shape.pos.y < 62.0 {
                        let txt = text_shape.galley.text();
                        let bounds = text_shape.galley.rect.translate(text_shape.pos.to_vec2());
                        if txt == "VCA BUS" {
                            vca_max_x = Some(bounds.max.x);
                        } else if txt == "PRESETS" {
                            presets_min_x = Some(bounds.min.x);
                        }
                    }
                }
            }

            let vca_x = vca_max_x.expect("VCA BUS text in top_bar");
            let pre_x = presets_min_x.expect("PRESETS text in top_bar");
            assert!(
                vca_x + 4.0 <= pre_x,
                "VCA BUS ({vca_x}) overlapped PRESETS ({pre_x}) at {w}x{h} (stems_w={stems_w})"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn track_strip_layout_centers_mid_controls_and_aligns_trk_with_ms() {
        // 1. Pure geometry check across min/default/max drawer widths:
        //    visual gap (VU right -> M left) matches visual gap (S right -> TRIM dial left).
        const TRIM_DIAL_LEFT_INSET: f32 = 33.0 - 38.0 * 0.45; // 15.9 px inside 66 px right_col
        for drawer_w in [STEMS_MIN_WIDTH, STEMS_DEFAULT_WIDTH, STEMS_MAX_WIDTH] {
            let content_w = drawer_w - 28.0;
            let layout = TrackStripLayout::compute(egui::vec2(content_w, 84.0));
            let visual_left_gap = layout.gap_left;
            let visual_right_gap = layout.gap_right + TRIM_DIAL_LEFT_INSET;
            assert!(
                (visual_left_gap - visual_right_gap).abs() < 0.5,
                "mid column not centered at drawer_w={drawer_w}: left={visual_left_gap}, right={visual_right_gap}"
            );
            assert_eq!(layout.mid_col_w, 52.0);
            assert_eq!(layout.top_row_h, 20.0);
        }
        assert_eq!(
            TrackStripLayout::left_stack_height(),
            TrackStripLayout::MID_STACK_H,
            "left column stack (header + meter + quick info) must match middle column height without inflating strip"
        );

        // Quick info formatting tiers: silent, narrow, default, wide.
        let mut sample_track = TrackUiState {
            track_index: 1,
            name: "TRK 01".to_owned(),
            is_stereo: true,
            is_silent: false,
            auto_trim_db: 2.4,
            crest_factor_db: 12.1,
            gated_rms_dbfs: -18.4,
            auto_tame_recommended: false,
            trim_db: 0.0,
            pan: 0.0,
            tame: false,
            mute: false,
            solo: false,
            polarity_invert: false,
            rumble_cut: false,
            user_touched: false,
        };
        assert_eq!(format_track_quick_info(&sample_track, 120.0), "ST · -18 dB · CF 12");
        assert_eq!(format_track_quick_info(&sample_track, 150.0), "ST · -18.4 dB · CF 12.1");
        assert_eq!(
            format_track_quick_info(&sample_track, 220.0),
            "ST · -18.4 dB · CF 12.1 · AUTO +2.4"
        );
        sample_track.is_stereo = false;
        sample_track.is_silent = true;
        assert_eq!(format_track_quick_info(&sample_track, 150.0), "MONO · SILENT");

        // 2. Headless rendered frame check: `TRK 01` and `M`/`S` share the exact vertical center.
        let dir = temp_config_dir("track_strip_align");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);
        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);
        let mut app = RoughCutApp::new_for_test(store, hub);
        attach_dummy_session(&mut app);
        app.state.stems_drawer_open = true;

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 820.0),
            )),
            ..Default::default()
        };
        let mut last_output = None;
        for _ in 0..2 {
            last_output = Some(ctx.run(input.clone(), |ctx| {
                app.update_ui(ctx);
            }));
        }
        let output = last_output.expect("frame output");

        // Embossed `TRK 01` emits 3 text passes (-0.5, +1.0, 0.0); take the middle (primary) y.
        let mut trk_ys = Vec::new();
        let mut m_y: Option<f32> = None;
        let mut s_y: Option<f32> = None;
        for clipped in &output.shapes {
            if let egui::epaint::Shape::Text(text_shape) = &clipped.shape {
                if text_shape.pos.x < STEMS_DEFAULT_WIDTH && text_shape.pos.y > 60.0 {
                    let txt = text_shape.galley.text();
                    let bounds = text_shape.galley.rect.translate(text_shape.pos.to_vec2());
                    if txt == "TRK 01" {
                        trk_ys.push(bounds.center().y);
                    } else if txt == "M" && m_y.is_none() {
                        m_y = Some(bounds.center().y);
                    } else if txt == "S" && s_y.is_none() {
                        s_y = Some(bounds.center().y);
                    }
                }
            }
        }

        assert_eq!(trk_ys.len(), 3, "expected 3 recessed passes for TRK 01");
        trk_ys.sort_by(f32::total_cmp);
        let trk_center_y = trk_ys[1];
        let m_center_y = m_y.expect("M button text in stems drawer");
        let s_center_y = s_y.expect("S button text in stems drawer");
        assert!(
            (trk_center_y - m_center_y).abs() < 1.0,
            "TRK 01 center_y ({trk_center_y}) should align with M ({m_center_y})"
        );
        assert!(
            (trk_center_y - s_center_y).abs() < 1.0,
            "TRK 01 center_y ({trk_center_y}) should align with S ({s_center_y})"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn footer_vu_meter_symmetry_and_face_markings() {
        let dir = temp_config_dir("footer_vu_symmetry");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);
        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);
        let mut app = RoughCutApp::new_for_test(store, hub);
        attach_dummy_session(&mut app);

        let screen_h = 820.0_f32;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, screen_h),
            )),
            ..Default::default()
        };

        let mut last_output = None;
        for _ in 0..2 {
            last_output = Some(ctx.run(input.clone(), |ctx| {
                app.update_ui(ctx);
            }));
        }
        let output = last_output.expect("frame output");

        let footer_top = screen_h - 156.0;
        let bezel_fill = egui::Color32::from_rgb(0x13, 0x15, 0x19);
        let mut bezel_rect_found: Option<egui::Rect> = None;
        let mut saw_gain_reduction_caption = false;
        let mut saw_db = false;
        let mut saw_gr = false;
        let mut saw_300ms = false;
        let mut saw_lim = false;
        let mut saw_ceil = false;
        let mut saw_out = false;

        for clipped in &output.shapes {
            match &clipped.shape {
                egui::epaint::Shape::Rect(rect_shape)
                    if rect_shape.rect.top() > footer_top
                        && (rect_shape.rect.width() - 260.0).abs() < 0.5
                        && (rect_shape.rect.height() - 136.0).abs() < 0.5
                        && rect_shape.fill == bezel_fill =>
                {
                    bezel_rect_found = Some(rect_shape.rect);
                }
                egui::epaint::Shape::Text(text_shape) if text_shape.pos.y > footer_top => {
                    let txt = text_shape.galley.text();
                    if txt == "GAIN REDUCTION" {
                        saw_gain_reduction_caption = true;
                    } else if txt == "dB" {
                        saw_db = true;
                    } else if txt == "GR" {
                        saw_gr = true;
                    } else if txt == "300 ms" {
                        saw_300ms = true;
                    } else if txt == "LIM" {
                        saw_lim = true;
                    } else if txt.starts_with("CEIL ") {
                        saw_ceil = true;
                    } else if txt.starts_with("OUT ") {
                        saw_out = true;
                    }
                }
                _ => {}
            }
        }

        let bezel_rect = bezel_rect_found.expect("full-height 260x136 VU bezel rect in footer");
        let top_margin = bezel_rect.top() - footer_top;
        let bottom_margin = screen_h - bezel_rect.bottom();
        assert!(
            (top_margin - 10.0).abs() <= 1.0 && (bottom_margin - 10.0).abs() <= 1.0,
            "VU bezel should have symmetric ~10 px footer margins (top={top_margin}, bottom={bottom_margin})"
        );

        assert!(
            !saw_gain_reduction_caption,
            "did not expect external 'GAIN REDUCTION' caption beneath VU meter"
        );
        assert!(saw_db, "expected 'dB' unit in footer VU meter");
        assert!(saw_gr, "expected internal 'GR' label in footer VU meter");
        assert!(saw_300ms, "expected '300 ms' marking in footer VU meter");
        assert!(saw_lim, "expected 'LIM' marking in footer VU meter");
        assert!(saw_ceil, "expected 'CEIL ...' marking in footer VU meter");
        assert!(saw_out, "expected 'OUT ...' marking in footer VU meter");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn player_layout_renders_at_min_viewport_and_master_gates_render_while_analyzing() {
        use roughcut_core::config::UiMode;
        use roughcut_core::ingest::{SessionMetadata, SessionProbe, SourceKind, TrackProbe};

        let dir = std::env::temp_dir().join(format!(
            "roughcut_player_layout_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ConfigStore::resolve(Some(&dir)).expect("config store");
        let hub = FileOpenHub::new_with_cli_arg(None);
        let mut app = RoughCutApp::new_for_test(store, hub);

        let probe = SessionProbe {
            source_path: dir.join("jam.wav"),
            source_kind: SourceKind::WavFile,
            name: "jam".to_owned(),
            metadata: SessionMetadata {
                sample_rate: 48_000,
                bit_depth: 24,
                num_frames: 48_000 * 10,
                bpm_acid: None,
                bpm_detected: None,
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks: vec![
                TrackProbe {
                    track_index: 1,
                    source_channels: (1, 1),
                    name: "Kick".to_owned(),
                    is_stereo: false,
                    is_silent: Some(false),
                    peak_dbfs: Some(-6.0),
                    rms_dbfs: Some(-18.0),
                },
                TrackProbe {
                    track_index: 2,
                    source_channels: (2, 3),
                    name: "Keys".to_owned(),
                    is_stereo: true,
                    is_silent: Some(false),
                    peak_dbfs: Some(-4.0),
                    rms_dbfs: Some(-16.0),
                },
            ],
        };
        let resolved = app.state.build_resolved_config(false).expect("resolved");
        app.state.apply_probed_session(
            probe,
            1024,
            dir.join("jam.roughcut.toml"),
            false,
            roughcut_core::config::MetadataOverrides::default(),
            &[0.0, 0.0],
            &[false, false],
            resolved,
            false,
            &[false, false],
        );

        let ctx = egui::Context::default();
        // 1. `PLAYER` mode at 640x480 renders cleanly with PLAYER/MASTER toggle and STEMS mixer.
        app.set_ui_mode(&ctx, UiMode::Player);
        assert_eq!(app.state.ui_mode, UiMode::Player);
        let raw_player = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(640.0, 480.0),
            )),
            ..Default::default()
        };
        let out_player = ctx.run(raw_player, |ctx| app.update_ui(ctx));
        let mut texts = Vec::new();
        fn collect_texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(ts) => out.push(ts.galley.text().to_owned()),
                egui::Shape::Vec(children) => {
                    for ch in children {
                        collect_texts(ch, out);
                    }
                }
                _ => {}
            }
        }
        for clipped in &out_player.shapes {
            collect_texts(&clipped.shape, &mut texts);
        }
        assert!(texts.iter().any(|t| t.contains("PLAYER")), "expected PLAYER toggle");
        assert!(texts.iter().any(|t| t.contains("MASTER")), "expected MASTER toggle");
        assert!(texts.iter().any(|t| t.contains("Kick")), "expected Kick track row in PLAYER stacked mixer");

        // 2. `MASTER` mode while `analysis` is `None` shows `Analyzing…` on the disabled render button.
        app.set_ui_mode(&ctx, UiMode::Master);
        let mk_master_input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1280.0, 720.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(mk_master_input(), |ctx| app.update_ui(ctx));
        let out_master = ctx.run(mk_master_input(), |ctx| app.update_ui(ctx));
        let mut master_texts = Vec::new();
        for clipped in &out_master.shapes {
            collect_texts(&clipped.shape, &mut master_texts);
        }
        assert!(
            master_texts
                .iter()
                .any(|t| t.to_ascii_uppercase().contains("ANALYZING")),
            "expected MASTER [ RENDER ] button to show Analyzing… while analysis is pending (got: {master_texts:?})"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bypass_changes_clear_stale_exports_and_preserve_active_renders() {
        use roughcut_core::dsp::{SessionAnalysis, StereoSumMetrics};
        use roughcut_core::export::ExportReport;

        let dir = std::env::temp_dir().join(format!("roughcut_bypass_test_{}", std::process::id()));
        let store = ConfigStore::resolve(Some(&dir)).expect("config store");
        let mut app = RoughCutApp::new_for_test(store, FileOpenHub::new_with_cli_arg(None));
        let report = ExportReport {
            output_dir: dir.clone(),
            artifacts: Vec::new(),
            analysis: SessionAnalysis {
                stems: Vec::new(),
                raw_sum_lufs: -14.0,
                raw_sum_rms_dbfs: -14.0,
                raw_sum_peak_dbfs: -1.0,
                raw_sum_crest_factor_db: 13.0,
                top_energy_timestamps_sec: Vec::new(),
            },
            sum_metrics: StereoSumMetrics {
                integrated_lufs: -14.0,
                gated_rms_dbfs: -14.0,
                peak_dbfs: -1.0,
                crest_factor_db: 13.0,
            },
            auto_calibrate_gain_db: 0.0,
            max_flavor_gr_db: 0.0,
            avg_flavor_gr_db: 0.0,
        };
        app.finish_export(BypassMode::Off, Ok(report.clone()));
        app.set_bypass_mode(BypassMode::Off);
        assert!(matches!(app.state.export_state, ExportUiState::Done(_)));
        app.set_bypass_mode(BypassMode::Raw);
        assert!(matches!(app.state.export_state, ExportUiState::Idle));

        app.state.export_state = ExportUiState::Failed("stale error".to_owned());
        app.set_bypass_mode(BypassMode::Matched);
        assert!(matches!(app.state.export_state, ExportUiState::Idle));

        app.state.export_state = ExportUiState::Rendering(ProgressEvent::indeterminate(
            ProgressStage::Precondition,
            "Rendering",
        ));
        app.set_bypass_mode(BypassMode::Off);
        assert!(matches!(app.state.export_state, ExportUiState::Rendering(_)));
        app.finish_export(BypassMode::Matched, Ok(report.clone()));
        assert!(matches!(app.state.export_state, ExportUiState::Idle));
        assert_eq!(app.state.status_toast, Some(("MATCH export complete".to_owned(), false)));

        app.state.export_state = ExportUiState::Rendering(ProgressEvent::indeterminate(
            ProgressStage::Precondition,
            "Rendering",
        ));
        app.set_bypass_mode(BypassMode::Raw);
        app.set_bypass_mode(BypassMode::Off);
        app.finish_export(BypassMode::Off, Ok(report));
        assert!(matches!(app.state.export_state, ExportUiState::Done(_)));

        app.finish_export(BypassMode::Raw, Err("disk full".to_owned()));
        assert!(matches!(app.state.export_state, ExportUiState::Idle));
        assert_eq!(app.state.status_toast, Some(("RAW export failed: disk full".to_owned(), true)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mode_scoped_shortcuts_isolate_player_and_master() {
        use roughcut_core::config::UiMode;
        use roughcut_core::ingest::{SessionMetadata, SessionProbe, SourceKind, TrackProbe};

        let dir = std::env::temp_dir().join(format!(
            "roughcut_shortcuts_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ConfigStore::resolve(Some(&dir)).expect("config store");
        let hub = FileOpenHub::new_with_cli_arg(None);
        let mut app = RoughCutApp::new_for_test(store, hub);
        let probe = SessionProbe {
            source_path: dir.join("s.wav"),
            source_kind: SourceKind::WavFile,
            name: "s".to_owned(),
            metadata: SessionMetadata {
                sample_rate: 48_000,
                bit_depth: 24,
                num_frames: 48_000 * 30,
                bpm_acid: None,
                bpm_detected: None,
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks: vec![TrackProbe {
                track_index: 1,
                source_channels: (1, 1),
                name: "Vox".to_owned(),
                is_stereo: false,
                is_silent: Some(false),
                peak_dbfs: None,
                rms_dbfs: None,
            }],
        };
        let resolved = app.state.build_resolved_config(false).expect("resolved");
        app.state.apply_probed_session(
            probe,
            100,
            dir.join("s.roughcut.toml"),
            false,
            roughcut_core::config::MetadataOverrides::default(),
            &[0.0],
            &[false],
            resolved,
            true,
            &[false],
        );

        let key_event = |key: egui::Key, shift: bool| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                shift,
                ..Default::default()
            },
        };

        let ctx = egui::Context::default();
        app.set_ui_mode(&ctx, UiMode::Player);

        // In PLAYER: `Num1` mutes track 1 (scheduling calibration & resetting Done badge),
        // `Shift+Num1` solos track 1, `B` is ignored.
        app.state.export_state = ExportUiState::Failed("stale error".to_owned());
        let mut inp = egui::RawInput::default();
        inp.events.push(key_event(egui::Key::Num1, false));
        inp.events.push(key_event(egui::Key::B, false));
        let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
        assert!(app.state.session.as_ref().unwrap().tracks[0].mute);
        assert_eq!(
            app.state.bypass,
            BypassMode::Off,
            "`B` must be ignored in PLAYER mode"
        );
        assert!(app.workers.is_calibration_pending(), "PLAYER mute must schedule calibration");
        assert!(matches!(app.state.export_state, ExportUiState::Idle), "PLAYER mute must reset Done export badge");

        let mut inp = egui::RawInput::default();
        inp.modifiers.shift = true;
        inp.events.push(egui::Event::Key {
            key: egui::Key::Num1,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: egui::Modifiers {
                shift: true,
                ..Default::default()
            },
        });
        inp.events.push(key_event(egui::Key::Num1, true));
        inp.events.push(key_event(egui::Key::B, true));
        let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
        assert!(app.state.session.as_ref().unwrap().tracks[0].solo);
        assert_eq!(
            app.state.bypass,
            BypassMode::Off,
            "`Shift+B` must be ignored in PLAYER mode"
        );

        // In MASTER: `Num2` selects Tube60 and `B` toggles Off <-> Matched without muting track 1.
        app.set_ui_mode(&ctx, UiMode::Master);
        let mut inp = egui::RawInput::default();
        inp.events.push(key_event(egui::Key::Num2, false));
        inp.events.push(key_event(egui::Key::B, false));
        let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
        assert_eq!(app.state.flavor_engine, FlavorEngine::Tube60);
        assert_eq!(app.state.bypass, BypassMode::Matched);

        // `Shift+B` switches Matched -> Raw.
        let mut tracks = std::array::from_fn(|_| Default::default());
        app.state.export_state = ExportUiState::Failed("stale error".to_owned());
        let mut inp = egui::RawInput::default();
        inp.modifiers.shift = true;
        inp.events.push(key_event(egui::Key::B, true));
        let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
        assert_eq!(app.state.bypass, BypassMode::Raw);
        assert_eq!(app.audio_engine.shared().read_into(&mut tracks).bypass, BypassMode::Raw);
        assert!(matches!(app.state.export_state, ExportUiState::Idle));

        // `B` switches Raw -> Matched.
        let mut inp = egui::RawInput::default();
        inp.events.push(key_event(egui::Key::B, false));
        let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
        assert_eq!(app.state.bypass, BypassMode::Matched);
        assert_eq!(app.audio_engine.shared().read_into(&mut tracks).bypass, BypassMode::Matched);

        // `B` again toggles Matched -> Off.
        let mut inp = egui::RawInput::default();
        inp.events.push(key_event(egui::Key::B, false));
        let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
        assert_eq!(app.state.bypass, BypassMode::Off);

        // `Shift+B` toggles Off -> Raw -> Off.
        let mut inp = egui::RawInput::default();
        inp.modifiers.shift = true;
        inp.events.push(key_event(egui::Key::B, true));
        let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
        assert_eq!(app.state.bypass, BypassMode::Raw);

        let mut inp = egui::RawInput::default();
        inp.modifiers.shift = true;
        inp.events.push(key_event(egui::Key::B, true));
        let _ = ctx.run(inp, |ctx| app.update_ui(ctx));
        assert_eq!(app.state.bypass, BypassMode::Off);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_menu_refreshes_devices_on_first_open() {
        fn collect_text_entries(shape: &egui::Shape, out: &mut Vec<(egui::Rect, String)>) {
            match shape {
                egui::Shape::Text(ts) => {
                    out.push((
                        egui::Rect::from_min_size(ts.pos, ts.galley.size()),
                        ts.galley.text().to_owned(),
                    ));
                }
                egui::Shape::Vec(children) => {
                    for child in children {
                        collect_text_entries(child, out);
                    }
                }
                _ => {}
            }
        }

        fn click_at(pos: egui::Pos2) -> egui::RawInput {
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1360.0, 820.0),
                )),
                events: vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            }
        }

        fn frame_input() -> egui::RawInput {
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1360.0, 820.0),
                )),
                ..Default::default()
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "roughcut_audio_menu_refresh_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ConfigStore::resolve(Some(&dir)).expect("config store");
        let mut app = RoughCutApp::new_for_test(store, FileOpenHub::new_with_cli_arg(None));

        // Simulate hot-plugging DX3 Pro+ after app startup.
        app.audio_engine.set_test_output_devices(vec![
            AudioOutputDeviceInfo {
                id: "coreaudio:builtin".to_owned(),
                name: "Built-in Output".to_owned(),
                is_default: true,
            },
            AudioOutputDeviceInfo {
                id: "coreaudio:dx3".to_owned(),
                name: "DX3 Pro+".to_owned(),
                is_default: false,
            },
        ]);
        assert_eq!(
            app.audio_engine.test_list_output_devices_calls(),
            0,
            "startup must not enumerate output devices before AUDIO opens"
        );

        let ctx = egui::Context::default();
        // Settle layout and locate the AUDIO menu button.
        let mut audio_pos = None;
        for _ in 0..2 {
            let out = ctx.run(frame_input(), |ctx| app.update_ui(ctx));
            let mut entries = Vec::new();
            for s in &out.shapes {
                collect_text_entries(&s.shape, &mut entries);
            }
            if let Some((rect, _)) = entries.into_iter().find(|(_, text)| text == "AUDIO") {
                audio_pos = Some(rect.center());
            }
        }
        let audio_pos = audio_pos.expect("AUDIO menu button must be visible");

        // Open AUDIO menu: DX3 Pro+ must appear on the first open frame, calling list_output_devices once.
        let out_open = ctx.run(click_at(audio_pos), |ctx| app.update_ui(ctx));
        let mut entries = Vec::new();
        for s in &out_open.shapes {
            collect_text_entries(&s.shape, &mut entries);
        }
        // In egui bar menus, clicking opens the popup on the next immediate repaint frame.
        let out_open = if entries.iter().any(|(_, t)| t == "DX3 Pro+") {
            out_open
        } else {
            ctx.run(frame_input(), |ctx| app.update_ui(ctx))
        };
        let mut entries = Vec::new();
        for s in &out_open.shapes {
            collect_text_entries(&s.shape, &mut entries);
        }
        let dx3_pos = entries
            .iter()
            .find(|(_, t)| t == "DX3 Pro+")
            .map(|(rect, _)| rect.center())
            .unwrap_or_else(|| {
                panic!(
                    "DX3 Pro+ must appear on first AUDIO menu open; got: {:?}",
                    entries.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>()
                )
            });
        assert_eq!(
            app.audio_engine.test_list_output_devices_calls(),
            1,
            "list_output_devices must be called exactly once when AUDIO opens"
        );

        // Staying open across subsequent frames must not re-query devices.
        let _ = ctx.run(frame_input(), |ctx| app.update_ui(ctx));
        assert_eq!(
            app.audio_engine.test_list_output_devices_calls(),
            1,
            "list_output_devices must not be re-called while AUDIO remains open"
        );

        // Click DX3 Pro+ row: must pass dev.id (not dev.name) and close the menu.
        let _ = ctx.run(click_at(dx3_pos), |ctx| app.update_ui(ctx));
        let _ = ctx.run(frame_input(), |ctx| app.update_ui(ctx));
        assert_eq!(app.audio_engine.selected_device_id(), Some("coreaudio:dx3"));

        // Hot-plug a second DAC and reopen AUDIO.
        app.audio_engine.set_test_output_devices(vec![
            AudioOutputDeviceInfo {
                id: "coreaudio:builtin".to_owned(),
                name: "Built-in Output".to_owned(),
                is_default: true,
            },
            AudioOutputDeviceInfo {
                id: "coreaudio:dx3".to_owned(),
                name: "DX3 Pro+".to_owned(),
                is_default: false,
            },
            AudioOutputDeviceInfo {
                id: "coreaudio:dac2".to_owned(),
                name: "Studio Monitor DAC".to_owned(),
                is_default: false,
            },
        ]);

        let out_reopen = ctx.run(click_at(audio_pos), |ctx| app.update_ui(ctx));
        let mut entries = Vec::new();
        for s in &out_reopen.shapes {
            collect_text_entries(&s.shape, &mut entries);
        }
        let out_reopen = if entries.iter().any(|(_, t)| t == "Studio Monitor DAC") {
            out_reopen
        } else {
            ctx.run(frame_input(), |ctx| app.update_ui(ctx))
        };
        let mut entries = Vec::new();
        for s in &out_reopen.shapes {
            collect_text_entries(&s.shape, &mut entries);
        }
        assert!(
            entries.iter().any(|(_, t)| t == "Studio Monitor DAC"),
            "newly connected DAC must appear on first AUDIO reopen frame"
        );
        assert_eq!(
            app.audio_engine.test_list_output_devices_calls(),
            2,
            "list_output_devices must be called once more on reopen"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_flavor_switch_during_streaming_load_never_restarts_waveform_progress() {
        let dir = temp_config_dir("first_flavor_switch_progress");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new_for_test(store, hub);
        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);

        // Attach a probed streaming-only session (`sess.session = None`, `sess.analysis = None`),
        // simulating the window immediately after opening a > 15 min session while Pass 1 runs.
        attach_dummy_session(&mut app);
        let analysis = {
            let sess = app.state.session.as_mut().expect("session");
            let an = sess.analysis.take().expect("analysis");
            sess.session = None;
            sess.is_ram_promoted = false;
            sess.processed_waveform = None;
            sess.processed_waveform_ready_bins = 0;
            an
        };

        // User switches Flavor the first time while Pass 1 is still running (or while calibration runs).
        app.select_flavor_engine(FlavorEngine::Tube60);
        // Wait past the 300 ms waveform debounce window before Pass 1 completes.
        std::thread::sleep(Duration::from_millis(320));

        // Now Pass 1 finishes (`AnalysisReady`) on the streaming-only session (`!has_ram`).
        let load_gen = app.workers.test_load_generation();
        let total_frames = app.state.session.as_ref().unwrap().total_frames();
        app.workers
            .test_tx()
            .send(WorkerEvent::AnalysisReady {
                generation: load_gen,
                analysis,
                total_frames,
            })
            .expect("send AnalysisReady");

        let frame_input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 760.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(frame_input(), |ctx| app.update_ui(ctx));

        // While streaming calibration is still pending (`is_calibration_pending() == true`),
        // processed waveform MUST NOT launch prematurely (otherwise it reaches ~45% and restarts
        // from 0% when CalibrationReady arrives!).
        assert!(
            app.workers.is_calibration_active(false),
            "streaming calibration should be active immediately after AnalysisReady"
        );
        assert!(
            !app.workers.test_waveform_in_flight(),
            "processed waveform launched prematurely while calibration was still pending — will hit ~45% and restart on CalibrationReady!"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn master_stem_strip_labels_never_overlap_vertically() {
        let dir = temp_config_dir("stem_strip_no_overlap");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new_for_test(store, hub);
        app.state.ui_mode = roughcut_core::config::UiMode::Master;
        app.state.stems_drawer_open = true;
        attach_dummy_session(&mut app);
        if let Some(sess) = &mut app.state.session {
            let mut trk2 = sess.tracks[0].clone();
            trk2.track_index = 2;
            trk2.name = "Bass".to_owned();
            sess.tracks.push(trk2);
        }

        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1020.0, 640.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(raw_input.clone(), |ctx| app.update_ui(ctx));
        let out = ctx.run(raw_input, |ctx| app.update_ui(ctx));

        fn collect_text(shape: &egui::Shape, out: &mut Vec<(egui::Rect, String)>) {
            match shape {
                egui::Shape::Text(t) => out.push((t.visual_bounding_rect(), t.galley.text().to_owned())),
                egui::Shape::Vec(v) => {
                    for s in v {
                        collect_text(s, out);
                    }
                }
                _ => {}
            }
        }
        let mut entries = Vec::new();
        for s in &out.shapes {
            collect_text(&s.shape, &mut entries);
        }
        let trk_y = |code: &str| {
            entries
                .iter()
                .filter(|(r, t)| r.left() < STEMS_MAX_WIDTH && t == code)
                .map(|(r, _)| r.top())
                .next()
        };
        if let (Some(y1), Some(y2)) = (trk_y("TRK 01"), trk_y("TRK 02")) {
            assert!(
                y2 - y1 >= 100.0,
                "adjacent stem strips must stay separated without vertical overlap: y1={y1}, y2={y2}"
            );
        } else {
            panic!("expected TRK 01 and TRK 02 in MASTER stems drawer");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
