//! Loading, session info, and keyboard shortcuts overlays.

use super::*;

impl RoughCutApp {
    pub(super) fn draw_loading_overlay(&self, ctx: &egui::Context, accent: egui::Color32) {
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

    pub(super) fn draw_info_overlay(&mut self, ctx: &egui::Context, accent: egui::Color32) {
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

    pub(super) fn toggle_shortcuts_overlay(&mut self) {
        self.shortcuts_overlay_open = !self.shortcuts_overlay_open;
        if self.shortcuts_overlay_open {
            self.info_overlay_open = false;
        }
    }

    pub(super) fn draw_shortcuts_pill(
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

    pub(super) fn draw_shortcuts_overlay(&mut self, ctx: &egui::Context, accent: egui::Color32) {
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
                                    ("A", "Toggle Master RTA (MASTER)"),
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

}
