//! Central panel dispatch, banners, empty state, and MASTER oscilloscope/RTA well.

use super::*;

impl RoughCutApp {
    pub(super) fn draw_central_panel(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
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

            let body_h = (ui.available_height() - 31.0).max(150.0);
            let rta_h = if self.state.rta_open {
                (body_h * 0.32).clamp(110.0, 180.0)
            } else {
                0.0
            };
            let wave_h = if self.state.rta_open {
                (body_h - rta_h - 1.0).max(150.0)
            } else {
                body_h
            };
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
                        cue_markers: sess.cue_markers(),
                        cuts: sess.cuts.as_slice(),
                        selected_cut_index: self.state.selected_cut_index,
                        accent,
                        bypassed: self.state.bypass.is_bypassed(),
                        show_raw_outline: self.show_raw_outline,
                        snap_loop_duration_sec: (self
                            .state
                            .export_config
                            .formats
                            .contains(&ExportFormat::Mp4)
                            && !self.state.export_config.video.allow_long_video)
                            .then_some(roughcut_core::export::MAX_DEFAULT_VIDEO_DURATION_SEC),
                    };
                    wave_actions = draw_waveform_overview(ui, props);
                }
            });

            if self.state.rta_open {
                let (rta_sep_rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 1.0),
                    egui::Sense::hover(),
                );
                ui.painter().line_segment(
                    [rta_sep_rect.left_center(), rta_sep_rect.right_center()],
                    egui::Stroke::new(1.0_f32, BORDER_DARK),
                );
                let (rta_rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), rta_h),
                    egui::Sense::hover(),
                );
                let flavor_active = !self.state.bypass.is_bypassed();
                if let Some(SpectrumAction::ToggleMatchRef) = draw_spectrum_analyzer(
                    ui,
                    rta_rect,
                    SpectrumViewProps {
                        analyzer: &self.spectrum,
                        accent,
                        flavor_active,
                        show_match_ref: self.rta_show_match_ref,
                    },
                ) {
                    self.rta_show_match_ref = !self.rta_show_match_ref;
                }
            }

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
                let loop_range = sess.loop_range;
                let mp4_limit_sec = (self
                    .state
                    .export_config
                    .formats
                    .contains(&ExportFormat::Mp4)
                    && !self.state.export_config.video.allow_long_video)
                    .then_some(roughcut_core::export::MAX_DEFAULT_VIDEO_DURATION_SEC);
                let footer_w = footer_rect.width();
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

                if let Some((ls, le)) = loop_range {
                    let start_sec = ls as f64 / f64::from(sr.max(1));
                    let end_sec = le as f64 / f64::from(sr.max(1));
                    let dur_sec = (end_sec - start_sec).max(0.0);
                    let start_txt = format_duration_mmss(start_sec);
                    let end_txt = format_duration_mmss(end_sec);
                    let dur_txt = format_duration_mmss(dur_sec);
                    let mp4_over = mp4_limit_sec.is_some_and(|lim| dur_sec > lim);
                    let show_dur = footer_w >= 560.0;
                    let border_col = if mp4_over && loop_enabled {
                        AMBER_LED
                    } else if loop_enabled {
                        accent
                    } else {
                        BORDER_SUBTLE
                    };
                    let tip = if mp4_over {
                        format!(
                            "Loop {start_txt}–{end_txt} ({dur_txt}) exceeds 1:30 MP4 limit — click to jump to start"
                        )
                    } else {
                        format!(
                            "Loop {start_txt}–{end_txt} ({dur_txt}) — click to jump to start"
                        )
                    };

                    egui::Frame::none()
                        .fill(BG_RECESS)
                        .stroke(egui::Stroke::new(1.0_f32, border_col))
                        .rounding(egui::Rounding::same(3.0))
                        .inner_margin(egui::Margin::symmetric(5.0, 2.0))
                        .show(&mut footer_ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.horizontal(|ui| {
                                let mut job = egui::text::LayoutJob::default();
                                let font_id =
                                    egui::FontId::new(9.5, egui::FontFamily::Monospace);
                                let range_col = if loop_enabled {
                                    TEXT_PRIMARY
                                } else {
                                    TEXT_MUTED
                                };
                                job.append(
                                    &format!("{start_txt}–{end_txt}"),
                                    0.0,
                                    egui::TextFormat {
                                        font_id: font_id.clone(),
                                        color: range_col,
                                        ..Default::default()
                                    },
                                );
                                if show_dur {
                                    let dur_col = if mp4_over {
                                        AMBER_LED
                                    } else if loop_enabled {
                                        TEXT_MUTED
                                    } else {
                                        with_alpha(TEXT_MUTED, 150)
                                    };
                                    job.append(
                                        &format!(" ({dur_txt})"),
                                        0.0,
                                        egui::TextFormat {
                                            font_id,
                                            color: dur_col,
                                            ..Default::default()
                                        },
                                    );
                                }
                                let range_resp = ui
                                    .add(egui::Label::new(job).sense(egui::Sense::click()))
                                    .on_hover_text(tip);
                                if range_resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if range_resp.clicked() {
                                    seek_target = Some(ls);
                                }

                                let clr_resp = ui
                                    .add(
                                        egui::Label::new(
                                            egui::RichText::new("×")
                                                .size(10.5)
                                                .color(TEXT_MUTED),
                                        )
                                        .sense(egui::Sense::click()),
                                    )
                                    .on_hover_text("Clear loop region");
                                if clr_resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if clr_resp.clicked() {
                                    clear_loop = true;
                                }
                            });
                        });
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

        self.apply_waveform_actions(wave_actions);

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
            self.seek_clamped(frame);
        }
    }

}
