//! Warm incandescent backlit cream Gain Reduction VU meter and horizontal stereo stem meters.

use crate::theme::{
    blend_color, with_alpha, AMBER_LED, BORDER_DARK, BORDER_SUBTLE, CLIP_RED, METER_AMBER,
    METER_GREEN, METER_TRACK, METER_YELLOW_GREEN, TEXT_MUTED, VU_CREAM_CENTER, VU_CREAM_EDGE,
    VU_CREAM_MID, VU_NEEDLE, VU_SCALE_RED,
};
use roughcut_core::dsp::BypassMode;

const MAX_VU_GR_DB: f32 = 12.0;
const VU_ANGLE_MIN: f32 = -134.0_f32.to_radians(); // 0 dB GR (left of arc)
const VU_ANGLE_MAX: f32 = -46.0_f32.to_radians(); // 12 dB GR (right of arc)
const MIN_METER_DBFS: f32 = -60.0;

/// Live telemetry snapshot rendered by [`draw_gr_vu_meter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VuMeterInput {
    pub vu_gr_db: f32,
    pub limiter_gr_db: f32,
    pub out_peak_l: f32,
    pub out_peak_r: f32,
    pub ceiling_dbtp: f32,
    pub accent: egui::Color32,
    pub bypass_mode: BypassMode,
}

impl VuMeterInput {
    fn displayed_reduction(&self) -> (f32, f32) {
        let flavor = if self.bypass_mode.is_bypassed() || !self.vu_gr_db.is_finite() {
            0.0
        } else {
            self.vu_gr_db.clamp(0.0, MAX_VU_GR_DB)
        };
        // The safety limiter follows the bypass switch in every mode.
        let limiter = if self.limiter_gr_db.is_finite() {
            self.limiter_gr_db.max(0.0)
        } else {
            0.0
        };
        (flavor, limiter)
    }
}

fn limiter_led_color(limiter_db: f32) -> Option<egui::Color32> {
    (limiter_db > 0.05).then_some(if limiter_db > 2.0 { CLIP_RED } else { AMBER_LED })
}

/// Renders the warm incandescent backlit cream analog Gain Reduction VU meter (`0..12 dB GR`)
/// spanning the full console deck height with a discrete corner limiter ceiling LED and hover
/// telemetry tooltip.
pub fn draw_gr_vu_meter(ui: &mut egui::Ui, input: VuMeterInput) {
    let total_size = egui::vec2(260.0, 136.0);
    let (rect, response) = ui.allocate_exact_size(total_size, egui::Sense::hover());
    let (gr_db, limiter_db) = input.displayed_reduction();

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();

        let bezel_rect = rect;
        let glass_rect = bezel_rect.shrink(6.0);

        // Soft cast drop shadow beneath the analog VU bezel.
        painter.rect_filled(
            bezel_rect.translate(egui::vec2(0.0, 3.0)),
            egui::Rounding::same(6.0),
            egui::Color32::from_black_alpha(75),
        );

        // Deep dark double-beveled outer frame with subtle bottom/right catch-light.
        painter.rect(
            bezel_rect,
            egui::Rounding::same(5.0),
            egui::Color32::from_rgb(0x13, 0x15, 0x19),
            egui::Stroke::new(1.2_f32, BORDER_DARK),
        );
        painter.rect_stroke(
            bezel_rect.shrink(1.2),
            egui::Rounding::same(4.0),
            egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 145)),
        );
        painter.line_segment(
            [
                egui::pos2(bezel_rect.left() + 4.0, bezel_rect.bottom() - 0.8),
                egui::pos2(bezel_rect.right() - 4.0, bezel_rect.bottom() - 0.8),
            ],
            egui::Stroke::new(0.9_f32, egui::Color32::from_white_alpha(18)),
        );

        // Warm backlit cream-amber window with GPU-interpolated radial incandescent glow
        // and smooth inner-bezel recess vignette.
        paint_vu_backlight_mesh(painter, glass_rect, input.bypass_mode.is_bypassed());
        painter.rect_stroke(
            glass_rect,
            egui::Rounding::same(3.0),
            egui::Stroke::new(1.1_f32, BORDER_DARK),
        );

        // Curved analog scale geometry anchored below the lower bezel; numerals sit cleanly
        // outside/above the tick ring so the resting needle at 0 dB never obscures the `0` numeral.
        let pivot = egui::pos2(glass_rect.center().x, glass_rect.bottom() + 44.0);
        let scale_radius = glass_rect.height() + 10.0;
        let split_angle = gr_to_angle(5.0);

        let ink_dark = if input.bypass_mode.is_bypassed() {
            with_alpha(VU_NEEDLE, 175)
        } else {
            VU_NEEDLE
        };
        let ink_red = if input.bypass_mode.is_bypassed() {
            blend_color(VU_SCALE_RED, VU_NEEDLE, 0.45)
        } else {
            VU_SCALE_RED
        };

        // Scale arc: 0..5 dB dark charcoal, 5..12 dB terracotta-red.
        draw_arc_segment(
            painter,
            pivot,
            scale_radius,
            VU_ANGLE_MIN,
            split_angle,
            18,
            egui::Stroke::new(1.3_f32, ink_dark),
        );
        draw_arc_segment(
            painter,
            pivot,
            scale_radius,
            split_angle,
            VU_ANGLE_MAX,
            16,
            egui::Stroke::new(1.6_f32, ink_red),
        );

        // Major & minor calibrated GR ticks.
        const MAJOR_TICKS: &[(f32, Option<&str>)] = &[
            (0.0, Some("0")),
            (1.0, None),
            (2.0, Some("2")),
            (3.0, None),
            (5.0, Some("5")),
            (7.0, None),
            (10.0, Some("10")),
            (12.0, Some("12")),
        ];
        const MINOR_TICKS: &[f32] = &[0.5, 1.5, 2.5, 4.0, 6.0, 8.5, 11.0];

        for &db in MINOR_TICKS {
            let ang = gr_to_angle(db);
            let col = if db > 5.0 { ink_red } else { ink_dark };
            let p0 = polar(pivot, scale_radius, ang);
            let p1 = polar(pivot, scale_radius + 3.5, ang);
            painter.line_segment([p0, p1], egui::Stroke::new(0.8_f32, with_alpha(col, 190)));
        }

        for &(db, label) in MAJOR_TICKS {
            let ang = gr_to_angle(db);
            let col = if db > 5.0 { ink_red } else { ink_dark };
            let p0 = polar(pivot, scale_radius - 1.5, ang);
            let p1 = polar(pivot, scale_radius + 6.0, ang);
            painter.line_segment([p0, p1], egui::Stroke::new(1.3_f32, col));

            if let Some(txt) = label {
                let lbl_pos = polar(pivot, scale_radius + 13.0, ang);
                painter.text(
                    lbl_pos,
                    egui::Align2::CENTER_CENTER,
                    txt,
                    egui::FontId::new(9.0, egui::FontFamily::Proportional),
                    col,
                );
            }
        }

        // Crisp dark centered `dB` measurement unit with small `GR` legend directly below.
        painter.text(
            egui::pos2(glass_rect.center().x, glass_rect.bottom() - 34.0),
            egui::Align2::CENTER_CENTER,
            "dB",
            egui::FontId::new(15.5, egui::FontFamily::Proportional),
            ink_dark,
        );
        painter.text(
            egui::pos2(glass_rect.center().x, glass_rect.bottom() - 20.0),
            egui::Align2::CENTER_CENTER,
            "GR",
            egui::FontId::new(9.0, egui::FontFamily::Proportional),
            with_alpha(ink_dark, 185),
        );

        // Technical silkscreened dial-plate markings: ballistics (top-left), active True-Peak
        // ceiling (bottom-left), and live stereo output peak / bypass status (bottom-right).
        let micro_mono = egui::FontId::new(9.0, egui::FontFamily::Monospace);
        painter.text(
            egui::pos2(glass_rect.left() + 7.0, glass_rect.top() + 9.0),
            egui::Align2::LEFT_CENTER,
            "300 ms",
            micro_mono.clone(),
            with_alpha(ink_dark, 185),
        );
        painter.text(
            egui::pos2(glass_rect.left() + 7.0, glass_rect.bottom() - 5.5),
            egui::Align2::LEFT_BOTTOM,
            format!("CEIL {:.1} dBTP", input.ceiling_dbtp),
            micro_mono.clone(),
            with_alpha(ink_dark, 200),
        );
        let (out_peak_label, out_peak_hot) = format_vu_out_peak_label(&input);
        painter.text(
            egui::pos2(glass_rect.right() - 7.0, glass_rect.bottom() - 5.5),
            egui::Align2::RIGHT_BOTTOM,
            out_peak_label,
            micro_mono,
            if out_peak_hot {
                ink_red
            } else {
                with_alpha(ink_dark, 200)
            },
        );

        // Razor-sharp dark analog needle with soft offset cast shadow, clipped to glass window.
        let needle_ang = gr_to_angle(gr_db);
        let needle_start = polar(pivot, (scale_radius - glass_rect.height() + 2.0).max(8.0), needle_ang);
        let needle_tip = polar(pivot, scale_radius + 4.8, needle_ang);

        let glass_clip = painter.clip_rect().intersect(glass_rect.shrink(1.0));
        if glass_clip.is_positive() {
            let glass_painter = painter.with_clip_rect(glass_clip);
            let shadow_off = egui::vec2(1.6, 1.4);
            glass_painter.line_segment(
                [needle_start + shadow_off, needle_tip + shadow_off],
                egui::Stroke::new(2.8_f32, egui::Color32::from_black_alpha(55)),
            );
            glass_painter.line_segment(
                [needle_start, needle_tip],
                egui::Stroke::new(2.0_f32, VU_NEEDLE),
            );

            // Whisper-subtle feathered diagonal glass reflection in the upper-left corner + top sheen.
            let mut refl_mesh = egui::Mesh::default();
            refl_mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(glass_rect.left() + 1.5, glass_rect.top() + 1.5),
                uv: egui::epaint::WHITE_UV,
                color: egui::Color32::from_white_alpha(20),
            });
            refl_mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(glass_rect.left() + glass_rect.width() * 0.46, glass_rect.top() + 1.5),
                uv: egui::epaint::WHITE_UV,
                color: egui::Color32::from_white_alpha(0),
            });
            refl_mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(
                    glass_rect.left() + glass_rect.width() * 0.22,
                    glass_rect.top() + glass_rect.height() * 0.48,
                ),
                uv: egui::epaint::WHITE_UV,
                color: egui::Color32::from_white_alpha(0),
            });
            refl_mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(glass_rect.left() + 1.5, glass_rect.top() + glass_rect.height() * 0.28),
                uv: egui::epaint::WHITE_UV,
                color: egui::Color32::from_white_alpha(8),
            });
            refl_mesh.add_triangle(0, 1, 2);
            refl_mesh.add_triangle(0, 2, 3);
            glass_painter.add(egui::Shape::mesh(refl_mesh));
            glass_painter.line_segment(
                [
                    egui::pos2(glass_rect.left() + 4.0, glass_rect.top() + 1.5),
                    egui::pos2(glass_rect.right() - 4.0, glass_rect.top() + 1.5),
                ],
                egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(20)),
            );
        }

        // Discrete corner limiter LED dot + `LIM` silkscreen legend tucked in the top-right corner.
        let led = limiter_led_color(limiter_db);
        let led_center = egui::pos2(glass_rect.right() - 8.5, glass_rect.top() + 9.0);
        painter.text(
            egui::pos2(led_center.x - 6.5, led_center.y),
            egui::Align2::RIGHT_CENTER,
            "LIM",
            egui::FontId::new(9.0, egui::FontFamily::Proportional),
            if led.is_some() {
                ink_red
            } else {
                with_alpha(ink_dark, 195)
            },
        );
        if let Some(led_color) = led {
            painter.circle_filled(led_center, 4.8, with_alpha(led_color, 75));
        }
        let led_color = led.unwrap_or(egui::Color32::from_rgb(0x28, 0x2B, 0x31));
        painter.circle_filled(led_center, 2.5, led_color);
        painter.circle_stroke(
            led_center,
            2.5,
            egui::Stroke::new(0.8_f32, BORDER_DARK),
        );
    }

    // Exact numeric telemetry tooltip on hover.
    let mode_suffix = match input.bypass_mode {
        BypassMode::Off => "",
        BypassMode::Matched => " (BYPASS: MATCH)",
        BypassMode::Raw => " (BYPASS: RAW)",
    };
    let tip = format!(
        "GR: -{} dB | Limiter: -{} dB | Peak L/R: {} / {} dBFS | Ceiling: {:.1} dBTP{}",
        format_gr_val(gr_db),
        format_gr_val(limiter_db),
        format_dbfs(input.out_peak_l),
        format_dbfs(input.out_peak_r),
        input.ceiling_dbtp,
        mode_suffix,
    );
    response.on_hover_text(tip);
}

/// Fixed vertical slot height for horizontal stem meters (`12 + 4 + 12 = 28 px` stereo;
/// `16 px` bar vertically centered for mono so rows stay aligned across mixed sessions).
pub const STEM_METER_SLOT_HEIGHT: f32 = 28.0;
const STEREO_BAR_H: f32 = 12.0;
const STEREO_BAR_GAP: f32 = 4.0;
const MONO_BAR_H: f32 = 16.0;

/// Renders recessed dual horizontal green-to-amber stereo level troughs (`12 px` L / `4 px` gap /
/// `12 px` R, or a centered `16 px` mono trough) with bright crisp vertical peak-hold tick marks.
pub fn draw_stem_horizontal_stereo_meter(
    ui: &mut egui::Ui,
    peak_l: f32,
    peak_r: f32,
    hold_l: f32,
    hold_r: f32,
    is_stereo: bool,
    muted: bool,
) {
    let width = ui.available_width().max(40.0);
    let (rect, _resp) = ui.allocate_exact_size(
        egui::vec2(width, STEM_METER_SLOT_HEIGHT),
        egui::Sense::hover(),
    );

    if !ui.is_rect_visible(rect) {
        return;
    }

    let painter = ui.painter();
    if is_stereo {
        let top_rect = egui::Rect::from_min_size(rect.min, egui::vec2(width, STEREO_BAR_H));
        let bot_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left(), rect.top() + STEREO_BAR_H + STEREO_BAR_GAP),
            egui::vec2(width, STEREO_BAR_H),
        );
        draw_horizontal_meter_trough(painter, top_rect, peak_l, hold_l, muted);
        draw_horizontal_meter_trough(painter, bot_rect, peak_r, hold_r, muted);
    } else {
        let mono_top = rect.top() + (STEM_METER_SLOT_HEIGHT - MONO_BAR_H) * 0.5;
        let mono_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left(), mono_top),
            egui::vec2(width, MONO_BAR_H),
        );
        let mono_peak = peak_l.max(peak_r);
        let mono_hold = hold_l.max(hold_r);
        draw_horizontal_meter_trough(painter, mono_rect, mono_peak, mono_hold, muted);
    }
}

pub fn draw_horizontal_meter_trough(
    painter: &egui::Painter,
    rect: egui::Rect,
    peak_linear: f32,
    hold_linear: f32,
    muted: bool,
) {
    // Recessed trough well + subtle outer bevel.
    painter.rect(
        rect,
        egui::Rounding::same(1.5),
        METER_TRACK,
        egui::Stroke::new(0.8_f32, BORDER_DARK),
    );

    let inner = rect.shrink(1.0);
    if inner.width() <= 2.0 || inner.height() <= 1.0 {
        return;
    }

    // Subtle top inner trough shadow & bottom inner catch-light.
    painter.line_segment(
        [inner.left_top(), inner.right_top()],
        egui::Stroke::new(1.2_f32, egui::Color32::from_black_alpha(110)),
    );
    painter.line_segment(
        [
            egui::pos2(rect.left() + 1.0, rect.bottom() + 0.3),
            egui::pos2(rect.right() - 1.0, rect.bottom() + 0.3),
        ],
        egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(14)),
    );

    let norm = linear_peak_to_norm(peak_linear);
    if norm > 0.002 {
        let fill_w = (inner.width() * norm).max(1.5);
        let fill_rect = egui::Rect::from_min_size(inner.min, egui::vec2(fill_w, inner.height()));
        paint_horizontal_meter_gradient(painter, inner, fill_rect, muted);
        // Subtle 1.5 px top specular reflection strip across the lit meter bar.
        painter.rect_filled(
            egui::Rect::from_min_size(
                fill_rect.min + egui::vec2(0.0, 0.5),
                egui::vec2(fill_rect.width(), 1.5),
            ),
            egui::Rounding::ZERO,
            egui::Color32::from_white_alpha(38),
        );
    }

    // Bright crisp vertical peak-hold tick mark with tiny soft glow.
    let hold_norm = linear_peak_to_norm(hold_linear);
    if hold_norm > 0.01 {
        let tick_x = (inner.left() + inner.width() * hold_norm)
            .clamp(inner.left() + 1.0, inner.right() - 1.0);
        let tick_color = if muted {
            with_alpha(TEXT_MUTED, 150)
        } else if hold_linear >= 0.96 {
            CLIP_RED
        } else {
            egui::Color32::from_rgb(0xE8, 0xEA, 0xED)
        };
        painter.line_segment(
            [
                egui::pos2(tick_x, inner.top()),
                egui::pos2(tick_x, inner.bottom()),
            ],
            egui::Stroke::new(3.2_f32, with_alpha(tick_color, 45)),
        );
        painter.line_segment(
            [
                egui::pos2(tick_x, inner.top()),
                egui::pos2(tick_x, inner.bottom()),
            ],
            egui::Stroke::new(1.7_f32, tick_color),
        );
    }
}

fn paint_horizontal_meter_gradient(
    painter: &egui::Painter,
    full_inner: egui::Rect,
    clip_fill_rect: egui::Rect,
    muted: bool,
) {
    let stops: &[(f32, egui::Color32)] = if muted {
        &[
            (0.00, egui::Color32::from_rgb(0x46, 0x4A, 0x52)),
            (0.65, egui::Color32::from_rgb(0x58, 0x5D, 0x66)),
            (1.00, egui::Color32::from_rgb(0x6C, 0x70, 0x79)),
        ]
    } else {
        &[
            (0.00, METER_GREEN),
            (0.55, METER_YELLOW_GREEN),
            (0.84, METER_AMBER),
            (0.97, CLIP_RED),
            (1.00, CLIP_RED),
        ]
    };

    let mut mesh = egui::Mesh::default();
    let top_y = full_inner.top();
    let bot_y = full_inner.bottom();

    for (idx, &(t, col)) in stops.iter().enumerate() {
        let x = full_inner.left() + t * full_inner.width();
        let v_top = mesh.vertices.len() as u32;
        mesh.vertices.push(egui::epaint::Vertex {
            pos: egui::pos2(x, top_y),
            uv: egui::epaint::WHITE_UV,
            color: blend_color(col, egui::Color32::WHITE, 0.08),
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: egui::pos2(x, bot_y),
            uv: egui::epaint::WHITE_UV,
            color: blend_color(col, BORDER_DARK, 0.15),
        });
        if idx > 0 {
            let prev = v_top - 2;
            mesh.add_triangle(prev, v_top, prev + 1);
            mesh.add_triangle(prev + 1, v_top, v_top + 1);
        }
    }

    let clip = painter.clip_rect().intersect(clip_fill_rect);
    if clip.is_positive() {
        painter
            .with_clip_rect(clip)
            .add(egui::Shape::mesh(mesh));
    }
}

#[inline]
fn linear_peak_to_norm(peak_linear: f32) -> f32 {
    if !peak_linear.is_finite() || peak_linear <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * peak_linear.max(1e-6).log10();
    ((db - MIN_METER_DBFS) / -MIN_METER_DBFS).clamp(0.0, 1.0)
}

fn format_gr_val(gr_db: f32) -> String {
    if gr_db < 0.05 {
        "0.0".to_owned()
    } else {
        format!("{gr_db:.1}")
    }
}

fn format_dbfs(peak_linear: f32) -> String {
    if !peak_linear.is_finite() || peak_linear <= 1e-6 {
        "-inf".to_owned()
    } else {
        let db = 20.0 * peak_linear.log10();
        format!("{db:.1}")
    }
}

#[inline]
fn gr_to_angle(gr_db: f32) -> f32 {
    // Nonlinear compression on high GR so 0..5 dB reads clearly and 5..12 dB compresses naturally.
    let norm = (gr_db.clamp(0.0, MAX_VU_GR_DB) / MAX_VU_GR_DB).powf(0.82);
    VU_ANGLE_MIN + norm * (VU_ANGLE_MAX - VU_ANGLE_MIN)
}

#[inline]
fn polar(center: egui::Pos2, radius: f32, angle: f32) -> egui::Pos2 {
    egui::pos2(
        center.x + radius * angle.cos(),
        center.y + radius * angle.sin(),
    )
}

fn draw_arc_segment(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    start_angle: f32,
    end_angle: f32,
    segments: usize,
    stroke: egui::Stroke,
) {
    let steps = segments.max(2);
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = start_angle + t * (end_angle - start_angle);
        pts.push(polar(center, radius, a));
    }
    painter.add(egui::Shape::line(pts, stroke));
}

const VU_MESH_COLS: usize = 32;
const VU_MESH_ROWS: usize = 24;

fn sample_vu_backlight_color(u: f32, v: f32, bypassed: bool) -> egui::Color32 {
    let (corner_col, edge_col, mid_col, center_col, filament_col) = if bypassed {
        (
            egui::Color32::from_rgb(0x5E, 0x5B, 0x54),
            egui::Color32::from_rgb(0x76, 0x73, 0x6B),
            egui::Color32::from_rgb(0x90, 0x8D, 0x84),
            egui::Color32::from_rgb(0xA4, 0xA0, 0x96),
            egui::Color32::from_rgb(0xAE, 0xAA, 0x9F),
        )
    } else {
        (
            egui::Color32::from_rgb(0x96, 0x61, 0x22),
            VU_CREAM_EDGE,
            VU_CREAM_MID,
            VU_CREAM_CENTER,
            egui::Color32::from_rgb(0xF9, 0xE0, 0x9C),
        )
    };

    let u = u.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let dx = (u - 0.50) / 0.56;
    let dy = (v - 0.38) / 0.64;
    let dist = (dx * dx + dy * dy).sqrt();
    let raw = (1.0 - (dist / 1.28).clamp(0.0, 1.0)).powf(1.30);
    let t = raw * raw * (3.0 - 2.0 * raw);

    let base = if t < 0.30 {
        blend_color(corner_col, edge_col, t / 0.30)
    } else if t < 0.60 {
        blend_color(edge_col, mid_col, (t - 0.30) / 0.30)
    } else if t < 0.85 {
        blend_color(mid_col, center_col, (t - 0.60) / 0.25)
    } else {
        blend_color(center_col, filament_col, (t - 0.85) / 0.15)
    };

    let top_v = (-v * 9.0).exp() * 0.24;
    let side_v = ((-u * 14.0).exp() + (-(1.0 - u) * 14.0).exp()) * 0.12;
    let bot_v = (-(1.0 - v) * 14.0).exp() * 0.10;
    let shade = 1.0 - (top_v + side_v + bot_v).clamp(0.0, 0.44);

    egui::Color32::from_rgb(
        (base.r() as f32 * shade).round().clamp(0.0, 255.0) as u8,
        (base.g() as f32 * shade).round().clamp(0.0, 255.0) as u8,
        (base.b() as f32 * shade).round().clamp(0.0, 255.0) as u8,
    )
}

fn paint_vu_backlight_mesh(painter: &egui::Painter, glass_rect: egui::Rect, bypassed: bool) {
    painter.rect_filled(
        glass_rect,
        egui::Rounding::same(3.0),
        sample_vu_backlight_color(0.0, 0.0, bypassed),
    );

    let mut mesh = egui::Mesh::default();
    let stride = VU_MESH_COLS + 1;
    mesh.vertices.reserve(stride * (VU_MESH_ROWS + 1));

    for iy in 0..=VU_MESH_ROWS {
        let v = iy as f32 / VU_MESH_ROWS as f32;
        for ix in 0..=VU_MESH_COLS {
            let u = ix as f32 / VU_MESH_COLS as f32;
            let mut x = glass_rect.left() + u * glass_rect.width();
            let mut y = glass_rect.top() + v * glass_rect.height();

            if (ix == 0 || ix == VU_MESH_COLS) && (iy == 0 || iy == VU_MESH_ROWS) {
                x += if ix == 0 { 0.9 } else { -0.9 };
                y += if iy == 0 { 0.9 } else { -0.9 };
            }

            mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(x, y),
                uv: egui::epaint::WHITE_UV,
                color: sample_vu_backlight_color(u, v, bypassed),
            });
        }
    }

    for iy in 0..VU_MESH_ROWS {
        for ix in 0..VU_MESH_COLS {
            let tl = (iy * stride + ix) as u32;
            let tr = tl + 1;
            let bl = ((iy + 1) * stride + ix) as u32;
            let br = bl + 1;
            mesh.add_triangle(tl, tr, bl);
            mesh.add_triangle(tr, br, bl);
        }
    }

    painter.add(egui::Shape::mesh(mesh));
}

fn format_vu_out_peak_label(input: &VuMeterInput) -> (String, bool) {
    let prefix = match input.bypass_mode {
        BypassMode::Off => "OUT",
        BypassMode::Matched => "MATCH",
        BypassMode::Raw => "RAW",
    };
    let peak_lin = input.out_peak_l.max(input.out_peak_r);
    if !peak_lin.is_finite() || peak_lin <= 1e-5 {
        return (format!("{prefix}  -inf dB"), false);
    }
    let raw_db = (20.0 * peak_lin.log10()).clamp(-99.9, 99.9);
    let db = if raw_db.abs() < 0.05 { 0.0 } else { raw_db };
    let hot = raw_db >= input.ceiling_dbtp - 0.3;
    (format!("{prefix} {db:+5.1} dB"), hot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luma(col: egui::Color32) -> f32 {
        0.2126 * col.r() as f32 + 0.7152 * col.g() as f32 + 0.0722 * col.b() as f32
    }

    fn max_channel_delta(a: egui::Color32, b: egui::Color32) -> u8 {
        a.r().abs_diff(b.r())
            .max(a.g().abs_diff(b.g()))
            .max(a.b().abs_diff(b.b()))
    }

    #[test]
    fn vu_backlight_gradient_is_smooth_and_centered_at_hotspot() {
        for bypassed in [false, true] {
            let center = sample_vu_backlight_color(0.50, 0.38, bypassed);
            let mid_left = sample_vu_backlight_color(0.20, 0.38, bypassed);
            let top_left = sample_vu_backlight_color(0.0, 0.0, bypassed);
            let bot_right = sample_vu_backlight_color(1.0, 1.0, bypassed);

            assert!(
                luma(center) > luma(mid_left) && luma(mid_left) > luma(top_left),
                "expected monotonic falloff from hotspot to top-left corner (bypassed={bypassed})"
            );
            assert!(
                luma(center) > luma(bot_right),
                "expected hotspot brighter than bottom-right corner (bypassed={bypassed})"
            );

            let mut max_step = 0u8;
            for iy in 0..=VU_MESH_ROWS {
                let v = iy as f32 / VU_MESH_ROWS as f32;
                for ix in 0..=VU_MESH_COLS {
                    let u = ix as f32 / VU_MESH_COLS as f32;
                    let cur = sample_vu_backlight_color(u, v, bypassed);
                    if ix < VU_MESH_COLS {
                        let next_u = (ix + 1) as f32 / VU_MESH_COLS as f32;
                        max_step = max_step
                            .max(max_channel_delta(cur, sample_vu_backlight_color(next_u, v, bypassed)));
                    }
                    if iy < VU_MESH_ROWS {
                        let next_v = (iy + 1) as f32 / VU_MESH_ROWS as f32;
                        max_step = max_step
                            .max(max_channel_delta(cur, sample_vu_backlight_color(u, next_v, bypassed)));
                    }
                }
            }

            assert!(
                max_step <= 28,
                "expected smooth per-step gradient across mesh grid, got max_step={max_step} (bypassed={bypassed})"
            );
        }
    }

    #[test]
    fn bypass_preserves_limiter_readings_and_led() {
        for (bypass_mode, expected_gr) in [
            (BypassMode::Off, 4.0),
            (BypassMode::Matched, 0.0),
            (BypassMode::Raw, 0.0),
        ] {
            let mut input = VuMeterInput {
                vu_gr_db: 4.0,
                limiter_gr_db: 1.5,
                out_peak_l: 0.0,
                out_peak_r: 0.0,
                ceiling_dbtp: -1.0,
                accent: AMBER_LED,
                bypass_mode,
            };
            let (gr, limiter) = input.displayed_reduction();
            assert_eq!((gr, limiter), (expected_gr, 1.5));
            assert_eq!(limiter_led_color(limiter), Some(AMBER_LED));
            input.limiter_gr_db = 2.5;
            assert_eq!(limiter_led_color(input.displayed_reduction().1), Some(CLIP_RED));
            for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
                input.vu_gr_db = invalid;
                input.limiter_gr_db = invalid;
                assert_eq!(input.displayed_reduction(), (0.0, 0.0));
            }
        }
        assert_eq!(limiter_led_color(0.0), None);
        assert_eq!(limiter_led_color(0.05), None);
    }

    #[test]
    fn vu_out_peak_label_formatting() {
        let base = VuMeterInput {
            vu_gr_db: 2.0,
            limiter_gr_db: 0.0,
            out_peak_l: 0.0,
            out_peak_r: 0.0,
            ceiling_dbtp: -1.0,
            accent: AMBER_LED,
            bypass_mode: BypassMode::Off,
        };
        let (lbl_inf, hot_inf) = format_vu_out_peak_label(&base);
        assert_eq!(lbl_inf, "OUT  -inf dB");
        assert!(!hot_inf);
        assert_eq!(lbl_inf.len(), 12);

        let (lbl_match_inf, hot_match_inf) = format_vu_out_peak_label(&VuMeterInput {
            bypass_mode: BypassMode::Matched,
            ..base
        });
        assert_eq!(lbl_match_inf, "MATCH  -inf dB");
        assert!(!hot_match_inf);

        let (lbl_match, hot_match) = format_vu_out_peak_label(&VuMeterInput {
            bypass_mode: BypassMode::Matched,
            out_peak_l: 0.5,
            out_peak_r: 0.25,
            ..base
        });
        assert_eq!(lbl_match, "MATCH  -6.0 dB");
        assert!(!hot_match);
        assert_eq!(lbl_match.len(), lbl_match_inf.len());

        let (lbl_raw_inf, hot_raw_inf) = format_vu_out_peak_label(&VuMeterInput {
            bypass_mode: BypassMode::Raw,
            ..base
        });
        assert_eq!(lbl_raw_inf, "RAW  -inf dB");
        assert!(!hot_raw_inf);

        let (lbl_raw, hot_raw) = format_vu_out_peak_label(&VuMeterInput {
            bypass_mode: BypassMode::Raw,
            out_peak_l: 0.25,
            out_peak_r: 0.1,
            ..base
        });
        assert_eq!(lbl_raw, "RAW -12.0 dB");
        assert!(!hot_raw);
        assert_eq!(lbl_raw.len(), lbl_raw_inf.len());

        let (lbl_mid, hot_mid) = format_vu_out_peak_label(&VuMeterInput {
            out_peak_l: 0.5,
            out_peak_r: 0.25,
            ..base
        });
        assert_eq!(lbl_mid, "OUT  -6.0 dB");
        assert!(!hot_mid);
        assert_eq!(lbl_mid.len(), 12);

        let (lbl_two_digit, hot_two_digit) = format_vu_out_peak_label(&VuMeterInput {
            out_peak_l: 0.25,
            out_peak_r: 0.1,
            ..base
        });
        assert_eq!(lbl_two_digit, "OUT -12.0 dB");
        assert!(!hot_two_digit);
        assert_eq!(lbl_two_digit.len(), 12);

        let (lbl_hot, hot_flag) = format_vu_out_peak_label(&VuMeterInput {
            out_peak_l: 0.9,
            out_peak_r: 0.8,
            ..base
        });
        assert_eq!(lbl_hot, "OUT  -0.9 dB");
        assert!(hot_flag);
        assert_eq!(lbl_hot.len(), 12);

        let (lbl_zero, hot_zero) = format_vu_out_peak_label(&VuMeterInput {
            out_peak_l: 0.998,
            out_peak_r: 0.5,
            ..base
        });
        assert_eq!(lbl_zero, "OUT  +0.0 dB");
        assert!(hot_zero);
        assert_eq!(lbl_zero.len(), 12);
    }
}
