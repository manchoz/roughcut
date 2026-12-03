//! Tactile hardware toggle pills, A/B bypass housing switch, and brushed metallic render plate.

use crate::theme::{
    blend_color, with_alpha, AMBER_LED, BG_PANEL, BG_RECESS, BORDER_DARK, BORDER_SUBTLE,
    BTN_RENDER_BG, BTN_RENDER_TEXT, TEXT_ENGRAVED, TEXT_MUTED, TEXT_PRIMARY,
};

/// Renders a recessed hardware Flavor selector pill with a mechanical horizontal toggle-switch
/// glyph on the left and clean uppercase faceplate lettering on the right.
pub fn draw_flavor_toggle_pill(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    accent: egui::Color32,
    compact: bool,
) -> egui::Response {
    let upper = label.to_ascii_uppercase();
    let font = egui::FontId::new(
        if compact { 9.5 } else { 10.5 },
        egui::FontFamily::Proportional,
    );
    let galley = ui.painter().layout_no_wrap(upper, font, TEXT_PRIMARY);

    let track_w = 22.0;
    let track_h = 12.0;
    let pad_left = if compact { 6.0 } else { 8.0 };
    let gap = if compact { 5.0 } else { 7.0 };
    let pad_right = if compact { 7.0 } else { 9.0 };
    let min_w = if compact { 74.0 } else { 88.0 };
    let pill_w = (pad_left + track_w + gap + galley.size().x + pad_right).max(min_w);
    let pill_h = 28.0;

    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(pill_w, pill_h), egui::Sense::click());

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = response.hovered();
        let pressed = response.is_pointer_button_down_on();

        let active_base = blend_color(egui::Color32::from_rgb(0x28, 0x2B, 0x32), accent, 0.24);
        let fill = if selected {
            if hovered {
                blend_color(active_base, TEXT_PRIMARY, 0.08)
            } else {
                active_base
            }
        } else if pressed {
            egui::Color32::from_rgb(0x14, 0x16, 0x1A)
        } else if hovered {
            egui::Color32::from_rgb(0x23, 0x26, 0x2C)
        } else {
            egui::Color32::from_rgb(0x18, 0x1A, 0x1E)
        };

        let outer_stroke = if selected {
            blend_color(BORDER_DARK, accent, 0.30)
        } else {
            BORDER_DARK
        };
        let inner_stroke = if selected {
            blend_color(BORDER_SUBTLE, accent, 0.45)
        } else if hovered {
            with_alpha(TEXT_MUTED, 110)
        } else {
            with_alpha(BORDER_SUBTLE, 140)
        };

        // Subtle 2 px underside drop shadow + outer dark recessed bezel + inner metallic bevel.
        painter.rect_filled(
            rect.translate(egui::vec2(0.0, 2.0)),
            egui::Rounding::same(4.5),
            egui::Color32::from_black_alpha(70),
        );
        painter.rect(
            rect,
            egui::Rounding::same(4.0),
            fill,
            egui::Stroke::new(1.0_f32, outer_stroke),
        );
        painter.rect_stroke(
            rect.shrink(1.0),
            egui::Rounding::same(3.0),
            egui::Stroke::new(0.8_f32, inner_stroke),
        );
        painter.line_segment(
            [
                egui::pos2(rect.left() + 4.0, rect.top() + 1.2),
                egui::pos2(rect.right() - 4.0, rect.top() + 1.2),
            ],
            egui::Stroke::new(
                0.8_f32,
                egui::Color32::from_white_alpha(if selected { 18 } else { 10 }),
            ),
        );

        // Left mechanical toggle-switch track (22 x 12 px).
        let track_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + pad_left, rect.center().y - track_h * 0.5),
            egui::vec2(track_w, track_h),
        );
        let track_fill = if selected {
            blend_color(BG_RECESS, accent, 0.16)
        } else {
            egui::Color32::from_rgb(0x0B, 0x0D, 0x10)
        };
        painter.rect(
            track_rect,
            egui::Rounding::same(track_h * 0.5),
            track_fill,
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        painter.rect_stroke(
            track_rect.shrink(0.8),
            egui::Rounding::same((track_h * 0.5 - 0.8).max(1.0)),
            egui::Stroke::new(
                0.7_f32,
                if selected {
                    with_alpha(accent, 110)
                } else {
                    with_alpha(BORDER_SUBTLE, 120)
                },
            ),
        );

        // Round machined thumb knob sliding left <-> right inside the track.
        let thumb_r = 4.3;
        let thumb_inset = 6.0;
        let thumb_cx = if selected {
            track_rect.right() - thumb_inset
        } else {
            track_rect.left() + thumb_inset
        };
        let thumb_center = egui::pos2(thumb_cx, track_rect.center().y);

        if selected {
            let glow = accent;
            painter.circle_filled(thumb_center, thumb_r + 3.2, with_alpha(glow, 45));
            painter.circle_filled(
                thumb_center,
                thumb_r,
                blend_color(egui::Color32::from_rgb(0xB8, 0xBE, 0xC8), glow, 0.48),
            );
            painter.circle_stroke(
                thumb_center,
                thumb_r,
                egui::Stroke::new(0.9_f32, blend_color(BORDER_DARK, glow, 0.55)),
            );
            painter.circle_filled(
                thumb_center + egui::vec2(-1.1, -1.1),
                1.3,
                with_alpha(egui::Color32::WHITE, 145),
            );
        } else {
            painter.circle_filled(
                thumb_center + egui::vec2(0.0, 0.8),
                thumb_r,
                egui::Color32::from_black_alpha(120),
            );
            painter.circle_filled(thumb_center, thumb_r, egui::Color32::from_rgb(0x4A, 0x4E, 0x57));
            painter.circle_stroke(
                thumb_center,
                thumb_r,
                egui::Stroke::new(0.8_f32, BORDER_DARK),
            );
            painter.circle_filled(
                thumb_center + egui::vec2(-1.0, -1.0),
                1.1,
                with_alpha(TEXT_PRIMARY, 75),
            );
        }

        // Crisp faceplate label on the right.
        let text_color = if selected {
            TEXT_PRIMARY
        } else if hovered {
            TEXT_ENGRAVED
        } else {
            TEXT_MUTED
        };
        let text_pos = egui::pos2(
            track_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, text_color);
    }

    response
}

/// Renders a recessed hardware dropdown menu button with an optional leading status LED dot,
/// engraved uppercase label, and crisp vector downward chevron (zero Unicode glyph reliance).
pub fn draw_hardware_menu_button<R>(
    ui: &mut egui::Ui,
    id_salt: &str,
    label: &str,
    status_dot: Option<egui::Color32>,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    let font = egui::FontId::new(10.5, egui::FontFamily::Proportional);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, TEXT_PRIMARY);

    let pad_left = 8.0;
    let dot_block = if status_dot.is_some() { 10.0 } else { 0.0 };
    let chevron_gap = 6.0;
    let chevron_w = 7.0;
    let pad_right = 8.0;
    let width = pad_left + dot_block + galley.size().x + chevron_gap + chevron_w + pad_right;
    let height = 28.0;

    let bar_id = ui.id();
    let (rect, response) = ui
        .push_id(id_salt, |ui| {
            ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click())
        })
        .inner;

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = response.hovered();
        let pressed = response.is_pointer_button_down_on();

        let fill = if pressed {
            egui::Color32::from_rgb(0x10, 0x12, 0x15)
        } else if hovered {
            egui::Color32::from_rgb(0x1E, 0x21, 0x26)
        } else {
            BG_RECESS
        };
        let inner_stroke = if let Some(dot) = status_dot {
            with_alpha(dot, if hovered { 210 } else { 155 })
        } else if hovered {
            with_alpha(TEXT_MUTED, 140)
        } else {
            with_alpha(BORDER_SUBTLE, 175)
        };

        painter.rect(
            rect,
            egui::Rounding::same(3.5),
            fill,
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        painter.rect_stroke(
            rect.shrink(1.0),
            egui::Rounding::same(2.5),
            egui::Stroke::new(0.8_f32, inner_stroke),
        );

        if let Some(dot) = status_dot {
            let dot_center = egui::pos2(rect.left() + pad_left + 2.5, rect.center().y);
            painter.circle_filled(dot_center, 4.2, with_alpha(dot, 70));
            painter.circle_filled(dot_center, 2.3, dot);
        }

        let text_col = if hovered || pressed {
            TEXT_PRIMARY
        } else {
            TEXT_ENGRAVED
        };
        let text_pos = egui::pos2(
            rect.left() + pad_left + dot_block,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, text_col);

        let chev_cx = rect.right() - pad_right - chevron_w * 0.5;
        let chev_cy = rect.center().y + 0.5;
        let chevron_col = if hovered || pressed {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        let pts = vec![
            egui::pos2(chev_cx - 3.2, chev_cy - 1.7),
            egui::pos2(chev_cx, chev_cy + 1.8),
            egui::pos2(chev_cx + 3.2, chev_cy - 1.7),
        ];
        painter.add(egui::Shape::line(
            pts,
            egui::Stroke::new(1.35_f32, chevron_col),
        ));
    }

    let mut bar_state = egui::menu::BarState::load(ui.ctx(), bar_id);
    let inner = bar_state.bar_menu(&response, add_contents);
    bar_state.store(ui.ctx(), bar_id);
    egui::InnerResponse::new(inner.map(|r| r.inner), response)
}

/// Renders a wide recessed `A/B BYPASS` hardware switch housing with a tactile right-hand pill
/// toggle slider (`#E09F3E` warm amber glow when bypassed).
pub fn draw_ab_bypass_switch(ui: &mut egui::Ui, bypassed: &mut bool) -> egui::Response {
    let width = ui.available_width().clamp(168.0, 240.0);
    let height = 30.0;
    let (rect, mut response) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());

    if response.clicked() {
        *bypassed = !*bypassed;
        response.mark_changed();
    }

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = response.hovered();
        let active = *bypassed;

        let housing_fill = if active {
            blend_color(egui::Color32::from_rgb(0x28, 0x22, 0x18), AMBER_LED, 0.10)
        } else if hovered {
            egui::Color32::from_rgb(0x1E, 0x21, 0x26)
        } else {
            egui::Color32::from_rgb(0x17, 0x19, 0x1D)
        };

        let inner_stroke = if active {
            with_alpha(AMBER_LED, 150)
        } else if hovered {
            with_alpha(TEXT_MUTED, 110)
        } else {
            BORDER_SUBTLE
        };

        // Subtle underside drop shadow + outer housing bezel + top inner bevel highlight.
        painter.rect_filled(
            rect.translate(egui::vec2(0.0, 2.0)),
            egui::Rounding::same(4.5),
            egui::Color32::from_black_alpha(70),
        );
        painter.rect(
            rect,
            egui::Rounding::same(4.0),
            housing_fill,
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        painter.rect_stroke(
            rect.shrink(1.0),
            egui::Rounding::same(3.0),
            egui::Stroke::new(0.8_f32, inner_stroke),
        );
        painter.line_segment(
            [
                egui::pos2(rect.left() + 4.0, rect.top() + 1.2),
                egui::pos2(rect.right() - 4.0, rect.top() + 1.2),
            ],
            egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(if active { 18 } else { 10 })),
        );

        // Engraved `A/B BYPASS` caption on the left.
        let label_color = if active {
            AMBER_LED
        } else if hovered {
            TEXT_PRIMARY
        } else {
            TEXT_ENGRAVED
        };
        painter.text(
            egui::pos2(rect.left() + 12.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "A/B BYPASS",
            egui::FontId::new(11.0, egui::FontFamily::Proportional),
            label_color,
        );

        // Tactile pill toggle slider on the right.
        let track_w = 34.0;
        let track_h = 16.0;
        let track_rect = egui::Rect::from_min_size(
            egui::pos2(rect.right() - 10.0 - track_w, rect.center().y - track_h * 0.5),
            egui::vec2(track_w, track_h),
        );
        let track_fill = if active {
            blend_color(BG_RECESS, AMBER_LED, 0.24)
        } else {
            egui::Color32::from_rgb(0x0B, 0x0D, 0x10)
        };
        painter.rect(
            track_rect,
            egui::Rounding::same(track_h * 0.5),
            track_fill,
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        painter.rect_stroke(
            track_rect.shrink(0.8),
            egui::Rounding::same((track_h * 0.5 - 0.8).max(1.0)),
            egui::Stroke::new(
                0.8_f32,
                if active {
                    with_alpha(AMBER_LED, 180)
                } else {
                    with_alpha(BORDER_SUBTLE, 130)
                },
            ),
        );

        let knob_r = 5.8;
        let knob_cx = if active {
            track_rect.right() - 8.0
        } else {
            track_rect.left() + 8.0
        };
        let knob_center = egui::pos2(knob_cx, track_rect.center().y);

        if active {
            painter.circle_filled(knob_center, knob_r + 4.0, with_alpha(AMBER_LED, 55));
            painter.circle_filled(
                knob_center,
                knob_r,
                blend_color(AMBER_LED, TEXT_PRIMARY, 0.25),
            );
            painter.circle_stroke(
                knob_center,
                knob_r,
                egui::Stroke::new(0.9_f32, BORDER_DARK),
            );
            painter.circle_filled(
                knob_center + egui::vec2(-1.4, -1.4),
                1.6,
                with_alpha(egui::Color32::WHITE, 160),
            );
        } else {
            painter.circle_filled(
                knob_center + egui::vec2(0.0, 1.0),
                knob_r,
                egui::Color32::from_black_alpha(130),
            );
            painter.circle_filled(
                knob_center,
                knob_r,
                egui::Color32::from_rgb(0x4D, 0x52, 0x5B),
            );
            painter.circle_stroke(
                knob_center,
                knob_r,
                egui::Stroke::new(0.9_f32, BORDER_DARK),
            );
            painter.circle_filled(
                knob_center + egui::vec2(-1.3, -1.3),
                1.4,
                with_alpha(TEXT_PRIMARY, 85),
            );
        }
    }

    response
}

/// Renders a double-bezel brushed anodized gunmetal-silver metallic plate button (`RENDER` /
/// `DONE — REVEAL`) with horizontal specular sheen strips and crisp engraved uppercase lettering.
pub fn draw_metallic_render_button(
    ui: &mut egui::Ui,
    label: &str,
    highlight: Option<egui::Color32>,
    enabled: bool,
) -> egui::Response {
    let width = ui.available_width().clamp(140.0, 240.0);
    let height = 40.0;
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (outer_rect, response) = ui.allocate_exact_size(egui::vec2(width, height), sense);

    if ui.is_rect_visible(outer_rect) {
        let painter = ui.painter();
        let hovered = enabled && response.hovered();
        let pressed = enabled && response.is_pointer_button_down_on();

        // Subtle 2.5 px cast shadow + outer recessed dark hardware bezel.
        painter.rect_filled(
            outer_rect.translate(egui::vec2(0.0, 2.5)),
            egui::Rounding::same(5.5),
            egui::Color32::from_black_alpha(85),
        );
        painter.rect(
            outer_rect,
            egui::Rounding::same(5.0),
            BG_RECESS,
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        painter.rect_stroke(
            outer_rect.shrink(1.0),
            egui::Rounding::same(4.0),
            egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 140)),
        );

        let mut plate_rect = outer_rect.shrink(3.5);
        if pressed {
            plate_rect = plate_rect.translate(egui::vec2(0.0, 1.0));
        }

        // Brushed light-aluminum sheen centered on `BTN_RENDER_BG` (`#B5B8BC`) fading to
        // anodized aluminum edges, painted cleanly using vertex-colored horizontal gradient strips.
        let edge_color_base = egui::Color32::from_rgb(0x74, 0x78, 0x7E);
        let mid_color_base =
            blend_color(BTN_RENDER_BG, egui::Color32::from_rgb(0x88, 0x8C, 0x92), 0.35);
        let center_color_base = BTN_RENDER_BG;

        let tint = |c: egui::Color32| -> egui::Color32 {
            let mut out = if let Some(h) = highlight {
                blend_color(c, h, 0.22)
            } else {
                c
            };
            if !enabled {
                out = blend_color(out, BG_PANEL, 0.50);
            } else if pressed {
                out = blend_color(out, BORDER_DARK, 0.16);
            } else if hovered {
                out = blend_color(out, egui::Color32::WHITE, 0.08);
            }
            out
        };

        let edge_col = tint(edge_color_base);
        let mid_col = tint(mid_color_base);
        let center_col = tint(center_color_base);

        // Paint metallic sheen inside clipped inner plate rounded rectangle.
        painter.rect_filled(plate_rect, egui::Rounding::same(3.0), edge_col);
        paint_brushed_metallic_sheen(
            painter,
            plate_rect.shrink(0.5),
            edge_col,
            mid_col,
            center_col,
        );

        // Inner top specular edge + outer plate border.
        let border_col = if let Some(h) = highlight {
            if enabled {
                blend_color(BORDER_DARK, h, 0.45)
            } else {
                BORDER_DARK
            }
        } else {
            BORDER_DARK
        };
        painter.rect_stroke(
            plate_rect,
            egui::Rounding::same(3.0),
            egui::Stroke::new(1.0_f32, border_col),
        );
        if enabled {
            let top_hl_alpha = if pressed { 35 } else { 90 };
            painter.line_segment(
                [
                    egui::pos2(plate_rect.left() + 3.0, plate_rect.top() + 1.2),
                    egui::pos2(plate_rect.right() - 3.0, plate_rect.top() + 1.2),
                ],
                egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(top_hl_alpha)),
            );
            painter.line_segment(
                [
                    egui::pos2(plate_rect.left() + 3.0, plate_rect.bottom() - 1.2),
                    egui::pos2(plate_rect.right() - 3.0, plate_rect.bottom() - 1.2),
                ],
                egui::Stroke::new(1.0_f32, egui::Color32::from_black_alpha(75)),
            );
        }

        // Crisp dark engraved uppercase lettering with subtle stamped emboss highlight.
        let upper = label.to_ascii_uppercase();
        let font = egui::FontId::new(13.0, egui::FontFamily::Proportional);
        let text_color = if enabled {
            BTN_RENDER_TEXT
        } else {
            egui::Color32::from_rgb(0x36, 0x3A, 0x42)
        };
        if enabled {
            painter.text(
                plate_rect.center() + egui::vec2(0.0, 0.8),
                egui::Align2::CENTER_CENTER,
                &upper,
                font.clone(),
                egui::Color32::from_white_alpha(55),
            );
        }
        painter.text(
            plate_rect.center(),
            egui::Align2::CENTER_CENTER,
            upper,
            font,
            text_color,
        );
    }

    response
}

fn paint_brushed_metallic_sheen(
    painter: &egui::Painter,
    rect: egui::Rect,
    edge: egui::Color32,
    mid: egui::Color32,
    center: egui::Color32,
) {
    if rect.width() <= 2.0 || rect.height() <= 2.0 {
        return;
    }

    // Horizontal specular gradient: edge -> mid -> center -> mid -> edge, slightly lifted toward
    // the upper-middle band for an authentic studio faceplate reflection.
    let stops = [
        (0.00_f32, edge),
        (0.22_f32, mid),
        (0.50_f32, center),
        (0.78_f32, mid),
        (1.00_f32, edge),
    ];

    let mut mesh = egui::Mesh::default();
    let top_y = rect.top();
    let bot_y = rect.bottom();

    for (idx, &(t, col)) in stops.iter().enumerate() {
        let x = rect.left() + t * rect.width();
        let top_col = blend_color(col, egui::Color32::WHITE, 0.08);
        let bot_col = blend_color(col, BORDER_DARK, 0.14);

        let v_top = mesh.vertices.len() as u32;
        mesh.vertices.push(egui::epaint::Vertex {
            pos: egui::pos2(x, top_y),
            uv: egui::epaint::WHITE_UV,
            color: top_col,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: egui::pos2(x, bot_y),
            uv: egui::epaint::WHITE_UV,
            color: bot_col,
        });

        if idx > 0 {
            let prev = v_top - 2;
            mesh.add_triangle(prev, v_top, prev + 1);
            mesh.add_triangle(prev + 1, v_top, v_top + 1);
        }
    }

    let clip = painter.clip_rect().intersect(rect);
    if clip.is_positive() {
        painter.with_clip_rect(clip).add(egui::Shape::mesh(mesh));
    }
}
