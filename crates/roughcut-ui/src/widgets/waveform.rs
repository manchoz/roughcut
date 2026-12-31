//! Split-stereo (`L`/`R`) dual-lane oscilloscope with full-width raw/processed overlay and empty-state grid.

use crate::theme::{
    blend_color, paint_inset_glass_shadow, with_alpha, AMBER_LED, BG_PANEL, BG_RECESS, BG_SCOPE,
    BORDER_DARK, BORDER_SUBTLE, CLIP_RED, TEXT_MUTED, TEXT_PRIMARY,
};
use roughcut_core::config::CutDefinition;
use roughcut_core::dsp::{WaveformBin, WaveformOverview};
use roughcut_core::ingest::CueMarker;

pub(crate) const RIGHT_AXIS_W: f32 = 32.0;
pub(crate) const AXIS_LABEL_RIGHT_PAD: f32 = 3.0;
const TOP_MARKER_BAR_H: f32 = 14.0;
const CUT_BRACKET_HIT_H: f32 = 20.0;
const CUT_HANDLE_HIT_HALF_W: f32 = 7.0;
const CUT_OVERLAY_SLATE: egui::Color32 = egui::Color32::from_rgb(0x94, 0xA3, 0xB8);

/// Returns `(plot_left, plot_right, axis_right)` matching the oscilloscope bezel datum
/// so stacked meters (waveform + Master RTA) share identical horizontal edges and dB ticks.
pub(crate) fn scope_horizontal_bounds(outer_rect: egui::Rect) -> (f32, f32, f32) {
    let inner_rect = outer_rect.shrink(2.0);
    let plot_left = inner_rect.left() + 2.0;
    let plot_right = (inner_rect.right() - RIGHT_AXIS_W).max(inner_rect.left() + 40.0);
    let axis_right = inner_rect.right() - 2.0;
    (plot_left, plot_right, axis_right)
}

/// User interaction events emitted by [`draw_waveform_overview`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WaveformAction {
    Seek(usize),
    SetLoop(Option<(usize, usize)>),
    SelectCut(usize),
    UpdateCutBounds {
        index: usize,
        start_sec: f64,
        end_sec: f64,
    },
}

/// Read-only inputs required to render [`draw_waveform_overview`].
pub struct WaveformViewProps<'a> {
    pub raw: &'a WaveformOverview,
    pub processed: Option<&'a WaveformOverview>,
    pub processed_updating: bool,
    pub processed_calibrating: bool,
    pub processed_sweep_fraction: Option<f32>,
    /// Optional `0.0..=1.0` progress while the initial raw waveform is scanning from disk.
    pub loading_fraction: Option<f32>,
    pub playhead_frame: usize,
    pub loop_range: Option<(usize, usize)>,
    pub peak_timestamps_sec: &'a [f64],
    pub cue_markers: &'a [CueMarker],
    pub cuts: &'a [CutDefinition],
    pub selected_cut_index: Option<usize>,
    pub accent: egui::Color32,
    pub bypassed: bool,
    pub show_raw_outline: bool,
    /// Optional target loop duration (e.g. `90.0` s for MP4) providing a soft magnetic detent on resize.
    pub snap_loop_duration_sec: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CutEdge {
    Start,
    End,
}

struct CutOverlayCtx<'a> {
    plot_rect: egui::Rect,
    total_frames: usize,
    sample_rate: u32,
    cuts: &'a [CutDefinition],
    selected_cut_index: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default)]
enum DragInteraction {
    #[default]
    None,
    Scrub,
    LoopSelect { anchor_frame: usize },
    LoopMoveStart { fixed_end: usize },
    LoopMoveEnd { fixed_start: usize },
    LoopSlide {
        orig_start: usize,
        span: usize,
        anchor_frame: usize,
    },
    CutMoveStart { index: usize, fixed_end_sec: f64 },
    CutMoveEnd { index: usize, fixed_start_sec: f64 },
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

    let (marker_bar_rect, plot_rect, axis_rect) = compute_scope_rects(outer_rect);
    let marker_hit_rect = egui::Rect::from_min_max(
        egui::pos2(plot_rect.left(), marker_bar_rect.top()),
        egui::pos2(plot_rect.right(), marker_bar_rect.bottom()),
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
        paint_marker_bar(painter, marker_bar_rect);

        // Oscilloscope grid + L/R lane divider + right-edge dB axis labels aligned to fixed 0 dBFS scale.
        draw_stereo_scope_grid(painter, plot_rect, axis_rect);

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
                props.accent,
                true,
            );
        } else {
            let active_overview = props.processed.unwrap_or(props.raw);
            draw_split_stereo_gradient(
                painter,
                plot_rect,
                active_overview,
                props.accent,
                false,
            );
            if props.show_raw_outline {
                draw_split_stereo_outline(
                    painter,
                    plot_rect,
                    props.raw,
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

        // WAV cue ticks and clickable amber ▼ peak markers seated inside `marker_bar_rect`
        // (drawn before loop handles so [A]/[B] badges stay on top).
        draw_cue_markers(
            painter,
            marker_bar_rect,
            plot_rect,
            total_frames,
            props.cue_markers,
        );
        draw_peak_markers(
            painter,
            marker_bar_rect,
            plot_rect,
            total_frames,
            sample_rate,
            props.peak_timestamps_sec,
        );

        let cut_ctx = CutOverlayCtx {
            plot_rect,
            total_frames,
            sample_rate,
            cuts: props.cuts,
            selected_cut_index: props.selected_cut_index,
        };

        // Saved Cut bracket overlays (visually distinct from active [A]/[B] loop).
        if !props.cuts.is_empty() && total_frames > 0 {
            draw_cut_overlays(painter, &cut_ctx);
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

                let loop_bar_y = marker_bar_rect.center().y;
                if x1 - x0 > 18.0 {
                    let bar_rect = egui::Rect::from_min_max(
                        egui::pos2(x0 + 8.0, loop_bar_y - 3.5),
                        egui::pos2(x1 - 8.0, loop_bar_y + 3.5),
                    );
                    painter.rect_filled(
                        bar_rect,
                        egui::Rounding::same(2.0),
                        with_alpha(props.accent, 68),
                    );
                    painter.line_segment(
                        [
                            egui::pos2(bar_rect.left(), bar_rect.center().y),
                            egui::pos2(bar_rect.right(), bar_rect.center().y),
                        ],
                        egui::Stroke::new(1.0_f32, with_alpha(props.accent, 180)),
                    );
                }

                draw_handle_badge(
                    painter,
                    egui::pos2(x0, loop_bar_y),
                    "A",
                    props.accent,
                );
                draw_handle_badge(
                    painter,
                    egui::pos2(x1, loop_bar_y),
                    "B",
                    props.accent,
                );
            }
        }

        // Quiet bottom time ruler (auto-spaced major ticks, stays clear of top marker lane).
        if total_frames > 0 && sample_rate > 0 {
            draw_time_ruler(painter, plot_rect, total_frames, sample_rate);
        }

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

        // Unified top-right lifecycle pill:
        // "LOADING  X%" -> "CALIBRATING..." (breathing LED) -> "UPDATING  X%" -> hidden.
        let status_pill: Option<(String, bool)> = if let Some(frac) = props.loading_fraction {
            let pct = (frac.clamp(0.0, 1.0) * 100.0).round() as u32;
            Some((format!("LOADING {pct:>2}%"), true))
        } else if props.processed_updating && props.processed_calibrating {
            Some(("CALIBRATING...".to_owned(), true))
        } else if props.processed_updating {
            let txt = if let Some(frac) = props.processed_sweep_fraction {
                format!("UPDATING {:>2}%", (frac.clamp(0.0, 1.0) * 100.0).round() as u32)
            } else {
                "UPDATING...".to_owned()
            };
            Some((txt, false))
        } else {
            None
        };
        if let Some((badge_txt, breathing)) = status_pill {
            let font = egui::FontId::new(9.0, egui::FontFamily::Monospace);
            let galley = painter.layout_no_wrap(badge_txt, font, AMBER_LED);
            let badge_w = (galley.size().x + 24.0).max(88.0);
            let badge_rect = egui::Rect::from_min_size(
                egui::pos2(plot_rect.right() - badge_w - 6.0, plot_rect.top() + 6.0),
                egui::vec2(badge_w, 18.0),
            );
            painter.rect(
                badge_rect,
                egui::Rounding::same(3.0),
                with_alpha(BG_PANEL, 225),
                egui::Stroke::new(1.0_f32, with_alpha(AMBER_LED, 165)),
            );
            let led_center = egui::pos2(badge_rect.left() + 9.0, badge_rect.center().y);
            if breathing {
                // Smooth ~1.2 s hardware LED breathing pulse so indeterminate states feel alive.
                let t = ui.input(|i| i.time);
                let pulse = (0.5 + 0.5 * (t * std::f64::consts::TAU / 1.2).sin()) as f32;
                let halo_alpha = (28.0 + pulse * 62.0) as u8;
                let core_alpha = (140.0 + pulse * 115.0) as u8;
                painter.circle_filled(led_center, 4.6, with_alpha(AMBER_LED, halo_alpha));
                painter.circle_filled(led_center, 2.4, with_alpha(AMBER_LED, core_alpha));
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(50));
            } else {
                painter.circle_filled(led_center, 2.4, AMBER_LED);
            }
            painter.galley(
                egui::pos2(
                    badge_rect.left() + 16.0,
                    badge_rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                AMBER_LED,
            );
        }
    }

    let cut_ctx = CutOverlayCtx {
        plot_rect,
        total_frames,
        sample_rate,
        cuts: props.cuts,
        selected_cut_index: props.selected_cut_index,
    };

    // Hover tooltips for PK 1..3 and WAV cue markers, plus resize cursor on Cut handles.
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
            } else {
                if let Some((ls, le)) = props.loop_range.filter(|(ls, le)| total_frames > 0 && ls < le) {
                    let x0 = frame_to_x(ls, total_frames, plot_rect);
                    let x1 = frame_to_x(le, total_frames, plot_rect);
                    if marker_bar_rect.contains(hover_pos)
                        && hover_pos.x > x0 + 9.0
                        && hover_pos.x < x1 - 9.0
                    {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                    } else if (marker_bar_rect.contains(hover_pos)
                        && ((hover_pos.x - x0).abs() <= 9.0 || (hover_pos.x - x1).abs() <= 9.0))
                        || (plot_rect.contains(hover_pos)
                            && hit_test_cut_handle(hover_pos, &cut_ctx).is_some())
                    {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }
                } else if plot_rect.contains(hover_pos)
                    && hit_test_cut_handle(hover_pos, &cut_ctx).is_some()
                {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }

                if total_frames > 0 && sample_rate > 0 && plot_rect.contains(hover_pos) && !response.dragged() {
                    let hover_frame = x_to_frame(hover_pos.x, total_frames, plot_rect);
                    let hover_sec = hover_frame as f64 / f64::from(sample_rate);
                    let x = hover_pos.x.clamp(plot_rect.left(), plot_rect.right());
                    let painter = ui.painter().with_clip_rect(plot_rect.intersect(ui.painter().clip_rect()));
                    painter.line_segment(
                        [
                            egui::pos2(x, plot_rect.top()),
                            egui::pos2(x, plot_rect.bottom()),
                        ],
                        egui::Stroke::new(1.0_f32, with_alpha(TEXT_PRIMARY, 72)),
                    );
                    paint_time_pill_at_x(&painter, plot_rect, x, &format_ruler_time(hover_sec));
                }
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
                if let Some(cut_idx) = hit_test_cut_bracket(pos, &cut_ctx) {
                    actions.push(WaveformAction::SelectCut(cut_idx));
                    return actions;
                }
            }
        }

        if response.drag_started() {
            if let Some(pos) = ui
                .input(|i| i.pointer.press_origin())
                .or_else(|| response.interact_pointer_pos())
            {
                let mut next_mode = DragInteraction::Scrub;
                if let Some((ls, le)) = props.loop_range {
                    if ls < le {
                        let x0 = frame_to_x(ls, total_frames, plot_rect);
                        let x1 = frame_to_x(le, total_frames, plot_rect);
                        if (pos.x - x0).abs() <= 9.0 {
                            next_mode = DragInteraction::LoopMoveStart { fixed_end: le };
                        } else if (pos.x - x1).abs() <= 9.0 {
                            next_mode = DragInteraction::LoopMoveEnd { fixed_start: ls };
                        } else if marker_bar_rect.contains(pos)
                            && pos.x > x0 + 9.0
                            && pos.x < x1 - 9.0
                        {
                            let anchor = x_to_frame(pos.x, total_frames, plot_rect);
                            next_mode = DragInteraction::LoopSlide {
                                orig_start: ls,
                                span: le - ls,
                                anchor_frame: anchor,
                            };
                        }
                    }
                }
                if matches!(next_mode, DragInteraction::Scrub) && plot_rect.contains(pos) {
                    if let Some((cut_idx, edge)) = hit_test_cut_handle(pos, &cut_ctx) {
                        let cut = &props.cuts[cut_idx];
                        next_mode = match edge {
                            CutEdge::Start => DragInteraction::CutMoveStart {
                                index: cut_idx,
                                fixed_end_sec: cut.end_sec,
                            },
                            CutEdge::End => DragInteraction::CutMoveEnd {
                                index: cut_idx,
                                fixed_start_sec: cut.start_sec,
                            },
                        };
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
                let duration_sec = total_frames as f64 / f64::from(sample_rate);
                let cur_sec = cur_frame as f64 / f64::from(sample_rate);
                let min_span_sec = (1.0 / f64::from(sample_rate)).min(duration_sec);
                let snap_tol_frames = if plot_rect.width() > 1.0 {
                    ((8.0 / plot_rect.width()) as f64 * total_frames as f64).round() as usize
                } else {
                    0
                };
                match mode {
                    DragInteraction::Scrub => {
                        show_drag_time_tip(ui, response.id, format_ruler_time(cur_sec));
                        actions.push(WaveformAction::Seek(cur_frame));
                    }
                    DragInteraction::LoopSelect { anchor_frame } => {
                        let moving_start = cur_frame < anchor_frame;
                        let (mut a, mut b, snapped) = if let Some(snap_sec) =
                            props.snap_loop_duration_sec
                        {
                            let (edge, snapped) = snap_loop_edge_to_duration(
                                cur_frame,
                                anchor_frame,
                                moving_start,
                                total_frames,
                                sample_rate,
                                snap_sec,
                                snap_tol_frames,
                            );
                            if moving_start {
                                (edge, anchor_frame, snapped)
                            } else {
                                (anchor_frame, edge, snapped)
                            }
                        } else {
                            (anchor_frame.min(cur_frame), anchor_frame.max(cur_frame), false)
                        };
                        if a > b {
                            std::mem::swap(&mut a, &mut b);
                        }
                        if b > a {
                            let s_sec = a as f64 / f64::from(sample_rate);
                            let e_sec = b as f64 / f64::from(sample_rate);
                            let dur_sec = (e_sec - s_sec).max(0.0);
                            let suffix = if snapped { " •" } else { "" };
                            show_drag_time_tip(
                                ui,
                                response.id,
                                format!(
                                    "{}–{} ({}){suffix}",
                                    format_ruler_time(s_sec),
                                    format_ruler_time(e_sec),
                                    format_ruler_time(dur_sec)
                                ),
                            );
                            actions.push(WaveformAction::SetLoop(Some((a, b))));
                        }
                    }
                    DragInteraction::LoopMoveStart { fixed_end } => {
                        let (new_start, snapped) = if let Some(snap_sec) =
                            props.snap_loop_duration_sec
                        {
                            snap_loop_edge_to_duration(
                                cur_frame,
                                fixed_end,
                                true,
                                total_frames,
                                sample_rate,
                                snap_sec,
                                snap_tol_frames,
                            )
                        } else {
                            (cur_frame.min(fixed_end.saturating_sub(1)), false)
                        };
                        if new_start < fixed_end {
                            let dur_sec = (fixed_end - new_start) as f64 / f64::from(sample_rate);
                            let tip = if snapped {
                                format!(
                                    "{} ({}) •",
                                    format_ruler_time(new_start as f64 / f64::from(sample_rate)),
                                    format_ruler_time(dur_sec),
                                )
                            } else {
                                format!(
                                    "{} ({})",
                                    format_ruler_time(new_start as f64 / f64::from(sample_rate)),
                                    format_ruler_time(dur_sec),
                                )
                            };
                            show_drag_time_tip(ui, response.id, tip);
                            actions.push(WaveformAction::SetLoop(Some((new_start, fixed_end))));
                        }
                    }
                    DragInteraction::LoopMoveEnd { fixed_start } => {
                        let (new_end, snapped) = if let Some(snap_sec) =
                            props.snap_loop_duration_sec
                        {
                            snap_loop_edge_to_duration(
                                cur_frame,
                                fixed_start,
                                false,
                                total_frames,
                                sample_rate,
                                snap_sec,
                                snap_tol_frames,
                            )
                        } else {
                            (cur_frame.max((fixed_start + 1).min(total_frames)), false)
                        };
                        if fixed_start < new_end {
                            let dur_sec = (new_end - fixed_start) as f64 / f64::from(sample_rate);
                            let tip = if snapped {
                                format!(
                                    "{} ({}) •",
                                    format_ruler_time(new_end as f64 / f64::from(sample_rate)),
                                    format_ruler_time(dur_sec),
                                )
                            } else {
                                format!(
                                    "{} ({})",
                                    format_ruler_time(new_end as f64 / f64::from(sample_rate)),
                                    format_ruler_time(dur_sec),
                                )
                            };
                            show_drag_time_tip(ui, response.id, tip);
                            actions.push(WaveformAction::SetLoop(Some((fixed_start, new_end))));
                        }
                    }
                    DragInteraction::LoopSlide {
                        orig_start,
                        span,
                        anchor_frame,
                    } => {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        let (new_start, new_end) =
                            slide_loop_bounds(orig_start, span, anchor_frame, cur_frame, total_frames);
                        if new_start < new_end {
                            let s_sec = new_start as f64 / f64::from(sample_rate);
                            let e_sec = new_end as f64 / f64::from(sample_rate);
                            show_drag_time_tip(
                                ui,
                                response.id,
                                format!(
                                    "{}–{} ({})",
                                    format_ruler_time(s_sec),
                                    format_ruler_time(e_sec),
                                    format_ruler_time((e_sec - s_sec).max(0.0))
                                ),
                            );
                            actions.push(WaveformAction::SetLoop(Some((new_start, new_end))));
                        }
                    }
                    DragInteraction::CutMoveStart {
                        index,
                        fixed_end_sec,
                    } => {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                        let resolved_idx = resolve_cut_index_by_fixed_edge(
                            props.cuts,
                            index,
                            fixed_end_sec,
                            CutEdge::End,
                        );
                        if resolved_idx != index {
                            ui.ctx().data_mut(|d| {
                                d.insert_temp(
                                    drag_state_id,
                                    DragInteraction::CutMoveStart {
                                        index: resolved_idx,
                                        fixed_end_sec,
                                    },
                                );
                            });
                        }
                        let clamped_end = fixed_end_sec.clamp(min_span_sec, duration_sec);
                        let new_start = cur_sec.clamp(0.0, (clamped_end - min_span_sec).max(0.0));
                        actions.push(WaveformAction::UpdateCutBounds {
                            index: resolved_idx,
                            start_sec: new_start,
                            end_sec: clamped_end,
                        });
                    }
                    DragInteraction::CutMoveEnd {
                        index,
                        fixed_start_sec,
                    } => {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                        let resolved_idx = resolve_cut_index_by_fixed_edge(
                            props.cuts,
                            index,
                            fixed_start_sec,
                            CutEdge::Start,
                        );
                        if resolved_idx != index {
                            ui.ctx().data_mut(|d| {
                                d.insert_temp(
                                    drag_state_id,
                                    DragInteraction::CutMoveEnd {
                                        index: resolved_idx,
                                        fixed_start_sec,
                                    },
                                );
                            });
                        }
                        let clamped_start =
                            fixed_start_sec.clamp(0.0, (duration_sec - min_span_sec).max(0.0));
                        let new_end = cur_sec
                            .clamp((clamped_start + min_span_sec).min(duration_sec), duration_sec);
                        actions.push(WaveformAction::UpdateCutBounds {
                            index: resolved_idx,
                            start_sec: clamped_start,
                            end_sec: new_end,
                        });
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
    let (marker_bar_rect, plot_rect, axis_rect) = compute_scope_rects(rect);
    paint_marker_bar(painter, marker_bar_rect);

    if is_dragging_file {
        painter.rect_filled(
            rect.shrink(2.5),
            egui::Rounding::same(3.0),
            with_alpha(drop_glow, 22),
        );
    }

    draw_stereo_scope_grid(painter, plot_rect, axis_rect);
}

fn compute_scope_rects(outer_rect: egui::Rect) -> (egui::Rect, egui::Rect, egui::Rect) {
    let inner_rect = outer_rect.shrink(2.0);
    let marker_bar_rect = egui::Rect::from_min_max(
        egui::pos2(inner_rect.left() + 1.0, inner_rect.top() + 1.0),
        egui::pos2(
            inner_rect.right() - 1.0,
            (inner_rect.top() + 1.0 + TOP_MARKER_BAR_H).min(inner_rect.bottom() - 2.0),
        ),
    );
    let plot_top = (marker_bar_rect.bottom() + 1.0).min(inner_rect.bottom() - 2.0);
    let (plot_left, plot_right, axis_right) = scope_horizontal_bounds(outer_rect);
    let plot_rect = egui::Rect::from_min_max(
        egui::pos2(plot_left, plot_top),
        egui::pos2(plot_right, inner_rect.bottom() - 2.0),
    );
    let axis_rect = egui::Rect::from_min_max(
        egui::pos2(plot_rect.right(), plot_top),
        egui::pos2(axis_right, inner_rect.bottom() - 2.0),
    );
    (marker_bar_rect, plot_rect, axis_rect)
}

fn paint_marker_bar(painter: &egui::Painter, marker_bar_rect: egui::Rect) {
    painter.rect_filled(
        marker_bar_rect,
        egui::Rounding {
            nw: 2.0,
            ne: 2.0,
            sw: 0.0,
            se: 0.0,
        },
        egui::Color32::from_white_alpha(6),
    );
    painter.line_segment(
        [
            egui::pos2(marker_bar_rect.left(), marker_bar_rect.bottom() + 0.5),
            egui::pos2(marker_bar_rect.right(), marker_bar_rect.bottom() + 0.5),
        ],
        egui::Stroke::new(0.8_f32, with_alpha(BORDER_SUBTLE, 90)),
    );
}

fn stereo_lane_rects(plot_rect: egui::Rect) -> (egui::Rect, egui::Rect) {
    let mid_y = plot_rect.center().y;
    let l_rect = egui::Rect::from_min_max(plot_rect.min, egui::pos2(plot_rect.right(), mid_y));
    let r_rect = egui::Rect::from_min_max(egui::pos2(plot_rect.left(), mid_y), plot_rect.max);
    (l_rect, r_rect)
}

fn draw_stereo_scope_grid(painter: &egui::Painter, plot_rect: egui::Rect, axis_rect: egui::Rect) {
    let mid_y = plot_rect.center().y;
    let (l_rect, r_rect) = stereo_lane_rects(plot_rect);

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

    // Horizontal division lines per stereo lane (0 dBFS ceiling guides, -6 dBFS halves, 0-axis).
    for lane_rect in [l_rect, r_rect] {
        let cy = lane_rect.center().y;
        let half_h = (lane_rect.height() * 0.42).max(1.0);
        for sign in [-1.0_f32, 1.0_f32] {
            let y_0db = cy + sign * half_h;
            painter.line_segment(
                [
                    egui::pos2(plot_rect.left(), y_0db),
                    egui::pos2(plot_rect.right(), y_0db),
                ],
                egui::Stroke::new(0.6_f32, with_alpha(BORDER_SUBTLE, 85)),
            );
        }
        for frac in [-0.5_f32, 0.5_f32] {
            let y = cy - frac * half_h;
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

    // Subtle L / R lane tags at top-left of each lane inside `plot_rect`.
    let axis_font = egui::FontId::new(9.0, egui::FontFamily::Monospace);
    let lane_tag_col = with_alpha(TEXT_MUTED, 150);
    painter.text(
        egui::pos2(plot_rect.left() + 6.0, l_rect.top() + 8.0),
        egui::Align2::LEFT_CENTER,
        "L",
        axis_font.clone(),
        lane_tag_col,
    );
    painter.text(
        egui::pos2(plot_rect.left() + 6.0, r_rect.top() + 8.0),
        egui::Align2::LEFT_CENTER,
        "R",
        axis_font.clone(),
        lane_tag_col,
    );

    // Symmetric right-edge dB axis labels aligned directly to the linear grid lines:
    // ±1.0 = 0 dBFS, ±0.5 = -6 dBFS, 0.0 = -inf.
    let l_cy = l_rect.center().y;
    let l_half = (l_rect.height() * 0.42).max(1.0);
    let r_cy = r_rect.center().y;
    let r_half = (r_rect.height() * 0.42).max(1.0);
    let axis_col = with_alpha(TEXT_MUTED, 170);
    let x_lbl = axis_rect.right() - AXIS_LABEL_RIGHT_PAD;

    let mut ticks: Vec<(f32, &str)> = Vec::with_capacity(10);
    ticks.push((l_cy - l_half, "0 dB"));
    if l_half >= 26.0 {
        ticks.push((l_cy - l_half * 0.5, "-6"));
    }
    ticks.push((l_cy, "-inf"));
    if l_half >= 26.0 {
        ticks.push((l_cy + l_half * 0.5, "-6"));
    }
    ticks.push((l_cy + l_half, "0"));

    ticks.push((r_cy - r_half, "0"));
    if r_half >= 26.0 {
        ticks.push((r_cy - r_half * 0.5, "-6"));
    }
    ticks.push((r_cy, "-inf"));
    if r_half >= 26.0 {
        ticks.push((r_cy + r_half * 0.5, "-6"));
    }
    ticks.push((r_cy + r_half, "0 dB"));

    for (y, lbl) in ticks {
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
    accent: egui::Color32,
    bypassed: bool,
) {
    let (l_rect, r_rect) = stereo_lane_rects(plot_rect);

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

    draw_lane_gradient_mesh(painter, l_rect, left_bins, accent, bypassed);
    draw_lane_gradient_mesh(painter, r_rect, right_bins, accent, bypassed);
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
    let step_x = lane_rect.width() / n as f32;
    let spike_w = (step_x * 0.92).clamp(1.0, 2.4);

    let mut mesh = egui::Mesh::default();
    for (i, bin) in bins.iter().enumerate() {
        let cx = lane_rect.left() + (i as f32 + 0.5) * step_x;
        let x0 = cx - spike_w * 0.5;
        let x1 = x0 + spike_w;

        let pos_raw = if bin.max.is_finite() {
            bin.max.max(0.0)
        } else {
            0.0
        };
        let neg_raw = if bin.min.is_finite() {
            (-bin.min).max(0.0)
        } else {
            0.0
        };
        let pos_norm = pos_raw.clamp(0.0, 1.0);
        let neg_norm = neg_raw.clamp(0.0, 1.0);

        let pos_h = (pos_norm * half_h).max(0.6);
        let neg_h = (neg_norm * half_h).max(0.6);

        let (c_center_top, c_mid_top, mut c_tip_top) =
            waveform_gradient_colors(accent, bypassed, pos_norm);
        if bypassed && pos_raw > 1.0 {
            c_tip_top = with_alpha(CLIP_RED, 225);
        }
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

        let (c_center_bot, c_mid_bot, mut c_tip_bot) =
            waveform_gradient_colors(accent, bypassed, neg_norm);
        if bypassed && neg_raw > 1.0 {
            c_tip_bot = with_alpha(CLIP_RED, 225);
        }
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
}

fn draw_split_stereo_outline(
    painter: &egui::Painter,
    plot_rect: egui::Rect,
    overview: &WaveformOverview,
    stroke_color: egui::Color32,
) {
    let (l_rect, r_rect) = stereo_lane_rects(plot_rect);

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

    draw_lane_outline(painter, l_rect, left_bins, stroke_color);
    draw_lane_outline(painter, r_rect, right_bins, stroke_color);
}

fn draw_lane_outline(
    painter: &egui::Painter,
    lane_rect: egui::Rect,
    bins: &[WaveformBin],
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

    let target_pts = (lane_rect.width() / 2.0)
        .round()
        .clamp(16.0, n as f32) as usize;
    let mut upper = Vec::with_capacity(target_pts);
    let mut lower = Vec::with_capacity(target_pts);
    let mut upper_clip_xs = Vec::new();
    let mut lower_clip_xs = Vec::new();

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
        let pos_norm = bucket_max.clamp(0.0, 1.0);
        let neg_norm = bucket_min.clamp(0.0, 1.0);
        upper.push(egui::pos2(x, center_y - pos_norm * half_h));
        lower.push(egui::pos2(x, center_y + neg_norm * half_h));
        if bucket_max > 1.0 {
            upper_clip_xs.push(x);
        }
        if bucket_min > 1.0 {
            lower_clip_xs.push(x);
        }
    }

    let clipped = painter.with_clip_rect(clip);
    let stroke = egui::Stroke::new(1.0_f32, stroke_color);
    clipped.add(egui::Shape::line(upper, stroke));
    clipped.add(egui::Shape::line(lower, stroke));

    if !upper_clip_xs.is_empty() || !lower_clip_xs.is_empty() {
        let cap_half_w = ((lane_rect.width() / target_pts as f32) * 0.55).max(1.2);
        let clip_stroke = egui::Stroke::new(1.4_f32, with_alpha(CLIP_RED, 195));
        for x in upper_clip_xs {
            clipped.line_segment(
                [
                    egui::pos2(x - cap_half_w, center_y - half_h),
                    egui::pos2(x + cap_half_w, center_y - half_h),
                ],
                clip_stroke,
            );
        }
        for x in lower_clip_xs {
            clipped.line_segment(
                [
                    egui::pos2(x - cap_half_w, center_y + half_h),
                    egui::pos2(x + cap_half_w, center_y + half_h),
                ],
                clip_stroke,
            );
        }
    }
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

fn is_cut_valid(cut: &CutDefinition) -> bool {
    cut.start_sec.is_finite() && cut.end_sec.is_finite() && cut.end_sec > cut.start_sec
}

fn sec_to_x(sec: f64, total_frames: usize, sample_rate: u32, plot_rect: egui::Rect) -> f32 {
    if total_frames == 0 || sample_rate == 0 {
        return plot_rect.left();
    }
    let duration_sec = total_frames as f64 / f64::from(sample_rate);
    if duration_sec <= 0.0 || !sec.is_finite() {
        return plot_rect.left();
    }
    let t = (sec / duration_sec).clamp(0.0, 1.0) as f32;
    plot_rect.left() + t * plot_rect.width()
}

fn cut_x_range(cut: &CutDefinition, ctx: &CutOverlayCtx<'_>) -> Option<(f32, f32)> {
    if !is_cut_valid(cut) {
        return None;
    }
    let x0 = sec_to_x(cut.start_sec, ctx.total_frames, ctx.sample_rate, ctx.plot_rect);
    let x1 = sec_to_x(cut.end_sec, ctx.total_frames, ctx.sample_rate, ctx.plot_rect);
    Some((x0, x1))
}

fn find_cut_selected_first<T>(
    ctx: &CutOverlayCtx<'_>,
    mut predicate: impl FnMut(usize, &CutDefinition, f32, f32) -> Option<T>,
) -> Option<T> {
    if ctx.cuts.is_empty() {
        return None;
    }
    if let Some(sel) = ctx.selected_cut_index {
        if let Some(cut) = ctx.cuts.get(sel) {
            if let Some((x0, x1)) = cut_x_range(cut, ctx) {
                if let Some(found) = predicate(sel, cut, x0, x1) {
                    return Some(found);
                }
            }
        }
    }
    for (idx, cut) in ctx.cuts.iter().enumerate() {
        if Some(idx) == ctx.selected_cut_index {
            continue;
        }
        if let Some((x0, x1)) = cut_x_range(cut, ctx) {
            if let Some(found) = predicate(idx, cut, x0, x1) {
                return Some(found);
            }
        }
    }
    None
}

fn resolve_cut_index_by_fixed_edge(
    cuts: &[CutDefinition],
    cached_index: usize,
    fixed_sec: f64,
    edge: CutEdge,
) -> usize {
    let matches = |c: &CutDefinition| match edge {
        CutEdge::Start => (c.start_sec - fixed_sec).abs() < 1e-9,
        CutEdge::End => (c.end_sec - fixed_sec).abs() < 1e-9,
    };
    if cuts.get(cached_index).is_some_and(matches) {
        return cached_index;
    }
    cuts.iter().position(matches).unwrap_or(cached_index)
}

fn draw_cut_overlays(painter: &egui::Painter, ctx: &CutOverlayCtx<'_>) {
    let plot_rect = ctx.plot_rect;
    let base_clip = painter.clip_rect().intersect(plot_rect);
    let label_font = egui::FontId::new(9.5, egui::FontFamily::Proportional);

    for (idx, cut) in ctx.cuts.iter().enumerate() {
        let Some((x0, x1)) = cut_x_range(cut, ctx) else {
            continue;
        };
        let width = x1 - x0;
        if width < 1.5 {
            continue;
        }

        let is_selected = ctx.selected_cut_index == Some(idx);
        let base_color = if is_selected {
            TEXT_PRIMARY
        } else {
            CUT_OVERLAY_SLATE
        };
        let fill_alpha = if !cut.enabled {
            6
        } else if is_selected {
            22
        } else {
            11
        };
        let rail_alpha = if !cut.enabled {
            70
        } else if is_selected {
            210
        } else {
            115
        };

        let box_rect = egui::Rect::from_min_max(
            egui::pos2(x0, plot_rect.top()),
            egui::pos2(x1, plot_rect.bottom()),
        );
        painter.rect_filled(
            box_rect,
            egui::Rounding::ZERO,
            with_alpha(base_color, fill_alpha),
        );

        let rail_stroke = egui::Stroke::new(
            if is_selected { 1.3_f32 } else { 1.0_f32 },
            with_alpha(base_color, rail_alpha),
        );
        painter.line_segment(
            [
                egui::pos2(x0, plot_rect.top() + 1.0),
                egui::pos2(x0, plot_rect.bottom() - 1.0),
            ],
            rail_stroke,
        );
        painter.line_segment(
            [
                egui::pos2(x1, plot_rect.top() + 1.0),
                egui::pos2(x1, plot_rect.bottom() - 1.0),
            ],
            rail_stroke,
        );

        // Top bracket bar linking start and end rails (visually distinct from [A]/[B] pills).
        painter.line_segment(
            [
                egui::pos2(x0, plot_rect.top() + 1.5),
                egui::pos2(x1, plot_rect.top() + 1.5),
            ],
            egui::Stroke::new(
                if is_selected { 2.0_f32 } else { 1.5_f32 },
                with_alpha(base_color, rail_alpha),
            ),
        );

        // Subtle draggable corner nubs on both rails.
        if width >= 18.0 || is_selected {
            let nub_h = 10.0_f32;
            let nub_w = 3.0_f32;
            let nub_color = with_alpha(base_color, if is_selected { 230 } else { 150 });
            painter.rect_filled(
                egui::Rect::from_min_size(egui::pos2(x0, plot_rect.top() + 1.5), egui::vec2(nub_w, nub_h)),
                egui::Rounding::same(1.0),
                nub_color,
            );
            painter.rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2((x1 - nub_w).max(x0), plot_rect.top() + 1.5),
                    egui::vec2(nub_w, nub_h),
                ),
                egui::Rounding::same(1.0),
                nub_color,
            );
        }

        // Compact title label pill clipped strictly inside the Cut span.
        if width >= 22.0 {
            let text_color = if !cut.enabled {
                TEXT_MUTED
            } else if is_selected {
                TEXT_PRIMARY
            } else {
                CUT_OVERLAY_SLATE
            };
            let title = cut.title.trim();
            let display_title = if title.is_empty() { "Cut" } else { title };
            let max_label_w = (width - 10.0).max(12.0);
            let mut job = egui::text::LayoutJob::single_section(
                display_title.to_owned(),
                egui::TextFormat::simple(label_font.clone(), text_color),
            );
            job.wrap = egui::text::TextWrapping {
                max_width: max_label_w,
                max_rows: 1,
                break_anywhere: true,
                overflow_character: Some('…'),
            };
            let galley = painter.layout_job(job);
            let pill_w = (galley.size().x + 8.0).min((width - 4.0).max(12.0));
            let pill_h = 15.0_f32;
            let pill_rect = egui::Rect::from_min_size(
                egui::pos2(x0 + 4.0, plot_rect.top() + 4.0),
                egui::vec2(pill_w, pill_h),
            );
            let cut_clip = base_clip.intersect(box_rect);
            let cp = painter.with_clip_rect(cut_clip);
            cp.rect(
                pill_rect,
                egui::Rounding::same(2.0),
                with_alpha(BG_RECESS, if is_selected { 235 } else { 195 }),
                egui::Stroke::new(
                    0.8_f32,
                    with_alpha(base_color, if is_selected { 190 } else { 100 }),
                ),
            );
            cp.galley(
                egui::pos2(
                    pill_rect.left() + 4.0,
                    pill_rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                text_color,
            );
        }
    }
}

fn hit_test_cut_handle(pos: egui::Pos2, ctx: &CutOverlayCtx<'_>) -> Option<(usize, CutEdge)> {
    if !ctx.plot_rect.contains(pos) {
        return None;
    }
    find_cut_selected_first(ctx, |idx, _cut, x0, x1| {
        let d0 = (pos.x - x0).abs();
        let d1 = (pos.x - x1).abs();
        if d0 <= CUT_HANDLE_HIT_HALF_W && d0 <= d1 {
            Some((idx, CutEdge::Start))
        } else if d1 <= CUT_HANDLE_HIT_HALF_W {
            Some((idx, CutEdge::End))
        } else {
            None
        }
    })
}

fn hit_test_cut_bracket(pos: egui::Pos2, ctx: &CutOverlayCtx<'_>) -> Option<usize> {
    if pos.y < ctx.plot_rect.top() || pos.y > ctx.plot_rect.top() + CUT_BRACKET_HIT_H {
        return None;
    }
    find_cut_selected_first(ctx, |idx, _cut, x0, x1| {
        (pos.x >= x0 && pos.x <= x1).then_some(idx)
    })
}

fn draw_cue_markers(
    painter: &egui::Painter,
    marker_bar_rect: egui::Rect,
    plot_rect: egui::Rect,
    total_frames: usize,
    cues: &[CueMarker],
) {
    if total_frames == 0 {
        return;
    }
    let tri_top_y = (marker_bar_rect.center().y - 2.25).max(marker_bar_rect.top() + 1.0);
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
            egui::pos2(x, tri_top_y),
            3.2,
            4.5,
            with_alpha(TEXT_MUTED, 190),
        );
    }
}

fn draw_peak_markers(
    painter: &egui::Painter,
    marker_bar_rect: egui::Rect,
    plot_rect: egui::Rect,
    total_frames: usize,
    sample_rate: u32,
    peak_secs: &[f64],
) {
    if total_frames == 0 {
        return;
    }
    let tri_top_y = (marker_bar_rect.center().y - 2.9).max(marker_bar_rect.top() + 1.0);
    for &sec in peak_secs.iter().take(3) {
        let frame = ((sec * f64::from(sample_rate)).round().max(0.0) as usize)
            .min(total_frames.saturating_sub(1));
        let x = frame_to_x(frame, total_frames, plot_rect);
        painter.line_segment(
            [
                egui::pos2(x, plot_rect.top()),
                egui::pos2(x, plot_rect.bottom()),
            ],
            egui::Stroke::new(0.8_f32, with_alpha(AMBER_LED, 70)),
        );
        draw_down_triangle(
            painter,
            egui::pos2(x, tri_top_y),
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

fn paint_time_pill_at_x(painter: &egui::Painter, plot_rect: egui::Rect, x: f32, label: &str) {
    let font = egui::FontId::new(9.5, egui::FontFamily::Monospace);
    let galley = painter.layout_no_wrap(label.to_owned(), font, TEXT_PRIMARY);
    let pad_x = 5.0_f32;
    let pad_y = 2.0_f32;
    let pill_w = galley.size().x + pad_x * 2.0;
    let pill_h = galley.size().y + pad_y * 2.0;
    let cx = x.clamp(
        plot_rect.left() + pill_w * 0.5 + 2.0,
        (plot_rect.right() - pill_w * 0.5 - 2.0).max(plot_rect.left() + pill_w * 0.5 + 2.0),
    );
    let bottom = (plot_rect.bottom() - 16.0).max(plot_rect.top() + pill_h + 2.0);
    let pill_rect = egui::Rect::from_min_max(
        egui::pos2(cx - pill_w * 0.5, bottom - pill_h),
        egui::pos2(cx + pill_w * 0.5, bottom),
    );
    painter.rect(
        pill_rect,
        egui::Rounding::same(3.0),
        with_alpha(BG_RECESS, 232),
        egui::Stroke::new(1.0_f32, with_alpha(BORDER_SUBTLE, 190)),
    );
    painter.galley(
        egui::pos2(pill_rect.left() + pad_x, pill_rect.top() + pad_y),
        galley,
        TEXT_PRIMARY,
    );
}

fn show_drag_time_tip(ui: &egui::Ui, id: egui::Id, label: String) {
    egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), id.with("drag_time_tip"), |ui| {
        ui.add(
            egui::Label::new(
                egui::RichText::new(label)
                    .size(9.5)
                    .monospace()
                    .color(TEXT_PRIMARY),
            )
            .wrap_mode(egui::TextWrapMode::Extend),
        );
    });
}

/// Formats a duration in seconds as compact `m:ss` (e.g. `1:30`, `15:30`).
#[must_use]
pub fn format_duration_mmss(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins}:{rem:02}")
}

fn format_ruler_time(secs: f64) -> String {
    format_duration_mmss(secs)
}

fn pick_time_ruler_step_sec(duration_sec: f64, width_px: f32) -> f64 {
    const STEPS: [f64; 10] = [5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0];
    let min_step = if width_px <= 1.0 {
        duration_sec
    } else {
        duration_sec * (78.0 / f64::from(width_px))
    };
    STEPS
        .into_iter()
        .find(|&s| s >= min_step)
        .unwrap_or(1800.0)
}

fn draw_time_ruler(
    painter: &egui::Painter,
    plot_rect: egui::Rect,
    total_frames: usize,
    sample_rate: u32,
) {
    let duration_sec = total_frames as f64 / f64::from(sample_rate.max(1));
    if duration_sec <= 0.0 || plot_rect.width() < 80.0 {
        return;
    }
    let step_sec = pick_time_ruler_step_sec(duration_sec, plot_rect.width());
    let tick_col = with_alpha(TEXT_MUTED, 95);
    let label_col = with_alpha(TEXT_MUTED, 145);
    let font = egui::FontId::new(8.5, egui::FontFamily::Monospace);

    let mut t = 0.0;
    let mut safety = 0usize;
    while t <= duration_sec && safety < 64 {
        let frac = (t / duration_sec).clamp(0.0, 1.0) as f32;
        let x = plot_rect.left() + frac * plot_rect.width();
        painter.line_segment(
            [
                egui::pos2(x, plot_rect.bottom() - 4.0),
                egui::pos2(x, plot_rect.bottom()),
            ],
            egui::Stroke::new(1.0_f32, tick_col),
        );
        if x < plot_rect.right() - 28.0 {
            let align = if safety == 0 {
                egui::Align2::LEFT_BOTTOM
            } else {
                egui::Align2::CENTER_BOTTOM
            };
            let label_x = if safety == 0 { x + 3.0 } else { x };
            painter.text(
                egui::pos2(label_x, plot_rect.bottom() - 4.5),
                align,
                format_ruler_time(t),
                font.clone(),
                label_col,
            );
        }
        t += step_sec;
        safety += 1;
    }
}

fn snap_loop_edge_to_duration(
    cur_frame: usize,
    fixed_frame: usize,
    moving_start: bool,
    total_frames: usize,
    sample_rate: u32,
    snap_sec: f64,
    snap_tol_frames: usize,
) -> (usize, bool) {
    let target_span = (snap_sec * f64::from(sample_rate.max(1))).round() as usize;
    if moving_start {
        let clamped = cur_frame.min(fixed_frame.saturating_sub(1));
        if target_span > 0 && fixed_frame >= target_span {
            let snap_start = fixed_frame - target_span;
            if clamped.abs_diff(snap_start) <= snap_tol_frames {
                return (snap_start, true);
            }
        }
        (clamped, false)
    } else {
        let clamped = cur_frame.max((fixed_frame + 1).min(total_frames));
        if target_span > 0 && fixed_frame + target_span <= total_frames {
            let snap_end = fixed_frame + target_span;
            if clamped.abs_diff(snap_end) <= snap_tol_frames {
                return (snap_end, true);
            }
        }
        (clamped, false)
    }
}

fn slide_loop_bounds(
    orig_start: usize,
    span: usize,
    anchor_frame: usize,
    cur_frame: usize,
    total_frames: usize,
) -> (usize, usize) {
    let clamped_span = span.min(total_frames);
    let max_start = total_frames.saturating_sub(clamped_span);
    let delta = cur_frame as i128 - anchor_frame as i128;
    let new_start = (orig_start as i128 + delta).clamp(0, max_start as i128) as usize;
    (new_start, new_start + clamped_span)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::flavor_accent;
    use roughcut_core::config::FlavorEngine;

    #[test]
    fn waveform_axis_labels_are_symmetric_and_raw_toggle_never_rescales() {
        let hot_raw = WaveformOverview {
            bins: vec![
                WaveformBin {
                    min: -1.85,
                    max: 1.40,
                    rms: 0.65,
                };
                16
            ],
            left_bins: vec![
                WaveformBin {
                    min: -1.85,
                    max: 1.40,
                    rms: 0.65,
                };
                16
            ],
            right_bins: vec![
                WaveformBin {
                    min: -0.90,
                    max: 1.20,
                    rms: 0.50,
                };
                16
            ],
            total_frames: 1024,
            sample_rate: 48_000,
        };
        let proc_wf = WaveformOverview {
            bins: vec![
                WaveformBin {
                    min: -0.80,
                    max: 0.85,
                    rms: 0.35,
                };
                16
            ],
            left_bins: vec![
                WaveformBin {
                    min: -0.80,
                    max: 0.85,
                    rms: 0.35,
                };
                16
            ],
            right_bins: vec![
                WaveformBin {
                    min: -0.75,
                    max: 0.80,
                    rms: 0.30,
                };
                16
            ],
            total_frames: 1024,
            sample_rate: 48_000,
        };

        let ctx = egui::Context::default();
        crate::theme::apply_industrial_theme(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 260.0),
            )),
            ..Default::default()
        };

        let render_and_collect = |show_raw_outline: bool, bypassed: bool| {
            let output = ctx.run(input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let _ = draw_waveform_overview(
                        ui,
                        WaveformViewProps {
                            raw: &hot_raw,
                            processed: Some(&proc_wf),
                            processed_updating: false,
                            processed_calibrating: false,
                            processed_sweep_fraction: None,
                            loading_fraction: None,
                            playhead_frame: 0,
                            loop_range: None,
                            peak_timestamps_sec: &[],
                            cue_markers: &[],
                            cuts: &[],
                            selected_cut_index: None,
                            accent: flavor_accent(FlavorEngine::Swiss71),
                            bypassed,
                            show_raw_outline,
                            snap_loop_duration_sec: None,
                        },
                    );
                });
            });

            let mut zero_db_ys = Vec::new();
            let mut zero_db_tops = Vec::new();
            let mut neg6_ys = Vec::new();
            let mut inf_ys = Vec::new();
            let mut zero_ys = Vec::new();
            let mut l_top: Option<f32> = None;
            let mut saw_r = false;
            let mut marker_bar_bottom: Option<f32> = None;
            for clipped in &output.shapes {
                match &clipped.shape {
                    egui::epaint::Shape::Rect(r)
                        if r.fill == egui::Color32::from_white_alpha(6)
                            && (r.rect.height() - TOP_MARKER_BAR_H).abs() < 0.5 =>
                    {
                        marker_bar_bottom = Some(r.rect.bottom());
                    }
                    egui::epaint::Shape::Text(t) => {
                        let txt = t.galley.text();
                        let bounds = t.galley.rect.translate(t.pos.to_vec2());
                        match txt {
                            "0 dB" => {
                                zero_db_ys.push(t.pos.y);
                                zero_db_tops.push(bounds.min.y);
                            }
                            "-6" => neg6_ys.push(t.pos.y),
                            "-inf" => inf_ys.push(t.pos.y),
                            "0" => zero_ys.push(t.pos.y),
                            "L" => l_top = Some(bounds.min.y),
                            "R" => saw_r = true,
                            "-12" | "-24" | "dB" => panic!("unexpected legacy axis label '{txt}'"),
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            assert_eq!(zero_db_ys.len(), 2, "expected 2 '0 dB' labels");
            assert_eq!(neg6_ys.len(), 4, "expected 4 '-6' labels");
            assert_eq!(inf_ys.len(), 2, "expected 2 '-inf' labels");
            assert_eq!(zero_ys.len(), 2, "expected 2 '0' labels");
            assert!(l_top.is_some() && saw_r, "expected L and R lane tags");
            let bar_bot = marker_bar_bottom.expect("dedicated top marker bar rect");
            let l_min_y = l_top.expect("L label bounds");
            zero_db_tops.sort_by(f32::total_cmp);
            assert!(
                l_min_y > bar_bot,
                "L label top ({l_min_y}) must sit strictly below marker bar bottom ({bar_bot})"
            );
            assert!(
                zero_db_tops[0] > bar_bot,
                "top 0 dB label ({}) must sit strictly below marker bar bottom ({bar_bot})",
                zero_db_tops[0]
            );
            zero_db_ys.sort_by(f32::total_cmp);
            inf_ys.sort_by(f32::total_cmp);
            (zero_db_ys, inf_ys)
        };

        let (z_no_raw, i_no_raw) = render_and_collect(false, false);
        let (z_with_raw, i_with_raw) = render_and_collect(true, false);
        let (z_bypass, i_bypass) = render_and_collect(true, true);

        for k in 0..2 {
            assert!(
                (z_no_raw[k] - z_with_raw[k]).abs() < 0.01
                    && (z_no_raw[k] - z_bypass[k]).abs() < 0.01,
                "0 dB tick shifted across RAW/bypass toggle"
            );
            assert!(
                (i_no_raw[k] - i_with_raw[k]).abs() < 0.01
                    && (i_no_raw[k] - i_bypass[k]).abs() < 0.01,
                "-inf tick shifted across RAW/bypass toggle"
            );
        }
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

    #[test]
    fn slide_loop_bounds_preserves_span_and_clamps_edges() {
        let total = 1000;
        // Slide forward within bounds.
        assert_eq!(slide_loop_bounds(200, 150, 250, 450, total), (400, 550));
        // Slide past end clamps cleanly without shrinking span.
        assert_eq!(slide_loop_bounds(200, 150, 250, 999, total), (850, 1000));
        // Slide before start clamps to 0 without shrinking span.
        assert_eq!(slide_loop_bounds(200, 150, 250, 0, total), (0, 150));
    }

    #[test]
    fn time_ruler_step_avoids_crowding_and_formats_mmss() {
        assert_eq!(format_ruler_time(0.0), "0:00");
        assert_eq!(format_ruler_time(90.0), "1:30");
        assert_eq!(format_ruler_time(930.2), "15:30");

        let step_short = pick_time_ruler_step_sec(60.0, 600.0);
        assert!(step_short >= 5.0 && (60.0 / step_short) <= 8.0);

        let step_long = pick_time_ruler_step_sec(930.0, 700.0);
        assert!(step_long >= 120.0 && (930.0 / step_long) <= 8.0);
    }

    #[test]
    fn snap_loop_edge_creates_detent_at_target_duration() {
        let sr = 1000;
        let total = 200_000;
        let tol = 3_000;
        // Moving end near 90 s (fixed start 10 s -> target end 100 s).
        assert_eq!(
            snap_loop_edge_to_duration(98_500, 10_000, false, total, sr, 90.0, tol),
            (100_000, true)
        );
        // Outside tolerance breaks free cleanly.
        assert_eq!(
            snap_loop_edge_to_duration(105_000, 10_000, false, total, sr, 90.0, tol),
            (105_000, false)
        );
        // Moving start near 90 s (fixed end 120 s -> target start 30 s).
        assert_eq!(
            snap_loop_edge_to_duration(31_200, 120_000, true, total, sr, 90.0, tol),
            (30_000, true)
        );
    }
}
