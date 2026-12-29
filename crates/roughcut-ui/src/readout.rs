//! Session probe/Pass 1 readout card, hardware progress bar, badge, and label formatting helpers.

use crate::state::RecentSessionMeta;
use crate::theme::{
    with_alpha, AMBER_LED, BG_PANEL, BG_RECESS, BORDER_DARK, BORDER_SUBTLE, TEXT_ENGRAVED,
    TEXT_MUTED, TEXT_PRIMARY,
};
use roughcut_core::dsp::SessionAnalysis;
use roughcut_core::ingest::{SessionProbe, SourceKind};
use roughcut_core::progress::ProgressEvent;

pub(crate) fn indeterminate_pulse_range(width: f32, time_sec: f64) -> (f32, f32) {
    let w = width.max(1.0);
    let phase = (time_sec * 0.75).rem_euclid(1.0) as f32;
    let pulse_w = (w * 0.32).clamp(24.0, 96.0).min(w);
    let travel = w + pulse_w;
    let start = phase * travel - pulse_w;
    (start, start + pulse_w)
}

pub(crate) fn paint_hardware_progress_bar(
    painter: &egui::Painter,
    bar_rect: egui::Rect,
    fraction: Option<f32>,
    time_sec: f64,
    accent: egui::Color32,
) {
    painter.rect(
        bar_rect,
        egui::Rounding::same(2.5),
        BG_RECESS,
        egui::Stroke::new(1.0_f32, BORDER_DARK),
    );

    let inner_rect = bar_rect.shrink(1.0);
    let clip = painter.clip_rect().intersect(inner_rect);
    if !clip.is_positive() {
        return;
    }
    let clipped = painter.with_clip_rect(clip);

    match fraction {
        Some(frac) => {
            let clamped = frac.clamp(0.0, 1.0);
            if clamped > 0.0 {
                let fill_w = (inner_rect.width() * clamped).max(2.0);
                let fill_rect = egui::Rect::from_min_size(
                    inner_rect.min,
                    egui::vec2(fill_w, inner_rect.height()),
                );
                clipped.rect_filled(fill_rect, egui::Rounding::same(1.5), accent);
                clipped.line_segment(
                    [
                        egui::pos2(fill_rect.left() + 1.0, fill_rect.top() + 0.6),
                        egui::pos2(fill_rect.right() - 1.0, fill_rect.top() + 0.6),
                    ],
                    egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(45)),
                );
            }
        }
        None => {
            let (start, end) = indeterminate_pulse_range(inner_rect.width(), time_sec);
            let pulse_rect = egui::Rect::from_min_max(
                egui::pos2(inner_rect.left() + start, inner_rect.top()),
                egui::pos2(inner_rect.left() + end, inner_rect.bottom()),
            );
            let halo_rect = pulse_rect.expand2(egui::vec2(3.0, 0.0));
            clipped.rect_filled(halo_rect, egui::Rounding::same(2.0), with_alpha(accent, 75));
            clipped.rect_filled(pulse_rect, egui::Rounding::same(1.5), accent);
            clipped.line_segment(
                [
                    egui::pos2(pulse_rect.left() + 1.5, pulse_rect.top() + 0.6),
                    egui::pos2(pulse_rect.right() - 1.5, pulse_rect.top() + 0.6),
                ],
                egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(55)),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_session_readout_card(
    ui: &mut egui::Ui,
    title: &str,
    probe: Option<&SessionProbe>,
    analysis: Option<&SessionAnalysis>,
    size_bytes: Option<u64>,
    loading_progress: Option<&ProgressEvent>,
    time_sec: f64,
    accent: egui::Color32,
    text_accent: egui::Color32,
    show_close: bool,
) -> bool {
    let mut closed = false;
    let card_width = (ui.ctx().screen_rect().width() - 64.0).clamp(480.0, 600.0);
    egui::Frame::none()
        .fill(with_alpha(BG_PANEL, 246))
        .stroke(egui::Stroke::new(1.5_f32, accent))
        .rounding(egui::Rounding::same(4.0))
        .inner_margin(egui::Margin::same(16.0))
        .show(ui, |ui| {
            ui.set_width(card_width);
            ui.spacing_mut().item_spacing.y = 6.0;

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(title)
                        .size(13.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                if show_close {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            egui::RichText::new("×").size(12.0).color(TEXT_ENGRAVED),
                        )
                        .min_size(egui::vec2(22.0, 20.0))
                        .fill(BG_RECESS)
                        .stroke(egui::Stroke::new(0.8_f32, BORDER_SUBTLE));
                        if ui.add(btn).clicked() {
                            closed = true;
                        }
                    });
                }
            });

            if let Some(p) = probe {
                let badge = source_kind_badge(p.source_kind);
                let dur = if p.metadata.sample_rate > 0 {
                    format_duration_mmss(
                        p.metadata.num_frames as f64 / f64::from(p.metadata.sample_rate),
                    )
                } else {
                    "--:--".to_owned()
                };
                let mut specs = vec![
                    format!("{} kHz", format_khz(p.metadata.sample_rate)),
                    format!("{}-bit", p.metadata.bit_depth),
                    dur,
                ];
                if let Some(bytes) = size_bytes.filter(|&b| b > 0) {
                    specs.push(format_file_size(bytes));
                }
                if let Some(bpm) = p.metadata.bpm_acid.or(p.metadata.bpm_detected) {
                    specs.push(format!("{bpm:.0} BPM"));
                }
                if !p.metadata.raw_riff_chunks.is_empty() {
                    specs.push(format!("{} RIFF", p.metadata.raw_riff_chunks.len()));
                }

                ui.horizontal(|ui| {
                    draw_pill_badge(ui, badge, text_accent, with_alpha(accent, 155));
                    ui.label(
                        egui::RichText::new(specs.join(" · "))
                            .family(egui::FontFamily::Monospace)
                            .size(10.0)
                            .color(TEXT_ENGRAVED),
                    );
                });

                egui::Frame::none()
                    .fill(BG_RECESS)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_DARK))
                    .rounding(egui::Rounding::same(3.0))
                    .inner_margin(egui::Margin::symmetric(8.0, 6.0))
                    .show(ui, |ui| {
                        let table_inner_w = ui.available_width();
                        ui.set_width(table_inner_w);
                        let mono_font = egui::FontId::monospace(9.5);
                        let cols = ReadoutColumnLayout::from_inner_width(table_inner_w);

                        draw_readout_table_row(
                            ui,
                            cols,
                            &mono_font,
                            TEXT_MUTED,
                            0,
                            "TRK",
                            "CH",
                            "NAME",
                            "PEAK",
                            "RMS",
                            "GAIN",
                            "STATE",
                        );
                        ui.separator();

                        egui::ScrollArea::vertical()
                            .max_height(172.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for trk in &p.tracks {
                                    let stem = analysis.and_then(|a| {
                                        a.stems.iter().find(|s| s.track_index == trk.track_index)
                                    });
                                    let trk_str = format!("{:02}", trk.track_index);
                                    let ch_str = if trk.is_stereo {
                                        format!(
                                            "S({}-{})",
                                            trk.source_channels.0, trk.source_channels.1
                                        )
                                    } else {
                                        format!("M({})", trk.source_channels.0)
                                    };
                                    let peak_str = stem
                                        .map(|s| format_db_cell(s.peak_dbfs))
                                        .or_else(|| trk.peak_dbfs.map(format_db_cell))
                                        .unwrap_or_else(|| "—".to_owned());
                                    let rms_str = stem
                                        .map(|s| format_db_cell(s.gated_rms_dbfs))
                                        .or_else(|| trk.rms_dbfs.map(format_db_cell))
                                        .unwrap_or_else(|| "—".to_owned());
                                    let gain_str = stem.map_or_else(
                                        || "—".to_owned(),
                                        |s| {
                                            if s.is_silent {
                                                "0.0dB".to_owned()
                                            } else {
                                                format!("{:+.1}dB", s.auto_trim_db)
                                            }
                                        },
                                    );
                                    let (state_str, row_col) = if let Some(s) = stem {
                                        if s.is_silent {
                                            ("SILENT", TEXT_MUTED)
                                        } else if s.auto_tame_recommended {
                                            ("TAME", AMBER_LED)
                                        } else {
                                            ("OK", TEXT_PRIMARY)
                                        }
                                    } else if trk.is_silent == Some(true) {
                                        ("SILENT", TEXT_MUTED)
                                    } else {
                                        ("PROBED", TEXT_ENGRAVED)
                                    };

                                    draw_readout_table_row(
                                        ui,
                                        cols,
                                        &mono_font,
                                        row_col,
                                        trk.track_index,
                                        &trk_str,
                                        &ch_str,
                                        &trk.name,
                                        &peak_str,
                                        &rms_str,
                                        &gain_str,
                                        state_str,
                                    );
                                }
                            });
                    });

                if let Some(a) = analysis {
                    let raw_lufs = if a.raw_sum_lufs.is_finite() {
                        format!("{:.1}", a.raw_sum_lufs)
                    } else {
                        "-inf".to_owned()
                    };
                    let peaks_txt = if a.top_energy_timestamps_sec.is_empty() {
                        "—".to_owned()
                    } else {
                        a.top_energy_timestamps_sec
                            .iter()
                            .map(|&s| format_duration_mmss(s))
                            .collect::<Vec<_>>()
                            .join(" / ")
                    };
                    ui.label(
                        egui::RichText::new(format!(
                            "BUS RAW {} LUFS · CREST {:.1} dB · PK {}",
                            raw_lufs, a.raw_sum_crest_factor_db, peaks_txt
                        ))
                        .family(egui::FontFamily::Monospace)
                        .size(9.5)
                        .color(TEXT_ENGRAVED),
                    );
                }
            } else {
                ui.label(
                    egui::RichText::new("Probing session header...")
                        .family(egui::FontFamily::Monospace)
                        .size(10.0)
                        .color(TEXT_MUTED),
                );
            }

            if let Some(prog) = loading_progress {
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(format!("{}: {}", prog.stage.label(), prog.detail))
                        .small()
                        .color(TEXT_MUTED),
                );
                let (bar_rect, _) =
                    ui.allocate_exact_size(egui::vec2(card_width, 10.0), egui::Sense::hover());
                paint_hardware_progress_bar(
                    ui.painter(),
                    bar_rect,
                    prog.fraction,
                    time_sec,
                    accent,
                );
            } else if loading_progress.is_none() && !show_close {
                let (bar_rect, _) =
                    ui.allocate_exact_size(egui::vec2(card_width, 10.0), egui::Sense::hover());
                paint_hardware_progress_bar(ui.painter(), bar_rect, None, time_sec, accent);
            }
        });
    closed
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadoutColumnLayout {
    pub(crate) trk: f32,
    pub(crate) ch: f32,
    pub(crate) name: f32,
    pub(crate) peak: f32,
    pub(crate) rms: f32,
    pub(crate) gain: f32,
    pub(crate) state: f32,
    pub(crate) gap: f32,
    pub(crate) state_gap: f32,
}

impl ReadoutColumnLayout {
    pub(crate) const SCROLLBAR_GUTTER_PX: f32 = 16.0;

    pub(crate) fn from_inner_width(inner_width: f32) -> Self {
        let trk = 26.0;
        let ch = 52.0;
        let peak = 44.0;
        let rms = 44.0;
        let gain = 54.0;
        let state = 54.0;
        let gap = 6.0;
        let state_gap = 10.0;
        let fixed = trk + ch + peak + rms + gain + state + gap * 5.0 + state_gap;
        let usable = (inner_width - Self::SCROLLBAR_GUTTER_PX).max(fixed + 80.0);
        let name = (usable - fixed).max(80.0);
        Self {
            trk,
            ch,
            name,
            peak,
            rms,
            gain,
            state,
            gap,
            state_gap,
        }
    }

    pub(crate) fn total_width(self) -> f32 {
        self.trk
            + self.ch
            + self.name
            + self.peak
            + self.rms
            + self.gain
            + self.state
            + self.gap * 5.0
            + self.state_gap
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_readout_table_row(
    ui: &mut egui::Ui,
    cols: ReadoutColumnLayout,
    font: &egui::FontId,
    color: egui::Color32,
    row_id_salt: usize,
    trk: &str,
    ch: &str,
    name: &str,
    peak: &str,
    rms: &str,
    gain: &str,
    state: &str,
) {
    let row_h = 14.0;
    let (row_rect, _) =
        ui.allocate_exact_size(egui::vec2(cols.total_width(), row_h), egui::Sense::hover());
    if !ui.is_rect_visible(row_rect) {
        return;
    }

    let painter = ui.painter();
    let cy = row_rect.center().y;
    let x_trk = row_rect.left();
    let x_ch = x_trk + cols.trk + cols.gap;
    let x_name = x_ch + cols.ch + cols.gap;
    let x_peak_right = x_name + cols.name + cols.gap + cols.peak;
    let x_rms_right = x_peak_right + cols.gap + cols.rms;
    let x_gain_right = x_rms_right + cols.gap + cols.gain;
    let x_state = x_gain_right + cols.state_gap;

    painter.text(
        egui::pos2(x_trk, cy),
        egui::Align2::LEFT_CENTER,
        trk,
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(x_ch, cy),
        egui::Align2::LEFT_CENTER,
        ch,
        font.clone(),
        color,
    );

    let name_rect = egui::Rect::from_min_size(
        egui::pos2(x_name, row_rect.top()),
        egui::vec2(cols.name, row_h),
    );
    let mut name_job = egui::text::LayoutJob::single_section(
        name.to_owned(),
        egui::TextFormat::simple(font.clone(), color),
    );
    name_job.wrap = egui::text::TextWrapping::truncate_at_width(cols.name);
    let name_galley = ui.fonts(|f| f.layout_job(name_job));
    let name_elided = name_galley.elided;
    let name_clip = painter.clip_rect().intersect(name_rect);
    if name_clip.is_positive() {
        let name_pos = egui::pos2(x_name, cy - name_galley.size().y * 0.5);
        painter
            .with_clip_rect(name_clip)
            .galley(name_pos, name_galley, color);
    }
    if name_elided {
        ui.interact(
            name_rect,
            ui.id().with(("readout_name", row_id_salt)),
            egui::Sense::hover(),
        )
        .on_hover_text(name);
    }

    painter.text(
        egui::pos2(x_peak_right, cy),
        egui::Align2::RIGHT_CENTER,
        peak,
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(x_rms_right, cy),
        egui::Align2::RIGHT_CENTER,
        rms,
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(x_gain_right, cy),
        egui::Align2::RIGHT_CENTER,
        gain,
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(x_state, cy),
        egui::Align2::LEFT_CENTER,
        state,
        font.clone(),
        color,
    );
}

fn format_db_cell(db: f32) -> String {
    if db.is_finite() {
        format!("{db:+.1}")
    } else {
        "-inf".to_owned()
    }
}

fn source_kind_badge(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Tp7Bundle => "TP7",
        SourceKind::MkaArchive => "MKA",
        SourceKind::WavPackArchive => "WV",
        SourceKind::WavFile => "WAV",
        SourceKind::StemDirectory => "STEMS",
    }
}

fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.0} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_duration_mmss(sec: f64) -> String {
    if !sec.is_finite() || sec <= 0.0 {
        return "00:00".to_owned();
    }
    let total = sec.round() as u64;
    let mins = total / 60;
    let secs = total % 60;
    format!("{mins:02}:{secs:02}")
}

pub(crate) fn format_recent_meta_summary(meta: &RecentSessionMeta) -> String {
    if !meta.exists {
        return "MISSING".to_owned();
    }
    let mut parts = Vec::new();
    if let Some(kind) = meta.source_kind {
        parts.push(source_kind_badge(kind).to_owned());
    }
    if meta.size_bytes > 0 {
        parts.push(format_file_size(meta.size_bytes));
    }
    if let Some(dur) = meta.duration_sec {
        parts.push(format_duration_mmss(dur));
    }
    if let Some(trks) = meta.track_count {
        parts.push(format!("{trks} TRK"));
    }
    if let Some(sr) = meta.sample_rate {
        parts.push(format!("{}k", format_khz(sr)));
    }
    if parts.is_empty() {
        "AUDIO".to_owned()
    } else {
        parts.join(" · ")
    }
}

pub(crate) fn format_recent_dropdown_meta(meta: &RecentSessionMeta) -> String {
    if !meta.exists {
        return "MISSING".to_owned();
    }
    let mut parts = Vec::new();
    if let Some(kind) = meta.source_kind {
        parts.push(source_kind_badge(kind).to_owned());
    }
    if meta.size_bytes > 0 {
        parts.push(format_file_size(meta.size_bytes));
    }
    if meta.has_sidecar {
        parts.push("SIDECAR".to_owned());
    }
    parts.join(" · ")
}

pub(crate) fn draw_pill_badge(
    ui: &mut egui::Ui,
    text: &str,
    text_color: egui::Color32,
    border_color: egui::Color32,
) -> egui::Response {
    egui::Frame::none()
        .fill(BG_RECESS)
        .stroke(egui::Stroke::new(1.0_f32, border_color))
        .rounding(egui::Rounding::same(2.5))
        .inner_margin(egui::Margin::symmetric(5.0, 1.5))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .size(9.5)
                    .strong()
                    .color(text_color),
            );
        })
        .response
}

pub(crate) fn format_khz(sample_rate: u32) -> String {
    if sample_rate.is_multiple_of(1000) {
        format!("{}", sample_rate / 1000)
    } else {
        format!("{:.1}", f64::from(sample_rate) / 1000.0)
    }
}

pub(crate) fn recent_display_label(path: &std::path::Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string());
    if let Some(parent) = path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
        format!("{name}  ({parent})")
    } else {
        name
    }
}

pub(crate) fn truncate_label(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 1 {
        let trimmed: String = head.chars().take(max_chars - 1).collect();
        format!("{trimmed}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::apply_industrial_theme;
    use roughcut_core::ingest::SessionMetadata;
    use std::path::PathBuf;

    #[test]
    fn recent_meta_formatting_helpers_produce_expected_strings() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2 KB");
        assert_eq!(format_file_size(442 * 1024 * 1024), "442 MB");
        assert_eq!(format_file_size(1_610_612_736), "1.5 GB");
        assert_eq!(format_duration_mmss(930.0), "15:30");

        let meta = RecentSessionMeta {
            exists: true,
            size_bytes: 442 * 1024 * 1024,
            has_sidecar: true,
            source_kind: Some(SourceKind::Tp7Bundle),
            sample_rate: Some(48_000),
            bit_depth: Some(24),
            duration_sec: Some(930.0),
            track_count: Some(4),
            bpm: Some(110.0),
        };
        assert_eq!(
            format_recent_meta_summary(&meta),
            "TP7 · 442 MB · 15:30 · 4 TRK · 48k"
        );
        assert_eq!(format_recent_dropdown_meta(&meta), "TP7 · 442 MB · SIDECAR");

        let missing = RecentSessionMeta {
            exists: false,
            ..meta
        };
        assert_eq!(format_recent_meta_summary(&missing), "MISSING");
        assert_eq!(format_recent_dropdown_meta(&missing), "MISSING");
    }

    #[test]
    fn indeterminate_progress_pulse_moves_strictly_left_to_right() {
        let width = 280.0;
        let mut prev = indeterminate_pulse_range(width, 0.0);
        // Within a single cycle (1 / 0.75 = 1.3333 s), the pulse advances monotonically rightward.
        for step in 1..12 {
            let t = f64::from(step) * 0.1;
            let cur = indeterminate_pulse_range(width, t);
            assert!(
                cur.0 > prev.0 && cur.1 > prev.1,
                "pulse must advance strictly left-to-right: prev={prev:?}, cur={cur:?} at t={t}"
            );
            prev = cur;
        }

        // At cycle wrap (t = 1.3334s), the pulse resets cleanly to the left edge.
        let wrapped = indeterminate_pulse_range(width, 1.34);
        assert!(wrapped.0 < 0.0 && wrapped.1 > 0.0);
    }

    #[test]
    fn readout_name_column_expands_with_available_width() {
        let compact = ReadoutColumnLayout::from_inner_width(462.0);
        let wide = ReadoutColumnLayout::from_inner_width(582.0);

        assert!(wide.name > compact.name);
        assert!(
            wide.name >= 240.0,
            "expected >= 240px NAME width, got {}",
            wide.name
        );
        assert!(compact.state >= 54.0 && wide.state >= 54.0);
        assert!(
            compact.total_width() <= 462.0 - ReadoutColumnLayout::SCROLLBAR_GUTTER_PX + 0.01,
            "compact row must fit inside scrollbar gutter"
        );
        assert!(
            wide.total_width() <= 582.0 - ReadoutColumnLayout::SCROLLBAR_GUTTER_PX + 0.01,
            "wide row must fit inside scrollbar gutter"
        );
    }

    fn collect_text_shapes<'a>(
        shape: &'a egui::epaint::Shape,
        out: &mut Vec<&'a egui::epaint::TextShape>,
    ) {
        match shape {
            egui::epaint::Shape::Text(t) => out.push(t),
            egui::epaint::Shape::Vec(children) => {
                for child in children {
                    collect_text_shapes(child, out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn readout_table_columns_align_across_rows_and_never_truncate_state() {
        let ctx = egui::Context::default();
        apply_industrial_theme(&ctx);

        let probe = SessionProbe {
            source_path: PathBuf::from("/tmp/readout_align.wav"),
            source_kind: SourceKind::WavFile,
            name: "readout_align".to_owned(),
            metadata: SessionMetadata {
                sample_rate: 48_000,
                bit_depth: 24,
                num_frames: 48_000 * 90,
                bpm_acid: None,
                bpm_detected: Some(120.0),
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks: vec![
                roughcut_core::ingest::TrackProbe {
                    track_index: 1,
                    source_channels: (1, 1),
                    name: "Kick".to_owned(),
                    is_stereo: false,
                    is_silent: None,
                    peak_dbfs: None,
                    rms_dbfs: None,
                },
                roughcut_core::ingest::TrackProbe {
                    track_index: 2,
                    source_channels: (2, 3),
                    name: "Very_Long_Multitrack_Stem_Name_For_Alignment_Verification_Test_01"
                        .to_owned(),
                    is_stereo: true,
                    is_silent: None,
                    peak_dbfs: Some(-6.2),
                    rms_dbfs: Some(-18.4),
                },
                roughcut_core::ingest::TrackProbe {
                    track_index: 3,
                    source_channels: (11, 12),
                    name: "OH".to_owned(),
                    is_stereo: true,
                    is_silent: Some(true),
                    peak_dbfs: None,
                    rms_dbfs: None,
                },
            ],
        };

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 720.0),
            )),
            ..Default::default()
        };

        let mut last_output = None;
        for _ in 0..2 {
            last_output = Some(ctx.run(input.clone(), |ctx| {
                egui::Area::new(egui::Id::new("readout_align_test"))
                    .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                    .show(ctx, |ui| {
                        draw_session_readout_card(
                            ui,
                            "LOADING readout_align.wav",
                            Some(&probe),
                            None,
                            Some(12_345_678),
                            None,
                            0.25,
                            AMBER_LED,
                            AMBER_LED,
                            false,
                        );
                    });
            }));
        }

        let output = last_output.expect("frame output");
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect_text_shapes(&clipped.shape, &mut texts);
        }

        let bounds_of =
            |t: &egui::epaint::TextShape| -> egui::Rect { t.galley.rect.translate(t.pos.to_vec2()) };
        let find_one = |needle: &str| -> &egui::epaint::TextShape {
            texts
                .iter()
                .copied()
                .find(|t| t.galley.text() == needle)
                .unwrap_or_else(|| panic!("missing text shape {needle:?}"))
        };

        // TRK left alignment
        let trk_x = bounds_of(find_one("TRK")).min.x;
        for cell in ["01", "02", "03"] {
            let x = bounds_of(find_one(cell)).min.x;
            assert!((x - trk_x).abs() < 0.5, "TRK {cell} misaligned: {x} vs {trk_x}");
        }

        // CH left alignment
        let ch_x = bounds_of(find_one("CH")).min.x;
        for cell in ["M(1)", "S(2-3)", "S(11-12)"] {
            let x = bounds_of(find_one(cell)).min.x;
            assert!((x - ch_x).abs() < 0.5, "CH {cell} misaligned: {x} vs {ch_x}");
        }

        // NAME left alignment + elision on long stem name
        let name_x = bounds_of(find_one("NAME")).min.x;
        for cell in ["Kick", "OH"] {
            let x = bounds_of(find_one(cell)).min.x;
            assert!(
                (x - name_x).abs() < 0.5,
                "NAME {cell} misaligned: {x} vs {name_x}"
            );
        }
        let long_name_shape = texts
            .iter()
            .copied()
            .find(|t| t.galley.text().starts_with("Very_Long_Multitrack"))
            .expect("missing long stem name text shape");
        assert!(long_name_shape.galley.elided, "expected long stem name to elide");
        assert!(
            (bounds_of(long_name_shape).min.x - name_x).abs() < 0.5,
            "long NAME misaligned"
        );

        // PEAK & RMS right alignment
        let peak_max_x = bounds_of(find_one("PEAK")).max.x;
        let peak_val_x = bounds_of(find_one("-6.2")).max.x;
        assert!(
            (peak_val_x - peak_max_x).abs() < 0.5,
            "PEAK misaligned: {peak_val_x} vs {peak_max_x}"
        );
        let rms_max_x = bounds_of(find_one("RMS")).max.x;
        let rms_val_x = bounds_of(find_one("-18.4")).max.x;
        assert!(
            (rms_val_x - rms_max_x).abs() < 0.5,
            "RMS misaligned: {rms_val_x} vs {rms_max_x}"
        );

        // STATE left alignment + exact untruncated PROBED count
        let state_x = bounds_of(find_one("STATE")).min.x;
        let probed_shapes: Vec<_> = texts
            .iter()
            .copied()
            .filter(|t| t.galley.text() == "PROBED")
            .collect();
        assert_eq!(probed_shapes.len(), 2, "expected 2 untruncated PROBED cells");
        for p_shape in probed_shapes {
            let x = bounds_of(p_shape).min.x;
            assert!(
                (x - state_x).abs() < 0.5,
                "PROBED misaligned: {x} vs {state_x}"
            );
        }
        let silent_x = bounds_of(find_one("SILENT")).min.x;
        assert!(
            (silent_x - state_x).abs() < 0.5,
            "SILENT misaligned: {silent_x} vs {state_x}"
        );
    }
}
