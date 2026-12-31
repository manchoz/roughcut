//! Collapsible `CUTS (N)` drawer for managing named session Cuts.

use super::*;

const CUTS_DRAWER_WIDTH: f32 = 296.0;

impl RoughCutApp {
    pub(super) fn draw_cuts_drawer(&mut self, ctx: &egui::Context) {
        if !self.state.cuts_drawer_open || self.state.session.is_none() {
            return;
        }

        let accent = flavor_accent(self.state.flavor_engine);
        let text_accent = flavor_text_accent(self.state.flavor_engine);
        let has_loop = self.state.valid_loop_range_secs().is_some();
        let (total_cuts, has_rms_envelope, has_cue_markers) =
            self.state.session.as_ref().map_or((0, false, false), |s| {
                (
                    s.cuts.len(),
                    s.has_rms_envelope(),
                    !s.cue_markers().is_empty(),
                )
            });
        let enabled_cuts = self.state.enabled_cuts_count();
        let selected_cut_index = self.state.selected_cut_index;
        if total_cuts == 0 {
            self.pending_cut_replace = None;
        }

        let mut close_drawer = false;
        let mut add_from_loop = false;
        let mut request_detect = false;
        let mut request_from_cues = false;
        let mut confirm_replace: Option<PendingCutReplace> = None;
        let mut cancel_replace = false;
        let mut toggle_enabled: Option<(usize, bool)> = None;
        let mut rename_cut: Option<(usize, String)> = None;
        let mut audition_idx: Option<usize> = None;
        let mut delete_idx: Option<usize> = None;
        let mut copy_toml = false;
        let mut export_toml = false;

        egui::SidePanel::right("cuts_drawer")
            .resizable(false)
            .exact_width(CUTS_DRAWER_WIDTH)
            .frame(
                egui::Frame::none()
                    .fill(BG_CHASSIS)
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                ui.set_width(CUTS_DRAWER_WIDTH);
                ui.set_max_width(CUTS_DRAWER_WIDTH);
                let panel_rect = egui::Rect::from_min_size(
                    ui.max_rect().min,
                    egui::vec2(CUTS_DRAWER_WIDTH, ui.max_rect().height()),
                );
                ui.spacing_mut().item_spacing.y = 0.0;

                let header_inner_w = CUTS_DRAWER_WIDTH - 22.0;
                // Header bar: `CUTS (N)`, `+ From Loop`, close button.
                egui::Frame::none()
                    .fill(BG_RECESS)
                    .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .show(ui, |ui| {
                        ui.set_width(header_inner_w);
                        ui.set_max_width(header_inner_w);
                        ui.allocate_ui_with_layout(
                            egui::vec2(header_inner_w, 20.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                embossed_label(
                                    ui,
                                    format!("CUTS ({total_cuts})"),
                                    egui::FontId::new(10.5, egui::FontFamily::Proportional),
                                    TEXT_PRIMARY,
                                );
                                if total_cuts > 0 {
                                    ui.label(
                                        egui::RichText::new(format!("{enabled_cuts} on"))
                                            .size(9.5)
                                            .family(egui::FontFamily::Monospace)
                                            .color(TEXT_MUTED),
                                    );
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let close_btn =
                                            small_icon_btn("×", TEXT_MUTED, BORDER_DARK);
                                        if ui
                                            .add(close_btn)
                                            .on_hover_text("Collapse CUTS drawer")
                                            .clicked()
                                        {
                                            close_drawer = true;
                                        }

                                        let add_btn = egui::Button::new(
                                            egui::RichText::new("+ From Loop")
                                                .size(10.0)
                                                .strong()
                                                .color(if has_loop {
                                                    text_accent
                                                } else {
                                                    TEXT_ENGRAVED
                                                }),
                                        )
                                        .min_size(egui::vec2(76.0, 20.0))
                                        .fill(if has_loop {
                                            with_alpha(accent, 30)
                                        } else {
                                            BG_PANEL
                                        })
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            if has_loop {
                                                with_alpha(accent, 140)
                                            } else {
                                                BORDER_DARK
                                            },
                                        ))
                                        .rounding(egui::Rounding::same(3.0));
                                        let add_tip = if has_loop {
                                            "Promote the active [A, B] loop into a saved Cut"
                                        } else {
                                            "Set an [A]/[B] loop on the waveform (L) first"
                                        };
                                        if ui
                                            .add_enabled(has_loop, add_btn)
                                            .on_hover_text(add_tip)
                                            .clicked()
                                        {
                                            add_from_loop = true;
                                        }
                                    },
                                );
                            },
                        );
                    });

                let row_margin_x = 8.0_f32;
                let row_margin_y = 6.0_f32;
                let row_inner_w = CUTS_DRAWER_WIDTH - row_margin_x * 2.0 - 2.0;

                // Compact discovery bar: Pass 1 Detect Cuts (+ threshold/min-gap) & conditional From Cue Markers.
                egui::Frame::none()
                    .fill(blend_color(BG_CHASSIS, BG_RECESS, 0.55))
                    .inner_margin(egui::Margin::symmetric(8.0, 6.0))
                    .stroke(egui::Stroke::new(0.5_f32, BORDER_DARK))
                    .show(ui, |ui| {
                        ui.set_width(row_inner_w);
                        ui.set_max_width(row_inner_w);
                        ui.spacing_mut().item_spacing.y = 5.0;

                        ui.allocate_ui_with_layout(
                            egui::vec2(row_inner_w, 20.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.label(
                                    egui::RichText::new("Gap")
                                        .size(9.5)
                                        .color(TEXT_MUTED),
                                );
                                ui.add(
                                    egui::DragValue::new(&mut self.cut_detect_threshold_dbfs)
                                        .range(-72.0..=-12.0)
                                        .speed(0.5)
                                        .suffix(" dB")
                                        .fixed_decimals(0),
                                )
                                .on_hover_text("Quiet-gap silence threshold (dBFS)");

                                ui.add(
                                    egui::DragValue::new(&mut self.cut_detect_min_gap_sec)
                                        .range(0.5..=20.0)
                                        .speed(0.1)
                                        .suffix(" s")
                                        .fixed_decimals(1),
                                )
                                .on_hover_text("Minimum quiet gap duration (seconds) to split Cuts");

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let detect_btn = egui::Button::new(
                                            egui::RichText::new("Detect Cuts")
                                                .size(10.0)
                                                .strong()
                                                .color(if has_rms_envelope {
                                                    TEXT_PRIMARY
                                                } else {
                                                    TEXT_ENGRAVED
                                                }),
                                        )
                                        .min_size(egui::vec2(82.0, 20.0))
                                        .fill(if has_rms_envelope {
                                            BG_PANEL
                                        } else {
                                            BG_RECESS
                                        })
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            if has_rms_envelope {
                                                BORDER_SUBTLE
                                            } else {
                                                BORDER_DARK
                                            },
                                        ))
                                        .rounding(egui::Rounding::same(3.0));
                                        let detect_tip = if has_rms_envelope {
                                            "Detect Cuts from the in-memory Pass 1 100 ms RMS envelope (no disk re-read)"
                                        } else {
                                            "Waiting for Pass 1 RMS envelope analysis"
                                        };
                                        if ui
                                            .add_enabled(has_rms_envelope, detect_btn)
                                            .on_hover_text(detect_tip)
                                            .clicked()
                                        {
                                            request_detect = true;
                                        }
                                    },
                                );
                            },
                        );

                        if has_cue_markers {
                            let cue_btn = egui::Button::new(
                                egui::RichText::new("From Cue Markers")
                                    .size(10.0)
                                    .strong()
                                    .color(text_accent),
                            )
                            .min_size(egui::vec2(row_inner_w, 20.0))
                            .fill(with_alpha(accent, 18))
                            .stroke(egui::Stroke::new(1.0_f32, with_alpha(accent, 110)))
                            .rounding(egui::Rounding::same(3.0));
                            if ui
                                .add_sized(egui::vec2(row_inner_w, 20.0), cue_btn)
                                .on_hover_text(
                                    "Convert native Session Cue Markers into titled Cuts",
                                )
                                .clicked()
                            {
                                request_from_cues = true;
                            }
                        }

                        if let Some(pending) = self.pending_cut_replace {
                            egui::Frame::none()
                                .fill(with_alpha(AMBER_LED, 18))
                                .inner_margin(egui::Margin::symmetric(6.0, 5.0))
                                .stroke(egui::Stroke::new(1.0_f32, with_alpha(AMBER_LED, 130)))
                                .rounding(egui::Rounding::same(3.0))
                                .show(ui, |ui| {
                                    let inner_w = row_inner_w - 14.0;
                                    ui.set_width(inner_w);
                                    ui.set_max_width(inner_w);
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(inner_w, 20.0),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "Replace {total_cuts} {}?",
                                                    cut_noun(total_cuts)
                                                ))
                                                .size(10.0)
                                                .color(AMBER_LED),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x = 4.0;
                                                    let cancel_btn = egui::Button::new(
                                                        egui::RichText::new("Cancel")
                                                            .size(9.5)
                                                            .color(TEXT_MUTED),
                                                    )
                                                    .min_size(egui::vec2(46.0, 18.0))
                                                    .fill(BG_RECESS)
                                                    .stroke(egui::Stroke::new(
                                                        1.0_f32,
                                                        BORDER_DARK,
                                                    ))
                                                    .rounding(egui::Rounding::same(3.0));
                                                    if ui.add(cancel_btn).clicked() {
                                                        cancel_replace = true;
                                                    }
                                                    let confirm_btn = egui::Button::new(
                                                        egui::RichText::new("Replace")
                                                            .size(9.5)
                                                            .strong()
                                                            .color(BG_CHASSIS),
                                                    )
                                                    .min_size(egui::vec2(52.0, 18.0))
                                                    .fill(AMBER_LED)
                                                    .stroke(egui::Stroke::NONE)
                                                    .rounding(egui::Rounding::same(3.0));
                                                    if ui.add(confirm_btn).clicked() {
                                                        confirm_replace = Some(pending);
                                                    }
                                                },
                                            );
                                        },
                                    );
                                });
                        }
                    });

                const CHECK_W: f32 = 20.0;
                const PLAY_W: f32 = 24.0;
                const DEL_W: f32 = 22.0;
                const ROW_H: f32 = 22.0;
                const BTN_H: f32 = 20.0;
                const GAP: f32 = 6.0;
                const FOOTER_H: f32 = 38.0;

                let scroll_h = (ui.available_height() - FOOTER_H).max(48.0);

                // Scrollable Cut rows in canonical chronological order.
                ui.allocate_ui_with_layout(
                    egui::vec2(CUTS_DRAWER_WIDTH, scroll_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .max_width(CUTS_DRAWER_WIDTH)
                            .max_height(scroll_h)
                            .show(ui, |ui| {
                                ui.set_width(CUTS_DRAWER_WIDTH);
                                ui.set_max_width(CUTS_DRAWER_WIDTH);
                                let Some(sess) = &self.state.session else {
                                    return;
                                };
                                if sess.cuts.is_empty() {
                                    ui.add_space(18.0);
                                    ui.vertical_centered(|ui| {
                                        ui.label(
                                            egui::RichText::new("No Cuts yet")
                                                .size(11.5)
                                                .color(TEXT_MUTED),
                                        );
                                        ui.add_space(4.0);
                                        ui.label(
                                            egui::RichText::new(
                                                "Set an [A]/[B] loop on the waveform,\nthen click + From Loop.",
                                            )
                                            .size(10.0)
                                            .color(TEXT_ENGRAVED),
                                        );
                                    });
                                    return;
                                }

                                ui.spacing_mut().item_spacing.y = 0.0;
                                let cuts_snapshot = sess.cuts.clone();
                                for (idx, cut) in cuts_snapshot.iter().enumerate() {
                                    let is_selected = selected_cut_index == Some(idx);
                                    let row_bg = if is_selected {
                                        blend_color(BG_PANEL, accent, 0.10)
                                    } else if cut.enabled {
                                        BG_PANEL
                                    } else {
                                        blend_color(BG_CHASSIS, BG_PANEL, 0.35)
                                    };
                                    let row_stroke = if is_selected {
                                        egui::Stroke::new(0.8_f32, with_alpha(accent, 150))
                                    } else {
                                        egui::Stroke::new(0.5_f32, BORDER_DARK)
                                    };
                                    egui::Frame::none()
                                        .fill(row_bg)
                                        .inner_margin(egui::Margin::symmetric(
                                            row_margin_x,
                                            row_margin_y,
                                        ))
                                        .stroke(row_stroke)
                                        .show(ui, |ui| {
                                            ui.set_width(row_inner_w);
                                            ui.set_max_width(row_inner_w);
                                            ui.spacing_mut().item_spacing.y = 2.0;

                                            // Row 1: fixed-width columns on a shared vertical centerline.
                                            let title_w = (row_inner_w
                                                - CHECK_W
                                                - PLAY_W
                                                - DEL_W
                                                - GAP * 3.0)
                                                .max(60.0);
                                            ui.allocate_ui_with_layout(
                                                egui::vec2(row_inner_w, ROW_H),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x = GAP;

                                                    let mut enabled = cut.enabled;
                                                    if ui
                                                        .add_sized(
                                                            egui::vec2(CHECK_W, BTN_H),
                                                            egui::Checkbox::without_text(
                                                                &mut enabled,
                                                            ),
                                                        )
                                                        .on_hover_text(
                                                            "Include this Cut in multi-Cut export",
                                                        )
                                                        .changed()
                                                    {
                                                        toggle_enabled = Some((idx, enabled));
                                                    }

                                                    let mut title = cut.title.clone();
                                                    let resp = ui.add_sized(
                                                        egui::vec2(title_w, BTN_H),
                                                        egui::TextEdit::singleline(&mut title)
                                                            .id(ui.id().with((
                                                                "cut_title_edit",
                                                                cut.start_sec.to_bits(),
                                                                cut.end_sec.to_bits(),
                                                            )))
                                                            .vertical_align(egui::Align::Center)
                                                            .font(egui::FontId::new(
                                                                11.0,
                                                                egui::FontFamily::Proportional,
                                                            ))
                                                            .text_color(if cut.enabled {
                                                                TEXT_PRIMARY
                                                            } else {
                                                                TEXT_MUTED
                                                            }),
                                                    );
                                                    if resp.changed() {
                                                        rename_cut = Some((idx, title));
                                                    }

                                                    let play_btn = egui::Button::new(
                                                        egui::RichText::new("▶")
                                                            .size(10.0)
                                                            .color(text_accent),
                                                    )
                                                    .min_size(egui::vec2(PLAY_W, BTN_H))
                                                    .fill(BG_RECESS)
                                                    .stroke(egui::Stroke::new(
                                                        1.0_f32,
                                                        BORDER_SUBTLE,
                                                    ))
                                                    .rounding(egui::Rounding::same(3.0));
                                                    if ui
                                                        .add_sized(
                                                            egui::vec2(PLAY_W, BTN_H),
                                                            play_btn,
                                                        )
                                                        .on_hover_text(
                                                            "Audition Cut in player loop",
                                                        )
                                                        .clicked()
                                                    {
                                                        audition_idx = Some(idx);
                                                    }

                                                    let del_btn = small_icon_btn(
                                                        "×",
                                                        TEXT_MUTED,
                                                        BORDER_DARK,
                                                    );
                                                    if ui
                                                        .add_sized(
                                                            egui::vec2(DEL_W, BTN_H),
                                                            del_btn,
                                                        )
                                                        .on_hover_text("Delete Cut")
                                                        .clicked()
                                                    {
                                                        delete_idx = Some(idx);
                                                    }
                                                },
                                            );

                                            // Row 2: Cut index, start–end timestamps, and duration.
                                            let dur = (cut.end_sec - cut.start_sec).max(0.0);
                                            let meta_line = format!(
                                                "{:02}  {} – {}  ({})",
                                                idx + 1,
                                                format_cut_timestamp(cut.start_sec),
                                                format_cut_timestamp(cut.end_sec),
                                                format_cut_timestamp(dur),
                                            );
                                            ui.allocate_ui_with_layout(
                                                egui::vec2(row_inner_w, 14.0),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x = 0.0;
                                                    ui.add_space(CHECK_W + GAP);
                                                    ui.label(
                                                        egui::RichText::new(meta_line)
                                                            .size(9.5)
                                                            .family(egui::FontFamily::Monospace)
                                                            .color(if cut.enabled {
                                                                TEXT_MUTED
                                                            } else {
                                                                TEXT_ENGRAVED
                                                            }),
                                                    );
                                                },
                                            );
                                        });
                                }
                            });
                    },
                );

                // Fixed footer bar (always rendered so 0 -> 1 Cut produces zero layout shift).
                let has_cuts = total_cuts > 0;
                egui::Frame::none()
                    .fill(BG_RECESS)
                    .inner_margin(egui::Margin::symmetric(8.0, 7.0))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .show(ui, |ui| {
                        ui.set_width(row_inner_w);
                        ui.set_max_width(row_inner_w);
                        let btn_gap = 6.0_f32;
                        let btn_w = (row_inner_w - btn_gap) * 0.5;
                        ui.allocate_ui_with_layout(
                            egui::vec2(row_inner_w, 22.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = btn_gap;
                                let copy_btn = egui::Button::new(
                                    egui::RichText::new("Copy TOML")
                                        .size(10.0)
                                        .strong()
                                        .color(if has_cuts {
                                            TEXT_PRIMARY
                                        } else {
                                            TEXT_ENGRAVED
                                        }),
                                )
                                .min_size(egui::vec2(btn_w, 22.0))
                                .fill(BG_PANEL)
                                .stroke(egui::Stroke::new(
                                    1.0_f32,
                                    if has_cuts { BORDER_SUBTLE } else { BORDER_DARK },
                                ))
                                .rounding(egui::Rounding::same(3.0));
                                if ui
                                    .add_enabled_ui(has_cuts, |ui| {
                                        ui.add_sized(egui::vec2(btn_w, 22.0), copy_btn)
                                    })
                                    .inner
                                    .on_hover_text("Copy standalone [[cuts]] TOML to clipboard")
                                    .clicked()
                                {
                                    copy_toml = true;
                                }

                                let export_busy = self.cuts_toml_save_rx.is_some();
                                let can_export = has_cuts && !export_busy;
                                let export_btn = egui::Button::new(
                                    egui::RichText::new(if export_busy {
                                        "Saving…"
                                    } else {
                                        "Export TOML…"
                                    })
                                    .size(10.0)
                                    .strong()
                                    .color(if can_export {
                                        text_accent
                                    } else {
                                        TEXT_ENGRAVED
                                    }),
                                )
                                .min_size(egui::vec2(btn_w, 22.0))
                                .fill(if can_export {
                                    with_alpha(accent, 26)
                                } else {
                                    BG_PANEL
                                })
                                .stroke(egui::Stroke::new(
                                    1.0_f32,
                                    if can_export {
                                        with_alpha(accent, 140)
                                    } else {
                                        BORDER_DARK
                                    },
                                ))
                                .rounding(egui::Rounding::same(3.0));
                                if ui
                                    .add_enabled_ui(can_export, |ui| {
                                        ui.add_sized(egui::vec2(btn_w, 22.0), export_btn)
                                    })
                                    .inner
                                    .on_hover_text(
                                        "Save standalone [[cuts]] TOML without modifying the session sidecar",
                                    )
                                    .clicked()
                                {
                                    export_toml = true;
                                }
                            },
                        );
                    });

                // Recessed left seam dividing drawer from center well.

                // Recessed left seam dividing drawer from center well.
                paint_recessed_groove_v(
                    ui.painter(),
                    panel_rect.left() + 0.5,
                    panel_rect.top(),
                    panel_rect.bottom(),
                );
            });

        if close_drawer {
            self.state.cuts_drawer_open = false;
            self.pending_cut_replace = None;
        }
        if cancel_replace {
            self.pending_cut_replace = None;
        }
        if request_detect {
            if total_cuts > 0 {
                self.pending_cut_replace = Some(PendingCutReplace::Detect);
            } else {
                confirm_replace = Some(PendingCutReplace::Detect);
            }
        }
        if request_from_cues {
            if total_cuts > 0 {
                self.pending_cut_replace = Some(PendingCutReplace::CueMarkers);
            } else {
                confirm_replace = Some(PendingCutReplace::CueMarkers);
            }
        }
        if let Some(action) = confirm_replace {
            self.pending_cut_replace = None;
            match action {
                PendingCutReplace::Detect => {
                    let opts = roughcut_core::dsp::CutDetectionOptions {
                        silence_threshold_dbfs: self.cut_detect_threshold_dbfs,
                        min_gap_sec: self.cut_detect_min_gap_sec,
                        ..roughcut_core::dsp::CutDetectionOptions::default()
                    };
                    let count = self.state.detect_cuts_from_analysis(&opts);
                    self.reset_done_export_state();
                    self.state.status_toast = Some((
                        if count == 0 {
                            "No Cuts detected with current Gap settings".to_owned()
                        } else {
                            format!("Detected {count} {}", cut_noun(count))
                        },
                        false,
                    ));
                }
                PendingCutReplace::CueMarkers => {
                    let count = self.state.replace_cuts_from_cue_markers();
                    self.reset_done_export_state();
                    self.state.status_toast = Some((
                        format!("Imported {count} {} from Cue Markers", cut_noun(count)),
                        false,
                    ));
                }
            }
        }
        if add_from_loop && self.state.add_cut_from_loop().is_some() {
            self.reset_done_export_state();
        }
        if let Some((idx, enabled)) = toggle_enabled {
            if self.state.set_cut_enabled(idx, enabled) {
                self.reset_done_export_state();
            }
        }
        if let Some((idx, title)) = rename_cut {
            if self.state.rename_cut(idx, title) {
                self.reset_done_export_state();
            }
        }
        if let Some(idx) = audition_idx {
            if let Some((start_frame, end_frame)) = self.state.audition_cut(idx) {
                self.set_loop_range(Some((start_frame, end_frame)));
                self.seek_clamped(start_frame);
            }
        }
        if let Some(idx) = delete_idx {
            if self.state.delete_cut(idx) {
                self.reset_done_export_state();
            }
        }
        if copy_toml {
            match self.state.cuts_to_toml() {
                Ok(toml) => {
                    ctx.copy_text(toml);
                    self.state.status_toast =
                        Some(("Copied Cuts TOML to clipboard".to_owned(), false));
                }
                Err(err) => {
                    self.state.status_toast = Some((format!("Copy TOML failed: {err}"), true));
                }
            }
        }
        if export_toml && self.cuts_toml_save_rx.is_none() {
            match self.state.cuts_to_toml() {
                Ok(toml) => {
                    let default_name = self.state.cuts_toml_default_filename();
                    self.cuts_toml_save_rx =
                        Some(request_save_cuts_toml_async(default_name, toml, ctx.clone()));
                }
                Err(err) => {
                    self.state.status_toast = Some((format!("Export TOML failed: {err}"), true));
                }
            }
        }
    }
}

fn small_icon_btn(label: &str, color: egui::Color32, border: egui::Color32) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).size(12.0).color(color))
        .min_size(egui::vec2(20.0, 20.0))
        .fill(BG_RECESS)
        .stroke(egui::Stroke::new(1.0_f32, border))
        .rounding(egui::Rounding::same(3.0))
}

fn cut_noun(count: usize) -> &'static str {
    if count == 1 {
        "Cut"
    } else {
        "Cuts"
    }
}

fn format_cut_timestamp(sec: f64) -> String {
    let clamped = sec.max(0.0);
    let total_secs = clamped.floor() as u64;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}
