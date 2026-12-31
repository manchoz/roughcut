//! Pure-Rust Signal // Telemetry frame renderer for MP4 clip export (`docs/adr/0003-mp4-video-export-architecture.md`).
//!
//! Renders audio-reactive 2D frames using `tiny-skia` and `ab_glyph` with zero GPU/windowing
//! dependencies. A static opaque base `Pixmap` is cached once per clip so per-frame drawing
//! composites only dynamic elements in parallel via `rayon`.

use crate::config::{FlavorEngine, VideoAspect, VideoStyle};
use crate::export::metadata::ExportLabel;
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use rayon::prelude::*;
use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_2, PI, TAU};
use std::sync::OnceLock;
use tiny_skia::{Color, FillRule, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

const FONT_BYTES: &[u8] = include_bytes!("../../../../assets/fonts/IBMPlexMono-Regular.otf");
const WAVE_BUCKETS: usize = 128;

fn bundled_font() -> Option<FontRef<'static>> {
    static FONT: OnceLock<Option<FontRef<'static>>> = OnceLock::new();
    FONT.get_or_init(|| FontRef::try_from_slice(FONT_BYTES).ok())
        .clone()
}

/// Concrete visual signature selected for a rendered MP4 clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedVideoStyle {
    Ribbon,
    Crt,
    Terrain,
    Goniometer,
    Mirror,
    NeutralScope,
}

impl ResolvedVideoStyle {
    /// Resolves a user-selected [`VideoStyle`] against the active [`ExportLabel`].
    #[must_use]
    pub(crate) fn resolve(style: VideoStyle, label: ExportLabel) -> Self {
        match style {
            VideoStyle::Ribbon => Self::Ribbon,
            VideoStyle::Crt => Self::Crt,
            VideoStyle::Terrain => Self::Terrain,
            VideoStyle::Goniometer => Self::Goniometer,
            VideoStyle::Mirror => Self::Mirror,
            VideoStyle::Auto => match label {
                ExportLabel::Flavor(FlavorEngine::Swiss71, _) => Self::Ribbon,
                ExportLabel::Flavor(FlavorEngine::Tube60, _) => Self::Crt,
                ExportLabel::Flavor(FlavorEngine::Brit70, _) => Self::Terrain,
                ExportLabel::Flavor(FlavorEngine::Us2520, _) => Self::Goniometer,
                ExportLabel::Flavor(FlavorEngine::VcaBus, _) => Self::Mirror,
                ExportLabel::Match(_) | ExportLabel::Raw => Self::NeutralScope,
            },
        }
    }

    /// Short uppercase subtitle describing the active visual signature.
    #[must_use]
    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::Ribbon => "HYSTERESIS RIBBON // 15-IPS FIELD TAPE",
            Self::Crt => "PHOSPHOR CRT // VARI-MU HARMONIC STAGE",
            Self::Terrain => "FLUX TERRAIN // UK TRANSFORMER & DIODE",
            Self::Goniometer => "VECTOR GONIOMETER // DISCRETE OP-AMP",
            Self::Mirror => "M/S MIRROR HORIZON // MODERN VCA BUS",
            Self::NeutralScope => "REFERENCE SCOPE // TRANSPARENT MONITOR",
        }
    }
}

/// Compact RGB color tuple.
#[derive(Clone, Copy)]
struct Rgb(u8, u8, u8);

impl Rgb {
    fn from_label(label: ExportLabel) -> Self {
        match label {
            ExportLabel::Flavor(FlavorEngine::Swiss71, _) => Self(0xE0, 0x2F, 0x6B),
            ExportLabel::Flavor(FlavorEngine::Tube60, _) => Self(0x94, 0xD8, 0x2D),
            ExportLabel::Flavor(FlavorEngine::Brit70, _) => Self(0x3B, 0x82, 0xF6),
            ExportLabel::Flavor(FlavorEngine::Us2520, _) => Self(0x06, 0xB6, 0xD4),
            ExportLabel::Flavor(FlavorEngine::VcaBus, _) => Self(0xA8, 0x55, 0xF7),
            ExportLabel::Match(_) => Self(0xFF, 0xB3, 0x47),
            ExportLabel::Raw => Self(0x88, 0xB4, 0xD8),
        }
    }
}

/// Per-frame RGBA color helper for minimal call signatures.
#[derive(Clone, Copy)]
struct Rgba(u8, u8, u8, u8);

impl Rgba {
    fn new(rgb: Rgb, a: u8) -> Self {
        Self(rgb.0, rgb.1, rgb.2, a)
    }

    const fn hex(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self(r, g, b, a)
    }
}

/// Rectangle bounds in pixel coordinates.
#[derive(Clone, Copy)]
struct BoxRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Aspect-aware layout coordinates scaled linearly to target `(width, height)`.
#[derive(Clone, Copy)]
struct VideoLayout {
    w: f32,
    h: f32,
    scale: f32,
    pad_l: f32,
    pad_r: f32,
    hud_y: f32,
    sub_y: f32,
    stage: BoxRect,
    wave: BoxRect,
    title_y: f32,
    subtitle_y: f32,
    footer_y: f32,
    meter_segs: usize,
    badge_h: f32,
    badge_w: f32,
    badge_font_px: f32,
    pill_font_px: f32,
    hud_meta_px: f32,
    sub_font_px: f32,
    title_font_px: f32,
    subtitle_font_px: f32,
    footer_font_px: f32,
}

impl VideoLayout {
    fn new(width: u32, height: u32, aspect: VideoAspect) -> Self {
        let w = width as f32;
        let h = height as f32;
        match aspect {
            VideoAspect::Vertical9x16 => {
                // Symmetric horizontal margins keep all visuals centered; tall stage fills 9:16 frame
                // with smartphone-readable typography.
                let s = w / 1080.0;
                let pad = 48.0 * s;
                let content_w = w - pad * 2.0;
                Self {
                    w,
                    h,
                    scale: s,
                    pad_l: pad,
                    pad_r: pad,
                    hud_y: 136.0 * s,
                    sub_y: 232.0 * s,
                    stage: BoxRect {
                        x: pad,
                        y: 280.0 * s,
                        w: content_w,
                        h: 1150.0 * s,
                    },
                    wave: BoxRect {
                        x: pad,
                        y: 1460.0 * s,
                        w: content_w,
                        h: 158.0 * s,
                    },
                    title_y: 1652.0 * s,
                    subtitle_y: 1716.0 * s,
                    footer_y: 1776.0 * s,
                    meter_segs: 24,
                    badge_h: 68.0 * s,
                    badge_w: 150.0 * s,
                    badge_font_px: 42.0 * s,
                    pill_font_px: 34.0 * s,
                    hud_meta_px: 28.0 * s,
                    sub_font_px: 26.0 * s,
                    title_font_px: 44.0 * s,
                    subtitle_font_px: 26.0 * s,
                    footer_font_px: 22.0 * s,
                }
            }
            VideoAspect::Square1x1 => {
                let s = w / 1080.0;
                let pad = 44.0 * s;
                let content_w = w - pad * 2.0;
                Self {
                    w,
                    h,
                    scale: s,
                    pad_l: pad,
                    pad_r: pad,
                    hud_y: 30.0 * s,
                    sub_y: 104.0 * s,
                    stage: BoxRect {
                        x: pad,
                        y: 144.0 * s,
                        w: content_w,
                        h: 636.0 * s,
                    },
                    wave: BoxRect {
                        x: pad,
                        y: 802.0 * s,
                        w: content_w,
                        h: 108.0 * s,
                    },
                    title_y: 928.0 * s,
                    subtitle_y: 978.0 * s,
                    footer_y: 1024.0 * s,
                    meter_segs: 18,
                    badge_h: 58.0 * s,
                    badge_w: 132.0 * s,
                    badge_font_px: 36.0 * s,
                    pill_font_px: 30.0 * s,
                    hud_meta_px: 25.0 * s,
                    sub_font_px: 23.0 * s,
                    title_font_px: 38.0 * s,
                    subtitle_font_px: 23.0 * s,
                    footer_font_px: 20.0 * s,
                }
            }
            VideoAspect::Landscape16x9 => {
                let s = h / 1080.0;
                let pad = 56.0 * s;
                let content_w = w - pad * 2.0;
                Self {
                    w,
                    h,
                    scale: s,
                    pad_l: pad,
                    pad_r: pad,
                    hud_y: 30.0 * s,
                    sub_y: 104.0 * s,
                    stage: BoxRect {
                        x: pad,
                        y: 144.0 * s,
                        w: content_w,
                        h: 644.0 * s,
                    },
                    wave: BoxRect {
                        x: pad,
                        y: 810.0 * s,
                        w: content_w,
                        h: 106.0 * s,
                    },
                    title_y: 934.0 * s,
                    subtitle_y: 984.0 * s,
                    footer_y: 1026.0 * s,
                    meter_segs: 18,
                    badge_h: 58.0 * s,
                    badge_w: 132.0 * s,
                    badge_font_px: 36.0 * s,
                    pill_font_px: 30.0 * s,
                    hud_meta_px: 25.0 * s,
                    sub_font_px: 23.0 * s,
                    title_font_px: 40.0 * s,
                    subtitle_font_px: 24.0 * s,
                    footer_font_px: 20.0 * s,
                }
            }
        }
    }
}

/// Text and badge metadata displayed on the static base chassis.
#[derive(Debug, Clone)]
pub struct VideoFrameMetadata {
    pub title: String,
    pub subtitle: String,
    pub badge_label: String,
    pub target_lufs: Option<f32>,
    pub true_peak_dbtp: Option<f32>,
    pub footer_spec: String,
}

/// Precomputed per-frame audio analysis features for smooth 2D animation.
#[derive(Clone)]
pub struct FrameAnalysis {
    pub spectrum: [f32; 64],
    pub mid_spec: [f32; 48],
    pub side_spec: [f32; 48],
    pub osc_l: [f32; 160],
    pub osc_r: [f32; 160],
    pub gonio: [(f32, f32); 180],
    pub rms: f32,
    pub bass: f32,
    pub transient: f32,
    pub correlation: f32,
}

/// Reusable state for rendering all frames of a single MP4 clip.
pub struct VideoRenderer {
    base: Pixmap,
    layout: VideoLayout,
    style: ResolvedVideoStyle,
    accent: Rgb,
    fps: u32,
    total_frames: usize,
    analyses: Vec<FrameAnalysis>,
    wave_peaks: [f32; WAVE_BUCKETS],
    wave_rms: [f32; WAVE_BUCKETS],
    font: Option<FontRef<'static>>,
}

/// Parameters controlling [`VideoRenderer::new`].
pub(crate) struct VideoRenderSpec<'a> {
    pub width: u32,
    pub height: u32,
    pub aspect: VideoAspect,
    pub style: ResolvedVideoStyle,
    pub label: ExportLabel,
    pub fps: u32,
    pub sample_rate: u32,
    pub meta: &'a VideoFrameMetadata,
}

impl VideoRenderer {
    /// Analyzes the audio buffer in parallel and caches the static base `Pixmap`.
    pub(crate) fn new(
        left: &[f32],
        right: &[f32],
        spec: VideoRenderSpec<'_>,
    ) -> Option<Self> {
        let n = left.len().min(right.len());
        let duration_sec = if spec.sample_rate > 0 {
            n as f64 / f64::from(spec.sample_rate)
        } else {
            0.0
        };
        let total_frames = (duration_sec * f64::from(spec.fps.max(1)))
            .round()
            .max(1.0) as usize;

        let mut analyses: Vec<FrameAnalysis> = (0..total_frames)
            .into_par_iter()
            .map(|fi| analyze_frame(&left[..n], &right[..n], spec.sample_rate, fi, spec.fps.max(1)))
            .collect();

        // Smooth temporal ballistics + transient onset detector.
        let mut prev_rms = 0.0_f32;
        let mut prev_spec = [0.0_f32; 64];
        for a in &mut analyses {
            let onset = (a.rms - prev_rms * 0.92).max(0.0) * 4.5;
            a.transient = onset.clamp(0.0, 1.0);
            prev_rms = prev_rms * 0.72 + a.rms * 0.28;
            for (i, s) in a.spectrum.iter_mut().enumerate() {
                *s = if *s > prev_spec[i] {
                    prev_spec[i] * 0.25 + *s * 0.75
                } else {
                    prev_spec[i] * 0.78 + *s * 0.22
                };
                prev_spec[i] = *s;
            }
        }

        let (wave_peaks, wave_rms) = compute_waveform_buckets(&left[..n], &right[..n]);
        let layout = VideoLayout::new(spec.width, spec.height, spec.aspect);
        let accent = Rgb::from_label(spec.label);
        let font = bundled_font();
        let base = build_base_pixmap(&layout, spec.style, accent, spec.meta, font.as_ref())?;

        Some(Self {
            base,
            layout,
            style: spec.style,
            accent,
            fps: spec.fps.max(1),
            total_frames,
            analyses,
            wave_peaks,
            wave_rms,
            font,
        })
    }

    /// Total frame count scheduled for rendering.
    #[must_use]
    pub fn total_frames(&self) -> usize {
        self.total_frames
    }

    /// Renders a single frame index (`0..total_frames`) into an opaque premultiplied RGBA `Pixmap`.
    #[must_use]
    pub fn render_frame(&self, frame_index: usize) -> Pixmap {
        let fi = frame_index.min(self.total_frames.saturating_sub(1));
        let mut pm = self.base.clone();
        let a = &self.analyses[fi];
        let st = self.layout.stage;
        let ar = self.accent;
        let s = self.layout.scale;

        // Subtle transient bezel glow.
        if a.transient > 0.12 {
            let glow_a = ((a.transient * 130.0).min(150.0)) as u8;
            stroke_rect(&mut pm, st, Rgba::new(ar, glow_a), 3.5 * s);
        }

        match self.style {
            ResolvedVideoStyle::Ribbon => draw_ribbon(&mut pm, st, fi, &self.analyses, ar),
            ResolvedVideoStyle::Crt => draw_crt(&mut pm, st, fi, &self.analyses, ar),
            ResolvedVideoStyle::Terrain => draw_terrain(&mut pm, st, fi, &self.analyses, ar),
            ResolvedVideoStyle::Goniometer => draw_goniometer(&mut pm, st, a, ar),
            ResolvedVideoStyle::Mirror => draw_mirror(&mut pm, st, a, ar),
            ResolvedVideoStyle::NeutralScope => draw_neutral_scope(&mut pm, st, a, ar),
        }

        // Live top-right timecode + blinking status dot.
        let cur_sec = fi as f32 / self.fps as f32;
        let tot_sec = self.total_frames as f32 / self.fps as f32;
        let tc = format!("{} / {}", fmt_tc(cur_sec), fmt_tc(tot_sec));
        let right_edge = self.layout.w - self.layout.pad_r;
        let tc_px = self.layout.sub_font_px;
        let tc_w = self
            .font
            .as_ref()
            .map_or(220.0 * s, |font| measure_text_width(font, &tc, tc_px));
        let tc_x = right_edge - tc_w;
        if let Some(font) = &self.font {
            draw_text(
                &mut pm,
                font,
                &tc,
                tc_x,
                self.layout.sub_y,
                tc_px,
                Rgba::hex(0xD8, 0xDE, 0xE9, 0xFF),
            );
        }
        let blink_on = (fi / (self.fps as usize / 2).max(1)) % 2 == 0;
        let dot_sz = 12.0 * s;
        fill_rect(
            &mut pm,
            BoxRect {
                x: tc_x - dot_sz - 12.0 * s,
                y: self.layout.sub_y + (tc_px - dot_sz) * 0.55,
                w: dot_sz,
                h: dot_sz,
            },
            Rgba::new(ar, if blink_on { 0xFF } else { 0x44 }),
        );

        // Compact live LED level ladder on right edge of scope stage.
        draw_level_ladder(&mut pm, &self.layout, a.rms, ar);

        // Bottom dual-layer waveform scrubber + glowing playhead.
        draw_waveform_scrubber(
            &mut pm,
            self.layout.wave,
            &self.wave_peaks,
            &self.wave_rms,
            fi as f32 / self.total_frames.max(1) as f32,
            ar,
            s,
        );

        pm
    }

    /// Renders a contiguous slice of frames in parallel using `rayon`.
    #[must_use]
    pub fn render_batch(&self, start: usize, end: usize) -> Vec<Pixmap> {
        let clamped_end = end.min(self.total_frames);
        (start..clamped_end)
            .into_par_iter()
            .map(|fi| self.render_frame(fi))
            .collect()
    }
}

fn build_base_pixmap(
    layout: &VideoLayout,
    style: ResolvedVideoStyle,
    accent: Rgb,
    meta: &VideoFrameMetadata,
    font: Option<&FontRef<'_>>,
) -> Option<Pixmap> {
    let w = layout.w.round().max(1.0) as u32;
    let h = layout.h.round().max(1.0) as u32;
    let mut pm = Pixmap::new(w, h)?;
    let s = layout.scale;

    // 1. Matte industrial dark chassis (#111216).
    pm.fill(Color::from_rgba8(0x11, 0x12, 0x16, 0xFF));

    // Top accent glow strip.
    fill_rect(
        &mut pm,
        BoxRect {
            x: 0.0,
            y: 0.0,
            w: layout.w,
            h: 5.0 * s,
        },
        Rgba::new(accent, 0xFF),
    );
    fill_rect(
        &mut pm,
        BoxRect {
            x: 0.0,
            y: 5.0 * s,
            w: layout.w,
            h: 16.0 * s,
        },
        Rgba::new(accent, 0x22),
    );

    // 2. Main recessed scope stage.
    let st = layout.stage;
    fill_rect(&mut pm, st, Rgba::hex(0x16, 0x18, 0x1E, 0xFF));
    stroke_rect(&mut pm, st, Rgba::hex(0x2B, 0x30, 0x3B, 0xFF), 2.0 * s);

    // Subtle dot-matrix grid inside scope stage.
    let step = (44.0 * s).max(16.0);
    let mut gy = st.y + step * 0.8;
    while gy < st.y + st.h - 20.0 * s {
        let mut gx = st.x + step * 0.8;
        while gx < st.x + st.w - 20.0 * s {
            fill_rect(
                &mut pm,
                BoxRect {
                    x: gx,
                    y: gy,
                    w: 2.0 * s,
                    h: 2.0 * s,
                },
                Rgba::hex(0x36, 0x3C, 0x4A, 0x88),
            );
            gx += step;
        }
        gy += step;
    }

    // Precision crosshair hairlines.
    fill_rect(
        &mut pm,
        BoxRect {
            x: st.x + 14.0 * s,
            y: st.y + st.h * 0.5,
            w: st.w - 28.0 * s,
            h: 1.0,
        },
        Rgba::hex(0x2C, 0x32, 0x40, 0xAA),
    );
    fill_rect(
        &mut pm,
        BoxRect {
            x: st.x + st.w * 0.5,
            y: st.y + 14.0 * s,
            w: 1.0,
            h: st.h - 28.0 * s,
        },
        Rgba::hex(0x2C, 0x32, 0x40, 0xAA),
    );

    draw_corner_brackets(&mut pm, st, 22.0 * s, 3.0 * s, Rgba::new(accent, 0xCC));

    // 3. Top HUD: R/C badge + Flavor/Mode pill + LUFS/TP telemetry (omitted in RAW).
    let badge_w = layout.badge_w;
    let bh = layout.badge_h;
    fill_rect(
        &mut pm,
        BoxRect {
            x: layout.pad_l,
            y: layout.hud_y,
            w: badge_w,
            h: bh,
        },
        Rgba::hex(0x18, 0x1A, 0x21, 0xFF),
    );
    stroke_rect(
        &mut pm,
        BoxRect {
            x: layout.pad_l,
            y: layout.hud_y,
            w: badge_w,
            h: bh,
        },
        Rgba::hex(0x38, 0x3E, 0x4D, 0xFF),
        2.0 * s,
    );
    draw_line(
        &mut pm,
        (layout.pad_l + badge_w * 0.42, layout.hud_y + bh * 0.78),
        (layout.pad_l + badge_w * 0.58, layout.hud_y + bh * 0.22),
        4.5 * s,
        Rgba::new(accent, 0xFF),
    );

    let pill_x = layout.pad_l + badge_w + 18.0 * s;
    let pill_text_w = font.map_or(
        meta.badge_label.chars().count() as f32 * layout.pill_font_px * 0.62,
        |f| measure_text_width(f, &meta.badge_label, layout.pill_font_px),
    );
    let pill_w = pill_text_w + 68.0 * s;
    fill_rect(
        &mut pm,
        BoxRect {
            x: pill_x,
            y: layout.hud_y,
            w: pill_w,
            h: bh,
        },
        Rgba::new(accent, 0x26),
    );
    stroke_rect(
        &mut pm,
        BoxRect {
            x: pill_x,
            y: layout.hud_y,
            w: pill_w,
            h: bh,
        },
        Rgba::new(accent, 0xFF),
        2.5 * s,
    );
    let dot_sz = 12.0 * s;
    fill_rect(
        &mut pm,
        BoxRect {
            x: pill_x + 18.0 * s,
            y: layout.hud_y + (bh - dot_sz) * 0.5,
            w: dot_sz,
            h: dot_sz,
        },
        Rgba::new(accent, 0xFF),
    );

    if let Some(font) = font {
        let rc_y = layout.hud_y + (bh - layout.badge_font_px) * 0.42;
        draw_text(
            &mut pm,
            font,
            "R",
            layout.pad_l + badge_w * 0.16,
            rc_y,
            layout.badge_font_px,
            Rgba::hex(0xF0, 0xF2, 0xF6, 0xFF),
        );
        draw_text(
            &mut pm,
            font,
            "C",
            layout.pad_l + badge_w * 0.65,
            rc_y,
            layout.badge_font_px,
            Rgba::hex(0xF0, 0xF2, 0xF6, 0xFF),
        );
        draw_text(
            &mut pm,
            font,
            &meta.badge_label,
            pill_x + 44.0 * s,
            layout.hud_y + (bh - layout.pill_font_px) * 0.42,
            layout.pill_font_px,
            Rgba::hex(0xF6, 0xF7, 0xFA, 0xFF),
        );

        // LUFS & TP telemetry readout (omitted when target_lufs/true_peak_dbtp are None, i.e. RAW).
        let right_edge = layout.w - layout.pad_r;
        let meta_px = layout.hud_meta_px;
        if let Some(lufs) = meta.target_lufs {
            let lufs_txt = format!("INT {lufs:.1} LUFS");
            let lufs_w = measure_text_width(font, &lufs_txt, meta_px);
            draw_text(
                &mut pm,
                font,
                &lufs_txt,
                right_edge - lufs_w,
                layout.hud_y + 2.0 * s,
                meta_px,
                Rgba::hex(0xC8, 0xCE, 0xDB, 0xFF),
            );
        }
        if let Some(tp) = meta.true_peak_dbtp {
            let tp_txt = format!("TP  {tp:.1} dBTP");
            let tp_w = measure_text_width(font, &tp_txt, meta_px);
            draw_text(
                &mut pm,
                font,
                &tp_txt,
                right_edge - tp_w,
                layout.hud_y + meta_px + 6.0 * s,
                meta_px,
                Rgba::hex(0x84, 0x8C, 0x9E, 0xFF),
            );
        }

        // Mode subtitle strip above scope (truncated so it never collides with live timecode).
        let tc_reserve = measure_text_width(font, "00:00.00 / 00:00.00", layout.sub_font_px) + 48.0 * s;
        let sub_avail_w = (layout.stage.w - tc_reserve).max(160.0 * s);
        let max_mode_chars = (sub_avail_w / (layout.sub_font_px * 0.62)).floor() as usize;
        let mode_disp = truncate_ellipsis(style.subtitle(), max_mode_chars.max(12));
        draw_text(
            &mut pm,
            font,
            &mode_disp,
            layout.pad_l + 2.0 * s,
            layout.sub_y,
            layout.sub_font_px,
            Rgba::new(accent, 0xDD),
        );
    }

    // 4. Bottom waveform container + track title/subtitle + footer.
    fill_rect(&mut pm, layout.wave, Rgba::hex(0x16, 0x18, 0x1E, 0xFF));
    stroke_rect(
        &mut pm,
        layout.wave,
        Rgba::hex(0x2B, 0x30, 0x3B, 0xFF),
        1.5 * s,
    );

    if let Some(font) = font {
        let max_title_chars = ((layout.stage.w / (layout.title_font_px * 0.62)).floor() as usize).max(14);
        let title_disp = truncate_ellipsis(&meta.title.to_uppercase(), max_title_chars);
        draw_text(
            &mut pm,
            font,
            &title_disp,
            layout.pad_l + 2.0 * s,
            layout.title_y,
            layout.title_font_px,
            Rgba::hex(0xF4, 0xF6, 0xFA, 0xFF),
        );
        let max_sub_chars = ((layout.stage.w / (layout.subtitle_font_px * 0.62)).floor() as usize).max(18);
        let sub_disp = truncate_ellipsis(&meta.subtitle.to_uppercase(), max_sub_chars);
        draw_text(
            &mut pm,
            font,
            &sub_disp,
            layout.pad_l + 2.0 * s,
            layout.subtitle_y,
            layout.subtitle_font_px,
            Rgba::hex(0x8A, 0x92, 0xA4, 0xFF),
        );
        draw_text(
            &mut pm,
            font,
            "SIGNAL // TELEMETRY",
            layout.pad_l + 2.0 * s,
            layout.footer_y,
            layout.footer_font_px,
            Rgba::hex(0x55, 0x5D, 0x6E, 0xFF),
        );
        let right_edge = layout.w - layout.pad_r;
        let spec_w = measure_text_width(font, &meta.footer_spec, layout.footer_font_px);
        draw_text(
            &mut pm,
            font,
            &meta.footer_spec,
            (right_edge - spec_w).max(layout.pad_l + 260.0 * s),
            layout.footer_y,
            layout.footer_font_px,
            Rgba::hex(0x55, 0x5D, 0x6E, 0xFF),
        );
    }

    Some(pm)
}

fn truncate_ellipsis(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
}

fn draw_level_ladder(pm: &mut Pixmap, layout: &VideoLayout, rms: f32, accent: Rgb) {
    let s = layout.scale;
    let st = layout.stage;
    let segs = layout.meter_segs;
    let meter_w = 10.0 * s;
    let meter_x = st.x + st.w - 26.0 * s;
    let total_h = st.h - 80.0 * s;
    let seg_pitch = total_h / segs as f32;
    let seg_h = (seg_pitch * 0.68).max(2.0);
    let db = 20.0 * rms.max(1e-5).log10();
    let norm = ((db + 42.0) / 42.0).clamp(0.0, 1.0);
    let lit = (norm * segs as f32).round() as usize;

    for idx in 0..segs {
        let from_bottom = segs - 1 - idx;
        let sy = st.y + 40.0 * s + idx as f32 * seg_pitch;
        let color = if from_bottom < lit {
            if from_bottom >= segs.saturating_sub(3) {
                Rgba::hex(0xFF, 0x4D, 0x4F, 0xEE)
            } else {
                Rgba::new(accent, 0xEE)
            }
        } else {
            Rgba::hex(0x26, 0x2B, 0x36, 0xAA)
        };
        fill_rect(
            pm,
            BoxRect {
                x: meter_x,
                y: sy,
                w: meter_w,
                h: seg_h,
            },
            color,
        );
    }
}

fn draw_waveform_scrubber(
    pm: &mut Pixmap,
    wave: BoxRect,
    peaks: &[f32; WAVE_BUCKETS],
    rms: &[f32; WAVE_BUCKETS],
    progress: f32,
    accent: Rgb,
    s: f32,
) {
    let wx0 = wave.x + 20.0 * s;
    let ww = wave.w - 40.0 * s;
    let wy_mid = wave.y + wave.h * 0.5;
    let max_half = wave.h * 0.40;
    let step_w = ww / WAVE_BUCKETS as f32;
    let bar_w = (step_w * 0.68).max(1.5);
    let playhead_x = wx0 + progress.clamp(0.0, 1.0) * ww;

    for b in 0..WAVE_BUCKETS {
        let bx = wx0 + b as f32 * step_w;
        let played = bx + bar_w * 0.5 <= playhead_x;
        let pk_h = (peaks[b] * max_half).max(1.5);
        let rms_h = (rms[b] * max_half).max(1.0).min(pk_h);
        let (pk_col, rms_col) = if played {
            (Rgba::new(accent, 0x58), Rgba::new(accent, 0xEE))
        } else {
            (
                Rgba::hex(0x4E, 0x56, 0x68, 0x55),
                Rgba::hex(0x6A, 0x73, 0x87, 0x99),
            )
        };
        fill_rect(
            pm,
            BoxRect {
                x: bx,
                y: wy_mid - pk_h,
                w: bar_w,
                h: pk_h * 2.0,
            },
            pk_col,
        );
        fill_rect(
            pm,
            BoxRect {
                x: bx,
                y: wy_mid - rms_h,
                w: bar_w,
                h: rms_h * 2.0,
            },
            rms_col,
        );
    }

    // Glowing playhead line.
    fill_rect(
        pm,
        BoxRect {
            x: playhead_x - 4.0 * s,
            y: wave.y + 2.0,
            w: 8.0 * s,
            h: wave.h - 4.0,
        },
        Rgba::new(accent, 0x44),
    );
    fill_rect(
        pm,
        BoxRect {
            x: playhead_x - 1.5 * s,
            y: wave.y + 2.0,
            w: (3.0 * s).max(2.0),
            h: wave.h - 4.0,
        },
        Rgba::hex(0xFF, 0xFF, 0xFF, 0xFF),
    );
}

/// SWISS 71 — Hysteresis Ribbon with 4-frame phosphor trail + dual spinning tape-reel hubs.
fn draw_ribbon(pm: &mut Pixmap, st: BoxRect, fi: usize, analyses: &[FrameAnalysis], ar: Rgb) {
    let a = &analyses[fi];
    let min_dim = st.w.min(st.h);
    let reel_y = st.y + st.h * 0.25;
    let reel_r = min_dim * 0.115 + a.bass * min_dim * 0.012;
    let angle = fi as f32 * 0.085;
    let rx_l = st.x + st.w * 0.30;
    let rx_r = st.x + st.w * 0.70;
    for rx in [rx_l, rx_r] {
        stroke_circle(pm, rx, reel_y, reel_r, 3.0, Rgba::new(ar, 0x99));
        stroke_circle(
            pm,
            rx,
            reel_y,
            reel_r * 0.36,
            2.2,
            Rgba::hex(0xD8, 0xDE, 0xE9, 0xCC),
        );
        for spoke in 0..3 {
            let ang = angle + spoke as f32 * (TAU / 3.0);
            let p1 = (rx + ang.cos() * (reel_r * 0.38), reel_y + ang.sin() * (reel_r * 0.38));
            let p2 = (rx + ang.cos() * (reel_r * 0.94), reel_y + ang.sin() * (reel_r * 0.94));
            draw_line(pm, p1, p2, 2.8, Rgba::new(ar, 0xCC));
        }
    }
    draw_line(
        pm,
        (rx_l, reel_y + reel_r),
        (rx_r, reel_y + reel_r),
        2.0,
        Rgba::new(ar, 0x66),
    );

    let mid_y = st.y + st.h * 0.66;
    let x0 = st.x + st.w * 0.05;
    let w = st.w * 0.87;
    let amp = st.h * 0.22;

    for trail in (0..4).rev() {
        let fa = &analyses[fi.saturating_sub(trail)];
        let alpha_scale = [1.0_f32, 0.45, 0.22, 0.10][trail];
        let mut pb_l = PathBuilder::new();
        let mut pb_r = PathBuilder::new();
        let pts = fa.osc_l.len();
        for i in 0..pts {
            let t = i as f32 / (pts - 1) as f32;
            let x = x0 + t * w;
            let env = (t * PI).sin().max(0.0).powf(0.55);
            let yl = mid_y - fa.osc_l[i] * amp * env - st.h * 0.025;
            let yr = mid_y + fa.osc_r[i] * amp * env + st.h * 0.025;
            if i == 0 {
                pb_l.move_to(x, yl);
                pb_r.move_to(x, yr);
            } else {
                pb_l.line_to(x, yl);
                pb_r.line_to(x, yr);
            }
        }
        if let Some(p) = pb_l.finish() {
            stroke_path(
                pm,
                &p,
                if trail == 0 { 4.0 } else { 2.5 },
                Rgba::new(ar, (235.0 * alpha_scale) as u8),
            );
        }
        if let Some(p) = pb_r.finish() {
            stroke_path(
                pm,
                &p,
                if trail == 0 { 3.5 } else { 2.0 },
                Rgba::hex(0xF5, 0xD0, 0xE0, (190.0 * alpha_scale) as u8),
            );
        }
    }
}

/// TUBE 60 — Phosphor CRT Oscilloscope + breathing concentric harmonic halos.
fn draw_crt(pm: &mut Pixmap, st: BoxRect, fi: usize, analyses: &[FrameAnalysis], ar: Rgb) {
    let a = &analyses[fi];
    let cx = st.x + st.w * 0.5;
    let cy = st.y + st.h * 0.5;
    let min_dim = st.w.min(st.h);

    for ring in 0..5 {
        let base_r = min_dim * (0.12 + ring as f32 * 0.085);
        let band = a.spectrum[(ring * 10 + 3).min(63)];
        let r = base_r + band * min_dim * 0.055 + a.bass * min_dim * 0.02;
        let alpha = (40.0 + band * 140.0).min(180.0) as u8;
        stroke_circle(pm, cx, cy, r, 1.8 + band * 2.5, Rgba::new(ar, alpha));
    }

    let x0 = st.x + st.w * 0.05;
    let w = st.w * 0.87;
    let amp = st.h * 0.30;
    for trail in (0..3).rev() {
        let fa = &analyses[fi.saturating_sub(trail)];
        let mut pb = PathBuilder::new();
        let pts = fa.osc_l.len();
        for i in 0..pts {
            let t = i as f32 / (pts - 1) as f32;
            let x = x0 + t * w;
            let env = (t * PI).sin().max(0.0).powf(0.4);
            let s = 0.5 * (fa.osc_l[i] + fa.osc_r[i]);
            let y = cy - s * amp * env;
            if i == 0 {
                pb.move_to(x, y);
            } else {
                pb.line_to(x, y);
            }
        }
        if let Some(path) = pb.finish() {
            if trail == 0 {
                stroke_path(pm, &path, 14.0, Rgba::new(ar, 0x26));
                stroke_path(pm, &path, 7.5, Rgba::new(ar, 0x66));
                stroke_path(pm, &path, 3.0, Rgba::hex(0xF0, 0xFF, 0xE0, 0xFF));
            } else {
                let al = if trail == 1 { 0x44 } else { 0x1E };
                stroke_path(pm, &path, 3.8, Rgba::new(ar, al));
            }
        }
    }
}

/// BRIT 70 — 3D Perspective Flux Terrain (scrolling FFT ridge waterfall).
fn draw_terrain(pm: &mut Pixmap, st: BoxRect, fi: usize, analyses: &[FrameAnalysis], ar: Rgb) {
    let slices = 22usize;
    let cx = st.x + st.w * 0.5;
    let horizon_y = st.y + st.h * 0.19;
    let near_y = st.y + st.h * 0.90;

    for depth in (0..slices).rev() {
        let hist_idx = fi.saturating_sub(depth * 2);
        let fa = &analyses[hist_idx];
        let z = 1.0 - (depth as f32 / (slices - 1) as f32);
        let z_curve = z.max(0.0).powf(1.55);
        let base_y = horizon_y + z_curve * (near_y - horizon_y);
        let row_w = st.w * (0.34 + 0.55 * z_curve);
        let height_scale = st.h * (0.045 + 0.21 * z_curve);

        let mut ridge = PathBuilder::new();
        let mut fill = PathBuilder::new();
        let bins = fa.spectrum.len();
        for (b, &spec_val) in fa.spectrum.iter().enumerate() {
            let t = b as f32 / (bins - 1) as f32;
            let x = cx + (t - 0.5) * row_w;
            let edge_taper = (t * PI).sin().max(0.0).powf(0.45);
            let y = base_y - spec_val * height_scale * edge_taper;
            if b == 0 {
                ridge.move_to(x, y);
                fill.move_to(x, base_y + st.h * 0.05);
                fill.line_to(x, y);
            } else {
                ridge.line_to(x, y);
                fill.line_to(x, y);
            }
        }
        fill.line_to(cx + 0.5 * row_w, base_y + st.h * 0.05);
        fill.close();

        if let Some(fp) = fill.finish() {
            fill_path(pm, &fp, Rgba::hex(0x16, 0x18, 0x1E, 0xEE));
        }
        if let Some(rp) = ridge.finish() {
            let alpha = (48.0 + 207.0 * z_curve) as u8;
            let width = 1.2 + 2.4 * z_curve;
            if depth == 0 {
                stroke_path(pm, &rp, 8.5, Rgba::new(ar, 0x3A));
                stroke_path(pm, &rp, 3.2, Rgba::hex(0xE6, 0xF2, 0xFF, 0xFF));
            } else {
                stroke_path(pm, &rp, width, Rgba::new(ar, alpha));
            }
        }
    }
}

/// US 2520 — Vector Goniometer (L/R X-Y phase cloud) + 64-band Polar RTA ring.
fn draw_goniometer(pm: &mut Pixmap, st: BoxRect, a: &FrameAnalysis, ar: Rgb) {
    let cx = st.x + st.w * 0.5;
    let cy = st.y + st.h * 0.5;
    let min_dim = st.w.min(st.h);
    let inner_r = min_dim * 0.245;
    let max_bar = min_dim * 0.195;

    stroke_circle(pm, cx, cy, inner_r, 2.0, Rgba::hex(0x30, 0x37, 0x46, 0xCC));
    stroke_circle(
        pm,
        cx,
        cy,
        inner_r * 0.5,
        1.2,
        Rgba::hex(0x26, 0x2C, 0x38, 0xAA),
    );
    let diag = inner_r * FRAC_1_SQRT_2;
    draw_line(
        pm,
        (cx - diag, cy - diag),
        (cx + diag, cy + diag),
        1.2,
        Rgba::hex(0x2D, 0x35, 0x44, 0xAA),
    );
    draw_line(
        pm,
        (cx - diag, cy + diag),
        (cx + diag, cy - diag),
        1.2,
        Rgba::hex(0x2D, 0x35, 0x44, 0xAA),
    );

    let bins = a.spectrum.len();
    for (i, &val) in a.spectrum.iter().enumerate() {
        let ang = (i as f32 / bins as f32) * TAU - FRAC_PI_2;
        let len = 6.0 + val * max_bar;
        let x1 = cx + ang.cos() * (inner_r + 6.0);
        let y1 = cy + ang.sin() * (inner_r + 6.0);
        let x2 = cx + ang.cos() * (inner_r + 6.0 + len);
        let y2 = cy + ang.sin() * (inner_r + 6.0 + len);
        draw_line(pm, (x1, y1), (x2, y2), (min_dim * 0.006).max(3.0), Rgba::new(ar, 0xDD));
        let px = cx + ang.cos() * (inner_r + 12.0 + len);
        let py = cy + ang.sin() * (inner_r + 12.0 + len);
        fill_rect(
            pm,
            BoxRect {
                x: px - 2.2,
                y: py - 2.2,
                w: 4.4,
                h: 4.4,
            },
            Rgba::hex(0xE6, 0xFB, 0xFF, 0xFF),
        );
    }

    let mut pb = PathBuilder::new();
    let scale = inner_r * 0.88;
    for (i, &(l, r)) in a.gonio.iter().enumerate() {
        let mid = ((l + r) * FRAC_1_SQRT_2 * 1.45).tanh();
        let side = ((l - r) * FRAC_1_SQRT_2 * 2.2).tanh();
        let px = cx + side * scale;
        let py = cy - mid * scale;
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    if let Some(path) = pb.finish() {
        stroke_path(pm, &path, 5.5, Rgba::new(ar, 0x35));
        stroke_path(pm, &path, 2.0, Rgba::hex(0xD8, 0xFA, 0xFF, 0xEE));
    }
}

/// VCA BUS — Symmetrical M/S Split-Horizon Mirror Spectrum + Stereo Width Arcs.
fn draw_mirror(pm: &mut Pixmap, st: BoxRect, a: &FrameAnalysis, ar: Rgb) {
    let cx = st.x + st.w * 0.5;
    let cy = st.y + st.h * 0.5;
    let x0 = st.x + st.w * 0.06;
    let w = st.w * 0.85;
    let bins = a.mid_spec.len();
    let step = w / bins as f32;
    let bar_w = (step * 0.64).max(3.0);
    let max_h = st.h * 0.34;
    let min_dim = st.w.min(st.h);

    let spread = (1.0 - a.correlation.clamp(-1.0, 1.0)) * 0.5;
    for ring in 0..3 {
        let r = min_dim * (0.16 + ring as f32 * 0.095) + spread * min_dim * 0.075;
        stroke_circle(pm, cx, cy, r, 1.5, Rgba::new(ar, (35 + ring * 20) as u8));
    }

    for i in 0..bins {
        let bx = x0 + i as f32 * step;
        let mh = (a.mid_spec[i] * max_h).max(3.0);
        let sh_bar = (a.side_spec[i] * max_h * 0.85).max(2.5);

        fill_rect(
            pm,
            BoxRect {
                x: bx,
                y: cy - mh - 4.0,
                w: bar_w,
                h: mh,
            },
            Rgba::new(ar, 0xDD),
        );
        fill_rect(
            pm,
            BoxRect {
                x: bx,
                y: cy - mh - 9.0,
                w: bar_w,
                h: 2.5,
            },
            Rgba::hex(0xF5, 0xE8, 0xFF, 0xEE),
        );
        fill_rect(
            pm,
            BoxRect {
                x: bx,
                y: cy + 4.0,
                w: bar_w,
                h: sh_bar,
            },
            Rgba::hex(0xC8, 0x9B, 0xFF, 0x99),
        );
        fill_rect(
            pm,
            BoxRect {
                x: bx,
                y: cy + 4.0 + sh_bar + 3.0,
                w: bar_w,
                h: 2.5,
            },
            Rgba::new(ar, 0xAA),
        );
    }

    fill_rect(
        pm,
        BoxRect {
            x: x0,
            y: cy - 1.5,
            w,
            h: 3.0,
        },
        Rgba::hex(0xF2, 0xE8, 0xFF, 0xCC),
    );
}

/// Neutral reference scope used when `style == auto` and bypass is `MATCH` or `RAW`.
fn draw_neutral_scope(pm: &mut Pixmap, st: BoxRect, a: &FrameAnalysis, ar: Rgb) {
    let x0 = st.x + st.w * 0.05;
    let w = st.w * 0.87;
    let mid_y = st.y + st.h * 0.42;
    let amp = st.h * 0.25;

    let mut pb_l = PathBuilder::new();
    let mut pb_r = PathBuilder::new();
    let pts = a.osc_l.len();
    for i in 0..pts {
        let t = i as f32 / (pts - 1) as f32;
        let x = x0 + t * w;
        let env = (t * PI).sin().max(0.0).powf(0.4);
        let yl = mid_y - a.osc_l[i] * amp * env;
        let yr = mid_y - a.osc_r[i] * amp * env;
        if i == 0 {
            pb_l.move_to(x, yl);
            pb_r.move_to(x, yr);
        } else {
            pb_l.line_to(x, yl);
            pb_r.line_to(x, yr);
        }
    }
    if let Some(pl) = pb_l.finish() {
        stroke_path(pm, &pl, 3.0, Rgba::new(ar, 0xEE));
    }
    if let Some(pr) = pb_r.finish() {
        stroke_path(pm, &pr, 2.2, Rgba::hex(0xD8, 0xDE, 0xE9, 0xAA));
    }

    // Compact lower bar display.
    let bar_base_y = st.y + st.h * 0.88;
    let max_bar_h = st.h * 0.22;
    let bins = a.spectrum.len();
    let step = w / bins as f32;
    let bw = (step * 0.65).max(2.0);
    for (i, &val) in a.spectrum.iter().enumerate() {
        let bh = (val * max_bar_h).max(2.0);
        fill_rect(
            pm,
            BoxRect {
                x: x0 + i as f32 * step,
                y: bar_base_y - bh,
                w: bw,
                h: bh,
            },
            Rgba::new(ar, 0xAA),
        );
    }
}

fn compute_waveform_buckets(
    left: &[f32],
    right: &[f32],
) -> ([f32; WAVE_BUCKETS], [f32; WAVE_BUCKETS]) {
    let mut peaks = [0.0_f32; WAVE_BUCKETS];
    let mut rms = [0.0_f32; WAVE_BUCKETS];
    let n = left.len().min(right.len());
    if n == 0 {
        return (peaks, rms);
    }
    for b in 0..WAVE_BUCKETS {
        let s0 = (b * n) / WAVE_BUCKETS;
        let s1 = (((b + 1) * n) / WAVE_BUCKETS).max(s0 + 1).min(n);
        let mut pk = 0.0_f32;
        let mut sq = 0.0_f64;
        for i in s0..s1 {
            let v = 0.5 * (left[i].abs() + right[i].abs());
            if v.is_finite() {
                pk = pk.max(v);
                sq += f64::from(v) * f64::from(v);
            }
        }
        peaks[b] = pk.clamp(0.0, 1.0);
        rms[b] = (sq / (s1 - s0).max(1) as f64).sqrt() as f32;
    }
    (peaks, rms)
}

fn analyze_frame(left: &[f32], right: &[f32], sr: u32, fi: usize, fps: u32) -> FrameAnalysis {
    const FFT_N: usize = 2048;
    let center = ((fi as f64 / f64::from(fps)) * f64::from(sr)).round() as usize;
    let half = FFT_N / 2;
    let n = left.len().min(right.len());

    let mut re = [0.0_f32; FFT_N];
    let mut im = [0.0_f32; FFT_N];
    let mut re_s = [0.0_f32; FFT_N];
    let mut im_s = [0.0_f32; FFT_N];

    let mut sum_sq = 0.0_f32;
    let mut sum_lr = 0.0_f32;
    let mut sum_ll = 0.0_f32;
    let mut sum_rr = 0.0_f32;

    for i in 0..FFT_N {
        let idx = (center + i).saturating_sub(half);
        let (l, r) = if idx < n {
            (left[idx], right[idx])
        } else {
            (0.0, 0.0)
        };
        let win = 0.5 - 0.5 * (TAU * i as f32 / (FFT_N - 1) as f32).cos();
        let mid = 0.5 * (l + r);
        let side = 0.5 * (l - r);
        re[i] = mid * win;
        re_s[i] = side * win;
        sum_sq += mid * mid;
        sum_lr += l * r;
        sum_ll += l * l;
        sum_rr += r * r;
    }

    fft_in_place(&mut re, &mut im);
    fft_in_place(&mut re_s, &mut im_s);

    let mut spectrum = [0.0_f32; 64];
    let mut mid_spec = [0.0_f32; 48];
    let mut side_spec = [0.0_f32; 48];
    if sr > 0 {
        fill_log_bands(&re, &im, sr, &mut spectrum);
        fill_log_bands(&re, &im, sr, &mut mid_spec);
        fill_log_bands(&re_s, &im_s, sr, &mut side_spec);
    }

    let mut osc_l = [0.0_f32; 160];
    let mut osc_r = [0.0_f32; 160];
    let stride = 4usize;
    for i in 0..osc_l.len() {
        let idx = (center + i * stride).saturating_sub((osc_l.len() * stride) / 2);
        if idx < n {
            osc_l[i] = left[idx];
            osc_r[i] = right[idx];
        }
    }

    let mut gonio = [(0.0_f32, 0.0_f32); 180];
    for i in 0..gonio.len() {
        let idx = (center + i * 3).saturating_sub((gonio.len() * 3) / 2);
        if idx < n {
            gonio[i] = (left[idx], right[idx]);
        }
    }

    let bass = spectrum[0..8].iter().sum::<f32>() / 8.0;
    let denom = (sum_ll * sum_rr).sqrt().max(1e-9);
    let correlation = (sum_lr / denom).clamp(-1.0, 1.0);

    FrameAnalysis {
        spectrum,
        mid_spec,
        side_spec,
        osc_l,
        osc_r,
        gonio,
        rms: (sum_sq / FFT_N as f32).sqrt(),
        bass,
        transient: 0.0,
        correlation,
    }
}

fn fill_log_bands(re: &[f32], im: &[f32], sr: u32, out: &mut [f32]) {
    let fft_n = re.len();
    let max_bin = fft_n / 2;
    let f_min = 32.0_f32;
    let f_max = (sr as f32 * 0.45).min(18_000.0).max(f_min * 2.0);
    let nb = out.len();
    for (b, slot) in out.iter_mut().enumerate() {
        let t0 = b as f32 / nb as f32;
        let t1 = (b + 1) as f32 / nb as f32;
        let hz0 = f_min * (f_max / f_min).powf(t0);
        let hz1 = f_min * (f_max / f_min).powf(t1);
        let k0 = ((hz0 * fft_n as f32 / sr as f32).floor() as usize).clamp(1, max_bin - 1);
        let k1 = ((hz1 * fft_n as f32 / sr as f32).ceil() as usize).clamp(k0 + 1, max_bin);
        let mut mag_sq = 0.0_f32;
        for k in k0..k1 {
            mag_sq += re[k] * re[k] + im[k] * im[k];
        }
        let rms_mag = (mag_sq / (k1 - k0) as f32).sqrt() / (fft_n as f32 * 0.25);
        let center_hz = (hz0 * hz1).sqrt();
        let tilt_db = 3.0 * (center_hz / 100.0).max(0.25).log2();
        let db = 20.0 * rms_mag.max(1e-6).log10() + tilt_db;
        *slot = ((db + 54.0) / 48.0).clamp(0.0, 1.0);
    }
}

fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let ang = -TAU / len as f32;
        let wlen_r = ang.cos();
        let wlen_i = ang.sin();
        for i in (0..n).step_by(len) {
            let mut wr = 1.0_f32;
            let mut wi = 0.0_f32;
            for k in 0..(len / 2) {
                let u_r = re[i + k];
                let u_i = im[i + k];
                let v_r = re[i + k + len / 2] * wr - im[i + k + len / 2] * wi;
                let v_i = re[i + k + len / 2] * wi + im[i + k + len / 2] * wr;
                re[i + k] = u_r + v_r;
                im[i + k] = u_i + v_i;
                re[i + k + len / 2] = u_r - v_r;
                im[i + k + len / 2] = u_i - v_i;
                let nwr = wr * wlen_r - wi * wlen_i;
                wi = wr * wlen_i + wi * wlen_r;
                wr = nwr;
            }
        }
        len <<= 1;
    }
}

fn fmt_tc(sec: f32) -> String {
    let mins = (sec / 60.0).floor() as u32;
    let rem = sec - mins as f32 * 60.0;
    format!("{mins:02}:{rem:05.2}")
}

fn fill_rect(pm: &mut Pixmap, r: BoxRect, col: Rgba) {
    if !r.x.is_finite() || !r.y.is_finite() || !r.w.is_finite() || !r.h.is_finite() {
        return;
    }
    if r.w <= 0.0 || r.h <= 0.0 {
        return;
    }
    // Avoid tiny-skia 0.11 hairline_aa::fill_dot8 assertion panic on sub-pixel / fractional 1px rects.
    let (x, y, w, h) = if r.w < 1.5 || r.h < 1.5 {
        (r.x.floor(), r.y.floor(), r.w.max(1.0).round(), r.h.max(1.0).round())
    } else {
        (r.x, r.y, r.w, r.h)
    };
    let Some(rect) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(col.0, col.1, col.2, col.3);
    paint.anti_alias = false;
    pm.fill_rect(rect, &paint, Transform::identity(), None);
}

fn stroke_rect(pm: &mut Pixmap, r: BoxRect, col: Rgba, width: f32) {
    let Some(rect) = Rect::from_xywh(r.x, r.y, r.w, r.h) else {
        return;
    };
    let path = PathBuilder::from_rect(rect);
    stroke_path(pm, &path, width, col);
}

fn draw_line(pm: &mut Pixmap, p1: (f32, f32), p2: (f32, f32), width: f32, col: Rgba) {
    let mut pb = PathBuilder::new();
    pb.move_to(p1.0, p1.1);
    pb.line_to(p2.0, p2.1);
    if let Some(p) = pb.finish() {
        stroke_path(pm, &p, width, col);
    }
}

fn stroke_circle(pm: &mut Pixmap, cx: f32, cy: f32, radius: f32, width: f32, col: Rgba) {
    if let Some(p) = PathBuilder::from_circle(cx, cy, radius) {
        stroke_path(pm, &p, width, col);
    }
}

fn stroke_path(pm: &mut Pixmap, path: &Path, width: f32, col: Rgba) {
    let mut paint = Paint::default();
    paint.set_color_rgba8(col.0, col.1, col.2, col.3);
    paint.anti_alias = true;
    let stroke = Stroke {
        // Clamp >= 1.0 to avoid tiny-skia 0.11's hairline_aa assertion panic at small scales.
        width: width.max(1.0),
        ..Stroke::default()
    };
    pm.stroke_path(path, &paint, &stroke, Transform::identity(), None);
}

fn fill_path(pm: &mut Pixmap, path: &Path, col: Rgba) {
    let mut paint = Paint::default();
    paint.set_color_rgba8(col.0, col.1, col.2, col.3);
    paint.anti_alias = true;
    pm.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
}

fn draw_corner_brackets(pm: &mut Pixmap, b: BoxRect, len: f32, t: f32, col: Rgba) {
    let rects = [
        BoxRect { x: b.x, y: b.y, w: len, h: t },
        BoxRect { x: b.x, y: b.y, w: t, h: len },
        BoxRect { x: b.x + b.w - len, y: b.y, w: len, h: t },
        BoxRect { x: b.x + b.w - t, y: b.y, w: t, h: len },
        BoxRect { x: b.x, y: b.y + b.h - t, w: len, h: t },
        BoxRect { x: b.x, y: b.y + b.h - len, w: t, h: len },
        BoxRect { x: b.x + b.w - len, y: b.y + b.h - t, w: len, h: t },
        BoxRect { x: b.x + b.w - t, y: b.y + b.h - len, w: t, h: len },
    ];
    for r in rects {
        fill_rect(pm, r, col);
    }
}

fn measure_text_width(font: &FontRef<'_>, text: &str, px: f32) -> f32 {
    let scale = PxScale::from(px.max(6.0));
    let scaled = font.as_scaled(scale);
    let mut width = 0.0_f32;
    let mut prev_id = None;
    for ch in text.chars() {
        let gid = font.glyph_id(ch);
        if let Some(prev) = prev_id {
            width += scaled.kern(prev, gid);
        }
        prev_id = Some(gid);
        width += scaled.h_advance(gid);
    }
    width
}

fn draw_text(
    pm: &mut Pixmap,
    font: &FontRef<'_>,
    text: &str,
    x: f32,
    y: f32,
    px: f32,
    col: Rgba,
) {
    let scale = PxScale::from(px.max(6.0));
    let scaled = font.as_scaled(scale);
    let baseline = y + scaled.ascent();
    let mut cursor_x = x;
    let pw = pm.width() as i32;
    let ph = pm.height() as i32;
    let data = pm.data_mut();
    let alpha_global = f32::from(col.3) / 255.0;

    let mut prev_id = None;
    for ch in text.chars() {
        let gid = font.glyph_id(ch);
        if let Some(prev) = prev_id {
            cursor_x += scaled.kern(prev, gid);
        }
        prev_id = Some(gid);

        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(cursor_x, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let ox = bounds.min.x.floor() as i32;
            let oy = bounds.min.y.floor() as i32;
            outlined.draw(|gx, gy, cov| {
                let px_x = ox + gx as i32;
                let px_y = oy + gy as i32;
                if px_x < 0 || px_y < 0 || px_x >= pw || px_y >= ph {
                    return;
                }
                let src_a = (cov * alpha_global).clamp(0.0, 1.0);
                if src_a <= 0.002 {
                    return;
                }
                let idx = ((px_y * pw + px_x) * 4) as usize;
                let inv = 1.0 - src_a;
                data[idx] = (f32::from(col.0) * src_a + f32::from(data[idx]) * inv).round() as u8;
                data[idx + 1] =
                    (f32::from(col.1) * src_a + f32::from(data[idx + 1]) * inv).round() as u8;
                data[idx + 2] =
                    (f32::from(col.2) * src_a + f32::from(data[idx + 2]) * inv).round() as u8;
                data[idx + 3] = 0xFF;
            });
        }
        cursor_x += scaled.h_advance(gid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_meta(badge: &str, raw: bool) -> VideoFrameMetadata {
        VideoFrameMetadata {
            title: "Late Night Rehearsal".to_owned(),
            subtitle: "Test Artist  ·  2026-12-31".to_owned(),
            badge_label: badge.to_owned(),
            target_lufs: if raw { None } else { Some(-14.0) },
            true_peak_dbtp: if raw { None } else { Some(-1.5) },
            footer_spec: "48KHZ · 30 FPS · H.264".to_owned(),
        }
    }

    #[test]
    fn resolve_video_style_auto_maps_all_flavors_and_bypass() {
        assert_eq!(
            ResolvedVideoStyle::resolve(VideoStyle::Auto, ExportLabel::Flavor(FlavorEngine::Swiss71, -14.0)),
            ResolvedVideoStyle::Ribbon
        );
        assert_eq!(
            ResolvedVideoStyle::resolve(VideoStyle::Auto, ExportLabel::Flavor(FlavorEngine::Tube60, -14.0)),
            ResolvedVideoStyle::Crt
        );
        assert_eq!(
            ResolvedVideoStyle::resolve(VideoStyle::Auto, ExportLabel::Flavor(FlavorEngine::Brit70, -14.0)),
            ResolvedVideoStyle::Terrain
        );
        assert_eq!(
            ResolvedVideoStyle::resolve(VideoStyle::Auto, ExportLabel::Flavor(FlavorEngine::Us2520, -14.0)),
            ResolvedVideoStyle::Goniometer
        );
        assert_eq!(
            ResolvedVideoStyle::resolve(VideoStyle::Auto, ExportLabel::Flavor(FlavorEngine::VcaBus, -14.0)),
            ResolvedVideoStyle::Mirror
        );
        assert_eq!(
            ResolvedVideoStyle::resolve(VideoStyle::Auto, ExportLabel::Match(-14.0)),
            ResolvedVideoStyle::NeutralScope
        );
        assert_eq!(
            ResolvedVideoStyle::resolve(VideoStyle::Auto, ExportLabel::Raw),
            ResolvedVideoStyle::NeutralScope
        );
    }

    #[test]
    fn renders_all_styles_and_aspects_opaque_without_panics() {
        let sr = 48_000_u32;
        let frames = 4_800_usize; // 0.1 s -> 3 frames @ 30 fps
        let left: Vec<f32> = (0..frames)
            .map(|i| 0.4 * (TAU * 110.0 * i as f32 / sr as f32).sin())
            .collect();
        let right: Vec<f32> = (0..frames)
            .map(|i| 0.35 * (TAU * 220.0 * i as f32 / sr as f32).cos())
            .collect();

        let styles = [
            (ResolvedVideoStyle::Ribbon, ExportLabel::Flavor(FlavorEngine::Swiss71, -14.0), false),
            (ResolvedVideoStyle::Crt, ExportLabel::Flavor(FlavorEngine::Tube60, -14.0), false),
            (ResolvedVideoStyle::Terrain, ExportLabel::Flavor(FlavorEngine::Brit70, -14.0), false),
            (ResolvedVideoStyle::Goniometer, ExportLabel::Flavor(FlavorEngine::Us2520, -14.0), false),
            (ResolvedVideoStyle::Mirror, ExportLabel::Flavor(FlavorEngine::VcaBus, -14.0), false),
            (ResolvedVideoStyle::NeutralScope, ExportLabel::Match(-14.0), false),
            (ResolvedVideoStyle::NeutralScope, ExportLabel::Raw, true),
        ];

        // Small scaled sizes keep the unit test fast while exercising all 3 layout branches.
        let aspects = [
            (VideoAspect::Vertical9x16, 270, 480),
            (VideoAspect::Square1x1, 270, 270),
            (VideoAspect::Landscape16x9, 480, 270),
        ];

        for (style, label, raw) in styles {
            for (aspect, w, h) in aspects {
                let meta = test_meta(label.display_name(), raw);
                let renderer = VideoRenderer::new(
                    &left,
                    &right,
                    VideoRenderSpec {
                        width: w,
                        height: h,
                        aspect,
                        style,
                        label,
                        fps: 30,
                        sample_rate: sr,
                        meta: &meta,
                    },
                )
                .expect("init renderer");
                assert!(renderer.total_frames() >= 1);
                let first = renderer.render_frame(0);
                let last = renderer.render_frame(renderer.total_frames() - 1);
                for pm in [first, last] {
                    assert_eq!((pm.width(), pm.height()), (w, h));
                    // Verify every pixel is opaque (alpha == 0xFF) so premul == straight RGBA.
                    assert!(pm.data().as_chunks::<4>().0.iter().all(|px| px[3] == 0xFF));
                }
            }
        }
    }
}
