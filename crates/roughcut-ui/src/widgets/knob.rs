//! Sculpted machined hardware rotary knob widgets (`DRIVE`, `GLUE`, `TONE`, `WIDTH`, `MON`,
//! `PAN`, and `TRIM`).

use crate::theme::{
    blend_color, with_alpha, AMBER_LED, BG_RECESS, BORDER_DARK, BORDER_SUBTLE, KNOB_CAP_FILL,
    KNOB_CAP_RING, KNOB_DRIVE, KNOB_GLUE, KNOB_TONE, KNOB_WIDTH, TEXT_ENGRAVED, TEXT_MUTED,
    TEXT_PRIMARY,
};
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::ops::RangeInclusive;

const START_ANGLE: f32 = 0.75 * PI; // 135 deg (7:30 o'clock in screen coords)
const SWEEP_ANGLE: f32 = 1.50 * PI; // 270 deg clockwise sweep
const CENTER_ANGLE: f32 = 1.50 * PI; // 270 deg (12:00 o'clock straight up)
const DRAG_SENSITIVITY_NORMAL: f32 = 0.005;
const DRAG_SENSITIVITY_FINE: f32 = 0.001;
const ARC_SEGMENTS: usize = 36;
const KNURL_COUNT: usize = 28;

type FormatterFn<'a> = Box<dyn Fn(f32) -> String + 'a>;

#[derive(Debug, Clone, Copy)]
enum KnobStyle {
    /// Full-size master or `MON` sculpted cap with radial tick ring, label below, and hover/drag pill.
    MasterColored {
        cap_color: egui::Color32,
        major_ticks: usize,
        minor_dots: bool,
    },
    /// Compact dark knurled `PAN` knob with 7 surrounding tick dots, label below, and hover/drag pill.
    CompactPan,
    /// Compact dark knurled `TRIM` / arc knob with label above, glowing 270° track arc, and dB readout below.
    CompactArc,
}

/// Machined dark or color-coded rotary hardware knob with vertical drag, fine Shift+drag,
/// mouse-wheel adjustment, and double-click reset.
pub struct RotaryKnob<'a> {
    value: &'a mut f32,
    range: RangeInclusive<f32>,
    label: &'a str,
    size: f32,
    bipolar: bool,
    accent: egui::Color32,
    default_value: f32,
    suffix: &'a str,
    formatter: Option<FormatterFn<'a>>,
    style: KnobStyle,
}

impl<'a> RotaryKnob<'a> {
    /// Creates a rotary knob bound to `value` over `range` with an uppercase `label`.
    #[must_use]
    pub fn new(value: &'a mut f32, range: RangeInclusive<f32>, label: &'a str) -> Self {
        let min = *range.start();
        let max = *range.end();
        let default_value = (0.5 * (min + max)).clamp(min.min(max), min.max(max));
        Self {
            value,
            range,
            label,
            size: 52.0,
            bipolar: false,
            accent: AMBER_LED,
            default_value,
            suffix: "",
            formatter: None,
            style: KnobStyle::CompactArc,
        }
    }

    /// Sets the diameter of the rotary cap/dial in logical pixels.
    #[must_use]
    pub fn size(mut self, size: f32) -> Self {
        self.size = size.max(20.0);
        self
    }

    /// Enables center-out bipolar arc rendering (`TONE`, `PAN`, `TRIM`).
    #[must_use]
    pub fn bipolar(mut self, bipolar: bool) -> Self {
        self.bipolar = bipolar;
        self
    }

    /// Sets the active Flavor accent color for illuminated arcs and drag highlights.
    #[must_use]
    pub fn accent(mut self, accent: egui::Color32) -> Self {
        self.accent = accent;
        self
    }

    /// Sets the value restored when the knob is double-clicked.
    #[must_use]
    pub fn default_value(mut self, default_value: f32) -> Self {
        self.default_value = default_value;
        self
    }

    /// Appends a unit suffix to the default numeric readout (ignored when a custom formatter is set).
    #[must_use]
    pub fn suffix(mut self, suffix: &'a str) -> Self {
        self.suffix = suffix;
        self
    }

    /// Supplies a custom monospace value formatter for the readout label/pill.
    #[must_use]
    pub fn formatter(mut self, formatter: impl Fn(f32) -> String + 'a) -> Self {
        self.formatter = Some(Box::new(formatter));
        self
    }

    /// Full-size master `DRIVE` knob (`0.00..=1.00`, default `0.50`, anodized charcoal gunmetal).
    #[must_use]
    pub fn drive(value: &'a mut f32, accent: egui::Color32) -> Self {
        Self::new(value, 0.0..=1.0, "DRIVE")
            .size(76.0)
            .accent(accent)
            .default_value(0.5)
            .formatter(|v| format!("{v:.2}"))
            .with_style(KnobStyle::MasterColored {
                cap_color: KNOB_DRIVE,
                major_ticks: 13,
                minor_dots: true,
            })
    }

    /// Full-size master `GLUE` knob (`0.00..=1.00`, default `0.50`, brushed antique brass/gold).
    #[must_use]
    pub fn glue(value: &'a mut f32, accent: egui::Color32) -> Self {
        Self::new(value, 0.0..=1.0, "GLUE")
            .size(76.0)
            .accent(accent)
            .default_value(0.5)
            .formatter(|v| format!("{v:.2}"))
            .with_style(KnobStyle::MasterColored {
                cap_color: KNOB_GLUE,
                major_ticks: 13,
                minor_dots: true,
            })
    }

    /// Full-size bipolar master `TONE` tilt knob (`-1.00..=+1.00`, default `0.00`, terracotta copper).
    #[must_use]
    pub fn tone(value: &'a mut f32, accent: egui::Color32) -> Self {
        Self::new(value, -1.0..=1.0, "TONE")
            .size(76.0)
            .bipolar(true)
            .accent(accent)
            .default_value(0.0)
            .formatter(|v| {
                if v.abs() < 0.005 {
                    "0.00".to_owned()
                } else {
                    format!("{v:+.2}")
                }
            })
            .with_style(KnobStyle::MasterColored {
                cap_color: KNOB_TONE,
                major_ticks: 13,
                minor_dots: true,
            })
    }

    /// Full-size master `WIDTH` knob (`0.00..=2.00`, default `1.00`, brushed slate steel blue).
    #[must_use]
    pub fn width(value: &'a mut f32, accent: egui::Color32) -> Self {
        Self::new(value, 0.0..=2.0, "WIDTH")
            .size(76.0)
            .accent(accent)
            .default_value(1.0)
            .formatter(|v| format!("{v:.2}"))
            .with_style(KnobStyle::MasterColored {
                cap_color: KNOB_WIDTH,
                major_ticks: 13,
                minor_dots: true,
            })
    }

    /// Compact gunmetal `MON` output monitor level knob (`-24.0..=+6.0 dB`, default `0.0 dB`).
    #[must_use]
    pub fn mon(value: &'a mut f32, accent: egui::Color32) -> Self {
        Self::new(value, -24.0..=6.0, "MON")
            .size(46.0)
            .accent(accent)
            .default_value(0.0)
            .formatter(format_trim_readout)
            .with_style(KnobStyle::MasterColored {
                cap_color: KNOB_DRIVE,
                major_ticks: 11,
                minor_dots: false,
            })
    }

    /// Compact stem `PAN` knob (`-1.0..=+1.0`, formatted `L35` / `C` / `R35` on hover/drag).
    #[must_use]
    pub fn pan(value: &'a mut f32, accent: egui::Color32) -> Self {
        Self::new(value, -1.0..=1.0, "PAN")
            .size(36.0)
            .bipolar(true)
            .accent(accent)
            .default_value(0.0)
            .formatter(format_pan_readout)
            .with_style(KnobStyle::CompactPan)
    }

    /// Compact stem `TRIM` knob (`-24.0..=+24.0 dB`, glowing track arc, formatted `+2.5 dB` below).
    #[must_use]
    pub fn trim(value: &'a mut f32, accent: egui::Color32) -> Self {
        Self::new(value, -24.0..=24.0, "TRIM")
            .size(38.0)
            .bipolar(true)
            .accent(accent)
            .default_value(0.0)
            .formatter(format_trim_readout)
            .with_style(KnobStyle::CompactArc)
    }

    #[must_use]
    fn with_style(mut self, style: KnobStyle) -> Self {
        self.style = style;
        self
    }

    /// Renders the rotary knob and processes drag, wheel, and double-click interactions.
    pub fn show(self, ui: &mut egui::Ui) -> egui::Response {
        let Self {
            value,
            range,
            label,
            size,
            bipolar,
            accent,
            default_value,
            suffix,
            formatter,
            style,
        } = self;

        let min = (*range.start()).min(*range.end());
        let max = (*range.start()).max(*range.end());
        let span = (max - min).max(f32::EPSILON);

        let (widget_w, widget_h) = match style {
            KnobStyle::MasterColored { .. } => {
                let dial_h = size + 10.0;
                let label_h = 14.0;
                ((size + 20.0).max(56.0), 4.0 + dial_h + 2.0 + label_h)
            }
            KnobStyle::CompactPan => {
                let dial_h = size + 8.0;
                let label_h = 12.0;
                ((size + 16.0).max(40.0), 2.0 + dial_h + 2.0 + label_h)
            }
            KnobStyle::CompactArc => {
                let compact = size < 38.0;
                let label_h = if compact { 12.0 } else { 14.0 };
                let readout_h = if compact { 12.0 } else { 14.0 };
                let w = (size + if compact { 18.0 } else { 20.0 })
                    .max(if compact { 46.0 } else { 66.0 });
                (w, label_h + size + 4.0 + readout_h)
            }
        };

        let (rect, mut response) =
            ui.allocate_exact_size(egui::vec2(widget_w, widget_h), egui::Sense::click_and_drag());

        let clean_current = if value.is_finite() {
            value.clamp(min, max)
        } else {
            default_value.clamp(min, max)
        };
        if (clean_current - *value).abs() > f32::EPSILON || !value.is_finite() {
            *value = clean_current;
        }

        // Interaction handling: vertical drag, Shift+drag fine mode, mouse wheel, double-click reset.
        if response.double_clicked() {
            let reset_val = default_value.clamp(min, max);
            if (*value - reset_val).abs() > 1e-6 {
                *value = reset_val;
                response.mark_changed();
            }
        } else {
            let fine = ui.input(|i| i.modifiers.shift);
            let sensitivity = if fine {
                DRAG_SENSITIVITY_FINE
            } else {
                DRAG_SENSITIVITY_NORMAL
            };

            if response.dragged() {
                let dy = response.drag_delta().y;
                if dy.abs() > 0.0 {
                    let norm = ((*value - min) / span).clamp(0.0, 1.0);
                    let next_norm = (norm - dy * sensitivity).clamp(0.0, 1.0);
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
        }

        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            let norm = ((*value - min) / span).clamp(0.0, 1.0);
            let angle = START_ANGLE + norm * SWEEP_ANGLE;
            let active_interaction = response.hovered() || response.dragged();

            let formatted_text = match formatter {
                Some(fmt) => fmt(*value),
                None if suffix.is_empty() => format!("{:.2}", *value),
                None => format!("{:.1}{suffix}", *value),
            };

            match style {
                KnobStyle::MasterColored {
                    cap_color,
                    major_ticks,
                    minor_dots,
                } => {
                    let center = egui::pos2(rect.center().x, rect.top() + 4.0 + (size + 10.0) * 0.5);
                    let tick_r_in = size * 0.43;
                    let tick_r_out = size * 0.51;
                    let rim_radius = size * 0.37;
                    let cap_radius = size * 0.305;

                    // Radial tick marks around 270° dial ring.
                    draw_master_dial_ticks(
                        painter,
                        center,
                        tick_r_in,
                        tick_r_out,
                        major_ticks,
                        minor_dots,
                        bipolar,
                    );

                    // Sculpted knurled outer collar + drop shadow + color-coded machined cap.
                    draw_sculpted_knurled_cap(
                        painter,
                        center,
                        rim_radius,
                        cap_radius,
                        cap_color,
                        angle,
                        accent,
                        response.hovered(),
                        response.dragged(),
                    );

                    // Clean uppercase engraved label centered underneath.
                    let label_pos = egui::pos2(rect.center().x, rect.bottom() - 7.0);
                    painter.text(
                        label_pos,
                        egui::Align2::CENTER_CENTER,
                        label.to_ascii_uppercase(),
                        egui::FontId::new(
                            if size >= 64.0 {
                                11.5
                            } else if size >= 52.0 {
                                10.5
                            } else {
                                9.5
                            },
                            egui::FontFamily::Proportional,
                        ),
                        if active_interaction {
                            TEXT_PRIMARY
                        } else {
                            TEXT_ENGRAVED
                        },
                    );

                    // Crisp floating dark numeric pill on hover or drag only.
                    if active_interaction {
                        paint_floating_readout_pill(
                            ui.ctx(),
                            response.id,
                            egui::pos2(center.x, rect.top() - 8.0),
                            &formatted_text,
                            if response.dragged() {
                                accent
                            } else {
                                BORDER_SUBTLE
                            },
                        );
                    }
                }
                KnobStyle::CompactPan => {
                    let center = egui::pos2(rect.center().x, rect.top() + 2.0 + (size + 8.0) * 0.5);
                    let dot_radius = size * 0.48;
                    let rim_radius = size * 0.36;
                    let cap_radius = size * 0.29;

                    // 7 subtle surrounding dial tick dots.
                    for i in 0..7 {
                        let t = i as f32 / 6.0;
                        let a = START_ANGLE + t * SWEEP_ANGLE;
                        let dot_pos = polar(center, dot_radius, a);
                        let is_center = i == 3;
                        painter.circle_filled(
                            dot_pos,
                            if is_center { 1.2 } else { 0.9 },
                            with_alpha(TEXT_MUTED, if is_center { 195 } else { 130 }),
                        );
                    }

                    draw_sculpted_knurled_cap(
                        painter,
                        center,
                        rim_radius,
                        cap_radius,
                        KNOB_CAP_FILL,
                        angle,
                        accent,
                        response.hovered(),
                        response.dragged(),
                    );

                    // Engraved `PAN` label below.
                    painter.text(
                        egui::pos2(rect.center().x, rect.bottom() - 6.0),
                        egui::Align2::CENTER_CENTER,
                        label.to_ascii_uppercase(),
                        egui::FontId::new(9.5, egui::FontFamily::Proportional),
                        if active_interaction {
                            TEXT_PRIMARY
                        } else {
                            TEXT_MUTED
                        },
                    );

                    if active_interaction {
                        paint_floating_readout_pill(
                            ui.ctx(),
                            response.id,
                            egui::pos2(center.x, rect.top() - 8.0),
                            &formatted_text,
                            if response.dragged() {
                                accent
                            } else {
                                BORDER_SUBTLE
                            },
                        );
                    }
                }
                KnobStyle::CompactArc => {
                    let compact = size < 38.0;
                    let label_height = if compact { 12.0 } else { 14.0 };
                    let readout_height = if compact { 12.0 } else { 14.0 };

                    // Uppercase engraved label at top (`TRIM`).
                    let label_pos = egui::pos2(rect.center().x, rect.top() + label_height * 0.5);
                    painter.text(
                        label_pos,
                        egui::Align2::CENTER_CENTER,
                        label.to_ascii_uppercase(),
                        egui::FontId::new(
                            if compact { 9.5 } else { 10.5 },
                            egui::FontFamily::Proportional,
                        ),
                        if active_interaction {
                            TEXT_PRIMARY
                        } else {
                            TEXT_MUTED
                        },
                    );

                    let center =
                        egui::pos2(rect.center().x, rect.top() + label_height + size * 0.5 + 1.0);
                    let track_radius = size * 0.45;
                    let rim_radius = size * 0.35;
                    let cap_radius = size * 0.285;
                    let track_width = if compact { 2.4 } else { 3.0 };

                    // 270-degree recessed track groove.
                    draw_arc(
                        painter,
                        center,
                        track_radius,
                        START_ANGLE,
                        START_ANGLE + SWEEP_ANGLE,
                        ARC_SEGMENTS,
                        egui::Stroke::new(track_width + 1.2, BG_RECESS),
                    );
                    draw_arc(
                        painter,
                        center,
                        track_radius,
                        START_ANGLE,
                        START_ANGLE + SWEEP_ANGLE,
                        ARC_SEGMENTS,
                        egui::Stroke::new(track_width, BORDER_SUBTLE),
                    );

                    // Illuminated amber/accent active track arc.
                    let (arc_start, arc_end) = if bipolar {
                        if angle >= CENTER_ANGLE {
                            (CENTER_ANGLE, angle)
                        } else {
                            (angle, CENTER_ANGLE)
                        }
                    } else {
                        (START_ANGLE, angle)
                    };

                    if (arc_end - arc_start).abs() > 0.015 {
                        draw_arc(
                            painter,
                            center,
                            track_radius,
                            arc_start,
                            arc_end,
                            ARC_SEGMENTS,
                            egui::Stroke::new(track_width + 3.0, with_alpha(accent, 48)),
                        );
                        draw_arc(
                            painter,
                            center,
                            track_radius,
                            arc_start,
                            arc_end,
                            ARC_SEGMENTS,
                            egui::Stroke::new(track_width, accent),
                        );
                    }

                    // Center detent tick for bipolar knobs.
                    if bipolar {
                        let tick_in = polar(center, track_radius - track_width, CENTER_ANGLE);
                        let tick_out = polar(center, track_radius + track_width, CENTER_ANGLE);
                        painter.line_segment(
                            [tick_in, tick_out],
                            egui::Stroke::new(1.2_f32, with_alpha(TEXT_MUTED, 190)),
                        );
                    }

                    draw_sculpted_knurled_cap(
                        painter,
                        center,
                        rim_radius,
                        cap_radius,
                        KNOB_CAP_FILL,
                        angle,
                        accent,
                        response.hovered(),
                        response.dragged(),
                    );

                    // Crisp monospace numeric readout below cap (`-1.2 dB`).
                    let readout_pos =
                        egui::pos2(rect.center().x, rect.bottom() - readout_height * 0.5);
                    painter.text(
                        readout_pos,
                        egui::Align2::CENTER_CENTER,
                        formatted_text,
                        egui::FontId::new(
                            if compact { 9.5 } else { 11.0 },
                            egui::FontFamily::Monospace,
                        ),
                        TEXT_PRIMARY,
                    );
                }
            }
        }

        response
    }
}

fn draw_master_dial_ticks(
    painter: &egui::Painter,
    center: egui::Pos2,
    r_in: f32,
    r_out: f32,
    major_ticks: usize,
    minor_dots: bool,
    bipolar: bool,
) {
    let major_count = major_ticks.max(2);
    for i in 0..major_count {
        let t = i as f32 / (major_count - 1) as f32;
        let a = START_ANGLE + t * SWEEP_ANGLE;
        let is_endpoint = i == 0 || i == major_count - 1;
        let is_center = bipolar && i * 2 == major_count - 1;
        let inner = polar(center, r_in, a);
        let outer = polar(
            center,
            if is_endpoint || is_center {
                r_out + 1.2
            } else {
                r_out
            },
            a,
        );
        let alpha = if is_endpoint || is_center { 215 } else { 155 };
        painter.line_segment(
            [inner, outer],
            egui::Stroke::new(if is_center { 1.3_f32 } else { 1.0_f32 }, with_alpha(TEXT_MUTED, alpha)),
        );

        if minor_dots && i + 1 < major_count {
            let t_mid = (i as f32 + 0.5) / (major_count - 1) as f32;
            let a_mid = START_ANGLE + t_mid * SWEEP_ANGLE;
            let dot_pos = polar(center, (r_in + r_out) * 0.5, a_mid);
            painter.circle_filled(dot_pos, 0.8, with_alpha(TEXT_MUTED, 100));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_sculpted_knurled_cap(
    painter: &egui::Painter,
    center: egui::Pos2,
    rim_radius: f32,
    cap_radius: f32,
    cap_color: egui::Color32,
    angle: f32,
    accent: egui::Color32,
    hovered: bool,
    dragged: bool,
) {
    // Soft multi-ring cast drop shadow grounding the pot onto the dark brushed faceplate.
    let shadow_y = if rim_radius >= 20.0 { 4.5 } else { 2.5 };
    for &(extra_r, y_mul, alpha) in &[
        (3.2_f32, 1.08_f32, 22_u8),
        (2.0_f32, 0.96_f32, 38_u8),
        (0.9_f32, 0.80_f32, 55_u8),
    ] {
        painter.circle_filled(
            center + egui::vec2(0.0, shadow_y * y_mul),
            rim_radius + extra_r,
            egui::Color32::from_black_alpha(alpha),
        );
    }

    // Recessed dark base socket.
    painter.circle_filled(center, rim_radius + 1.4, BG_RECESS);

    // 28-ridge knurled metallic skirt with top-lit specular ridges & shadowed valleys.
    let outer_rim_col = egui::Color32::from_rgb(0x18, 0x1A, 0x1E);
    painter.circle_filled(center, rim_radius, outer_rim_col);
    for k in 0..KNURL_COUNT {
        let ka = (k as f32 / KNURL_COUNT as f32) * TAU + (angle * 0.25);
        let p0 = polar(center, cap_radius + 0.4, ka);
        let p1 = polar(center, rim_radius, ka);
        let upper_hemisphere = ka.sin() < 0.0;
        let knurl_col = if k % 2 == 0 {
            if upper_hemisphere {
                egui::Color32::from_black_alpha(105)
            } else {
                egui::Color32::from_black_alpha(145)
            }
        } else if upper_hemisphere {
            with_alpha(TEXT_PRIMARY, 36)
        } else {
            egui::Color32::from_white_alpha(12)
        };
        painter.line_segment([p0, p1], egui::Stroke::new(1.1_f32, knurl_col));
    }
    painter.circle_stroke(
        center,
        rim_radius,
        egui::Stroke::new(
            1.0_f32,
            if dragged {
                accent
            } else if hovered {
                TEXT_MUTED
            } else {
                BORDER_DARK
            },
        ),
    );

    // Directional metallic cap shading: subtle top-left catch-light fading to lower-right shadow.
    let base_cap = if dragged {
        blend_color(cap_color, egui::Color32::WHITE, 0.07)
    } else if hovered {
        blend_color(cap_color, egui::Color32::WHITE, 0.04)
    } else {
        cap_color
    };
    let cap_hi = blend_color(base_cap, egui::Color32::WHITE, 0.14);
    let cap_lo = blend_color(base_cap, BORDER_DARK, 0.28);
    paint_directional_cap_disc(painter, center, cap_radius, base_cap, cap_hi, cap_lo);

    // Curved upper-left specular rim reflection.
    draw_arc(
        painter,
        center,
        (cap_radius - 0.8).max(2.0),
        PI * 0.92,
        PI * 1.70,
        16,
        egui::Stroke::new(1.3_f32, egui::Color32::from_white_alpha(52)),
    );
    // Bottom-right subtle bevel shadow on the cap edge.
    draw_arc(
        painter,
        center,
        (cap_radius - 0.8).max(2.0),
        -0.08 * PI,
        0.65 * PI,
        14,
        egui::Stroke::new(1.2_f32, egui::Color32::from_black_alpha(75)),
    );

    // Fine concentric lathe groove ring.
    let lathe_r = (cap_radius * 0.72).max(2.0);
    painter.circle_stroke(
        center,
        lathe_r,
        egui::Stroke::new(0.8_f32, egui::Color32::from_black_alpha(55)),
    );
    painter.circle_stroke(
        center,
        cap_radius,
        egui::Stroke::new(0.9_f32, blend_color(BORDER_DARK, KNOB_CAP_RING, 0.35)),
    );

    // High-contrast pointer notch line with subtle 1 px side-shadow for physical depth.
    let luma = 0.299 * f32::from(cap_color.r())
        + 0.587 * f32::from(cap_color.g())
        + 0.114 * f32::from(cap_color.b());
    let notch_color = if luma > 92.0 {
        egui::Color32::from_rgb(0x18, 0x1A, 0x1E)
    } else {
        egui::Color32::from_rgb(0xE6, 0xEA, 0xF0)
    };
    let notch_w = if cap_radius >= 16.0 { 2.4_f32 } else { 1.7_f32 };
    let ptr_inner = polar(center, cap_radius * 0.26, angle);
    let ptr_outer = polar(center, cap_radius - 0.6, angle);
    let shadow_off = egui::vec2(0.9, 0.9);
    painter.line_segment(
        [ptr_inner + shadow_off, ptr_outer + shadow_off],
        egui::Stroke::new(notch_w, egui::Color32::from_black_alpha(75)),
    );
    painter.line_segment([ptr_inner, ptr_outer], egui::Stroke::new(notch_w, notch_color));
}

fn paint_directional_cap_disc(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    mid_col: egui::Color32,
    hi_col: egui::Color32,
    lo_col: egui::Color32,
) {
    let segs = 36usize;
    let mut mesh = egui::Mesh::default();
    mesh.vertices.push(egui::epaint::Vertex {
        pos: center,
        uv: egui::epaint::WHITE_UV,
        color: mid_col,
    });
    for i in 0..=segs {
        let a = (i as f32 / segs as f32) * TAU;
        let dx = a.cos();
        let dy = a.sin();
        // Top-left (-0.707, -0.707) -> +1.0 (hi_col); bottom-right (+0.707, +0.707) -> -1.0 (lo_col).
        let proj = (-dx - dy) * std::f32::consts::FRAC_1_SQRT_2;
        let col = if proj >= 0.0 {
            blend_color(mid_col, hi_col, proj)
        } else {
            blend_color(mid_col, lo_col, -proj)
        };
        mesh.vertices.push(egui::epaint::Vertex {
            pos: egui::pos2(center.x + radius * dx, center.y + radius * dy),
            uv: egui::epaint::WHITE_UV,
            color: col,
        });
    }
    for i in 1..=segs as u32 {
        mesh.add_triangle(0, i, i + 1);
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn paint_floating_readout_pill(
    ctx: &egui::Context,
    id: egui::Id,
    anchor_pos: egui::Pos2,
    text: &str,
    border_color: egui::Color32,
) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        id.with("knob_readout_pill"),
    ));
    let font = egui::FontId::new(10.5, egui::FontFamily::Monospace);
    let galley = painter.layout_no_wrap(text.to_owned(), font, TEXT_PRIMARY);
    let pill_size = egui::vec2(galley.size().x + 12.0, galley.size().y + 6.0);
    let screen = ctx.screen_rect().shrink(4.0);
    let mut pill_rect = egui::Rect::from_center_size(anchor_pos, pill_size);
    if pill_rect.top() < screen.top() {
        pill_rect = pill_rect.translate(egui::vec2(0.0, screen.top() - pill_rect.top()));
    }
    if pill_rect.left() < screen.left() {
        pill_rect = pill_rect.translate(egui::vec2(screen.left() - pill_rect.left(), 0.0));
    }
    if pill_rect.right() > screen.right() {
        pill_rect = pill_rect.translate(egui::vec2(screen.right() - pill_rect.right(), 0.0));
    }

    painter.rect(
        pill_rect,
        egui::Rounding::same(3.0),
        with_alpha(BG_RECESS, 240),
        egui::Stroke::new(1.0_f32, border_color),
    );
    painter.galley(
        egui::pos2(
            pill_rect.center().x - galley.size().x * 0.5,
            pill_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        TEXT_PRIMARY,
    );
}

/// Formats normalized stereo pan (`-1.0..=+1.0`) as `L35` / `C` / `R35`.
#[must_use]
pub fn format_pan_readout(pan: f32) -> String {
    let pct = (pan.clamp(-1.0, 1.0) * 100.0).round() as i32;
    if pct == 0 {
        "C".to_owned()
    } else if pct < 0 {
        format!("L{}", -pct)
    } else {
        format!("R{pct}")
    }
}

/// Formats trim gain in dB (`+2.5 dB` / `0.0 dB` / `-3.0 dB`).
#[must_use]
pub fn format_trim_readout(trim_db: f32) -> String {
    if trim_db.abs() < 0.05 {
        "0.0 dB".to_owned()
    } else {
        format!("{trim_db:+.1} dB")
    }
}

#[inline]
fn polar(center: egui::Pos2, radius: f32, angle: f32) -> egui::Pos2 {
    egui::pos2(
        center.x + radius * angle.cos(),
        center.y + radius * angle.sin(),
    )
}

fn draw_arc(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    start_angle: f32,
    end_angle: f32,
    segments: usize,
    stroke: egui::Stroke,
) {
    let steps = segments.max(4);
    let sweep = end_angle - start_angle;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        pts.push(polar(center, radius, start_angle + t * sweep));
    }
    painter.add(egui::Shape::line(pts, stroke));
}

#[allow(dead_code)]
const _CHECK_QUADRANT: f32 = FRAC_PI_2;
