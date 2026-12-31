//! Top header bar, session/profile/audio menus, and profile save modals.

use super::*;

impl RoughCutApp {
    pub(super) fn draw_top_bar(&mut self, ctx: &egui::Context, telemetry: &TelemetrySnapshot) {
        let accent = flavor_accent(self.state.flavor_engine);
        let is_player = self.state.ui_mode == roughcut_core::config::UiMode::Player;
        let drawer_open =
            !is_player && self.state.stems_drawer_open && self.state.session.is_some();
        let left_cell_w = if is_player {
            104.0
        } else if drawer_open {
            self.stems_panel_width
                .clamp(STEMS_MIN_WIDTH, STEMS_MAX_WIDTH)
        } else if self.state.session.is_some() {
            270.0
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

                // Left seam-aligned header cell (`STEMS · OPEN · SPECTRUM`), centered symmetrically.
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

                if !is_player && self.state.session.is_some() {
                    let text_accent = flavor_text_accent(self.state.flavor_engine);
                    left_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if draw_spectrum_toggle_button(ui, self.state.rta_open, accent, text_accent)
                            .clicked()
                        {
                            self.state.rta_open = !self.state.rta_open;
                        }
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
                    right_rect.min + egui::vec2(8.0, 14.0),
                    right_rect.max - egui::vec2(8.0, 14.0),
                );
                let mut right_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(right_inner)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                let avail_right = right_ui.available_width();
                let compact_header = avail_right < 840.0;
                let short_brand = avail_right < 750.0;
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
                let div_pad = if compact_header { 1.0 } else { 8.0 };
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
                }
                let flavor_span_start = if !is_player {
                    right_ui.add_space(div_pad);
                    Some(right_ui.cursor().left())
                } else {
                    None
                };

                // Far-right compact utility buttons (`CUTS` drawer toggle at right edge, then `AUDIO`, `PRESETS`).
                // Drawn before the centered Flavor pills so `right_util_left` is exact on the same frame.
                let mut right_util_left = right_inner.right();
                right_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = if avail_right >= 725.0 { 6.0 } else { 4.0 };

                    if !is_player && self.state.session.is_some() {
                        let cuts_count =
                            self.state.session.as_ref().map_or(0, |s| s.cuts.len());
                        let cuts_open = self.state.cuts_drawer_open;
                        let cuts_lbl = if cuts_count > 0 {
                            format!("CUTS {cuts_count}")
                        } else {
                            "CUTS".to_owned()
                        };
                        let cuts_btn = egui::Button::new(
                            egui::RichText::new(cuts_lbl)
                                .size(if compact_header { 10.5 } else { 11.5 })
                                .strong()
                                .color(if cuts_open {
                                    TEXT_PRIMARY
                                } else {
                                    TEXT_ENGRAVED
                                }),
                        )
                        .min_size(egui::vec2(
                            if cuts_count > 0 {
                                if compact_header { 58.0 } else { 68.0 }
                            } else if compact_header {
                                46.0
                            } else {
                                54.0
                            },
                            28.0,
                        ))
                        .fill(if cuts_open {
                            with_alpha(accent, 34)
                        } else {
                            BG_RECESS
                        })
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            if cuts_open {
                                with_alpha(accent, 140)
                            } else {
                                BORDER_SUBTLE
                            },
                        ))
                        .rounding(egui::Rounding::same(3.0));
                        if ui
                            .add(cuts_btn)
                            .on_hover_text("Toggle CUTS drawer")
                            .clicked()
                        {
                            self.state.cuts_drawer_open = !self.state.cuts_drawer_open;
                        }
                    }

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
                    let presets_resp = draw_hardware_menu_button(ui, "presets_menu", "PRESETS", None, |ui| {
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
                    right_util_left = presets_resp.response.rect.left();
                });

                // Draw the 5 Flavor pills centered strictly inside `[span_start, right_util_left - 8.0]`.
                if let Some(span_start) = flavor_span_start {
                    let span_end = (right_util_left - base_spacing.max(8.0)).max(span_start);
                    let span_w = span_end - span_start;
                    let measure_flavor_w = |compact: bool, gap: f32| -> f32 {
                        let font = egui::FontId::new(
                            if compact { 9.0 } else { 10.5 },
                            egui::FontFamily::Proportional,
                        );
                        let (track_w, pad_left, gap_inner, pad_right, min_w) = if compact {
                            (18.0, 5.0, 4.5, 6.0, 58.0)
                        } else {
                            (22.0, 9.0, 7.0, 10.0, 88.0)
                        };
                        let sum: f32 = FlavorEngine::all()
                            .iter()
                            .map(|e| {
                                let g = right_ui.painter().layout_no_wrap(
                                    e.display_name().to_ascii_uppercase(),
                                    font.clone(),
                                    TEXT_PRIMARY,
                                );
                                (pad_left + track_w + gap_inner + g.size().x + pad_right).max(min_w)
                            })
                            .sum();
                        sum + 4.0 * gap
                    };
                    let full_w = measure_flavor_w(false, 5.0);
                    let use_compact_pills = span_w < full_w;
                    let pill_gap = if use_compact_pills { 3.0 } else { 5.0 };
                    let group_w = if use_compact_pills {
                        measure_flavor_w(true, pill_gap)
                    } else {
                        full_w
                    };
                    let flavor_rect = egui::Rect::from_min_max(
                        egui::pos2(span_start, right_inner.top()),
                        egui::pos2(span_end, right_inner.bottom()),
                    );
                    let mut flavor_ui = right_ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(flavor_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    flavor_ui.set_clip_rect(flavor_rect.intersect(right_ui.clip_rect()));
                    let center_pad = ((span_w - group_w) * 0.5).max(0.0);
                    if center_pad > 0.0 {
                        flavor_ui.add_space(center_pad);
                    }
                    flavor_ui.spacing_mut().item_spacing.x = pill_gap;
                    for engine in FlavorEngine::all() {
                        let is_selected = self.state.flavor_engine == engine;
                        let eng_accent = flavor_accent(engine);
                        let resp = draw_flavor_toggle_pill(
                            &mut flavor_ui,
                            engine.display_name(),
                            is_selected,
                            eng_accent,
                            use_compact_pills,
                        );
                        if resp.clicked() {
                            self.select_flavor_engine(engine);
                        }
                    }
                }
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

}
