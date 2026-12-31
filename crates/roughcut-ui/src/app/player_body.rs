//! Stacked vertical `PLAYER` mode workspace body.

use super::*;

impl RoughCutApp {
    /// Stacked vertical `PLAYER` workspace: compact raw waveform + transport + Master Monitor Gain
    /// on top, full-width `STEMS` mixer filling the primary body below (`640×480` min viewport).
    pub(super) fn draw_player_stacked_body(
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
            if range_opt.is_none() && self.state.set_export_scope(ExportScope::Full) {
                self.reset_done_export_state();
            }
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

}
