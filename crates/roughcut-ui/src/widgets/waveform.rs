//! Split-stereo (`L`/`R`) dual-lane oscilloscope with full-width raw/processed overlay and empty-state grid.

use crate::theme::{
    blend_color, paint_inset_glass_shadow, with_alpha, AMBER_LED, BG_PANEL, BG_RECESS, BG_SCOPE,
    BORDER_DARK, BORDER_SUBTLE, TEXT_MUTED, TEXT_PRIMARY,
};
use roughcut_core::dsp::{WaveformBin, WaveformOverview};
use roughcut_core::ingest::CueMarker;

const RIGHT_AXIS_W: f32 = 28.0;
const TOP_MARKER_HIT_H: f32 = 16.0;

/// User interaction events emitted by [`draw_waveform_overview`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveformAction {
    Seek(usize),
    SetLoop(Option<(usize, usize)>),
}

/// Read-only inputs required to render [`draw_waveform_overview`].
pub struct WaveformViewProps<'a> {
    pub raw: &'a WaveformOverview,
    pub processed: Option<&'a WaveformOverview>,
    pub processed_updating: bool,
    pub processed_sweep_fraction: Option<f32>,
    pub playhead_frame: usize,
    pub loop_range: Option<(usize, usize)>,
    pub peak_timestamps_sec: &'a [f64],
    pub cue_markers: &'a [CueMarker],
    pub accent: egui::Color32,
    pub bypassed: bool,
    pub show_raw_outline: bool,
}

#[derive(Debug, Clone, Copy, Default)]
enum DragInteraction {
    #[default]
    None,
    Scrub,
    LoopSelect { anchor_frame: usize },
    LoopMoveStart { fixed_end: usize },
    LoopMoveEnd { fixed_start: usize },
}

/// Renders the interactive split-stereo (`L` top / `R` bottom) oscilloscope overview with
/// full-width raw/processed overlay, clickable `PK 1..3` markers, WAV cues, and `Shift+drag` loop selection.
pub fn draw_waveform_overview(
    ui: &mut egui::Ui,
    props: WaveformViewProps<'_>,
) -> Vec<WaveformAction> {
    let mut actions = Vec::new();

    let avail = ui.available_size();
    let size = egui::vec2(avail.x.max(240.0), avail.y.max(150.0));
    let (outer_rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());

    let total_frames = props.raw.total_frames;
    let sample_rate = props.raw.sample_rate.max(1);

    let inner_rect = outer_rect.shrink(2.0);
    let plot_rect = egui::Rect::from_min_max(
        egui::pos2(inner_rect.left() + 2.0, inner_rect.top() + 2.0),
        egui::pos2(
            (inner_rect.right() - RIGHT_AXIS_W).max(inner_rect.left() + 40.0),
            inner_rect.bottom() - 2.0,
        ),
    );
    let axis_rect = egui::Rect::from_min_max(
        egui::pos2(plot_rect.right(), inner_rect.top() + 2.0),
        egui::pos2(inner_rect.right() - 2.0, inner_rect.bottom() - 2.0),
    );
    let marker_hit_rect = egui::Rect::from_min_max(
        plot_rect.min,
        egui::pos2(plot_rect.right(), (plot_rect.top() + TOP_MARKER_HIT_H).min(plot_rect.bottom())),
    );

    if ui.is_rect_visible(outer_rect) {
        let painter = ui.painter();

        // Deep charcoal oscilloscope glass well with crisp double bezel, inset shadow & subtle sheen.
        painter.rect(
            outer_rect,
            egui::Rounding::same(4.0),
            BG_SCOPE,
            egui::Stroke::new(1.2_f32, BORDER_DARK),
        );
        painter.rect_stroke(
            outer_rect.shrink(1.0),
            egui::Rounding::same(3.0),
            egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 150)),
        );
        paint_inset_glass_shadow(painter, outer_rect.shrink(1.5), 5.0);
        let top_sheen_rect = egui::Rect::from_min_size(
            outer_rect.shrink(2.0).min,
            egui::vec2((outer_rect.width() - 4.0).max(1.0), 14.0),
        );
        painter.rect_filled(
            top_sheen_rect,
            egui::Rounding::same(2.0),
            egui::Color32::from_white_alpha(6),
        );

        // Oscilloscope grid + L/R lane divider + right-edge dB axis labels aligned to headroom scale.
        let peak_ceil = compute_display_peak_ceil(
            props.raw,
            props.processed,
            props.bypassed,
            props.show_raw_outline,
        );
        draw_stereo_scope_grid(painter, plot_rect, axis_rect, peak_ceil);

        // Split-stereo full-width waveform rendering:
        // - Bypassed: matte silver-grey gradient raw waveform across the entire timeline.
        // - Active: Option 1 gradient (luminous neutral platinum center -> Flavor-colored extremes)
        //   with an optional crisp raw reference envelope outline overlaid on top.
        let playhead_x = if total_frames > 0 {
            frame_to_x(props.playhead_frame.min(total_frames), total_frames, plot_rect)
        } else {
            plot_rect.left()
        };

        if props.bypassed {
            draw_split_stereo_gradient(
                painter,
                plot_rect,
                props.raw,
                peak_ceil,
                props.accent,
                true,
            );
        } else {
            let active_overview = props.processed.unwrap_or(props.raw);
            draw_split_stereo_gradient(
                painter,
                plot_rect,
                active_overview,
                peak_ceil,
                props.accent,
                false,
            );
            if props.show_raw_outline {
                draw_split_stereo_outline(
                    painter,
                    plot_rect,
                    props.raw,
                    peak_ceil,
                    with_alpha(egui::Color32::from_rgb(0x4A, 0x51, 0x5C), 195),
                );
            }
            if let Some(sweep_frac) = props.processed_sweep_fraction {
                let sweep_x = plot_rect.left() + sweep_frac.clamp(0.0, 1.0) * plot_rect.width();
                let trail_rect = egui::Rect::from_min_max(
                    egui::pos2((sweep_x - 10.0).max(plot_rect.left()), plot_rect.top()),
                    egui::pos2(sweep_x, plot_rect.bottom()),
                );
                painter.rect_filled(trail_rect, egui::Rounding::ZERO, with_alpha(props.accent, 26));
                painter.line_segment(
                    [
                        egui::pos2(sweep_x, plot_rect.top()),
                        egui::pos2(sweep_x, plot_rect.bottom()),
                    ],
                    egui::Stroke::new(1.2_f32, with_alpha(props.accent, 190)),
                );
            }
        }

        // Loop shaded region & [A] / [B] boundary handles.
        if let Some((ls, le)) = props.loop_range {
            if total_frames > 0 && ls < le {
                let x0 = frame_to_x(ls, total_frames, plot_rect);
                let x1 = frame_to_x(le, total_frames, plot_rect);
                let loop_box = egui::Rect::from_min_max(
                    egui::pos2(x0, plot_rect.top()),
                    egui::pos2(x1, plot_rect.bottom()),
                );
                painter.rect_filled(loop_box, egui::Rounding::ZERO, with_alpha(props.accent, 28));
                painter.line_segment(
                    [egui::pos2(x0, plot_rect.top()), egui::pos2(x0, plot_rect.bottom())],
                    egui::Stroke::new(1.5_f32, props.accent),
                );
                painter.line_segment(
                    [egui::pos2(x1, plot_rect.top()), egui::pos2(x1, plot_rect.bottom())],
                    egui::Stroke::new(1.5_f32, props.accent),
                );

                draw_handle_badge(
                    painter,
                    egui::pos2(x0, plot_rect.top() + 8.0),
                    "A",
                    props.accent,
                );
                draw_handle_badge(
                    painter,
                    egui::pos2(x1, plot_rect.top() + 8.0),
                    "B",
                    props.accent,
                );
            }
        }

        // WAV cue ticks and clickable amber ▼ peak markers pinned at top inner grid edge.
        draw_cue_markers(painter, plot_rect, total_frames, props.cue_markers);
        draw_peak_markers(
            painter,
            plot_rect,
            total_frames,
            sample_rate,
            props.peak_timestamps_sec,
        );

        // Full-height warm amber playhead hairline with top ▼ and bottom ▲ triangles.
        if total_frames > 0 {
            let ph_color = if props.bypassed {
                TEXT_PRIMARY
            } else {
                AMBER_LED
            };
            painter.line_segment(
                [
                    egui::pos2(playhead_x, plot_rect.top()),
                    egui::pos2(playhead_x, plot_rect.bottom()),
                ],
                egui::Stroke::new(1.6_f32, ph_color),
            );
            draw_down_triangle(
                painter,
                egui::pos2(playhead_x, plot_rect.top() + 1.0),
                4.5,
                6.0,
                ph_color,
            );
            draw_up_triangle(
                painter,
                egui::pos2(playhead_x, plot_rect.bottom() - 1.0),
                4.5,
                6.0,
                ph_color,
            );
        }

        // Subtle "UPDATING..." pill top-right only while `processed_updating` is true.
        if props.processed_updating {
            let badge_rect = egui::Rect::from_min_size(
                egui::pos2(plot_rect.right() - 94.0, plot_rect.top() + 6.0),
                egui::vec2(88.0, 18.0),
            );
            painter.rect(
                badge_rect,
                egui::Rounding::same(3.0),
                with_alpha(BG_PANEL, 225),
                egui::Stroke::new(1.0_f32, with_alpha(AMBER_LED, 165)),
            );
            painter.circle_filled(
                egui::pos2(badge_rect.left() + 9.0, badge_rect.center().y),
                2.4,
                AMBER_LED,
            );
            let badge_txt = if let Some(frac) = props.processed_sweep_fraction {
                format!("UPDATING {:>2}%", (frac.clamp(0.0, 1.0) * 100.0).round() as u32)
            } else {
                "UPDATING...".to_owned()
            };
            painter.text(
                egui::pos2(badge_rect.left() + 16.0, badge_rect.center().y),
                egui::Align2::LEFT_CENTER,
                badge_txt,
                egui::FontId::new(9.0, egui::FontFamily::Monospace),
                AMBER_LED,
            );
        }
    }

    // Hover tooltips for PK 1..3 and WAV cue markers.
    if total_frames > 0 {
        if let Some(hover_pos) = response.hover_pos() {
            if let Some(tip) = hover_marker_tooltip(
                hover_pos,
                marker_hit_rect,
                plot_rect,
                total_frames,
                sample_rate,
                props.peak_timestamps_sec,
                props.cue_markers,
            ) {
                egui::show_tooltip_at_pointer(
                    ui.ctx(),
                    ui.layer_id(),
                    response.id.with("marker_tip"),
                    |ui| {
                        ui.label(tip);
                    },
                );
            }
        }
    }

    // Interactions: clear loop, marker click, loop handle/shift-drag, plain click/drag seek.
    if total_frames > 0 {
        let drag_state_id = response.id.with("wave_drag");
        let shift = ui.input(|i| i.modifiers.shift);

        // Right-click or double-click on loop region clears loop.
        if let Some((ls, le)) = props.loop_range {
            if ls < le {
                let x0 = frame_to_x(ls, total_frames, plot_rect);
                let x1 = frame_to_x(le, total_frames, plot_rect);
                let on_loop = response.interact_pointer_pos().is_some_and(|p| {
                    p.x >= (x0 - 8.0) && p.x <= (x1 + 8.0) && outer_rect.contains(p)
                });
                if on_loop && (response.secondary_clicked() || response.double_clicked()) {
                    actions.push(WaveformAction::SetLoop(None));
                    ui.ctx()
                        .data_mut(|d| d.insert_temp(drag_state_id, DragInteraction::None));
                    return actions;
                }
            }
        }

        // Check top-edge marker clicks (`PK 1..3` and `cue `) before general canvas click.
        if response.clicked() && !shift {
            if let Some(pos) = response.interact_pointer_pos() {
                if let Some(seek_frame) = hit_test_markers(
                    pos,
                    marker_hit_rect,
                    plot_rect,
                    total_frames,
                    sample_rate,
                    props.peak_timestamps_sec,
                    props.cue_markers,
                ) {
                    actions.push(WaveformAction::Seek(seek_frame));
                    return actions;
                }
            }
        }

        if response.drag_started() {
            if let Some(pos) = response.interact_pointer_pos() {
                let mut next_mode = DragInteraction::Scrub;
                if let Some((ls, le)) = props.loop_range {
                    if ls < le {
                        let x0 = frame_to_x(ls, total_frames, plot_rect);
                        let x1 = frame_to_x(le, total_frames, plot_rect);
                        if (pos.x - x0).abs() <= 9.0 {
                            next_mode = DragInteraction::LoopMoveStart { fixed_end: le };
                        } else if (pos.x - x1).abs() <= 9.0 {
                            next_mode = DragInteraction::LoopMoveEnd { fixed_start: ls };
                        }
                    }
                }
                if matches!(next_mode, DragInteraction::Scrub) && shift {
                    let anchor = x_to_frame(pos.x, total_frames, plot_rect);
                    next_mode = DragInteraction::LoopSelect {
                        anchor_frame: anchor,
                    };
                }
                ui.ctx()
                    .data_mut(|d| d.insert_temp(drag_state_id, next_mode));
            }
        }

        if response.dragged() {
            let mode = ui
                .ctx()
                .data(|d| d.get_temp::<DragInteraction>(drag_state_id))
                .unwrap_or_default();
            if let Some(pos) = response.interact_pointer_pos() {
                let cur_frame = x_to_frame(pos.x, total_frames, plot_rect);
                match mode {
                    DragInteraction::Scrub => {
                        actions.push(WaveformAction::Seek(cur_frame));
                    }
                    DragInteraction::LoopSelect { anchor_frame } => {
                        let a = anchor_frame.min(cur_frame);
                        let b = anchor_frame.max(cur_frame);
                        if b > a {
                            actions.push(WaveformAction::SetLoop(Some((a, b))));
                        }
                    }
                    DragInteraction::LoopMoveStart { fixed_end } => {
                        let new_start = cur_frame.min(fixed_end.saturating_sub(1));
                        if new_start < fixed_end {
                            actions.push(WaveformAction::SetLoop(Some((new_start, fixed_end))));
                        }
                    }
                    DragInteraction::LoopMoveEnd { fixed_start } => {
                        let new_end = cur_frame.max((fixed_start + 1).min(total_frames));
                        if fixed_start < new_end {
                            actions.push(WaveformAction::SetLoop(Some((fixed_start, new_end))));
                        }
                    }
                    DragInteraction::None => {}
                }
            }
        } else if response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                let target_frame = x_to_frame(pos.x, total_frames, plot_rect);
                if shift {
                    let anchor = props.playhead_frame.min(total_frames);
                    let a = anchor.min(target_frame);
                    let b = anchor.max(target_frame);
                    if b > a {
                        actions.push(WaveformAction::SetLoop(Some((a, b))));
                    }
                } else {
                    actions.push(WaveformAction::Seek(target_frame));
                }
            }
        }

        if response.drag_stopped() {
            ui.ctx()
                .data_mut(|d| d.insert_temp(drag_state_id, DragInteraction::None));
        }
    }

    actions
}

/// Paints the split-stereo oscilloscope-grid empty state across the current container rectangle.
pub fn draw_empty_oscilloscope_grid(
    ui: &mut egui::Ui,
    accent: egui::Color32,
    is_dragging_file: bool,
) {
    let rect = ui.available_rect_before_wrap();
    if !ui.is_rect_visible(rect) || rect.width() < 20.0 || rect.height() < 20.0 {
        return;
    }

    let painter = ui.painter();
    let drop_glow = blend_color(AMBER_LED, accent, 0.35);

    painter.rect(
        rect,
        egui::Rounding::same(4.0),
        if is_dragging_file {
            blend_color(BG_SCOPE, drop_glow, 0.06)
        } else {
            BG_SCOPE
        },
        egui::Stroke::new(
            if is_dragging_file { 1.8_f32 } else { 1.2_f32 },
            if is_dragging_file {
                drop_glow
            } else {
                BORDER_DARK
            },
        ),
    );
    painter.rect_stroke(
        rect.shrink(1.2),
        egui::Rounding::same(3.0),
        egui::Stroke::new(
            0.8_f32,
            if is_dragging_file {
                with_alpha(drop_glow, 160)
            } else {
                with_alpha(BORDER_SUBTLE, 150)
            },
        ),
    );
    paint_inset_glass_shadow(painter, rect.shrink(1.5), 5.0);
    painter.rect_filled(
        egui::Rect::from_min_size(
            rect.shrink(2.0).min,
            egui::vec2((rect.width() - 4.0).max(1.0), 14.0),
        ),
        egui::Rounding::same(2.0),
        egui::Color32::from_white_alpha(6),
    );

    if is_dragging_file {
        painter.rect_filled(
            rect.shrink(2.5),
            egui::Rounding::same(3.0),
            with_alpha(drop_glow, 22),
        );
    }

    let inner = rect.shrink(2.0);
    let plot_rect = egui::Rect::from_min_max(
        egui::pos2(inner.left() + 2.0, inner.top() + 2.0),
        egui::pos2(
            (inner.right() - RIGHT_AXIS_W).max(inner.left() + 40.0),
            inner.bottom() - 2.0,
        ),
    );
    let axis_rect = egui::Rect::from_min_max(
        egui::pos2(plot_rect.right(), inner.top() + 2.0),
        egui::pos2(inner.right() - 2.0, inner.bottom() - 2.0),
    );
    draw_stereo_scope_grid(painter, plot_rect, axis_rect, 1.0);
}

fn overview_max_abs(overview: &WaveformOverview) -> f32 {
    let mut max_abs = 0.0_f32;
    let bins_iter = if overview.left_bins.is_empty() && overview.right_bins.is_empty() {
        overview.bins.iter().chain([].iter())
    } else {
        overview.left_bins.iter().chain(overview.right_bins.iter())
    };
    for bin in bins_iter {
        if bin.max.is_finite() {
            max_abs = max_abs.max(bin.max.abs());
        }
        if bin.min.is_finite() {
            max_abs = max_abs.max(bin.min.abs());
        }
    }
    max_abs
}

fn compute_display_peak_ceil(
    raw: &WaveformOverview,
    processed: Option<&WaveformOverview>,
    bypassed: bool,
    show_raw_outline: bool,
) -> f32 {
    let peak = if bypassed {
        overview_max_abs(raw)
    } else if show_raw_outline {
        let proc_peak = processed.map_or(0.0, overview_max_abs);
        overview_max_abs(raw).max(proc_peak)
    } else {
        processed.map_or_else(|| overview_max_abs(raw), overview_max_abs)
    };
    peak.max(1.0).clamp(1.0, 6.0)
}

fn draw_stereo_scope_grid(
    painter: &egui::Painter,
    plot_rect: egui::Rect,
    axis_rect: egui::Rect,
    peak_ceil: f32,
) {
    let mid_y = plot_rect.center().y;
    let l_rect = egui::Rect::from_min_max(plot_rect.min, egui::pos2(plot_rect.right(), mid_y));
    let r_rect = egui::Rect::from_min_max(egui::pos2(plot_rect.left(), mid_y), plot_rect.max);
    let frac_0db = (1.0 / peak_ceil.max(1.0)).clamp(0.16, 1.0);

    // Vertical time division lines.
    let cols = 10usize;
    for c in 1..cols {
        let x = plot_rect.left() + plot_rect.width() * (c as f32 / cols as f32);
        let is_center = c == cols / 2;
        painter.line_segment(
            [
                egui::pos2(x, plot_rect.top()),
                egui::pos2(x, plot_rect.bottom()),
            ],
            egui::Stroke::new(
                if is_center { 0.9_f32 } else { 0.6_f32 },
                with_alpha(BORDER_SUBTLE, if is_center { 95 } else { 58 }),
            ),
        );
    }

    // Horizontal division lines per stereo lane (0 dB ceiling guides + center 0-axis).
    for lane_rect in [l_rect, r_rect] {
        let cy = lane_rect.center().y;
        let half_h = (lane_rect.height() * 0.42).max(1.0);
        for sign in [-1.0_f32, 1.0_f32] {
            let y_0db = cy + sign * frac_0db * half_h;
            painter.line_segment(
                [
                    egui::pos2(plot_rect.left(), y_0db),
                    egui::pos2(plot_rect.right(), y_0db),
                ],
                egui::Stroke::new(0.6_f32, with_alpha(BORDER_SUBTLE, 85)),
            );
        }
        for frac in [-0.5_f32, 0.5_f32] {
            let y = cy - frac * frac_0db * half_h;
            painter.line_segment(
                [
                    egui::pos2(plot_rect.left(), y),
                    egui::pos2(plot_rect.right(), y),
                ],
                egui::Stroke::new(0.5_f32, with_alpha(BORDER_SUBTLE, 52)),
            );
        }
        painter.line_segment(
            [
                egui::pos2(plot_rect.left(), cy),
                egui::pos2(plot_rect.right(), cy),
            ],
            egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 125)),
        );
    }

    // Darker center divider between L and R lanes.
    painter.line_segment(
        [
            egui::pos2(plot_rect.left(), mid_y),
            egui::pos2(axis_rect.right(), mid_y),
        ],
        egui::Stroke::new(2.0_f32, BORDER_DARK),
    );
    painter.line_segment(
        [
            egui::pos2(plot_rect.left(), mid_y + 1.0),
            egui::pos2(axis_rect.right(), mid_y + 1.0),
        ],
        egui::Stroke::new(0.6_f32, with_alpha(BORDER_SUBTLE, 85)),
    );

    // Muted right-edge dB axis labels (`0`, `-12`, `-24`, `dB`) aligned to `frac_0db`.
    let l_cy = l_rect.center().y;
    let l_half = (l_rect.height() * 0.42).max(1.0);
    let r_cy = r_rect.center().y;
    let r_half = (r_rect.height() * 0.42).max(1.0);
    let axis_font = egui::FontId::new(8.5, egui::FontFamily::Monospace);
    let axis_col = with_alpha(TEXT_MUTED, 170);
    let x_lbl = axis_rect.right() - 3.0;

    let ticks: &[(f32, &str)] = &[
        (l_cy - l_half * frac_0db, "0"),
        (l_cy, "-12"),
        (l_cy + l_half * frac_0db * 0.80, "-24"),
        (r_cy - r_half * frac_0db * 0.80, "0"),
        (r_cy, "-12"),
        (r_cy + r_half * frac_0db, "dB"),
    ];
    for &(y, lbl) in ticks {
        painter.line_segment(
            [
                egui::pos2(plot_rect.right() - 2.0, y),
                egui::pos2(plot_rect.right() + 2.0, y),
            ],
            egui::Stroke::new(0.7_f32, with_alpha(BORDER_SUBTLE, 145)),
        );
        painter.text(
            egui::pos2(x_lbl, y),
            egui::Align2::RIGHT_CENTER,
            lbl,
            axis_font.clone(),
            axis_col,
        );
    }
}

fn waveform_gradient_colors(
    accent: egui::Color32,
    bypassed: bool,
    norm_mag: f32,
) -> (egui::Color32, egui::Color32, egui::Color32) {
    let mag = norm_mag.clamp(0.0, 1.0);
    if bypassed {
        let center_col = with_alpha(egui::Color32::from_rgb(0x1B, 0x1F, 0x25), 225);
        let mid_col = with_alpha(egui::Color32::from_rgb(0x3B, 0x40, 0x49), 225);
        let tip_col = with_alpha(
            blend_color(
                egui::Color32::from_rgb(0x4E, 0x54, 0x5E),
                egui::Color32::from_rgb(0x74, 0x7B, 0x86),
                mag,
            ),
            240,
        );
        (center_col, mid_col, tip_col)
    } else {
        // Option 1: dark smoked-charcoal unified center across all flavors,
        // blooming strongly outward into vivid Flavor color toward the crests.
        let center_base = egui::Color32::from_rgb(0x1D, 0x21, 0x28);
        let center_col = with_alpha(center_base, 230);
        let t = mag.powf(0.58);
        let mid_col = with_alpha(blend_color(center_base, accent, 0.45 + 0.30 * t), 242);
        let tip_col = with_alpha(blend_color(center_base, accent, 0.78 + 0.22 * t), 255);
        (center_col, mid_col, tip_col)
    }
}

fn draw_split_stereo_gradient(
    painter: &egui::Painter,
    plot_rect: egui::Rect,
    overview: &WaveformOverview,
    peak_ceil: f32,
    accent: egui::Color32,
    bypassed: bool,
) {
    let mid_y = plot_rect.center().y;
    let l_rect = egui::Rect::from_min_max(
        plot_rect.min,
        egui::pos2(plot_rect.right(), (mid_y - 2.0).max(plot_rect.top() + 2.0)),
    );
    let r_rect = egui::Rect::from_min_max(
        egui::pos2(plot_rect.left(), (mid_y + 2.0).min(plot_rect.bottom() - 2.0)),
        plot_rect.max,
    );

    let left_bins = if overview.left_bins.is_empty() {
        &overview.bins
    } else {
        &overview.left_bins
    };
    let right_bins = if overview.right_bins.is_empty() {
        &overview.bins
    } else {
        &overview.right_bins
    };

    draw_lane_gradient_mesh(painter, l_rect, left_bins, peak_ceil, accent, bypassed);
    draw_lane_gradient_mesh(painter, r_rect, right_bins, peak_ceil, accent, bypassed);
}

fn push_vertical_gradient_quad(
    mesh: &mut egui::Mesh,
    x0: f32,
    x1: f32,
    y_a: f32,
    y_b: f32,
    col_a: egui::Color32,
    col_b: egui::Color32,
) {
    let base = mesh.vertices.len() as u32;
    mesh.vertices.push(egui::epaint::Vertex {
        pos: egui::pos2(x0, y_a),
        uv: egui::epaint::WHITE_UV,
        color: col_a,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: egui::pos2(x1, y_a),
        uv: egui::epaint::WHITE_UV,
        color: col_a,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: egui::pos2(x0, y_b),
        uv: egui::epaint::WHITE_UV,
        color: col_b,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: egui::pos2(x1, y_b),
        uv: egui::epaint::WHITE_UV,
        color: col_b,
    });
    mesh.add_triangle(base, base + 1, base + 2);
    mesh.add_triangle(base + 1, base + 3, base + 2);
}

fn draw_lane_gradient_mesh(
    painter: &egui::Painter,
    lane_rect: egui::Rect,
    bins: &[WaveformBin],
    peak_ceil: f32,
    accent: egui::Color32,
    bypassed: bool,
) {
    let n = bins.len();
    if n == 0 || lane_rect.width() < 2.0 || lane_rect.height() < 4.0 {
        return;
    }

    let clip = painter.clip_rect().intersect(lane_rect);
    if !clip.is_positive() {
        return;
    }

    let center_y = lane_rect.center().y;
    let half_h = (lane_rect.height() * 0.42).max(1.0);
    let inv_ceil = 1.0 / peak_ceil.max(1.0);
    let step_x = lane_rect.width() / n as f32;
    let spike_w = (step_x * 0.92).clamp(1.0, 2.4);

    let mut mesh = egui::Mesh::default();
    for (i, bin) in bins.iter().enumerate() {
        let cx = lane_rect.left() + (i as f32 + 0.5) * step_x;
        let x0 = cx - spike_w * 0.5;
        let x1 = x0 + spike_w;

        let pos_norm = if bin.max.is_finite() {
            (bin.max.max(0.0) * inv_ceil).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let neg_norm = if bin.min.is_finite() {
            ((-bin.min).max(0.0) * inv_ceil).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let pos_h = (pos_norm * half_h).max(0.6);
        let neg_h = (neg_norm * half_h).max(0.6);

        let (c_center_top, c_mid_top, c_tip_top) =
            waveform_gradient_colors(accent, bypassed, pos_norm);
        let y_mid_top = center_y - pos_h * 0.36;
        let y_top = center_y - pos_h;
        push_vertical_gradient_quad(
            &mut mesh,
            x0,
            x1,
            center_y,
            y_mid_top,
            c_center_top,
            c_mid_top,
        );
        push_vertical_gradient_quad(&mut mesh, x0, x1, y_mid_top, y_top, c_mid_top, c_tip_top);

        let (c_center_bot, c_mid_bot, c_tip_bot) =
            waveform_gradient_colors(accent, bypassed, neg_norm);
        let y_mid_bot = center_y + neg_h * 0.36;
        let y_bot = center_y + neg_h;
        push_vertical_gradient_quad(
            &mut mesh,
            x0,
            x1,
            center_y,
            y_mid_bot,
            c_center_bot,
            c_mid_bot,
        );
        push_vertical_gradient_quad(&mut mesh, x0, x1, y_mid_bot, y_bot, c_mid_bot, c_tip_bot);
    }

    let clipped = painter.with_clip_rect(clip);
    clipped.add(egui::Shape::mesh(mesh));
    clipped.line_segment(
        [
            egui::pos2(lane_rect.left(), center_y),
            egui::pos2(lane_rect.right(), center_y),
        ],
        egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 75)),
    );
}

fn draw_split_stereo_outline(
    painter: &egui::Painter,
    plot_rect: egui::Rect,
    overview: &WaveformOverview,
    peak_ceil: f32,
    stroke_color: egui::Color32,
) {
    let mid_y = plot_rect.center().y;
    let l_rect = egui::Rect::from_min_max(
        plot_rect.min,
        egui::pos2(plot_rect.right(), (mid_y - 2.0).max(plot_rect.top() + 2.0)),
    );
    let r_rect = egui::Rect::from_min_max(
        egui::pos2(plot_rect.left(), (mid_y + 2.0).min(plot_rect.bottom() - 2.0)),
        plot_rect.max,
    );

    let left_bins = if overview.left_bins.is_empty() {
        &overview.bins
    } else {
        &overview.left_bins
    };
    let right_bins = if overview.right_bins.is_empty() {
        &overview.bins
    } else {
        &overview.right_bins
    };

    draw_lane_outline(painter, l_rect, left_bins, peak_ceil, stroke_color);
    draw_lane_outline(painter, r_rect, right_bins, peak_ceil, stroke_color);
}

fn draw_lane_outline(
    painter: &egui::Painter,
    lane_rect: egui::Rect,
    bins: &[WaveformBin],
    peak_ceil: f32,
    stroke_color: egui::Color32,
) {
    let n = bins.len();
    if n < 2 || lane_rect.width() < 4.0 || lane_rect.height() < 4.0 {
        return;
    }

    let clip = painter.clip_rect().intersect(lane_rect);
    if !clip.is_positive() {
        return;
    }

    let center_y = lane_rect.center().y;
    let half_h = (lane_rect.height() * 0.42).max(1.0);
    let inv_ceil = 1.0 / peak_ceil.max(1.0);

    let target_pts = (lane_rect.width() / 2.0)
        .round()
        .clamp(16.0, n as f32) as usize;
    let mut upper = Vec::with_capacity(target_pts);
    let mut lower = Vec::with_capacity(target_pts);

    for pt in 0..target_pts {
        let start_idx = (pt * n) / target_pts;
        let end_idx = (((pt + 1) * n) / target_pts).max(start_idx + 1).min(n);
        let mut bucket_max = 0.0_f32;
        let mut bucket_min = 0.0_f32;
        for bin in &bins[start_idx..end_idx] {
            if bin.max.is_finite() {
                bucket_max = bucket_max.max(bin.max.max(0.0));
            }
            if bin.min.is_finite() {
                bucket_min = bucket_min.max((-bin.min).max(0.0));
            }
        }
        let x = lane_rect.left() + ((pt as f32 + 0.5) / target_pts as f32) * lane_rect.width();
        let pos_norm = (bucket_max * inv_ceil).clamp(0.0, 1.0);
        let neg_norm = (bucket_min * inv_ceil).clamp(0.0, 1.0);
        upper.push(egui::pos2(x, center_y - pos_norm * half_h));
        lower.push(egui::pos2(x, center_y + neg_norm * half_h));
    }

    let clipped = painter.with_clip_rect(clip);
    let stroke = egui::Stroke::new(1.0_f32, stroke_color);
    clipped.add(egui::Shape::line(upper, stroke));
    clipped.add(egui::Shape::line(lower, stroke));
}

fn draw_handle_badge(painter: &egui::Painter, pos: egui::Pos2, text: &str, accent: egui::Color32) {
    let badge = egui::Rect::from_center_size(pos, egui::vec2(14.0, 14.0));
    painter.rect_filled(badge, egui::Rounding::same(2.0), accent);
    painter.text(
        badge.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::new(9.0, egui::FontFamily::Monospace),
        BG_RECESS,
    );
}

fn draw_cue_markers(
    painter: &egui::Painter,
    plot_rect: egui::Rect,
    total_frames: usize,
    cues: &[CueMarker],
) {
    if total_frames == 0 {
        return;
    }
    for cue in cues {
        let frame = (cue.sample_offset as usize).min(total_frames);
        let x = frame_to_x(frame, total_frames, plot_rect);
        painter.line_segment(
            [
                egui::pos2(x, plot_rect.top()),
                egui::pos2(x, plot_rect.bottom()),
            ],
            egui::Stroke::new(0.7_f32, with_alpha(TEXT_MUTED, 75)),
        );
        draw_down_triangle(
            painter,
            egui::pos2(x, plot_rect.top() + 1.0),
            3.2,
            4.5,
            with_alpha(TEXT_MUTED, 190),
        );
    }
}

fn draw_peak_markers(
    painter: &egui::Painter,
    plot_rect: egui::Rect,
    total_frames: usize,
    sample_rate: u32,
    peak_secs: &[f64],
) {
    if total_frames == 0 {
        return;
    }
    for &sec in peak_secs.iter().take(3) {
        let frame = ((sec * f64::from(sample_rate)).round().max(0.0) as usize)
            .min(total_frames.saturating_sub(1));
        let x = frame_to_x(frame, total_frames, plot_rect);
        painter.line_segment(
            [
                egui::pos2(x, plot_rect.top() + 6.0),
                egui::pos2(x, plot_rect.bottom()),
            ],
            egui::Stroke::new(0.8_f32, with_alpha(AMBER_LED, 70)),
        );
        draw_down_triangle(
            painter,
            egui::pos2(x, plot_rect.top() + 1.0),
            4.2,
            5.8,
            AMBER_LED,
        );
    }
}

fn draw_down_triangle(
    painter: &egui::Painter,
    top_center: egui::Pos2,
    half_w: f32,
    h: f32,
    color: egui::Color32,
) {
    let pts = vec![
        egui::pos2(top_center.x - half_w, top_center.y),
        egui::pos2(top_center.x + half_w, top_center.y),
        egui::pos2(top_center.x, top_center.y + h),
    ];
    painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
}

fn draw_up_triangle(
    painter: &egui::Painter,
    bot_center: egui::Pos2,
    half_w: f32,
    h: f32,
    color: egui::Color32,
) {
    let pts = vec![
        egui::pos2(bot_center.x, bot_center.y - h),
        egui::pos2(bot_center.x + half_w, bot_center.y),
        egui::pos2(bot_center.x - half_w, bot_center.y),
    ];
    painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
}

fn hover_marker_tooltip(
    pos: egui::Pos2,
    marker_hit_rect: egui::Rect,
    plot_rect: egui::Rect,
    total_frames: usize,
    sample_rate: u32,
    peak_secs: &[f64],
    cues: &[CueMarker],
) -> Option<String> {
    if !marker_hit_rect.expand(4.0).contains(pos) {
        return None;
    }
    for (idx, &sec) in peak_secs.iter().take(3).enumerate() {
        let frame = ((sec * f64::from(sample_rate)).round().max(0.0) as usize)
            .min(total_frames.saturating_sub(1));
        let x = frame_to_x(frame, total_frames, plot_rect);
        if (pos.x - x).abs() <= 7.0 {
            return Some(format!("PK {} ({})", idx + 1, format_timecode(sec)));
        }
    }
    for cue in cues {
        let frame = (cue.sample_offset as usize).min(total_frames.saturating_sub(1));
        let x = frame_to_x(frame, total_frames, plot_rect);
        if (pos.x - x).abs() <= 7.0 {
            let tip = if cue.label.trim().is_empty() {
                format!("CUE #{} ({})", cue.cue_id, format_timecode(cue.time_seconds))
            } else {
                format!("{} ({})", cue.label.trim(), format_timecode(cue.time_seconds))
            };
            return Some(tip);
        }
    }
    None
}

fn hit_test_markers(
    pos: egui::Pos2,
    marker_hit_rect: egui::Rect,
    plot_rect: egui::Rect,
    total_frames: usize,
    sample_rate: u32,
    peak_secs: &[f64],
    cues: &[CueMarker],
) -> Option<usize> {
    if !marker_hit_rect.expand(4.0).contains(pos) {
        return None;
    }
    for &sec in peak_secs.iter().take(3) {
        let frame = ((sec * f64::from(sample_rate)).round().max(0.0) as usize)
            .min(total_frames.saturating_sub(1));
        let x = frame_to_x(frame, total_frames, plot_rect);
        if (pos.x - x).abs() <= 7.0 {
            return Some(frame);
        }
    }
    for cue in cues {
        let frame = (cue.sample_offset as usize).min(total_frames.saturating_sub(1));
        let x = frame_to_x(frame, total_frames, plot_rect);
        if (pos.x - x).abs() <= 7.0 {
            return Some(frame);
        }
    }
    None
}

#[inline]
fn frame_to_x(frame: usize, total_frames: usize, rect: egui::Rect) -> f32 {
    if total_frames == 0 {
        return rect.left();
    }
    let t = (frame as f64 / total_frames as f64).clamp(0.0, 1.0) as f32;
    rect.left() + t * rect.width()
}

#[inline]
fn x_to_frame(x: f32, total_frames: usize, rect: egui::Rect) -> usize {
    if total_frames == 0 || rect.width() <= 0.0 {
        return 0;
    }
    let t = ((x - rect.left()) / rect.width()).clamp(0.0, 1.0);
    ((f64::from(t) * total_frames as f64).round() as usize).min(total_frames.saturating_sub(1))
}

fn format_timecode(seconds: f64) -> String {
    let clamped = if seconds.is_finite() {
        seconds.max(0.0)
    } else {
        0.0
    };
    let tenths = (clamped * 10.0).floor() as u64;
    let d = tenths % 10;
    let total_secs = tenths / 10;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}.{d}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::flavor_accent;
    use roughcut_core::config::FlavorEngine;

    #[test]
    fn display_peak_ceil_scales_unclipped_multitrack_overs() {
        let quiet = WaveformOverview {
            bins: vec![WaveformBin {
                min: -0.6,
                max: 0.55,
                rms: 0.25,
            }],
            left_bins: Vec::new(),
            right_bins: Vec::new(),
            total_frames: 1024,
            sample_rate: 48_000,
        };
        assert!((compute_display_peak_ceil(&quiet, None, false, true) - 1.0).abs() < 1e-6);

        let hot_raw = WaveformOverview {
            bins: Vec::new(),
            left_bins: vec![WaveformBin {
                min: -1.85,
                max: 1.40,
                rms: 0.65,
            }],
            right_bins: vec![WaveformBin {
                min: -0.9,
                max: 1.20,
                rms: 0.5,
            }],
            total_frames: 1024,
            sample_rate: 48_000,
        };
        assert!((compute_display_peak_ceil(&hot_raw, Some(&quiet), false, true) - 1.85).abs() < 1e-6);
        assert!(
            (compute_display_peak_ceil(&hot_raw, Some(&quiet), false, false) - 1.0).abs() < 1e-6
        );

        let extreme = WaveformOverview {
            bins: vec![WaveformBin {
                min: -20.0,
                max: 12.0,
                rms: 4.0,
            }],
            left_bins: Vec::new(),
            right_bins: Vec::new(),
            total_frames: 1024,
            sample_rate: 48_000,
        };
        assert!((compute_display_peak_ceil(&extreme, None, true, true) - 6.0).abs() < 1e-6);
    }

    #[test]
    fn option1_gradient_has_unified_neutral_center_and_flavor_extremes() {
        let swiss = flavor_accent(FlavorEngine::Swiss71);
        let tube = flavor_accent(FlavorEngine::Tube60);
        let brit = flavor_accent(FlavorEngine::Brit70);

        let (c_swiss, _, tip_swiss) = waveform_gradient_colors(swiss, false, 1.0);
        let (c_tube, _, tip_tube) = waveform_gradient_colors(tube, false, 1.0);
        let (c_brit, _, tip_brit) = waveform_gradient_colors(brit, false, 1.0);

        assert_eq!(
            c_swiss, c_brit,
            "Option 1 center color must be unified neutral across all flavors"
        );
        assert_eq!(c_swiss, c_tube);
        assert!(
            c_swiss.r() < 50 && c_swiss.g() < 50 && c_swiss.b() < 50,
            "center color should be dark smoked charcoal, got {c_swiss:?}"
        );
        assert_ne!(
            tip_swiss, tip_brit,
            "Option 1 crest extremes must reflect each flavor's accent"
        );
        assert!(tip_swiss.r() > 200 && tip_swiss.r() > tip_swiss.g());
        assert!(tip_tube.g() > 190 && tip_tube.g() > tip_tube.r() && tip_tube.g() > tip_tube.b());
        assert!(tip_brit.b() > 200 && tip_brit.b() > tip_brit.r());
    }
}
