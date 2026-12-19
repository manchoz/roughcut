//! Procedural 500×500 px PNG cover art generator (`docs/SPECS.md` §4, `docs/FEASIBILITY.md` §1).

use super::metadata::ExportLabel;
use crate::config::FlavorEngine;
use crate::export::ExportError;
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

const COVER_SIZE: u32 = 500;
const WAVE_BUCKETS: usize = 180;

/// Renders a 500×500 RGBA PNG containing the industrial chassis background, dual-layer
/// waveform overview, `R/C` slash mark, and Flavor badge.
pub fn render_cover_png(
    left: &[f32],
    right: &[f32],
    flavor: FlavorEngine,
    target_lufs: f32,
) -> Result<Vec<u8>, ExportError> {
    cover_for_label(left, right, ExportLabel::Flavor(flavor, target_lufs))
}

pub(super) fn cover_for_label(
    left: &[f32],
    right: &[f32],
    label: ExportLabel,
) -> Result<Vec<u8>, ExportError> {
    let mut pixmap = Pixmap::new(COVER_SIZE, COVER_SIZE)
        .ok_or_else(|| ExportError::CoverArt("failed to allocate 500x500 cover pixmap".to_owned()))?;

    // Outer industrial dark chassis (#141518).
    pixmap.fill(Color::from_rgba8(0x14, 0x15, 0x18, 0xFF));

    let (ar, ag, ab) = match label {
        ExportLabel::Flavor(flavor, _) => flavor_accent_rgb(flavor),
        ExportLabel::Match(_) => (0xFF, 0xB3, 0x47),
        ExportLabel::Raw => (0x88, 0xB4, 0xD8),
    };

    // Inner recessed scope panel (#1E2025) + crisp bezel (#2C3038).
    fill_rect_rgba(&mut pixmap, 24.0, 24.0, 452.0, 452.0, 0x1E, 0x20, 0x25, 0xFF);
    stroke_rect_rgba(&mut pixmap, 24.0, 24.0, 452.0, 452.0, 0x2C, 0x30, 0x38, 0xFF, 1.5);

    // Subtle oscilloscope grid lines.
    for gx in [114.0_f32, 204.0, 294.0, 384.0] {
        fill_rect_rgba(&mut pixmap, gx, 36.0, 1.0, 428.0, 0x26, 0x29, 0x32, 0xFF);
    }
    for gy in [110.0_f32, 180.0, 250.0, 320.0, 390.0] {
        fill_rect_rgba(&mut pixmap, 36.0, gy, 428.0, 1.0, 0x26, 0x29, 0x32, 0xFF);
    }

    // Center zero-axis hairstroke in subtle flavor tint.
    fill_rect_rgba(&mut pixmap, 36.0, 250.0, 428.0, 1.0, ar, ag, ab, 0x55);

    // Dual-layer waveform overview (outer peak silhouette + inner RMS core).
    let n = left.len().min(right.len());
    if n > 0 {
        let x0 = 40.0_f32;
        let total_w = 420.0_f32;
        let step_w = total_w / WAVE_BUCKETS as f32;
        let bar_w = (step_w * 0.72).max(1.2);
        let max_half_h = 128.0_f32;

        for b in 0..WAVE_BUCKETS {
            let start = (b * n) / WAVE_BUCKETS;
            let end = (((b + 1) * n) / WAVE_BUCKETS).max(start + 1).min(n);
            let mut peak = 0.0_f32;
            let mut sum_sq = 0.0_f64;
            let count = (end - start) as f64;

            for i in start..end {
                let s = 0.5 * (left[i].abs() + right[i].abs());
                if s.is_finite() {
                    peak = peak.max(s);
                    sum_sq += f64::from(s) * f64::from(s);
                }
            }

            let rms = (sum_sq / count.max(1.0)).sqrt() as f32;
            let peak_h = (peak.clamp(0.0, 1.0) * max_half_h).max(2.0);
            let rms_h = (rms.clamp(0.0, 1.0) * max_half_h).max(1.0).min(peak_h);
            let bx = x0 + b as f32 * step_w;

            fill_rect_rgba(
                &mut pixmap,
                bx,
                250.0 - peak_h,
                bar_w,
                peak_h * 2.0,
                ar,
                ag,
                ab,
                0x5E,
            );
            fill_rect_rgba(
                &mut pixmap,
                bx,
                250.0 - rms_h,
                bar_w,
                rms_h * 2.0,
                ar,
                ag,
                ab,
                0xE8,
            );
        }
    }

    // Top-left geometric R/C badge with 45-degree accent slash.
    fill_rect_rgba(&mut pixmap, 40.0, 40.0, 88.0, 34.0, 0x14, 0x15, 0x18, 0xFF);
    stroke_rect_rgba(&mut pixmap, 40.0, 40.0, 88.0, 34.0, 0x35, 0x3A, 0x45, 0xFF, 1.5);
    draw_pixel_text(&mut pixmap, "R", 52.0, 48.0, 2.5, 0xE8, 0xEA, 0xEE, 0xFF);
    draw_slash(&mut pixmap, 74.0, 66.0, 92.0, 48.0, 3.2, ar, ag, ab, 0xFF);
    draw_pixel_text(&mut pixmap, "C", 100.0, 48.0, 2.5, 0xE8, 0xEA, 0xEE, 0xFF);

    // Top-right target LUFS chip.
    if let Some(lufs_label) = label.lufs_label(" ") {
        let lufs_w = text_width(&lufs_label, 2.0) + 20.0;
        let lufs_x = 460.0 - lufs_w;
        fill_rect_rgba(&mut pixmap, lufs_x, 42.0, lufs_w, 28.0, 0x14, 0x15, 0x18, 0xFF);
        stroke_rect_rgba(&mut pixmap, lufs_x, 42.0, lufs_w, 28.0, 0x35, 0x3A, 0x45, 0xFF, 1.0);
        draw_pixel_text(
            &mut pixmap,
            &lufs_label,
            lufs_x + 10.0,
            49.0,
            2.0,
            0xA6,
            0xAD,
            0xBB,
            0xFF,
        );
    }

    // Bottom mode badge.
    let badge_text = label.display_name();
    let pill_w = (text_width(badge_text, 3.0) + 44.0).max(190.0);
    let pill_x = 250.0 - pill_w * 0.5;
    let pill_y = 408.0_f32;
    fill_rect_rgba(&mut pixmap, pill_x, pill_y, pill_w, 46.0, 0x14, 0x15, 0x18, 0xFF);
    stroke_rect_rgba(&mut pixmap, pill_x, pill_y, pill_w, 46.0, ar, ag, ab, 0xFF, 2.0);
    // Small LED dot on left of pill.
    fill_rect_rgba(&mut pixmap, pill_x + 14.0, pill_y + 19.0, 8.0, 8.0, ar, ag, ab, 0xFF);
    let text_x = pill_x + 32.0 + ((pill_w - 44.0) - text_width(badge_text, 3.0)) * 0.5;
    draw_pixel_text(
        &mut pixmap,
        badge_text,
        text_x,
        pill_y + 13.0,
        3.0,
        0xF3,
        0xF4,
        0xF6,
        0xFF,
    );

    // Encode RGBA buffer as PNG in memory.
    let mut png_bytes = Vec::with_capacity(32 * 1024);
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, COVER_SIZE, COVER_SIZE);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Best);
        let mut writer = encoder
            .write_header()
            .map_err(|e| ExportError::CoverArt(format!("png header write failed: {e}")))?;
        writer
            .write_image_data(pixmap.data())
            .map_err(|e| ExportError::CoverArt(format!("png pixel write failed: {e}")))?;
    }

    Ok(png_bytes)
}

#[must_use]
const fn flavor_accent_rgb(flavor: FlavorEngine) -> (u8, u8, u8) {
    match flavor {
        FlavorEngine::Swiss71 => (0xE0, 0x2F, 0x6B),
        FlavorEngine::Tube60 => (0x94, 0xD8, 0x2D),
        FlavorEngine::Brit70 => (0x3B, 0x82, 0xF6),
        FlavorEngine::Us2520 => (0x06, 0xB6, 0xD4),
        FlavorEngine::VcaBus => (0xA8, 0x55, 0xF7),
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rect_rgba(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let Some(rect) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, a);
    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
}

#[allow(clippy::too_many_arguments)]
fn stroke_rect_rgba(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
    width: f32,
) {
    let Some(rect) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, a);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

#[allow(clippy::too_many_arguments)]
fn draw_slash(
    pixmap: &mut Pixmap,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    width: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, a);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn text_width(text: &str, scale: f32) -> f32 {
    let count = text.chars().count();
    if count == 0 {
        0.0
    } else {
        (count as f32 * 6.0 - 1.0) * scale
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_pixel_text(
    pixmap: &mut Pixmap,
    text: &str,
    x: f32,
    y: f32,
    scale: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let mut cursor_x = x;
    for ch in text.chars() {
        let rows = glyph_5x7(ch.to_ascii_uppercase());
        for (row_idx, &row_bits) in rows.iter().enumerate() {
            for col_idx in 0..5 {
                if (row_bits >> (4 - col_idx)) & 1 == 1 {
                    fill_rect_rgba(
                        pixmap,
                        cursor_x + col_idx as f32 * scale,
                        y + row_idx as f32 * scale,
                        scale,
                        scale,
                        r,
                        g,
                        b,
                        a,
                    );
                }
            }
        }
        cursor_x += 6.0 * scale;
    }
}

/// Minimal 5×7 bitmap font for uppercase ASCII, digits, `-`, `.`, `/`, and space.
const fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        _ => [0; 7],
    }
}
