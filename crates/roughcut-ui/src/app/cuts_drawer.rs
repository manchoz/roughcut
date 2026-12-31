//! Collapsible `CUTS (N)` drawer for managing named session Cuts.

use super::*;

impl RoughCutApp {
    pub(super) fn draw_cuts_drawer(&mut self, ctx: &egui::Context) {
        if !self.state.cuts_drawer_open || self.state.session.is_none() {
            return;
        }

        let accent = flavor_accent(self.state.flavor_engine);
        let text_accent = flavor_text_accent(self.state.flavor_engine);
        let has_loop = self.state.valid_loop_range_secs().is_some();
        let total_cuts = self.state.session.as_ref().map_or(0, |s| s.cuts.len());
        let enabled_cuts = self.state.enabled_cuts_count();

        let mut close_drawer = false;
        let mut add_from_loop = false;
        let mut toggle_enabled: Option<(usize, bool)> = None;
        let mut rename_cut: Option<(usize, String)> = None;
        let mut audition_idx: Option<usize> = None;
        let mut delete_idx: Option<usize> = None;

        egui::SidePanel::right("cuts_drawer")
            .resizable(true)
            .default_width(296.0)
            .min_width(248.0)
            .max_width(420.0)
            .frame(
                egui::Frame::none()
                    .fill(BG_CHASSIS)
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                let panel_rect = ui.max_rect();
                ui.spacing_mut().item_spacing.y = 0.0;

                // Header bar: `CUTS (N)`, `+ From Loop`, close button.
                egui::Frame::none()
                    .fill(BG_RECESS)
                    .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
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
                                    let close_btn = egui::Button::new(
                                        egui::RichText::new("×")
                                            .size(13.0)
                                            .color(TEXT_MUTED),
                                    )
                                    .min_size(egui::vec2(20.0, 20.0))
                                    .fill(BG_PANEL)
                                    .stroke(egui::Stroke::new(1.0_f32, BORDER_DARK))
                                    .rounding(egui::Rounding::same(3.0));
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
                        });
                    });

                // Scrollable Cut rows in canonical chronological order.
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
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
                            let row_bg = if cut.enabled {
                                BG_PANEL
                            } else {
                                blend_color(BG_CHASSIS, BG_PANEL, 0.35)
                            };
                            egui::Frame::none()
                                .fill(row_bg)
                                .inner_margin(egui::Margin::symmetric(8.0, 6.0))
                                .stroke(egui::Stroke::new(0.5_f32, BORDER_DARK))
                                .show(ui, |ui| {
                                    // Row 1: enable checkbox, inline editable title, audition, delete.
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        let mut enabled = cut.enabled;
                                        if ui
                                            .checkbox(&mut enabled, "")
                                            .on_hover_text("Include this Cut in multi-Cut export")
                                            .changed()
                                        {
                                            toggle_enabled = Some((idx, enabled));
                                        }

                                        let mut title = cut.title.clone();
                                        let title_w = (ui.available_width() - 52.0).max(80.0);
                                        let resp = ui.add_sized(
                                            egui::vec2(title_w, 20.0),
                                            egui::TextEdit::singleline(&mut title)
                                                .id(ui.id().with(("cut_title_edit", idx)))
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
                                        .min_size(egui::vec2(22.0, 20.0))
                                        .fill(BG_RECESS)
                                        .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .rounding(egui::Rounding::same(3.0));
                                        if ui
                                            .add(play_btn)
                                            .on_hover_text("Audition Cut in player loop")
                                            .clicked()
                                        {
                                            audition_idx = Some(idx);
                                        }

                                        let del_btn = egui::Button::new(
                                            egui::RichText::new("×")
                                                .size(12.0)
                                                .color(TEXT_MUTED),
                                        )
                                        .min_size(egui::vec2(20.0, 20.0))
                                        .fill(BG_RECESS)
                                        .stroke(egui::Stroke::new(1.0_f32, BORDER_DARK))
                                        .rounding(egui::Rounding::same(3.0));
                                        if ui
                                            .add(del_btn)
                                            .on_hover_text("Delete Cut")
                                            .clicked()
                                        {
                                            delete_idx = Some(idx);
                                        }
                                    });

                                    // Row 2: track index, start–end timestamps, and duration.
                                    ui.add_space(2.0);
                                    let dur = (cut.end_sec - cut.start_sec).max(0.0);
                                    let meta_line = format!(
                                        "{:02}  {} – {}  ({})",
                                        idx + 1,
                                        format_cut_timestamp(cut.start_sec),
                                        format_cut_timestamp(cut.end_sec),
                                        format_cut_timestamp(dur),
                                    );
                                    ui.horizontal(|ui| {
                                        ui.add_space(24.0);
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
                                    });
                                });
                        }
                    });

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
                self.audio_engine.seek(start_frame);
            }
        }
        if let Some(idx) = delete_idx {
            if self.state.delete_cut(idx) {
                self.reset_done_export_state();
            }
        }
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
