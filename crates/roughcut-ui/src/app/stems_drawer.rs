//! Collapsible MASTER `STEMS` drawer and Auto-Trim control bar.

use super::*;

impl RoughCutApp {
    pub(super) fn draw_auto_trim_bar(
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

    pub(super) fn draw_stems_drawer(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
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

}
