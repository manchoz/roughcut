//! Native GPU-accelerated GUI controller (`eframe::App`) for Rough/Cut.

use crate::audio::{AudioEngine, AudioOutputDeviceInfo, TelemetrySnapshot};
use crate::platform::{
    copy_files_to_clipboard, normalize_session_open_path, pick_folder_path, pick_session_path,
    reveal_in_file_manager, supports_unified_session_picker, FileOpenHub,
};
use crate::state::{AppState, ExportUiState, RecentSessionMeta};
use crate::theme::{
    blend_color, flavor_accent, paint_dark_anodized_panel, paint_recessed_groove_h,
    paint_recessed_groove_v, with_alpha, AMBER_LED, BG_CHASSIS, BG_HEADER, BG_PANEL, BG_RECESS,
    BORDER_DARK, BORDER_SUBTLE, CLIP_RED, KNOB_GLUE, STEM_EDGE_ACTIVE, TEXT_ENGRAVED, TEXT_MUTED,
    TEXT_PRIMARY,
};
use crate::widgets::{
    draw_ab_bypass_switch, draw_empty_oscilloscope_grid, draw_flavor_toggle_pill,
    draw_gr_vu_meter, draw_hardware_menu_button, draw_metallic_render_button,
    draw_stem_horizontal_stereo_meter, draw_waveform_overview, RotaryKnob, VuMeterInput,
    WaveformAction, WaveformViewProps,
};
use crate::workers::{WorkerEvent, WorkerManager, CALIBRATION_DEBOUNCE_MS};
use roughcut_core::config::{ConfigStore, ExportFormat, FlavorEngine};
use roughcut_core::dsp::{flavor_engine_index, SessionAnalysis};
use roughcut_core::ingest::{SessionProbe, SourceKind};
use roughcut_core::progress::{ProgressEvent, ProgressStage};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DEFAULT_LOOP_SECONDS: f64 = 12.0;
const STEMS_DEFAULT_WIDTH: f32 = 316.0;
const STEMS_MIN_WIDTH: f32 = 296.0;
const STEMS_MAX_WIDTH: f32 = 360.0;
const PEAK_HOLD_SECONDS: f32 = 0.45;
const PEAK_RELEASE_DECAY_RATE: f32 = 4.5;
const ACTION_STACK_W: f32 = 224.0;

/// Primary native application controller integrating live `cpal` playback, background workers,
/// and the anodized dark hardware-rack `egui` interface.
pub struct RoughCutApp {
    state: AppState,
    audio_engine: AudioEngine,
    workers: WorkerManager,
    file_open_hub: FileOpenHub,
    cached_devices: Vec<AudioOutputDeviceInfo>,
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
    recent_probe_requested: bool,
    show_raw_outline: bool,
}

impl RoughCutApp {
    /// Creates a new [`RoughCutApp`] wired to `store` and `file_open_hub`.
    #[must_use]
    pub fn new(store: ConfigStore, file_open_hub: FileOpenHub) -> Self {
        let state = AppState::new(store);
        let audio_engine = AudioEngine::new();
        {
            let shared = audio_engine.shared();
            shared.set_flavor(state.flavor_engine);
            shared.set_macros(state.macros);
            shared.set_bypass(state.bypass);
            shared.set_ceiling_dbtp(state.active_preview_ceiling_dbtp());
            shared.set_monitor_gain_db(state.monitor_gain_db);
        }
        let cached_devices = audio_engine.list_output_devices();

        Self {
            state,
            audio_engine,
            workers: WorkerManager::new(),
            file_open_hub,
            cached_devices,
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
            recent_probe_requested: false,
            show_raw_outline: true,
        }
    }

    fn open_session_path(&mut self, path: PathBuf, ctx: &egui::Context) {
        let path = normalize_session_open_path(path);
        self.audio_engine.set_playing(false);
        self.state.status_toast = None;
        self.state.loading_path = Some(path.clone());
        self.state.loading_progress = Some(ProgressEvent::indeterminate(
            ProgressStage::Ingest,
            "Loading session",
        ));
        self.state.loading_probe = None;
        self.state.loading_size_bytes = None;
        self.state.loading_analysis = None;
        self.info_overlay_open = false;
        self.workers
            .spawn_load_session(path, self.state.store.clone(), ctx.clone());
    }

    fn open_session_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = pick_session_path() {
            self.open_session_path(path, ctx);
        }
    }

    fn open_folder_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = pick_folder_path() {
            self.open_session_path(path, ctx);
        }
    }

    fn select_flavor_engine(&mut self, engine: FlavorEngine) {
        self.state.select_flavor_engine(engine);
        self.audio_engine.shared().set_flavor(engine);
        self.reset_done_export_state();
        if self.state.session.is_some() {
            self.workers.schedule_processed_waveform();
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
                    self.workers.schedule_processed_waveform();
                }
            }
            Err(err) => {
                self.state.status_toast = Some((format!("Flavor preset error: {err}"), true));
            }
        }
    }

    fn apply_setup_profile(&mut self, name: Option<&str>) {
        match self.state.apply_setup_profile(name) {
            Ok(()) => {
                let tracks = self.state.live_track_params();
                self.audio_engine.shared().set_tracks(&tracks);
                self.reset_done_export_state();
                if self.state.session.is_some() {
                    self.workers.schedule_calibration(CALIBRATION_DEBOUNCE_MS);
                    self.workers.schedule_processed_waveform();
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

    fn select_output_device(&mut self, device_name: Option<String>) {
        let resolved_res = if self.state.session.is_some() {
            Some(self.state.build_resolved_config(false))
        } else {
            None
        };
        let ceiling = self.state.active_preview_ceiling_dbtp();

        let res = match (&self.state.session, resolved_res) {
            (Some(sess), Some(Ok(ref resolved))) => self.audio_engine.select_output_device(
                device_name,
                Some((
                    &sess.session,
                    &sess.analysis,
                    sess.calibration,
                    resolved,
                    ceiling,
                )),
            ),
            (Some(_), Some(Err(err))) => {
                self.state.status_toast = Some((format!("Audio config error: {err}"), true));
                return;
            }
            _ => self.audio_engine.select_output_device(device_name, None),
        };

        if let Err(err) = res {
            self.state.status_toast = Some((format!("Audio device error: {err}"), true));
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
                let sr = sess.session.metadata.sample_rate.max(1);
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
            self.workers.schedule_processed_waveform();
        }

        let Some(session_arc) = self.state.session.as_ref().map(|s| Arc::clone(&s.session)) else {
            return;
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
        self.workers
            .spawn_export(session_arc, resolved, self.state.bypass, ctx.clone());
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
                WorkerEvent::LoadProgress { event, .. } => {
                    self.state.loading_progress = Some(event);
                }
                WorkerEvent::LoadProbe {
                    probe, size_bytes, ..
                } => {
                    self.state.loading_probe = Some(*probe);
                    self.state.loading_size_bytes = Some(size_bytes);
                }
                WorkerEvent::LoadAnalysis { analysis, .. } => {
                    self.state.loading_analysis = Some(analysis);
                }
                WorkerEvent::RecentMetaReady { path, meta } => {
                    self.state.recent_meta.insert(path, meta);
                }
                WorkerEvent::SessionLoaded { result, .. } => match result {
                    Ok(bundle) => {
                        let source_path = bundle.session.source_path.clone();
                        self.state.record_recent_session(source_path.clone());
                        let duration_sec = if bundle.session.metadata.sample_rate > 0 {
                            Some(
                                bundle.session.metadata.num_frames as f64
                                    / f64::from(bundle.session.metadata.sample_rate),
                            )
                        } else {
                            None
                        };
                        self.state.recent_meta.insert(
                            source_path,
                            RecentSessionMeta {
                                exists: true,
                                size_bytes: bundle.size_bytes,
                                has_sidecar: bundle.has_sidecar,
                                source_kind: Some(bundle.session.source_kind),
                                sample_rate: Some(bundle.session.metadata.sample_rate),
                                bit_depth: Some(bundle.session.metadata.bit_depth),
                                duration_sec,
                                track_count: Some(bundle.session.tracks.len()),
                                bpm: bundle
                                    .session
                                    .metadata
                                    .bpm_acid
                                    .or(bundle.session.metadata.bpm_detected),
                            },
                        );
                        let peak1_frame = self.state.load_session_bundle(
                            Arc::clone(&bundle.session),
                            bundle.probe,
                            bundle.size_bytes,
                            bundle.analysis.clone(),
                            bundle.resolved_config.clone(),
                            bundle.sidecar_path,
                            bundle.has_sidecar,
                            bundle.raw_waveform,
                            bundle.calibration,
                        );
                        self.stem_peak_holds.clear();
                        self.stem_peak_hold_timers.clear();
                        let ceiling = self.state.active_preview_ceiling_dbtp();
                        if let Err(err) = self.audio_engine.load_session(
                            bundle.session,
                            &bundle.analysis,
                            bundle.calibration,
                            &bundle.resolved_config,
                            ceiling,
                            peak1_frame,
                        ) {
                            self.state.status_toast = Some((format!("Audio engine: {err}"), true));
                        }
                        let shared = self.audio_engine.shared();
                        shared.set_bypass(self.state.bypass);
                        shared.set_monitor_gain_db(self.state.monitor_gain_db);
                        self.workers.schedule_processed_waveform();
                    }
                    Err(err) => {
                        self.state.loading_path = None;
                        self.state.loading_progress = None;
                        self.state.loading_probe = None;
                        self.state.loading_size_bytes = None;
                        self.state.loading_analysis = None;
                        self.state.status_toast =
                            Some((format!("Failed to load session: {err}"), true));
                    }
                },
                WorkerEvent::CalibrationReady { calibration, .. } => {
                    if let Some(sess) = &mut self.state.session {
                        sess.calibration = calibration;
                        self.audio_engine.update_calibration(calibration);
                        self.workers.schedule_processed_waveform();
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
                        if sess.processed_waveform.is_none() {
                            sess.processed_waveform = Some(sess.raw_waveform.clone());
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
                WorkerEvent::ExportProgress(prog) => {
                    self.state.export_state = ExportUiState::Rendering(prog);
                }
                WorkerEvent::ExportFinished(result) => match result {
                    Ok(report) => {
                        self.state.export_state = ExportUiState::Done(report);
                    }
                    Err(err) => {
                        self.state.export_state = ExportUiState::Failed(err.clone());
                        self.state.status_toast = Some((format!("Export failed: {err}"), true));
                    }
                },
            }
        }
    }

    fn tick_background_schedulers(&mut self, ctx: &egui::Context) {
        let any_solo = self.state.any_solo_active();
        let track_map = self.state.resolved_track_map(false);
        let subsonic_hpf_hz = self.state.subsonic_hpf_hz;
        let target_lufs = self.state.export_config.target_lufs;

        if let Some(sess) = &self.state.session {
            self.workers.tick_calibration(
                any_solo,
                &sess.session,
                &sess.analysis,
                &track_map,
                subsonic_hpf_hz,
                target_lufs,
                ctx,
            );
        }

        if self.workers.is_waveform_updating() && self.state.session.is_some() {
            if let Ok(resolved) = self.state.build_resolved_config(false) {
                let ceiling = self.state.active_preview_ceiling_dbtp();
                if let Some(sess) = &self.state.session {
                    self.workers.tick_processed_waveform(
                        &sess.session,
                        &sess.analysis,
                        sess.calibration,
                        resolved,
                        ceiling,
                        ctx,
                    );
                }
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
        if ctx.wants_keyboard_input() {
            return;
        }

        let (open_pressed, save_pressed, space_pressed, bypass_pressed, loop_pressed, flavor_key) =
            ctx.input(|i| {
                let cmd = i.modifiers.command;
                let any_mod = i.modifiers.command || i.modifiers.ctrl || i.modifiers.alt;

                let open_pressed = cmd && i.key_pressed(egui::Key::O);
                let save_pressed = cmd && i.key_pressed(egui::Key::S);
                let space_pressed = !any_mod && i.key_pressed(egui::Key::Space);
                let bypass_pressed = !any_mod && i.key_pressed(egui::Key::B);
                let loop_pressed = !any_mod && i.key_pressed(egui::Key::L);

                let flavor_key = if any_mod {
                    None
                } else if i.key_pressed(egui::Key::Num1) {
                    Some(FlavorEngine::Swiss71)
                } else if i.key_pressed(egui::Key::Num2) {
                    Some(FlavorEngine::Tube60)
                } else if i.key_pressed(egui::Key::Num3) {
                    Some(FlavorEngine::Brit70)
                } else if i.key_pressed(egui::Key::Num4) {
                    Some(FlavorEngine::Us2520)
                } else if i.key_pressed(egui::Key::Num5) {
                    Some(FlavorEngine::VcaBus)
                } else {
                    None
                };

                (
                    open_pressed,
                    save_pressed,
                    space_pressed,
                    bypass_pressed,
                    loop_pressed,
                    flavor_key,
                )
            });

        if open_pressed {
            self.open_session_dialog(ctx);
        }
        if save_pressed && self.state.session.is_some() {
            self.save_sidecar();
        }
        if space_pressed && self.state.session.is_some() {
            self.audio_engine.set_playing(!telemetry.is_playing);
        }
        if bypass_pressed && self.state.session.is_some() {
            self.state.bypass = !self.state.bypass;
            self.audio_engine.shared().set_bypass(self.state.bypass);
        }
        if loop_pressed && self.state.session.is_some() {
            self.toggle_loop(telemetry.playhead_frame);
        }
        if let Some(engine) = flavor_key {
            self.select_flavor_engine(engine);
        }
    }

    fn draw_top_bar(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
        let accent = flavor_accent(self.state.flavor_engine);
        let drawer_open = self.state.stems_drawer_open && self.state.session.is_some();
        let left_cell_w = if drawer_open {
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
                } else {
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
                let compact_header = avail_right < 785.0;
                let short_brand = avail_right < 690.0;
                let show_flavor_caption = avail_right >= 890.0;
                let base_spacing = if avail_right >= 880.0 {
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
                right_ui.label(brand_job);

                // Distinct separation + vertical anodized divider between `Rough/Cut` and `ANALOG FLAVOR`.
                let div_pad = if compact_header { 5.0 } else { 10.0 };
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

                if show_flavor_caption {
                    right_ui.label(
                        egui::RichText::new("ANALOG FLAVOR")
                            .size(10.5)
                            .color(TEXT_MUTED),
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

                    let audio_menu =
                        draw_hardware_menu_button(ui, "audio_menu", "AUDIO", audio_dot, |ui| {
                            ui.set_min_width(240.0);
                            ui.label(
                                egui::RichText::new("OUTPUT DEVICE")
                                    .small()
                                    .color(TEXT_MUTED),
                            );
                            let is_default_sel = self.audio_engine.selected_device_name().is_none();
                            if ui
                                .selectable_label(is_default_sel, "System Default")
                                .clicked()
                            {
                                ui.close_menu();
                                self.select_output_device(None);
                            }
                            let devices = self.cached_devices.clone();
                            for dev in devices {
                                let is_sel = self.audio_engine.selected_device_name()
                                    == Some(dev.name.as_str());
                                let label = if dev.is_default {
                                    format!("{} (Default)", dev.name)
                                } else {
                                    dev.name.clone()
                                };
                                if ui.selectable_label(is_sel, label).clicked() {
                                    ui.close_menu();
                                    self.select_output_device(Some(dev.name));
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
                        });

                    if audio_menu.response.clicked() {
                        self.cached_devices = self.audio_engine.list_output_devices();
                    }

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
                            self.apply_setup_profile(None);
                        }
                        let setups = self.state.available_setups.clone();
                        for name in setups {
                            let selected = self.state.active_setup.as_deref() == Some(&name);
                            if ui.selectable_label(selected, &name).clicked() {
                                ui.close_menu();
                                self.apply_setup_profile(Some(&name));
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
        if self.setup_save_open {
            let mut keep_open = true;
            egui::Window::new("Save Setup Profile")
                .open(&mut keep_open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 56.0))
                .show(ctx, |ui| {
                    ui.label("Profile name (saved to setups/<name>.toml):");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.setup_save_name)
                            .desired_width(220.0)
                            .hint_text("e.g. rehearsal-room"),
                    );
                    if self.focus_save_input {
                        resp.request_focus();
                        self.focus_save_input = false;
                    }
                    let submit_enter =
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() || submit_enter {
                            let name = self.setup_save_name.trim().to_owned();
                            match self.state.save_setup_profile(&name) {
                                Ok(_) => {
                                    self.state.status_toast =
                                        Some((format!("Saved setup profile '{name}'"), false));
                                    self.setup_save_open = false;
                                }
                                Err(err) => {
                                    self.state.status_toast =
                                        Some((format!("Save setup failed: {err}"), true));
                                }
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            self.setup_save_open = false;
                        }
                    });
                });
            if !keep_open {
                self.setup_save_open = false;
            }
        }

        if self.flavor_save_open {
            let mut keep_open = true;
            egui::Window::new("Save Flavor Preset")
                .open(&mut keep_open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 56.0))
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Preset name for {} (flavors/<name>.toml):",
                        self.state.flavor_engine.display_name()
                    ));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.flavor_save_name)
                            .desired_width(220.0)
                            .hint_text("e.g. warm-tape"),
                    );
                    if self.focus_save_input {
                        resp.request_focus();
                        self.focus_save_input = false;
                    }
                    let submit_enter =
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() || submit_enter {
                            let name = self.flavor_save_name.trim().to_owned();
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
                        if ui.button("Cancel").clicked() {
                            self.flavor_save_open = false;
                        }
                    });
                });
            if !keep_open {
                self.flavor_save_open = false;
            }
        }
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

                let avail_h = ui.available_height();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let Some(sess) = &mut self.state.session else {
                            return;
                        };
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let track_count = sess.tracks.len().max(1);
                        let strip_h = (avail_h / track_count as f32).clamp(96.0, 152.0);

                        for (idx, track) in sess.tracks.iter_mut().enumerate() {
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
                            strip_ui.spacing_mut().item_spacing.x = 8.0;

                            // Left column: `TRK {:02}` (16 pt) + clickable `TAME ●` over 10 px stereo meter.
                            let mid_col_w = 56.0;
                            let right_col_w = 66.0;
                            let left_col_w = (content_rect.width() - mid_col_w - right_col_w - 16.0)
                                .max(108.0);
                            strip_ui.allocate_ui_with_layout(
                                egui::vec2(left_col_w, content_rect.height()),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    let inner_h = 56.0;
                                    let top_pad = ((content_rect.height() - inner_h) * 0.5).max(4.0);
                                    ui.add_space(top_pad);
                                    ui.horizontal(|ui| {
                                        ui.set_width(left_col_w);
                                        ui.spacing_mut().item_spacing.x = 2.0;
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "TRK {:02}",
                                                track.track_index
                                            ))
                                            .size(16.0)
                                            .color(if muted_in_mix || track.is_silent {
                                                TEXT_MUTED
                                            } else {
                                                TEXT_PRIMARY
                                            }),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let tame_resp = draw_tame_led_toggle(
                                                    ui,
                                                    track.tame,
                                                    track.is_silent,
                                                );
                                                if tame_resp.clicked() && !track.is_silent {
                                                    track.tame = !track.tame;
                                                    mix_changed = true;
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(8.0);
                                    draw_stem_horizontal_stereo_meter(
                                        ui,
                                        peak_l,
                                        peak_r,
                                        hold_l,
                                        hold_r,
                                        track.is_stereo,
                                        muted_in_mix || track.is_silent,
                                    );
                                },
                            );

                            // Middle column (56 px): tactile `[ M ]` `[ S ]` over centered 36 px `PAN` knob.
                            strip_ui.allocate_ui_with_layout(
                                egui::vec2(mid_col_w, content_rect.height()),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| {
                                    let mid_h = 76.0;
                                    let top_pad = ((content_rect.height() - mid_h) * 0.5).max(2.0);
                                    ui.add_space(top_pad);
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let m_fill = if track.mute {
                                            egui::Color32::from_rgb(0x8E, 0x2C, 0x2C)
                                        } else {
                                            BG_RECESS
                                        };
                                        let m_btn = egui::Button::new(
                                            egui::RichText::new("M").size(10.0).strong().color(
                                                if track.mute {
                                                    TEXT_PRIMARY
                                                } else {
                                                    TEXT_MUTED
                                                },
                                            ),
                                        )
                                        .min_size(egui::vec2(24.0, 20.0))
                                        .fill(m_fill)
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            if track.mute { CLIP_RED } else { BORDER_SUBTLE },
                                        ))
                                        .rounding(egui::Rounding::same(2.5));
                                        let m_resp = ui.add(m_btn).on_hover_text("Mute stem");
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

                                        let s_fill = if track.solo { KNOB_GLUE } else { BG_RECESS };
                                        let s_btn = egui::Button::new(
                                            egui::RichText::new("S").size(10.0).strong().color(
                                                if track.solo {
                                                    BORDER_DARK
                                                } else {
                                                    TEXT_MUTED
                                                },
                                            ),
                                        )
                                        .min_size(egui::vec2(24.0, 20.0))
                                        .fill(s_fill)
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            if track.solo { AMBER_LED } else { BORDER_SUBTLE },
                                        ))
                                        .rounding(egui::Rounding::same(2.5));
                                        let s_resp = ui.add(s_btn).on_hover_text("Solo stem");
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

                                    if RotaryKnob::pan(&mut track.pan, accent).show(ui).changed() {
                                        mix_changed = true;
                                    }
                                },
                            );

                            // Right column (66 px): centered 38 px `TRIM` knob with glowing arc & dB readout.
                            strip_ui.allocate_ui_with_layout(
                                egui::vec2(right_col_w, content_rect.height()),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| {
                                    let trim_h = 70.0;
                                    let top_pad = ((content_rect.height() - trim_h) * 0.5).max(4.0);
                                    ui.add_space(top_pad);
                                    if RotaryKnob::trim(&mut track.trim_db, AMBER_LED)
                                        .show(ui)
                                        .changed()
                                    {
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
            self.workers.schedule_processed_waveform();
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

                self.draw_banners(ui);

                if self.state.session.is_none() {
                    self.draw_empty_state(ctx, ui, accent);
                } else {
                    self.draw_loaded_session_center(ui, telemetry, accent);
                }
            });

        if self.state.loading_path.is_some() {
            self.draw_loading_overlay(ctx, accent);
        } else if self.info_overlay_open && self.state.session.is_some() {
            self.draw_info_overlay(ctx, accent);
        }
    }

    fn draw_banners(&mut self, ui: &mut egui::Ui) {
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
                                let dev = self.audio_engine.selected_device_name().map(str::to_owned);
                                self.select_output_device(dev);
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
                                egui::RichText::new("DROP .tp7 / .wv / .wav / STEM FOLDER")
                                    .size(14.0)
                                    .strong()
                                    .color(if is_hovering { accent } else { TEXT_PRIMARY }),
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
                                                egui::pos2(card_rect.right() - 20.0, card_rect.top() + 13.0),
                                                egui::vec2(22.0, 14.0),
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
                                                "SC",
                                                egui::FontId::new(8.5, egui::FontFamily::Monospace),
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
                    let processed_sweep_fraction = if self.workers.is_waveform_updating()
                        && total_bins > 0
                        && sess.processed_waveform_ready_bins > 0
                        && sess.processed_waveform_ready_bins < total_bins
                    {
                        Some(sess.processed_waveform_ready_bins as f32 / total_bins as f32)
                    } else {
                        None
                    };
                    let props = WaveformViewProps {
                        raw: &sess.raw_waveform,
                        processed: sess.processed_waveform.as_ref(),
                        processed_updating: self.workers.is_waveform_updating(),
                        processed_sweep_fraction,
                        playhead_frame: telemetry.playhead_frame,
                        loop_range: if sess.loop_enabled {
                            sess.loop_range
                        } else {
                            None
                        },
                        peak_timestamps_sec: &sess.analysis.top_energy_timestamps_sec,
                        cue_markers: &sess.session.metadata.cue_markers,
                        accent,
                        bypassed: self.state.bypass,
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
                let sr = sess.session.metadata.sample_rate.max(1);
                let loop_enabled = sess.loop_enabled;
                let has_loop_range = sess.loop_range.is_some();
                let peaks: Vec<f64> = sess
                    .analysis
                    .top_energy_timestamps_sec
                    .iter()
                    .take(3)
                    .copied()
                    .collect();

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
                let mut timecode_str = format!(
                    "{} / {}",
                    format_timecode(telemetry.playhead_frame.min(total_frames), sr),
                    format_timecode(total_frames, sr),
                );
                let mut summary_parts = vec![
                    truncate_label(&sess.session.name, 22),
                    format!("{} kHz", format_khz(sess.session.metadata.sample_rate)),
                ];
                if let Some(bpm) = sess
                    .session
                    .metadata
                    .bpm_acid
                    .or(sess.session.metadata.bpm_detected)
                {
                    summary_parts.push(format!("{bpm:.0} BPM"));
                }
                let cal_db = sess.calibration.auto_cal_db[f_idx];
                summary_parts.push(format!("CAL {cal_db:+.1} dB"));
                let summary_text = summary_parts.join(" · ");

                let raw_lufs = if sess.analysis.raw_sum_lufs.is_finite() {
                    format!("{:.1}", sess.analysis.raw_sum_lufs)
                } else {
                    "-inf".to_owned()
                };
                let summary_tip = format!(
                    "{} ({}) | {}-bit | RAW {} LUFS | CREST {:.1} dB | MAKEUP {:+.1} dB",
                    sess.session.name,
                    sess.session.source_kind.to_string().to_ascii_uppercase(),
                    sess.session.metadata.bit_depth,
                    raw_lufs,
                    sess.analysis.raw_sum_crest_factor_db,
                    sess.calibration.preview_makeup_db[f_idx],
                );
                if timecode_str.is_empty() {
                    timecode_str.push_str("00:00.0 / 00:00.0");
                }

                let mut toggle_info = false;
                let mut toggle_raw_outline = false;
                footer_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        egui::RichText::new(timecode_str)
                            .family(egui::FontFamily::Monospace)
                            .size(10.5)
                            .color(TEXT_ENGRAVED),
                    );

                    let info_resp = draw_pill_badge(
                        ui,
                        "INFO",
                        if self.info_overlay_open {
                            accent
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

                    let raw_active = self.show_raw_outline && !self.state.bypass;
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
                    self.state.loading_probe.as_ref(),
                    self.state.loading_analysis.as_ref(),
                    self.state.loading_size_bytes,
                    self.state.loading_progress.as_ref(),
                    time_sec,
                    accent,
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
        let title = format!("SESSION INFO — {}", truncate_label(&sess.session.name, 42));
        let fallback_probe = SessionProbe {
            source_path: sess.session.source_path.clone(),
            source_kind: sess.session.source_kind,
            name: sess.session.name.clone(),
            metadata: sess.session.metadata.clone(),
            tracks: sess
                .session
                .tracks
                .iter()
                .map(|t| roughcut_core::ingest::TrackProbe {
                    track_index: t.track_index,
                    source_channels: t.source_channels,
                    name: t.name.clone(),
                    is_stereo: matches!(t.audio, roughcut_core::ingest::StemChannels::Stereo(_)),
                    is_silent: Some(t.is_silent),
                    peak_dbfs: None,
                    rms_dbfs: None,
                })
                .collect(),
        };
        let probe_ref = sess.probe.as_ref().unwrap_or(&fallback_probe);
        let time_sec = ctx.input(|i| i.time);
        let mut close_clicked = false;

        egui::Area::new(egui::Id::new("session_info_overlay"))
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                close_clicked = draw_session_readout_card(
                    ui,
                    &title,
                    Some(probe_ref),
                    Some(&sess.analysis),
                    Some(sess.size_bytes),
                    None,
                    time_sec,
                    accent,
                    true,
                );
            });

        if close_clicked {
            self.info_overlay_open = false;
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
                            self.workers.schedule_processed_waveform();
                            self.reset_done_export_state();
                        }

                        ui.add_space(group_gap);

                        // Center group: warm backlit `GR` VU Meter (260x126) + `MON` level knob.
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
                                        bypassed: self.state.bypass,
                                    },
                                );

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
                            },
                        );

                        ui.add_space(group_gap);

                        // Right action stack (exact `224 px` wide): `A/B BYPASS`, format micro-pills, `RENDER`.
                        ui.allocate_ui_with_layout(
                            egui::vec2(ACTION_STACK_W, deck_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                let stack_h = 30.0 + 12.0 + 22.0 + 12.0 + 40.0;
                                ui.add_space(((deck_h - stack_h) * 0.5).max(0.0));

                                let bypass_resp = draw_ab_bypass_switch(ui, &mut self.state.bypass)
                                    .on_hover_text(
                                        "Level-matched bypass comparing wet bus vs dry sum (B)",
                                    );
                                if bypass_resp.changed() {
                                    self.audio_engine.shared().set_bypass(self.state.bypass);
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
                                        "MP3 Chat <= 8 MB (-1.5 dBTP if lossy-only)",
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
                                        self.workers.schedule_processed_waveform();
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

        match &self.state.export_state {
            ExportUiState::Idle | ExportUiState::Failed(_) => {
                if draw_metallic_render_button(ui, "RENDER", None, has_session).clicked() {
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
        self.draw_bottom_bar(ctx, &telemetry);
        self.draw_stems_drawer(ctx, &telemetry);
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

fn draw_tame_led_toggle(ui: &mut egui::Ui, active: bool, disabled: bool) -> egui::Response {
    let desired = egui::vec2(48.0, 16.0);
    let sense = if disabled {
        egui::Sense::hover()
    } else {
        egui::Sense::click()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let text_col = if disabled {
            with_alpha(TEXT_MUTED, 120)
        } else if active || resp.hovered() {
            TEXT_ENGRAVED
        } else {
            TEXT_MUTED
        };
        painter.text(
            egui::pos2(rect.left() + 2.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "TAME",
            egui::FontId::new(10.5, egui::FontFamily::Proportional),
            text_col,
        );

        // 3D jewel micro-LED with recessed bezel ring, amber halo, and specular pinpoint.
        let led_center = egui::pos2(rect.right() - 6.0, rect.center().y);
        painter.circle_filled(led_center, 4.0, BG_RECESS);
        if active && !disabled {
            painter.circle_filled(led_center, 6.0, with_alpha(AMBER_LED, 68));
            painter.circle_filled(led_center, 3.1, AMBER_LED);
            painter.circle_stroke(
                led_center,
                3.1,
                egui::Stroke::new(0.8_f32, blend_color(BORDER_DARK, AMBER_LED, 0.35)),
            );
            painter.circle_filled(
                led_center + egui::vec2(-0.9, -0.9),
                1.0,
                egui::Color32::from_white_alpha(185),
            );
        } else {
            painter.circle_filled(led_center, 3.0, BG_RECESS);
            painter.circle_stroke(
                led_center,
                3.0,
                egui::Stroke::new(
                    0.8_f32,
                    if !disabled && resp.hovered() {
                        TEXT_MUTED
                    } else {
                        BORDER_SUBTLE
                    },
                ),
            );
        }
    }
    resp.on_hover_text("Toggle Pass 1 Auto-Peak Tamer")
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
    }
    resp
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
    }
    resp
}

fn indeterminate_pulse_range(width: f32, time_sec: f64) -> (f32, f32) {
    let w = width.max(1.0);
    let phase = (time_sec * 0.75).rem_euclid(1.0) as f32;
    let pulse_w = (w * 0.32).clamp(24.0, 96.0).min(w);
    let travel = w + pulse_w;
    let start = phase * travel - pulse_w;
    (start, start + pulse_w)
}

fn paint_hardware_progress_bar(
    painter: &egui::Painter,
    bar_rect: egui::Rect,
    fraction: Option<f32>,
    time_sec: f64,
    accent: egui::Color32,
) {
    painter.rect(
        bar_rect,
        egui::Rounding::same(2.5),
        BG_RECESS,
        egui::Stroke::new(1.0_f32, BORDER_DARK),
    );

    let inner_rect = bar_rect.shrink(1.0);
    let clip = painter.clip_rect().intersect(inner_rect);
    if !clip.is_positive() {
        return;
    }
    let clipped = painter.with_clip_rect(clip);

    match fraction {
        Some(frac) => {
            let clamped = frac.clamp(0.0, 1.0);
            if clamped > 0.0 {
                let fill_w = (inner_rect.width() * clamped).max(2.0);
                let fill_rect = egui::Rect::from_min_size(
                    inner_rect.min,
                    egui::vec2(fill_w, inner_rect.height()),
                );
                clipped.rect_filled(fill_rect, egui::Rounding::same(1.5), accent);
                clipped.line_segment(
                    [
                        egui::pos2(fill_rect.left() + 1.0, fill_rect.top() + 0.6),
                        egui::pos2(fill_rect.right() - 1.0, fill_rect.top() + 0.6),
                    ],
                    egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(45)),
                );
            }
        }
        None => {
            let (start, end) = indeterminate_pulse_range(inner_rect.width(), time_sec);
            let pulse_rect = egui::Rect::from_min_max(
                egui::pos2(inner_rect.left() + start, inner_rect.top()),
                egui::pos2(inner_rect.left() + end, inner_rect.bottom()),
            );
            let halo_rect = pulse_rect.expand2(egui::vec2(3.0, 0.0));
            clipped.rect_filled(halo_rect, egui::Rounding::same(2.0), with_alpha(accent, 75));
            clipped.rect_filled(pulse_rect, egui::Rounding::same(1.5), accent);
            clipped.line_segment(
                [
                    egui::pos2(pulse_rect.left() + 1.5, pulse_rect.top() + 0.6),
                    egui::pos2(pulse_rect.right() - 1.5, pulse_rect.top() + 0.6),
                ],
                egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(55)),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_session_readout_card(
    ui: &mut egui::Ui,
    title: &str,
    probe: Option<&SessionProbe>,
    analysis: Option<&SessionAnalysis>,
    size_bytes: Option<u64>,
    loading_progress: Option<&ProgressEvent>,
    time_sec: f64,
    accent: egui::Color32,
    show_close: bool,
) -> bool {
    let mut closed = false;
    let card_width = (ui.ctx().screen_rect().width() - 64.0).clamp(480.0, 600.0);
    egui::Frame::none()
        .fill(with_alpha(BG_PANEL, 246))
        .stroke(egui::Stroke::new(1.5_f32, accent))
        .rounding(egui::Rounding::same(4.0))
        .inner_margin(egui::Margin::same(16.0))
        .show(ui, |ui| {
            ui.set_width(card_width);
            ui.spacing_mut().item_spacing.y = 6.0;

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(title)
                        .size(13.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                if show_close {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            egui::RichText::new("×").size(12.0).color(TEXT_ENGRAVED),
                        )
                        .min_size(egui::vec2(22.0, 20.0))
                        .fill(BG_RECESS)
                        .stroke(egui::Stroke::new(0.8_f32, BORDER_SUBTLE));
                        if ui.add(btn).clicked() {
                            closed = true;
                        }
                    });
                }
            });

            if let Some(p) = probe {
                let badge = source_kind_badge(p.source_kind);
                let dur = if p.metadata.sample_rate > 0 {
                    format_duration_mmss(
                        p.metadata.num_frames as f64 / f64::from(p.metadata.sample_rate),
                    )
                } else {
                    "--:--".to_owned()
                };
                let mut specs = vec![
                    format!("{} kHz", format_khz(p.metadata.sample_rate)),
                    format!("{}-bit", p.metadata.bit_depth),
                    dur,
                ];
                if let Some(bytes) = size_bytes.filter(|&b| b > 0) {
                    specs.push(format_file_size(bytes));
                }
                if let Some(bpm) = p.metadata.bpm_acid.or(p.metadata.bpm_detected) {
                    specs.push(format!("{bpm:.0} BPM"));
                }
                if !p.metadata.raw_riff_chunks.is_empty() {
                    specs.push(format!("{} RIFF", p.metadata.raw_riff_chunks.len()));
                }

                ui.horizontal(|ui| {
                    draw_pill_badge(ui, badge, accent, with_alpha(accent, 155));
                    ui.label(
                        egui::RichText::new(specs.join(" · "))
                            .family(egui::FontFamily::Monospace)
                            .size(10.0)
                            .color(TEXT_ENGRAVED),
                    );
                });

                egui::Frame::none()
                    .fill(BG_RECESS)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_DARK))
                    .rounding(egui::Rounding::same(3.0))
                    .inner_margin(egui::Margin::symmetric(8.0, 6.0))
                    .show(ui, |ui| {
                        let table_inner_w = ui.available_width();
                        ui.set_width(table_inner_w);
                        let mono_font = egui::FontId::monospace(9.5);
                        let cols = ReadoutColumnLayout::from_inner_width(table_inner_w);

                        draw_readout_table_row(
                            ui,
                            cols,
                            &mono_font,
                            TEXT_MUTED,
                            0,
                            "TRK",
                            "CH",
                            "NAME",
                            "PEAK",
                            "RMS",
                            "GAIN",
                            "STATE",
                        );
                        ui.separator();

                        egui::ScrollArea::vertical()
                            .max_height(172.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for trk in &p.tracks {
                                    let stem = analysis.and_then(|a| {
                                        a.stems.iter().find(|s| s.track_index == trk.track_index)
                                    });
                                    let trk_str = format!("{:02}", trk.track_index);
                                    let ch_str = if trk.is_stereo {
                                        format!("S({}-{})", trk.source_channels.0, trk.source_channels.1)
                                    } else {
                                        format!("M({})", trk.source_channels.0)
                                    };
                                    let peak_str = stem
                                        .map(|s| format_db_cell(s.peak_dbfs))
                                        .or_else(|| trk.peak_dbfs.map(format_db_cell))
                                        .unwrap_or_else(|| "—".to_owned());
                                    let rms_str = stem
                                        .map(|s| format_db_cell(s.gated_rms_dbfs))
                                        .or_else(|| trk.rms_dbfs.map(format_db_cell))
                                        .unwrap_or_else(|| "—".to_owned());
                                    let gain_str = stem.map_or_else(
                                        || "—".to_owned(),
                                        |s| {
                                            if s.is_silent {
                                                "0.0dB".to_owned()
                                            } else {
                                                format!("{:+.1}dB", s.auto_trim_db)
                                            }
                                        },
                                    );
                                    let (state_str, row_col) = if let Some(s) = stem {
                                        if s.is_silent {
                                            ("SILENT", TEXT_MUTED)
                                        } else if s.auto_tame_recommended {
                                            ("TAME", AMBER_LED)
                                        } else {
                                            ("OK", TEXT_PRIMARY)
                                        }
                                    } else if trk.is_silent == Some(true) {
                                        ("SILENT", TEXT_MUTED)
                                    } else {
                                        ("PROBED", TEXT_ENGRAVED)
                                    };

                                    draw_readout_table_row(
                                        ui,
                                        cols,
                                        &mono_font,
                                        row_col,
                                        trk.track_index,
                                        &trk_str,
                                        &ch_str,
                                        &trk.name,
                                        &peak_str,
                                        &rms_str,
                                        &gain_str,
                                        state_str,
                                    );
                                }
                            });
                    });

                if let Some(a) = analysis {
                    let raw_lufs = if a.raw_sum_lufs.is_finite() {
                        format!("{:.1}", a.raw_sum_lufs)
                    } else {
                        "-inf".to_owned()
                    };
                    let peaks_txt = if a.top_energy_timestamps_sec.is_empty() {
                        "—".to_owned()
                    } else {
                        a.top_energy_timestamps_sec
                            .iter()
                            .map(|&s| format_duration_mmss(s))
                            .collect::<Vec<_>>()
                            .join(" / ")
                    };
                    ui.label(
                        egui::RichText::new(format!(
                            "BUS RAW {} LUFS · CREST {:.1} dB · PK {}",
                            raw_lufs, a.raw_sum_crest_factor_db, peaks_txt
                        ))
                        .family(egui::FontFamily::Monospace)
                        .size(9.5)
                        .color(TEXT_ENGRAVED),
                    );
                }
            } else {
                ui.label(
                    egui::RichText::new("Probing session header...")
                        .family(egui::FontFamily::Monospace)
                        .size(10.0)
                        .color(TEXT_MUTED),
                );
            }

            if let Some(prog) = loading_progress {
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(format!("{}: {}", prog.stage.label(), prog.detail))
                        .small()
                        .color(TEXT_MUTED),
                );
                let (bar_rect, _) =
                    ui.allocate_exact_size(egui::vec2(card_width, 10.0), egui::Sense::hover());
                paint_hardware_progress_bar(
                    ui.painter(),
                    bar_rect,
                    prog.fraction,
                    time_sec,
                    accent,
                );
            } else if loading_progress.is_none() && !show_close {
                let (bar_rect, _) =
                    ui.allocate_exact_size(egui::vec2(card_width, 10.0), egui::Sense::hover());
                paint_hardware_progress_bar(ui.painter(), bar_rect, None, time_sec, accent);
            }
        });
    closed
}

#[derive(Debug, Clone, Copy)]
struct ReadoutColumnLayout {
    trk: f32,
    ch: f32,
    name: f32,
    peak: f32,
    rms: f32,
    gain: f32,
    state: f32,
    gap: f32,
    state_gap: f32,
}

impl ReadoutColumnLayout {
    const SCROLLBAR_GUTTER_PX: f32 = 16.0;

    fn from_inner_width(inner_width: f32) -> Self {
        let trk = 26.0;
        let ch = 52.0;
        let peak = 44.0;
        let rms = 44.0;
        let gain = 54.0;
        let state = 54.0;
        let gap = 6.0;
        let state_gap = 10.0;
        let fixed = trk + ch + peak + rms + gain + state + gap * 5.0 + state_gap;
        let usable = (inner_width - Self::SCROLLBAR_GUTTER_PX).max(fixed + 80.0);
        let name = (usable - fixed).max(80.0);
        Self {
            trk,
            ch,
            name,
            peak,
            rms,
            gain,
            state,
            gap,
            state_gap,
        }
    }

    fn total_width(self) -> f32 {
        self.trk
            + self.ch
            + self.name
            + self.peak
            + self.rms
            + self.gain
            + self.state
            + self.gap * 5.0
            + self.state_gap
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_readout_table_row(
    ui: &mut egui::Ui,
    cols: ReadoutColumnLayout,
    font: &egui::FontId,
    color: egui::Color32,
    row_id_salt: usize,
    trk: &str,
    ch: &str,
    name: &str,
    peak: &str,
    rms: &str,
    gain: &str,
    state: &str,
) {
    let row_h = 14.0;
    let (row_rect, _) =
        ui.allocate_exact_size(egui::vec2(cols.total_width(), row_h), egui::Sense::hover());
    if !ui.is_rect_visible(row_rect) {
        return;
    }

    let painter = ui.painter();
    let cy = row_rect.center().y;
    let x_trk = row_rect.left();
    let x_ch = x_trk + cols.trk + cols.gap;
    let x_name = x_ch + cols.ch + cols.gap;
    let x_peak_right = x_name + cols.name + cols.gap + cols.peak;
    let x_rms_right = x_peak_right + cols.gap + cols.rms;
    let x_gain_right = x_rms_right + cols.gap + cols.gain;
    let x_state = x_gain_right + cols.state_gap;

    painter.text(
        egui::pos2(x_trk, cy),
        egui::Align2::LEFT_CENTER,
        trk,
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(x_ch, cy),
        egui::Align2::LEFT_CENTER,
        ch,
        font.clone(),
        color,
    );

    let name_rect = egui::Rect::from_min_size(
        egui::pos2(x_name, row_rect.top()),
        egui::vec2(cols.name, row_h),
    );
    let mut name_job = egui::text::LayoutJob::single_section(
        name.to_owned(),
        egui::TextFormat::simple(font.clone(), color),
    );
    name_job.wrap = egui::text::TextWrapping::truncate_at_width(cols.name);
    let name_galley = ui.fonts(|f| f.layout_job(name_job));
    let name_elided = name_galley.elided;
    let name_clip = painter.clip_rect().intersect(name_rect);
    if name_clip.is_positive() {
        let name_pos = egui::pos2(x_name, cy - name_galley.size().y * 0.5);
        painter
            .with_clip_rect(name_clip)
            .galley(name_pos, name_galley, color);
    }
    if name_elided {
        ui.interact(
            name_rect,
            ui.id().with(("readout_name", row_id_salt)),
            egui::Sense::hover(),
        )
        .on_hover_text(name);
    }

    painter.text(
        egui::pos2(x_peak_right, cy),
        egui::Align2::RIGHT_CENTER,
        peak,
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(x_rms_right, cy),
        egui::Align2::RIGHT_CENTER,
        rms,
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(x_gain_right, cy),
        egui::Align2::RIGHT_CENTER,
        gain,
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(x_state, cy),
        egui::Align2::LEFT_CENTER,
        state,
        font.clone(),
        color,
    );
}

fn format_db_cell(db: f32) -> String {
    if db.is_finite() {
        format!("{db:+.1}")
    } else {
        "-inf".to_owned()
    }
}

fn source_kind_badge(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Tp7Bundle => "TP7",
        SourceKind::WavPackArchive => "WV",
        SourceKind::WavFile => "WAV",
        SourceKind::StemDirectory => "STEMS",
    }
}

fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.0} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_duration_mmss(sec: f64) -> String {
    if !sec.is_finite() || sec <= 0.0 {
        return "00:00".to_owned();
    }
    let total = sec.round() as u64;
    let mins = total / 60;
    let secs = total % 60;
    format!("{mins:02}:{secs:02}")
}

fn format_recent_meta_summary(meta: &RecentSessionMeta) -> String {
    if !meta.exists {
        return "MISSING".to_owned();
    }
    let mut parts = Vec::new();
    if let Some(kind) = meta.source_kind {
        parts.push(source_kind_badge(kind).to_owned());
    }
    if meta.size_bytes > 0 {
        parts.push(format_file_size(meta.size_bytes));
    }
    if let Some(dur) = meta.duration_sec {
        parts.push(format_duration_mmss(dur));
    }
    if let Some(trks) = meta.track_count {
        parts.push(format!("{trks} TRK"));
    }
    if let Some(sr) = meta.sample_rate {
        parts.push(format!("{}k", format_khz(sr)));
    }
    if parts.is_empty() {
        "AUDIO".to_owned()
    } else {
        parts.join(" · ")
    }
}

fn format_recent_dropdown_meta(meta: &RecentSessionMeta) -> String {
    if !meta.exists {
        return "MISSING".to_owned();
    }
    let mut parts = Vec::new();
    if let Some(kind) = meta.source_kind {
        parts.push(source_kind_badge(kind).to_owned());
    }
    if meta.size_bytes > 0 {
        parts.push(format_file_size(meta.size_bytes));
    }
    if meta.has_sidecar {
        parts.push("SC".to_owned());
    }
    parts.join(" · ")
}

fn draw_pill_badge(
    ui: &mut egui::Ui,
    text: &str,
    text_color: egui::Color32,
    border_color: egui::Color32,
) -> egui::Response {
    egui::Frame::none()
        .fill(BG_RECESS)
        .stroke(egui::Stroke::new(1.0_f32, border_color))
        .rounding(egui::Rounding::same(2.5))
        .inner_margin(egui::Margin::symmetric(5.0, 1.5))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .size(9.0)
                    .strong()
                    .color(text_color),
            );
        })
        .response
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

fn format_khz(sample_rate: u32) -> String {
    if sample_rate.is_multiple_of(1000) {
        format!("{}", sample_rate / 1000)
    } else {
        format!("{:.1}", f64::from(sample_rate) / 1000.0)
    }
}

fn recent_display_label(path: &std::path::Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string());
    if let Some(parent) = path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
        format!("{name}  ({parent})")
    } else {
        name
    }
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 1 {
        let trimmed: String = head.chars().take(max_chars - 1).collect();
        format!("{trimmed}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::TrackUiState;
    use roughcut_core::config::MacroSettings;
    use roughcut_core::dsp::{LiveCalibrationTable, WaveformBin, WaveformOverview};
    use roughcut_core::ingest::{MultitrackSession, SessionMetadata, SourceKind, StemChannels, StemTrack};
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
        let analysis = roughcut_core::dsp::analyze_session(&session, -18.0, 16.0);
        let resolved = app.state.build_resolved_config(false).expect("resolved");
        let raw_wf = WaveformOverview {
            bins: vec![WaveformBin::default(); 16],
            left_bins: vec![WaveformBin::default(); 16],
            right_bins: vec![WaveformBin::default(); 16],
            total_frames: frames,
            sample_rate: sr,
        };
        app.state.load_session_bundle(
            session,
            None,
            1024 * 1024,
            analysis,
            resolved,
            PathBuf::from("/tmp/app_test.roughcut.toml"),
            false,
            raw_wf,
            LiveCalibrationTable::default(),
        );
    }

    #[test]
    fn app_flavor_switch_and_loop_toggle_semantics() {
        let dir = temp_config_dir("flavor_loop");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new(store, hub);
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

        let mut app = RoughCutApp::new(store, hub);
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
        app.state.loading_size_bytes = Some(464_000_000);
        let _ = ctx.run(raw_input, |ctx| {
            app.update_ui(ctx);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_meta_formatting_helpers_produce_expected_strings() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2 KB");
        assert_eq!(format_file_size(442 * 1024 * 1024), "442 MB");
        assert_eq!(format_file_size(1_610_612_736), "1.5 GB");
        assert_eq!(format_duration_mmss(930.0), "15:30");

        let meta = RecentSessionMeta {
            exists: true,
            size_bytes: 442 * 1024 * 1024,
            has_sidecar: true,
            source_kind: Some(SourceKind::Tp7Bundle),
            sample_rate: Some(48_000),
            bit_depth: Some(24),
            duration_sec: Some(930.0),
            track_count: Some(4),
            bpm: Some(110.0),
        };
        assert_eq!(
            format_recent_meta_summary(&meta),
            "TP7 · 442 MB · 15:30 · 4 TRK · 48k"
        );
        assert_eq!(format_recent_dropdown_meta(&meta), "TP7 · 442 MB · SC");

        let missing = RecentSessionMeta {
            exists: false,
            ..meta
        };
        assert_eq!(format_recent_meta_summary(&missing), "MISSING");
        assert_eq!(format_recent_dropdown_meta(&missing), "MISSING");
    }

    #[test]
    fn app_peak_hold_decay_and_min_viewport_states() {
        let dir = temp_config_dir("peak_hold_min");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new(store, hub);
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

        let mut app = RoughCutApp::new(store, hub);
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
        app.state.bypass = true;
        app.toggle_loop(48_000 * 10);
        let _ = ctx.run(input, |ctx| {
            app.update_ui(ctx);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indeterminate_progress_pulse_moves_strictly_left_to_right() {
        let width = 280.0;
        let mut prev = indeterminate_pulse_range(width, 0.0);
        // Within a single cycle (1 / 0.75 = 1.3333 s), the pulse advances monotonically rightward.
        for step in 1..12 {
            let t = f64::from(step) * 0.1;
            let cur = indeterminate_pulse_range(width, t);
            assert!(
                cur.0 > prev.0 && cur.1 > prev.1,
                "pulse must advance strictly left-to-right: prev={prev:?}, cur={cur:?} at t={t}"
            );
            prev = cur;
        }

        // At cycle wrap (t = 1.3334s), the pulse resets cleanly to the left edge.
        let wrapped = indeterminate_pulse_range(width, 1.34);
        assert!(wrapped.0 < 0.0 && wrapped.1 > 0.0);
    }

    #[test]
    fn top_bar_never_overlaps_flavor_pills_and_presets_at_min_width() {
        let dir = temp_config_dir("top_bar_overlap");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let hub = FileOpenHub::new_with_cli_arg(None);

        let mut app = RoughCutApp::new(store, hub);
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
    fn readout_name_column_expands_with_available_width() {
        let compact = ReadoutColumnLayout::from_inner_width(462.0);
        let wide = ReadoutColumnLayout::from_inner_width(582.0);

        assert!(wide.name > compact.name);
        assert!(wide.name >= 240.0, "expected >= 240px NAME width, got {}", wide.name);
        assert!(compact.state >= 54.0 && wide.state >= 54.0);
        assert!(
            compact.total_width() <= 462.0 - ReadoutColumnLayout::SCROLLBAR_GUTTER_PX + 0.01,
            "compact row must fit inside scrollbar gutter"
        );
        assert!(
            wide.total_width() <= 582.0 - ReadoutColumnLayout::SCROLLBAR_GUTTER_PX + 0.01,
            "wide row must fit inside scrollbar gutter"
        );
    }

    fn collect_text_shapes<'a>(
        shape: &'a egui::epaint::Shape,
        out: &mut Vec<&'a egui::epaint::TextShape>,
    ) {
        match shape {
            egui::epaint::Shape::Text(t) => out.push(t),
            egui::epaint::Shape::Vec(children) => {
                for child in children {
                    collect_text_shapes(child, out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn readout_table_columns_align_across_rows_and_never_truncate_state() {
        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);

        let probe = SessionProbe {
            source_path: PathBuf::from("/tmp/readout_align.wav"),
            source_kind: SourceKind::WavFile,
            name: "readout_align".to_owned(),
            metadata: SessionMetadata {
                sample_rate: 48_000,
                bit_depth: 24,
                num_frames: 48_000 * 90,
                bpm_acid: None,
                bpm_detected: Some(120.0),
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks: vec![
                roughcut_core::ingest::TrackProbe {
                    track_index: 1,
                    source_channels: (1, 1),
                    name: "Kick".to_owned(),
                    is_stereo: false,
                    is_silent: None,
                    peak_dbfs: None,
                    rms_dbfs: None,
                },
                roughcut_core::ingest::TrackProbe {
                    track_index: 2,
                    source_channels: (2, 3),
                    name: "Very_Long_Multitrack_Stem_Name_For_Alignment_Verification_Test_01"
                        .to_owned(),
                    is_stereo: true,
                    is_silent: None,
                    peak_dbfs: Some(-6.2),
                    rms_dbfs: Some(-18.4),
                },
                roughcut_core::ingest::TrackProbe {
                    track_index: 3,
                    source_channels: (11, 12),
                    name: "OH".to_owned(),
                    is_stereo: true,
                    is_silent: Some(true),
                    peak_dbfs: None,
                    rms_dbfs: None,
                },
            ],
        };

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 720.0),
            )),
            ..Default::default()
        };

        let mut last_output = None;
        for _ in 0..2 {
            last_output = Some(ctx.run(input.clone(), |ctx| {
                egui::Area::new(egui::Id::new("readout_align_test"))
                    .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                    .show(ctx, |ui| {
                        draw_session_readout_card(
                            ui,
                            "LOADING readout_align.wav",
                            Some(&probe),
                            None,
                            Some(12_345_678),
                            None,
                            0.25,
                            AMBER_LED,
                            false,
                        );
                    });
            }));
        }

        let output = last_output.expect("frame output");
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect_text_shapes(&clipped.shape, &mut texts);
        }

        let bounds_of = |t: &egui::epaint::TextShape| -> egui::Rect {
            t.galley.rect.translate(t.pos.to_vec2())
        };
        let find_one = |needle: &str| -> &egui::epaint::TextShape {
            texts
                .iter()
                .copied()
                .find(|t| t.galley.text() == needle)
                .unwrap_or_else(|| panic!("missing text shape {needle:?}"))
        };

        // TRK left alignment
        let trk_x = bounds_of(find_one("TRK")).min.x;
        for cell in ["01", "02", "03"] {
            let x = bounds_of(find_one(cell)).min.x;
            assert!((x - trk_x).abs() < 0.5, "TRK {cell} misaligned: {x} vs {trk_x}");
        }

        // CH left alignment
        let ch_x = bounds_of(find_one("CH")).min.x;
        for cell in ["M(1)", "S(2-3)", "S(11-12)"] {
            let x = bounds_of(find_one(cell)).min.x;
            assert!((x - ch_x).abs() < 0.5, "CH {cell} misaligned: {x} vs {ch_x}");
        }

        // NAME left alignment + elision on long stem name
        let name_x = bounds_of(find_one("NAME")).min.x;
        for cell in ["Kick", "OH"] {
            let x = bounds_of(find_one(cell)).min.x;
            assert!((x - name_x).abs() < 0.5, "NAME {cell} misaligned: {x} vs {name_x}");
        }
        let long_name_shape = texts
            .iter()
            .copied()
            .find(|t| t.galley.text().starts_with("Very_Long_Multitrack"))
            .expect("missing long stem name text shape");
        assert!(long_name_shape.galley.elided, "expected long stem name to elide");
        assert!(
            (bounds_of(long_name_shape).min.x - name_x).abs() < 0.5,
            "long NAME misaligned"
        );

        // PEAK & RMS right alignment
        let peak_max_x = bounds_of(find_one("PEAK")).max.x;
        let peak_val_x = bounds_of(find_one("-6.2")).max.x;
        assert!(
            (peak_val_x - peak_max_x).abs() < 0.5,
            "PEAK misaligned: {peak_val_x} vs {peak_max_x}"
        );
        let rms_max_x = bounds_of(find_one("RMS")).max.x;
        let rms_val_x = bounds_of(find_one("-18.4")).max.x;
        assert!(
            (rms_val_x - rms_max_x).abs() < 0.5,
            "RMS misaligned: {rms_val_x} vs {rms_max_x}"
        );

        // STATE left alignment + exact untruncated PROBED count
        let state_x = bounds_of(find_one("STATE")).min.x;
        let probed_shapes: Vec<_> = texts
            .iter()
            .copied()
            .filter(|t| t.galley.text() == "PROBED")
            .collect();
        assert_eq!(probed_shapes.len(), 2, "expected 2 untruncated PROBED cells");
        for p_shape in probed_shapes {
            let x = bounds_of(p_shape).min.x;
            assert!((x - state_x).abs() < 0.5, "PROBED misaligned: {x} vs {state_x}");
        }
        let silent_x = bounds_of(find_one("SILENT")).min.x;
        assert!(
            (silent_x - state_x).abs() < 0.5,
            "SILENT misaligned: {silent_x} vs {state_x}"
        );
    }
}
