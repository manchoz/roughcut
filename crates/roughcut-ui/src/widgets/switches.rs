//! Tactile hardware toggle pills, A/B bypass housing switch, and brushed metallic render plate.

use crate::theme::{
    blend_color, paint_focus_ring, with_alpha, AMBER_LED, BG_PANEL, BG_RECESS, BORDER_DARK,
    BORDER_SUBTLE, BTN_RENDER_BG, BTN_RENDER_TEXT, TEXT_ENGRAVED, TEXT_MUTED, TEXT_PRIMARY,
};
use roughcut_core::dsp::BypassMode;

/// Renders a recessed hardware Flavor selector pill with a mechanical horizontal toggle-switch
/// glyph on the left and clean uppercase faceplate lettering on the right.
/// Computes the exact pixel width of [`draw_flavor_toggle_pill`] using the same layout constants.
#[must_use]
pub fn flavor_toggle_pill_width(painter: &egui::Painter, label: &str, compact: bool) -> f32 {
    let upper = label.to_ascii_uppercase();
    let font = egui::FontId::new(
        if compact { 9.0 } else { 10.5 },
        egui::FontFamily::Proportional,
    );
    let galley = painter.layout_no_wrap(upper, font, TEXT_PRIMARY);
    let (track_w, pad_left, gap, pad_right, min_w) = flavor_pill_metrics(compact);
    (pad_left + track_w + gap + galley.size().x + pad_right).max(min_w)
}

const fn flavor_pill_metrics(compact: bool) -> (f32, f32, f32, f32, f32) {
    if compact {
        (18.0, 5.0, 4.5, 6.0, 58.0)
    } else {
        (22.0, 9.0, 7.0, 10.0, 88.0)
    }
}

pub fn draw_flavor_toggle_pill(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    accent: egui::Color32,
    compact: bool,
) -> egui::Response {
    let upper = label.to_ascii_uppercase();
    let font = egui::FontId::new(
        if compact { 9.0 } else { 10.5 },
        egui::FontFamily::Proportional,
    );
    let galley = ui.painter().layout_no_wrap(upper, font, TEXT_PRIMARY);

    let (track_w, pad_left, gap, pad_right, min_w) = flavor_pill_metrics(compact);
    let track_h = if compact { 10.0 } else { 12.0 };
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
            let glow_painter = painter.with_clip_rect(
                track_rect.expand(1.5).intersect(painter.clip_rect()),
            );
            glow_painter.circle_filled(thumb_center, thumb_r + 2.4, with_alpha(glow, 45));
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

        if response.has_focus() {
            paint_focus_ring(painter, rect, 5.0);
        }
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

        if response.has_focus() {
            paint_focus_ring(painter, rect, 4.5);
        }
    }

    let mut bar_state = egui::menu::BarState::load(ui.ctx(), bar_id);
    let inner = bar_state.bar_menu(&response, add_contents);
    bar_state.store(ui.ctx(), bar_id);
    egui::InnerResponse::new(inner.map(|r| r.inner), response)
}

/// Fixed height of the two-tier 3-position A/B slide switch widget.
pub const AB_SWITCH_HEIGHT: f32 = 38.0;

/// Maps a pointer `x` coordinate across `rect` into three equal detent thirds (`MATCH | FLAVOR | RAW`).
fn ab_mode_for_x(rect: egui::Rect, x: f32) -> BypassMode {
    let rel = x - rect.left();
    let third = rect.width() / 3.0;
    if rel < third {
        BypassMode::Matched
    } else if rel < third * 2.0 {
        BypassMode::Off
    } else {
        BypassMode::Raw
    }
}

/// Renders a recessed two-tier 3-position tactile slide switch ordered `MATCH · FLAVOR · RAW`.
///
/// Click any third (legend or track) to jump, drag horizontally across detents to slide, or
/// double-click anywhere to reset to `FLAVOR` (`BypassMode::Off`).
pub fn draw_ab_bypass_switch(
    ui: &mut egui::Ui,
    mode: &mut BypassMode,
    flavor_accent: egui::Color32,
) -> egui::Response {
    const RAW_ICE: egui::Color32 = egui::Color32::from_rgb(0x88, 0xB4, 0xD8);
    const DETENTS: [(BypassMode, &str); 3] = [
        (BypassMode::Matched, "MATCH"),
        (BypassMode::Off, "FLAVOR"),
        (BypassMode::Raw, "RAW"),
    ];

    let width = ui.available_width().clamp(168.0, 240.0);
    let (rect, mut response) =
        ui.allocate_exact_size(egui::vec2(width, AB_SWITCH_HEIGHT), egui::Sense::click_and_drag());

    let legend_y = rect.top() + 9.5;
    let track_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, rect.bottom() - 19.0),
        egui::pos2(rect.right() - 8.0, rect.bottom() - 4.0),
    );
    let thumb_w = (track_rect.width() * 0.28).clamp(42.0, 54.0);
    let thumb_h = track_rect.height() - 2.0;
    let detent_left = track_rect.left() + thumb_w * 0.5 + 1.0;
    let detent_right = track_rect.right() - thumb_w * 0.5 - 1.0;
    let detent_center = (detent_left + detent_right) * 0.5;
    let detent_xs = [detent_left, detent_center, detent_right];

    if response.double_clicked() {
        if *mode != BypassMode::Off {
            *mode = BypassMode::Off;
            response.mark_changed();
        }
    } else if response.dragged() || response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let target = ab_mode_for_x(rect, pos.x);
            if *mode != target {
                *mode = target;
                response.mark_changed();
            }
        } else if response.clicked() {
            // Keyboard activation (Enter / Space) cycles MATCH -> FLAVOR -> RAW -> FLAVOR.
            *mode = match *mode {
                BypassMode::Matched => BypassMode::Off,
                BypassMode::Off => BypassMode::Raw,
                BypassMode::Raw => BypassMode::Matched,
            };
            response.mark_changed();
        }
    } else if response.has_focus() {
        ui.ctx().memory_mut(|m| {
            m.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        let (left, right) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
            )
        });
        let target = if left {
            match *mode {
                BypassMode::Raw => Some(BypassMode::Off),
                BypassMode::Off => Some(BypassMode::Matched),
                BypassMode::Matched => None,
            }
        } else if right {
            match *mode {
                BypassMode::Matched => Some(BypassMode::Off),
                BypassMode::Off => Some(BypassMode::Raw),
                BypassMode::Raw => None,
            }
        } else {
            None
        };
        if let Some(next) = target {
            *mode = next;
            response.mark_changed();
        }
    }

    let target_t = match *mode {
        BypassMode::Matched => 0.0_f32,
        BypassMode::Off => 0.5_f32,
        BypassMode::Raw => 1.0_f32,
    };
    let anim_t = ui
        .ctx()
        .animate_value_with_time(response.id.with("ab_slide"), target_t, 0.08);
    let thumb_cx = egui::lerp(detent_left..=detent_right, anim_t);

    if ui.is_rect_visible(rect) {
        let clip = ui.painter().clip_rect().intersect(rect.expand(4.0));
        let painter = ui.painter().with_clip_rect(clip);
        let hover_pos = response.hover_pos();

        let active_led = match *mode {
            BypassMode::Matched => AMBER_LED,
            BypassMode::Off => flavor_accent,
            BypassMode::Raw => RAW_ICE,
        };
        let bypassed = *mode != BypassMode::Off;

        // Outer anodized housing: underside drop shadow, tinted body, outer/inner borders, top bevel.
        painter.rect_filled(
            rect.translate(egui::vec2(0.0, 2.0)),
            egui::Rounding::same(5.0),
            egui::Color32::from_black_alpha(78),
        );
        let body_fill = if bypassed {
            blend_color(egui::Color32::from_rgb(0x17, 0x19, 0x1D), active_led, 0.07)
        } else {
            egui::Color32::from_rgb(0x17, 0x19, 0x1D)
        };
        painter.rect(
            rect,
            egui::Rounding::same(4.5),
            body_fill,
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        let inner_border = if bypassed {
            blend_color(BORDER_SUBTLE, active_led, 0.35)
        } else {
            BORDER_SUBTLE
        };
        painter.rect_stroke(
            rect.shrink(1.0),
            egui::Rounding::same(3.5),
            egui::Stroke::new(0.8_f32, inner_border),
        );
        painter.line_segment(
            [
                egui::pos2(rect.left() + 5.0, rect.top() + 1.2),
                egui::pos2(rect.right() - 5.0, rect.top() + 1.2),
            ],
            egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(16)),
        );

        // Top tier engraved legends centered over each physical detent.
        let font = egui::FontId::new(9.5, egui::FontFamily::Proportional);
        for (i, ((detent_mode, label), &dx)) in DETENTS.iter().zip(detent_xs.iter()).enumerate() {
            let active = *mode == *detent_mode;
            let third_left = rect.left() + (rect.width() / 3.0) * i as f32;
            let third_right = third_left + rect.width() / 3.0;
            let hovered = hover_pos.is_some_and(|p| {
                rect.contains(p) && p.x >= third_left && p.x <= third_right
            });
            let text_col = if active {
                match detent_mode {
                    BypassMode::Matched => AMBER_LED,
                    BypassMode::Off => TEXT_PRIMARY,
                    BypassMode::Raw => RAW_ICE,
                }
            } else if hovered {
                TEXT_PRIMARY
            } else {
                TEXT_ENGRAVED
            };
            painter.text(
                egui::pos2(dx, legend_y),
                egui::Align2::CENTER_CENTER,
                *label,
                font.clone(),
                text_col,
            );
        }

        // Bottom tier recessed slide groove.
        let track_rounding = egui::Rounding::same(track_rect.height() * 0.5);
        painter.rect(
            track_rect,
            track_rounding,
            egui::Color32::from_rgb(0x0B, 0x0D, 0x10),
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        // Inner top shadow and bottom rim highlight inside the groove.
        painter.line_segment(
            [
                egui::pos2(track_rect.left() + 6.0, track_rect.top() + 1.2),
                egui::pos2(track_rect.right() - 6.0, track_rect.top() + 1.2),
            ],
            egui::Stroke::new(1.0_f32, egui::Color32::from_black_alpha(110)),
        );
        painter.line_segment(
            [
                egui::pos2(track_rect.left() + 6.0, track_rect.bottom() - 0.8),
                egui::pos2(track_rect.right() - 6.0, track_rect.bottom() - 0.8),
            ],
            egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(14)),
        );

        // 3 subtle detent dimples along the track centerline.
        let track_cy = track_rect.center().y;
        for &dx in &detent_xs {
            painter.circle_filled(
                egui::pos2(dx, track_cy),
                1.4,
                egui::Color32::from_white_alpha(26),
            );
        }

        // Smooth GPU vertex-colored horizontal halo inside the groove centered on the thumb.
        let halo_clip = track_rect.shrink(1.0);
        let halo_half = thumb_w * 0.95;
        let halo_left = (thumb_cx - halo_half).max(halo_clip.left());
        let halo_right = (thumb_cx + halo_half).min(halo_clip.right());
        if halo_right > halo_left {
            let center_col = with_alpha(active_led, 68);
            let edge_col = |x: f32| {
                let d = ((x - thumb_cx).abs() / halo_half).clamp(0.0, 1.0);
                with_alpha(active_led, ((1.0 - d) * 68.0).round() as u8)
            };
            let mut halo_mesh = egui::Mesh::default();
            let stops = [
                (halo_left, edge_col(halo_left)),
                (thumb_cx.clamp(halo_left, halo_right), center_col),
                (halo_right, edge_col(halo_right)),
            ];
            for (idx, &(x, col)) in stops.iter().enumerate() {
                let v = halo_mesh.vertices.len() as u32;
                halo_mesh.vertices.push(egui::epaint::Vertex {
                    pos: egui::pos2(x, halo_clip.top()),
                    uv: egui::epaint::WHITE_UV,
                    color: col,
                });
                halo_mesh.vertices.push(egui::epaint::Vertex {
                    pos: egui::pos2(x, halo_clip.bottom()),
                    uv: egui::epaint::WHITE_UV,
                    color: col,
                });
                if idx > 0 {
                    let prev = v - 2;
                    halo_mesh.add_triangle(prev, v, prev + 1);
                    halo_mesh.add_triangle(prev + 1, v, v + 1);
                }
            }
            let mesh_clip = painter.clip_rect().intersect(halo_clip);
            if mesh_clip.is_positive() {
                painter
                    .with_clip_rect(mesh_clip)
                    .add(egui::Shape::mesh(halo_mesh));
            }
        }

        // Machined metallic slider cap with brushed sheen, vertical grip ribs, and LED slit.
        let thumb_rect = egui::Rect::from_center_size(
            egui::pos2(thumb_cx, track_cy),
            egui::vec2(thumb_w, thumb_h),
        );
        let thumb_rounding = egui::Rounding::same(thumb_h * 0.42);

        painter.rect_filled(
            thumb_rect.translate(egui::vec2(0.0, 1.2)),
            thumb_rounding,
            egui::Color32::from_black_alpha(120),
        );
        painter.rect_filled(
            thumb_rect,
            thumb_rounding,
            egui::Color32::from_rgb(0x30, 0x35, 0x3D),
        );
        paint_brushed_metallic_sheen(
            &painter,
            thumb_rect.shrink(1.0),
            egui::Color32::from_rgb(0x30, 0x35, 0x3D),
            egui::Color32::from_rgb(0x48, 0x4E, 0x58),
            egui::Color32::from_rgb(0x5A, 0x61, 0x6D),
        );
        painter.rect_stroke(
            thumb_rect,
            thumb_rounding,
            egui::Stroke::new(1.0_f32, BORDER_DARK),
        );
        painter.line_segment(
            [
                egui::pos2(thumb_rect.left() + 4.0, thumb_rect.top() + 1.0),
                egui::pos2(thumb_rect.right() - 4.0, thumb_rect.top() + 1.0),
            ],
            egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(28)),
        );

        // Two pairs of fine vertical grip ribs flanking the center LED slit.
        for offset in [-10.5_f32, -7.0, 7.0, 10.5] {
            let rx = thumb_cx + offset;
            painter.line_segment(
                [
                    egui::pos2(rx, thumb_rect.top() + 2.5),
                    egui::pos2(rx, thumb_rect.bottom() - 2.5),
                ],
                egui::Stroke::new(0.9_f32, egui::Color32::from_black_alpha(115)),
            );
            painter.line_segment(
                [
                    egui::pos2(rx + 0.9, thumb_rect.top() + 2.5),
                    egui::pos2(rx + 0.9, thumb_rect.bottom() - 2.5),
                ],
                egui::Stroke::new(0.6_f32, egui::Color32::from_white_alpha(24)),
            );
        }

        // Recessed glowing center LED slit.
        let slit_rect = egui::Rect::from_center_size(
            thumb_rect.center(),
            egui::vec2(3.0, 8.0),
        );
        painter.rect_filled(
            slit_rect.expand(2.2),
            egui::Rounding::same(3.2),
            with_alpha(active_led, 70),
        );
        painter.rect(
            slit_rect,
            egui::Rounding::same(1.5),
            blend_color(active_led, egui::Color32::WHITE, 0.25),
            egui::Stroke::new(0.6_f32, egui::Color32::from_black_alpha(130)),
        );

        if response.has_focus() {
            paint_focus_ring(&painter, rect, 5.5);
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
    let width = ui.available_width().clamp(120.0, 240.0);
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

        if enabled && response.has_focus() {
            paint_focus_ring(painter, outer_rect, 6.0);
        }
    }

    response
}

/// Configuration for [`draw_hardware_fader`].
#[derive(Clone, Debug)]
pub struct HardwareFader {
    pub range: std::ops::RangeInclusive<f32>,
    pub default_value: f32,
    pub bipolar: bool,
    pub accent: egui::Color32,
    pub width: f32,
}

/// Renders a compact recessed anodized horizontal hardware fader with machined thumb cap,
/// glowing active track fill, optional bipolar center detent, double-click reset, `Shift+drag`
/// fine control, mouse-wheel adjustment, and keyboard focus/arrow stepping.
pub fn draw_hardware_fader(
    ui: &mut egui::Ui,
    value: &mut f32,
    cfg: HardwareFader,
) -> egui::Response {
    let HardwareFader {
        range,
        default_value,
        bipolar,
        accent,
        width,
    } = cfg;
    let min = (*range.start()).min(*range.end());
    let max = (*range.start()).max(*range.end());
    let span = (max - min).max(f32::EPSILON);

    let (rect, mut response) = ui.allocate_exact_size(
        egui::vec2(width.max(32.0), 20.0),
        egui::Sense::click_and_drag(),
    );

    let clean = if value.is_finite() {
        value.clamp(min, max)
    } else {
        default_value.clamp(min, max)
    };
    if (clean - *value).abs() > f32::EPSILON || !value.is_finite() {
        *value = clean;
    }

    let thumb_w = 10.0_f32;
    let track_left = rect.left() + thumb_w * 0.5 + 1.0;
    let track_right = (rect.right() - thumb_w * 0.5 - 1.0).max(track_left + 1.0);
    let track_span = (track_right - track_left).max(1.0);
    let fine = ui.input(|i| i.modifiers.shift);

    if response.double_clicked() {
        let reset_val = default_value.clamp(min, max);
        if (*value - reset_val).abs() > 1e-6 {
            *value = reset_val;
            response.mark_changed();
        }
    } else if response.dragged() {
        if fine {
            let dx = response.drag_delta().x;
            if dx.abs() > 0.0 {
                let norm = ((*value - min) / span).clamp(0.0, 1.0);
                let next_norm = (norm + dx * 0.0015).clamp(0.0, 1.0);
                let next_val = (min + next_norm * span).clamp(min, max);
                if (next_val - *value).abs() > 1e-6 {
                    *value = next_val;
                    response.mark_changed();
                }
            }
        } else if let Some(pos) = response.interact_pointer_pos() {
            let next_norm = ((pos.x - track_left) / track_span).clamp(0.0, 1.0);
            let next_val = (min + next_norm * span).clamp(min, max);
            if (next_val - *value).abs() > 1e-6 {
                *value = next_val;
                response.mark_changed();
            }
        }
    } else if response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let next_norm = ((pos.x - track_left) / track_span).clamp(0.0, 1.0);
            let next_val = (min + next_norm * span).clamp(min, max);
            if (next_val - *value).abs() > 1e-6 {
                *value = next_val;
                response.mark_changed();
            }
        }
    }

    if response.hovered() {
        let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll_y.abs() > 0.01 {
            let wheel_scale = if fine { 0.0004 } else { 0.0015 };
            let norm = ((*value - min) / span).clamp(0.0, 1.0);
            let next_norm = (norm + scroll_y * wheel_scale).clamp(0.0, 1.0);
            let next_val = (min + next_norm * span).clamp(min, max);
            if (next_val - *value).abs() > 1e-6 {
                *value = next_val;
                response.mark_changed();
            }
        }
    }

    super::apply_keyboard_step(ui, &mut response, value, min, max, default_value, fine);

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let cy = rect.center().y;
        let norm = ((*value - min) / span).clamp(0.0, 1.0);
        let thumb_cx = track_left + norm * track_span;

        // Recessed groove track
        let groove_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 2.0, cy - 3.0),
            egui::pos2(rect.right() - 2.0, cy + 3.0),
        );
        painter.rect(
            groove_rect,
            egui::Rounding::same(3.0),
            BG_RECESS,
            egui::Stroke::new(0.9_f32, BORDER_DARK),
        );

        // Bipolar center detent tick
        let center_x = track_left + 0.5 * track_span;
        if bipolar {
            painter.line_segment(
                [egui::pos2(center_x, cy - 5.5), egui::pos2(center_x, cy + 5.5)],
                egui::Stroke::new(1.0_f32, with_alpha(TEXT_MUTED, 160)),
            );
        }

        // Illuminated active fill
        let (fill_x0, fill_x1) = if bipolar {
            (center_x.min(thumb_cx), center_x.max(thumb_cx))
        } else {
            (groove_rect.left() + 1.0, thumb_cx)
        };
        if (fill_x1 - fill_x0) > 1.0 {
            let fill_rect = egui::Rect::from_min_max(
                egui::pos2(fill_x0, groove_rect.top() + 1.0),
                egui::pos2(fill_x1, groove_rect.bottom() - 1.0),
            );
            painter.rect_filled(fill_rect, egui::Rounding::same(2.0), with_alpha(accent, 195));
        }

        // Machined metallic fader cap
        let thumb_rect =
            egui::Rect::from_center_size(egui::pos2(thumb_cx, cy), egui::vec2(thumb_w, 14.0));
        let cap_fill = if response.dragged() {
            egui::Color32::from_rgb(0x46, 0x4C, 0x56)
        } else if response.hovered() {
            egui::Color32::from_rgb(0x3B, 0x40, 0x4A)
        } else {
            egui::Color32::from_rgb(0x2F, 0x34, 0x3C)
        };
        painter.rect_filled(
            thumb_rect.translate(egui::vec2(0.0, 1.0)),
            egui::Rounding::same(2.5),
            egui::Color32::from_black_alpha(110),
        );
        painter.rect(
            thumb_rect,
            egui::Rounding::same(2.5),
            cap_fill,
            egui::Stroke::new(
                1.0_f32,
                if response.dragged() {
                    accent
                } else {
                    BORDER_DARK
                },
            ),
        );
        painter.line_segment(
            [
                egui::pos2(thumb_cx, thumb_rect.top() + 2.5),
                egui::pos2(thumb_cx, thumb_rect.bottom() - 2.5),
            ],
            egui::Stroke::new(1.2_f32, with_alpha(TEXT_PRIMARY, 210)),
        );

        if response.has_focus() {
            paint_focus_ring(painter, rect, 4.0);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn run_frame(
        ctx: &egui::Context,
        time: f64,
        events: Vec<egui::Event>,
        mode: &mut BypassMode,
    ) -> bool {
        let mut changed = false;
        let inp = egui::RawInput {
            time: Some(time),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(224.0, AB_SWITCH_HEIGHT),
            )),
            events,
            ..Default::default()
        };
        let _ = ctx.run(inp, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| {
                    let resp = draw_ab_bypass_switch(ui, mode, AMBER_LED);
                    if resp.changed() {
                        changed = true;
                    }
                });
        });
        changed
    }

    fn click_at(ctx: &egui::Context, pos: egui::Pos2, mode: &mut BypassMode) -> bool {
        let mut changed = false;
        let mut t = ctx.input(|i| i.time);
        let click_events = [
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        for ev in click_events {
            t += 0.5;
            if run_frame(ctx, t, vec![ev], mode) {
                changed = true;
            }
        }
        changed
    }

    #[test]
    fn ab_bypass_switch_clicks_each_segment_directly() {
        let ctx = egui::Context::default();
        let mut mode = BypassMode::Off;

        // First settle layout frame.
        run_frame(&ctx, 0.0, vec![], &mut mode);

        // Left detent (track area) -> MATCH
        assert!(click_at(&ctx, egui::pos2(38.0, 28.0), &mut mode));
        assert_eq!(mode, BypassMode::Matched);

        // Clicking MATCH again reports unchanged.
        assert!(!click_at(&ctx, egui::pos2(38.0, 28.0), &mut mode));
        assert_eq!(mode, BypassMode::Matched);

        // Right detent (legend area) -> RAW
        assert!(click_at(&ctx, egui::pos2(186.0, 9.0), &mut mode));
        assert_eq!(mode, BypassMode::Raw);

        // Center detent -> FLAVOR (Off)
        assert!(click_at(&ctx, egui::pos2(112.0, 28.0), &mut mode));
        assert_eq!(mode, BypassMode::Off);
    }

    #[test]
    fn ab_bypass_switch_drags_between_detents() {
        let ctx = egui::Context::default();
        let mut mode = BypassMode::Off;

        run_frame(&ctx, 0.0, vec![], &mut mode);

        // Pointer down on left third (MATCH), then drag across center to right third (RAW).
        let left = egui::pos2(32.0, 28.0);
        let center = egui::pos2(112.0, 28.0);
        let right = egui::pos2(192.0, 28.0);

        run_frame(
            &ctx,
            0.1,
            vec![
                egui::Event::PointerMoved(left),
                egui::Event::PointerButton {
                    pos: left,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut mode,
        );
        // Drag slightly within left third -> enters Matched.
        assert!(run_frame(
            &ctx,
            0.15,
            vec![egui::Event::PointerMoved(egui::pos2(44.0, 28.0))],
            &mut mode,
        ));
        assert_eq!(mode, BypassMode::Matched);

        // Drag to center third -> Off (FLAVOR).
        assert!(run_frame(
            &ctx,
            0.20,
            vec![egui::Event::PointerMoved(center)],
            &mut mode,
        ));
        assert_eq!(mode, BypassMode::Off);

        // Drag to right third -> Raw.
        assert!(run_frame(
            &ctx,
            0.25,
            vec![egui::Event::PointerMoved(right)],
            &mut mode,
        ));
        assert_eq!(mode, BypassMode::Raw);

        // Release pointer.
        run_frame(
            &ctx,
            0.30,
            vec![egui::Event::PointerButton {
                pos: right,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut mode,
        );
        assert_eq!(mode, BypassMode::Raw);
    }

    #[test]
    fn ab_bypass_switch_double_click_resets_to_flavor() {
        let ctx = egui::Context::default();

        for start_pos in [egui::pos2(38.0, 28.0), egui::pos2(186.0, 28.0)] {
            let mut mode = if start_pos.x < 100.0 {
                BypassMode::Matched
            } else {
                BypassMode::Raw
            };
            let base_t = ctx.input(|i| i.time) + 1.0;
            run_frame(&ctx, base_t, vec![], &mut mode);

            // Rapid double-click at the same position resets to FLAVOR (Off).
            let mut changed = false;
            let seq = [
                (0.02, vec![egui::Event::PointerMoved(start_pos)]),
                (
                    0.04,
                    vec![egui::Event::PointerButton {
                        pos: start_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    }],
                ),
                (
                    0.06,
                    vec![egui::Event::PointerButton {
                        pos: start_pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                ),
                (
                    0.10,
                    vec![egui::Event::PointerButton {
                        pos: start_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    }],
                ),
                (
                    0.12,
                    vec![egui::Event::PointerButton {
                        pos: start_pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                ),
            ];
            for (dt, evs) in seq {
                if run_frame(&ctx, base_t + dt, evs, &mut mode) {
                    changed = true;
                }
            }
            assert!(changed);
            assert_eq!(mode, BypassMode::Off);
        }
    }
}
