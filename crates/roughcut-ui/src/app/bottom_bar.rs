//! Bottom mastering console bar and render/export cluster.

use super::*;

impl RoughCutApp {
    pub(super) fn draw_bottom_bar(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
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

                // Single-row hardware master console deck (height 148 px, 100% window width).
                let avail_w = ui.available_width();
                let knob_gap = ((avail_w - 966.0).max(0.0) * 0.14).clamp(6.0, 22.0);
                let knobs_w = 4.0 * 96.0 + 3.0 * knob_gap;
                let center_w = 260.0 + 14.0 + 66.0;
                let group_gap = ((avail_w - knobs_w - center_w - ACTION_STACK_W) * 0.5).max(8.0);
                let deck_h = 148.0;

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
                                let stack_h = AB_SWITCH_HEIGHT + 8.0 + 48.0 + 8.0 + 40.0;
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

                                ui.add_space(8.0);

                                // 3×2 equal engraved export format keycap bank (3 × 72 + 2 × 4 = 224 px).
                                // Row 1: archival / fidelity (`WAV`, `FLAC`, `320`).
                                // Row 2: shareable / social (`CHAT`, `AAC`, `MP4`).
                                const ROW1_PILLS: &[(ExportFormat, &str, &str)] = &[
                                    (ExportFormat::Wav, "WAV", "24-bit Stereo WAV (-1.0 dBTP)"),
                                    (ExportFormat::Flac, "FLAC", "24-bit Lossless FLAC (-1.0 dBTP)"),
                                    (
                                        ExportFormat::Mp3Hq,
                                        "320",
                                        "MP3 320 kbps High Quality (-1.5 dBTP if lossy-only)",
                                    ),
                                ];
                                const ROW2_PILLS: &[(ExportFormat, &str, &str)] = &[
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
                                const PILL_W: f32 = 72.0;
                                let prev_ceiling = self.state.active_preview_ceiling_dbtp();
                                let mut formats_changed = false;
                                let mp4_active = self
                                    .state
                                    .export_config
                                    .formats
                                    .contains(&ExportFormat::Mp4);
                                let mp4_duration_over =
                                    self.state.mp4_scope_duration_exceeds_limit();
                                let mut mp4_rect_opt = None;

                                ui.allocate_ui_with_layout(
                                    egui::vec2(ACTION_STACK_W, 22.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        for &(fmt, label, tip) in ROW1_PILLS {
                                            let active =
                                                self.state.export_config.formats.contains(&fmt);
                                            if draw_format_micro_pill(
                                                ui, label, active, accent, PILL_W,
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

                                ui.add_space(4.0);

                                ui.allocate_ui_with_layout(
                                    egui::vec2(ACTION_STACK_W, 22.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        for &(fmt, label, tip) in ROW2_PILLS {
                                            let active =
                                                self.state.export_config.formats.contains(&fmt);
                                            if draw_format_micro_pill(
                                                ui, label, active, accent, PILL_W,
                                            )
                                            .on_hover_text(tip)
                                            .clicked()
                                            {
                                                self.state.toggle_export_format(fmt);
                                                formats_changed = true;
                                            }
                                        }

                                        let mp4_tip = if !self.ffmpeg_available {
                                            format!("{MP4_MISSING_FFMPEG_MSG} Right-click for clip settings.")
                                        } else if let Some(dur) = mp4_duration_over {
                                            format!(
                                                "{} Right-click or click gear for settings.",
                                                mp4_duration_limit_msg(dur)
                                            )
                                        } else if mp4_active {
                                            format!(
                                                "MP4 H.264 + AAC clip ({} · {} · {} fps). Right-click or click gear for settings.",
                                                self.state.export_config.video.aspect,
                                                self.state.export_config.video.style,
                                                self.state.export_config.video.fps,
                                            )
                                        } else {
                                            "Audio-reactive MP4 clip (-1.5 dBTP if lossy-only). Right-click for settings.".to_owned()
                                        };
                                        let outcome = draw_mp4_format_pill(
                                            ui,
                                            Mp4PillProps {
                                                active: mp4_active,
                                                accent,
                                                width: PILL_W,
                                                popover_open: self.mp4_popover_open,
                                                ffmpeg_available: self.ffmpeg_available,
                                                duration_over: mp4_duration_over.is_some(),
                                                tooltip: &mp4_tip,
                                            },
                                        );
                                        mp4_rect_opt = Some(outcome.rect);
                                        if outcome.toggle_clicked {
                                            self.state.toggle_export_format(ExportFormat::Mp4);
                                            formats_changed = true;
                                            if !self
                                                .state
                                                .export_config
                                                .formats
                                                .contains(&ExportFormat::Mp4)
                                            {
                                                self.mp4_popover_open = false;
                                            }
                                        }
                                        if outcome.gear_clicked || outcome.right_clicked {
                                            self.mp4_popover_open = !self.mp4_popover_open;
                                            if self.mp4_popover_open && !self.ffmpeg_available {
                                                self.ffmpeg_available =
                                                    roughcut_core::export::find_ffmpeg_executable()
                                                        .is_some();
                                            }
                                        }
                                    },
                                );
                                if let Some(mp4_rect) = mp4_rect_opt {
                                    if self.mp4_popover_open {
                                        self.draw_mp4_settings_popover(
                                            ctx,
                                            mp4_rect,
                                            accent,
                                            mp4_duration_over,
                                        );
                                    }
                                }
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

                                ui.add_space(8.0);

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
            ExportUiState::Idle | ExportUiState::Failed(_) => {
                let can_render = has_session && analysis_ready;
                let effective_scope = self.state.effective_export_scope();
                let enabled_cuts_count = self.state.enabled_cuts_count();
                let loop_tag = self
                    .state
                    .valid_loop_range_secs()
                    .map(|(start_sec, end_sec)| {
                        roughcut_core::export::format_range_tag(start_sec, end_sec)
                    });
                let mut scope_change = None;

                let (btn_label, highlight, btn_tip) =
                    if let ExportUiState::Failed(err) = &self.state.export_state {
                        (
                            "RETRY RENDER",
                            Some(CLIP_RED),
                            format!("Last export failed: {err}\nClick to retry (⌘E)"),
                        )
                    } else if has_session && !analysis_ready {
                        (
                            "Analyzing…",
                            None,
                            "Waiting for background Pass 1 analysis to finish".to_owned(),
                        )
                    } else if effective_scope == ExportScope::Cuts && enabled_cuts_count > 0 {
                        (
                            "RENDER",
                            None,
                            format!("Render {enabled_cuts_count} enabled Cut(s) (⌘E)"),
                        )
                    } else if let (ExportScope::Loop, Some(tag)) = (effective_scope, &loop_tag) {
                        (
                            "RENDER",
                            None,
                            format!("Render [A, B] loop ({tag}) (⌘E)"),
                        )
                    } else {
                        (
                            "RENDER",
                            None,
                            "Render full session in selected formats (⌘E)".to_owned(),
                        )
                    };

                // Exact `224 px` row: scope bank + `4 px` gap + RENDER plate.
                let bank_w = if enabled_cuts_count > 0 { 88.0 } else { 74.0 };
                let render_w = ACTION_STACK_W - bank_w - 4.0;
                ui.allocate_ui_with_layout(
                    egui::vec2(ACTION_STACK_W, 40.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        scope_change = draw_export_scope_bank(
                            ui,
                            effective_scope,
                            loop_tag.as_deref(),
                            enabled_cuts_count,
                            accent,
                        );
                        ui.allocate_ui(egui::vec2(render_w, 40.0), |ui| {
                            let resp =
                                draw_metallic_render_button(ui, btn_label, highlight, can_render)
                                    .on_hover_text(btn_tip);
                            if can_render && resp.clicked() {
                                action = RenderAction::TriggerRender;
                            }
                        });
                    },
                );

                if let Some(new_scope) = scope_change {
                    if self.state.set_export_scope(new_scope) {
                        self.reset_done_export_state();
                    }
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

                    let raw_label = if prog.detail.starts_with("Cut ") {
                        prog.detail.clone()
                    } else {
                        format!("{}: {}", prog.stage.label(), prog.detail)
                    };
                    let stage_txt = truncate_label(&raw_label, 28);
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

/// Recessed `FULL / LOOP` (or `FULL | LOOP` + `CUTS (N)`) selector bank alongside `RENDER`.
/// Returns `Some(new_scope)` when the user clicks an enabled segment.
fn draw_export_scope_bank(
    ui: &mut egui::Ui,
    scope: ExportScope,
    loop_tag: Option<&str>,
    enabled_cuts_count: usize,
    accent: egui::Color32,
) -> Option<ExportScope> {
    let has_loop = loop_tag.is_some();
    let has_cuts = enabled_cuts_count > 0;
    let bank_w = if has_cuts { 88.0 } else { 74.0 };
    let font_size = if has_cuts { 9.0 } else { 9.5 };
    let (bank_rect, _) =
        ui.allocate_exact_size(egui::vec2(bank_w, 40.0), egui::Sense::hover());
    if !ui.is_rect_visible(bank_rect) {
        return None;
    }

    {
        let painter = ui.painter();
        painter.rect(
            bank_rect,
            egui::Rounding::same(4.0),
            BG_RECESS,
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        painter.rect_stroke(
            bank_rect.shrink(1.0),
            egui::Rounding::same(3.0),
            egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 110)),
        );
    }

    let row_h = bank_rect.height() * 0.5;
    let loop_tip = match loop_tag {
        Some(tag) => format!("Export [A, B] loop ({tag}) with 15 ms edge fades"),
        None => "Set an [A]/[B] loop on the waveform (L) to export a range".to_owned(),
    };

    let mut result = None;
    let draw_segment = |ui: &mut egui::Ui,
                        id_idx: usize,
                        seg_rect: egui::Rect,
                        label: &str,
                        active: bool,
                        enabled: bool,
                        tip: &str|
     -> bool {
        let sense = if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        };
        let resp = ui
            .interact(seg_rect, ui.id().with(("export_scope_bank", id_idx)), sense)
            .on_hover_text(tip);
        let painter = ui.painter();
        let inner = seg_rect.shrink(1.5);
        if active {
            painter.rect_filled(
                inner,
                egui::Rounding::same(2.0),
                with_alpha(accent, 34),
            );
            painter.line_segment(
                [
                    egui::pos2(inner.left() + 2.0, inner.top() + 3.0),
                    egui::pos2(inner.left() + 2.0, inner.bottom() - 3.0),
                ],
                egui::Stroke::new(2.0_f32, accent),
            );
        } else if enabled && resp.hovered() {
            painter.rect_filled(
                inner,
                egui::Rounding::same(2.0),
                with_alpha(TEXT_PRIMARY, 16),
            );
        }
        let text_color = if active {
            TEXT_PRIMARY
        } else if enabled {
            TEXT_MUTED
        } else {
            with_alpha(TEXT_ENGRAVED, 115)
        };
        painter.text(
            egui::pos2(inner.center().x + 1.5, inner.center().y),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::new(font_size, egui::FontFamily::Monospace),
            text_color,
        );
        if resp.has_focus() {
            paint_focus_ring(painter, seg_rect, 2.0);
        }
        enabled && resp.clicked()
    };

    let (full_rect, loop_rect) = if has_cuts {
        let half_w = bank_rect.width() * 0.5;
        (
            egui::Rect::from_min_size(bank_rect.min, egui::vec2(half_w, row_h)),
            egui::Rect::from_min_size(
                egui::pos2(bank_rect.left() + half_w, bank_rect.top()),
                egui::vec2(half_w, row_h),
            ),
        )
    } else {
        (
            egui::Rect::from_min_size(bank_rect.min, egui::vec2(bank_rect.width(), row_h)),
            egui::Rect::from_min_size(
                egui::pos2(bank_rect.left(), bank_rect.top() + row_h),
                egui::vec2(bank_rect.width(), row_h),
            ),
        )
    };

    if draw_segment(
        ui,
        0,
        full_rect,
        "FULL",
        scope == ExportScope::Full,
        true,
        "Export the entire Session",
    ) {
        result = Some(ExportScope::Full);
    }
    if draw_segment(
        ui,
        1,
        loop_rect,
        "LOOP",
        scope == ExportScope::Loop && has_loop,
        has_loop,
        loop_tip.as_str(),
    ) {
        result = Some(ExportScope::Loop);
    }

    if has_cuts {
        let cuts_rect = egui::Rect::from_min_size(
            egui::pos2(bank_rect.left(), bank_rect.top() + row_h),
            egui::vec2(bank_rect.width(), row_h),
        );
        let cuts_label = format!(
            "{enabled_cuts_count} {}",
            if enabled_cuts_count == 1 {
                "CUT"
            } else {
                "CUTS"
            }
        );
        let cuts_tip = format!("Batch-render {enabled_cuts_count} enabled Cut(s) in a single pass");
        if draw_segment(
            ui,
            2,
            cuts_rect,
            &cuts_label,
            scope == ExportScope::Cuts,
            true,
            cuts_tip.as_str(),
        ) {
            result = Some(ExportScope::Cuts);
        }

        // Vertical divider between FULL and LOOP.
        let mid_x = bank_rect.left() + bank_rect.width() * 0.5;
        ui.painter().line_segment(
            [
                egui::pos2(mid_x, bank_rect.top() + 2.0),
                egui::pos2(mid_x, bank_rect.top() + row_h - 1.0),
            ],
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
    }

    // Engraved horizontal divider between top and bottom rows.
    let mid_y = bank_rect.top() + row_h;
    ui.painter().line_segment(
        [
            egui::pos2(bank_rect.left() + 2.0, mid_y),
            egui::pos2(bank_rect.right() - 2.0, mid_y),
        ],
        egui::Stroke::new(1.0_f32, BORDER_DARK),
    );

    result
}

struct Mp4PillProps<'a> {
    active: bool,
    accent: egui::Color32,
    width: f32,
    popover_open: bool,
    ffmpeg_available: bool,
    duration_over: bool,
    tooltip: &'a str,
}

struct Mp4PillOutcome {
    rect: egui::Rect,
    toggle_clicked: bool,
    gear_clicked: bool,
    right_clicked: bool,
}

fn draw_mp4_format_pill(ui: &mut egui::Ui, props: Mp4PillProps<'_>) -> Mp4PillOutcome {
    let Mp4PillProps {
        active,
        accent,
        width,
        popover_open,
        ffmpeg_available,
        duration_over,
        tooltip,
    } = props;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::hover());
    let gear_w = if active { 18.0 } else { 0.0 };
    let toggle_rect =
        egui::Rect::from_min_max(rect.min, egui::pos2(rect.right() - gear_w, rect.bottom()));
    let gear_rect =
        egui::Rect::from_min_max(egui::pos2(rect.right() - gear_w, rect.top()), rect.max);

    let toggle_resp = ui
        .interact(toggle_rect, ui.id().with("mp4_pill_toggle"), egui::Sense::click())
        .on_hover_text(tooltip);
    let gear_resp = active.then(|| {
        ui.interact(gear_rect, ui.id().with("mp4_pill_gear"), egui::Sense::click())
            .on_hover_text("MP4 clip settings (Aspect, Style, FPS)")
    });

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let any_hovered =
            toggle_resp.hovered() || gear_resp.as_ref().is_some_and(egui::Response::hovered);
        let led_color = if !active {
            egui::Color32::from_rgb(0x28, 0x2B, 0x32)
        } else if !ffmpeg_available {
            CLIP_RED
        } else if duration_over {
            AMBER_LED
        } else {
            accent
        };
        // Pin label and LED to the full keycap rect so activating the gear never shifts "MP4".
        paint_format_pill_chrome(
            painter,
            FormatPillChrome {
                rect,
                label_rect: rect,
                label: "MP4",
                active,
                hovered: any_hovered,
                border_active: active || popover_open,
                led_color,
                accent,
            },
        );

        if let Some(ref g_resp) = gear_resp {
            painter.line_segment(
                [
                    egui::pos2(gear_rect.left(), rect.top() + 3.0),
                    egui::pos2(gear_rect.left(), rect.bottom() - 3.0),
                ],
                egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 130)),
            );
            if popover_open || g_resp.hovered() {
                painter.rect_filled(
                    gear_rect.shrink(1.5),
                    egui::Rounding::same(1.5),
                    with_alpha(accent, if popover_open { 42 } else { 22 }),
                );
            }
            painter.text(
                egui::pos2(gear_rect.center().x, rect.center().y + 0.5),
                egui::Align2::CENTER_CENTER,
                "⚙",
                egui::FontId::new(9.5, egui::FontFamily::Proportional),
                if popover_open || g_resp.hovered() {
                    TEXT_PRIMARY
                } else {
                    TEXT_MUTED
                },
            );
            if g_resp.has_focus() {
                paint_focus_ring(painter, gear_rect, 2.0);
            }
        }

        if toggle_resp.has_focus() {
            paint_focus_ring(painter, toggle_rect, 3.0);
        }
    }

    let gear_clicked = gear_resp.as_ref().is_some_and(egui::Response::clicked);
    let right_clicked = toggle_resp.secondary_clicked()
        || gear_resp.as_ref().is_some_and(egui::Response::secondary_clicked);
    Mp4PillOutcome {
        rect,
        toggle_clicked: toggle_resp.clicked(),
        gear_clicked,
        right_clicked,
    }
}

impl RoughCutApp {
    fn draw_mp4_settings_popover(
        &mut self,
        ctx: &egui::Context,
        anchor_rect: egui::Rect,
        accent: egui::Color32,
        duration_over: Option<f64>,
    ) {
        use roughcut_core::config::{VideoAspect, VideoFps, VideoStyle};

        const STYLE_ROWS: [[(VideoStyle, &str); 3]; 2] = [
            [
                (VideoStyle::Auto, "Auto"),
                (VideoStyle::Ribbon, "Ribbon"),
                (VideoStyle::Crt, "CRT"),
            ],
            [
                (VideoStyle::Terrain, "Terrain"),
                (VideoStyle::Goniometer, "Goniometer"),
                (VideoStyle::Mirror, "Mirror"),
            ],
        ];
        let popover_w = 276.0_f32;
        let anchor_pos = egui::pos2(anchor_rect.right().max(popover_w + 8.0), anchor_rect.top() - 6.0);

        let area_resp = egui::Area::new(egui::Id::new("mp4_settings_popover"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_BOTTOM)
            .fixed_pos(anchor_pos)
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(BG_PANEL)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_DARK))
                    .rounding(egui::Rounding::same(4.0))
                    .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 4.0),
                        blur: 14.0,
                        spread: 0.0,
                        color: egui::Color32::from_black_alpha(135),
                    })
                    .show(ui, |ui| {
                        ui.set_width(popover_w - 20.0);
                        ui.spacing_mut().item_spacing = egui::vec2(4.0, 5.0);

                        let mut changed = false;

                        ui.label(
                            egui::RichText::new("MP4 clip settings")
                                .size(11.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );

                        // Aspect row
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [42.0, 20.0],
                                egui::Label::new(
                                    egui::RichText::new("Aspect").size(10.0).color(TEXT_MUTED),
                                ),
                            );
                            for (aspect, label) in [
                                (VideoAspect::Vertical9x16, "9:16"),
                                (VideoAspect::Square1x1, "1:1"),
                                (VideoAspect::Landscape16x9, "16:9"),
                            ] {
                                let selected = self.state.export_config.video.aspect == aspect;
                                if draw_popover_option(ui, label, selected, accent, true).clicked()
                                    && !selected
                                {
                                    self.state.export_config.video.aspect = aspect;
                                    changed = true;
                                }
                            }
                        });

                        // Style rows (compact 3×2 grid)
                        ui.horizontal_top(|ui| {
                            ui.add_sized(
                                [42.0, 20.0],
                                egui::Label::new(
                                    egui::RichText::new("Style").size(10.0).color(TEXT_MUTED),
                                ),
                            );
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                                for row in &STYLE_ROWS {
                                    ui.horizontal(|ui| {
                                        for &(style, label) in row {
                                            let selected =
                                                self.state.export_config.video.style == style;
                                            if draw_popover_option(
                                                ui, label, selected, accent, false,
                                            )
                                            .clicked()
                                                && !selected
                                            {
                                                self.state.export_config.video.style = style;
                                                changed = true;
                                            }
                                        }
                                    });
                                }
                            });
                        });

                        // FPS row
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [42.0, 20.0],
                                egui::Label::new(
                                    egui::RichText::new("FPS").size(10.0).color(TEXT_MUTED),
                                ),
                            );
                            for (fps, label) in [(VideoFps::Fps30, "30"), (VideoFps::Fps24, "24")] {
                                let selected = self.state.export_config.video.fps == fps;
                                if draw_popover_option(ui, label, selected, accent, true).clicked()
                                    && !selected
                                {
                                    self.state.export_config.video.fps = fps;
                                    changed = true;
                                }
                            }
                        });

                        if changed {
                            self.state.persist_video_export_config();
                            self.reset_done_export_state();
                        }

                        let show_footer = !self.ffmpeg_available
                            || duration_over.is_some()
                            || self.state.export_config.video.allow_long_video;
                        if show_footer {
                            ui.add_space(2.0);
                            let (sep_rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 1.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().line_segment(
                                [sep_rect.left_center(), sep_rect.right_center()],
                                egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 110)),
                            );
                            ui.add_space(2.0);
                            if !self.ffmpeg_available {
                                ui.label(
                                    egui::RichText::new(MP4_MISSING_FFMPEG_MSG)
                                        .size(9.5)
                                        .color(CLIP_RED),
                                );
                            } else {
                                if let Some(dur) = duration_over {
                                    ui.label(
                                        egui::RichText::new(mp4_duration_limit_msg(dur))
                                            .size(9.5)
                                            .color(AMBER_LED),
                                    );
                                }
                                ui.horizontal(|ui| {
                                    if duration_over.is_some() {
                                        let btn_label = format!(
                                            "Set {} Loop",
                                            format_duration_mmss(
                                                roughcut_core::export::MAX_DEFAULT_VIDEO_DURATION_SEC
                                            )
                                        );
                                        let loop_btn = egui::Button::new(
                                            egui::RichText::new(btn_label)
                                                .size(9.5)
                                                .color(TEXT_PRIMARY),
                                        )
                                        .min_size(egui::vec2(76.0, 20.0))
                                        .fill(with_alpha(accent, 34))
                                        .stroke(egui::Stroke::new(1.0_f32, accent))
                                        .rounding(egui::Rounding::same(2.5));
                                        if ui
                                            .add(loop_btn)
                                            .on_hover_text(
                                                "Place a movable 1:30 loop bracket and switch export scope to LOOP",
                                            )
                                            .clicked()
                                        {
                                            self.set_mp4_default_loop();
                                        }
                                    }

                                    let mut allow_long =
                                        self.state.export_config.video.allow_long_video;
                                    if ui
                                        .checkbox(
                                            &mut allow_long,
                                            egui::RichText::new("Allow long MP4")
                                                .size(9.5)
                                                .color(TEXT_MUTED),
                                        )
                                        .on_hover_text(
                                            "Permit MP4 renders longer than 1:30 (may take several minutes)",
                                        )
                                        .changed()
                                    {
                                        self.state.export_config.video.allow_long_video =
                                            allow_long;
                                        self.state.persist_video_export_config();
                                        self.reset_done_export_state();
                                    }
                                });
                            }
                        }
                    });
            });

        let esc_pressed = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer.interact_pos().is_some_and(|p| {
                    !area_resp.response.rect.contains(p) && !anchor_rect.contains(p)
                })
        });
        if esc_pressed || clicked_outside {
            self.mp4_popover_open = false;
        }
    }
}

fn draw_popover_option(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    accent: egui::Color32,
    mono: bool,
) -> egui::Response {
    let text = egui::RichText::new(label)
        .size(9.5)
        .color(if selected { TEXT_PRIMARY } else { TEXT_MUTED });
    let text = if mono { text.monospace() } else { text };
    let btn = egui::Button::new(text)
        .min_size(egui::vec2(38.0, 20.0))
        .fill(if selected {
            with_alpha(accent, 34)
        } else {
            BG_RECESS
        })
        .stroke(egui::Stroke::new(
            1.0_f32,
            if selected { accent } else { BORDER_DARK },
        ))
        .rounding(egui::Rounding::same(2.5));
    ui.add(btn)
}
