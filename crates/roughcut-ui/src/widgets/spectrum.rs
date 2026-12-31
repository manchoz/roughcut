//! Monitor-only 31-band ISO 1/3-octave **Master RTA** with optional **Match Reference** overlay.

use crate::theme::{
    blend_color, with_alpha, AMBER_LED, BG_RECESS, BG_SCOPE, BORDER_SUBTLE, TEXT_MUTED,
    TEXT_PRIMARY,
};
use crate::widgets::waveform::{scope_horizontal_bounds, AXIS_LABEL_RIGHT_PAD};
use roughcut_core::dsp::preview::PreviewSpectrumTap;
use std::f32::consts::PI;

/// Number of ISO 1/3-octave bands from 20 Hz to 20 kHz.
pub const NUM_RTA_BANDS: usize = 31;

/// Fixed vertical display range in dB (tilted `+3 dB/oct` pivoted at `1 kHz`).
pub const RTA_MIN_DB: f32 = -60.0;
pub const RTA_MAX_DB: f32 = 0.0;

const DB_DECAY_PER_SEC: f32 = 20.0;
const PEAK_HOLD_SEC: f32 = 0.8;
const PEAK_FALL_DB_PER_SEC: f32 = 12.0;
const ACTIVE_EPSILON: f32 = 1e-4;
const RUMBLE_CUT_HZ: f32 = 100.0;

/// Standard ISO 266 / IEC 61260 1/3-octave center frequencies (20 Hz .. 20 kHz).
pub const ISO_THIRD_OCTAVE_HZ: [f32; NUM_RTA_BANDS] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0,
    8000.0, 10_000.0, 12_500.0, 16_000.0, 20_000.0,
];

const OCTAVE_LABELS: [(f32, &str); 10] = [
    (31.5, "31"),
    (63.0, "63"),
    (125.0, "125"),
    (250.0, "250"),
    (500.0, "500"),
    (1000.0, "1k"),
    (2000.0, "2k"),
    (4000.0, "4k"),
    (8000.0, "8k"),
    (16_000.0, "16k"),
];

const LOG_MIN_HZ: f32 = 18.0;
const LOG_MAX_HZ: f32 = 22_000.0;

struct StereoRing {
    l: Vec<f32>,
    r: Vec<f32>,
}

impl StereoRing {
    fn new(len: usize) -> Self {
        Self {
            l: vec![0.0; len],
            r: vec![0.0; len],
        }
    }

    fn clear(&mut self) {
        self.l.fill(0.0);
        self.r.fill(0.0);
    }

    #[inline]
    fn write(&mut self, idx: usize, l: f32, r: f32) {
        self.l[idx] = l;
        self.r[idx] = r;
    }
}

/// Zero-dependency radix-2 Cooley-Tukey Hann-windowed FFT + 31-band ISO 1/3-octave RTA state.
pub struct SpectrumAnalyzer {
    sample_rate: u32,
    fft_size: usize,
    ring_out: StereoRing,
    ring_match: StereoRing,
    write_pos: usize,
    samples_since_fft: usize,
    window: Vec<f32>,
    window_norm: f32,
    fft_re: Vec<f32>,
    fft_im: Vec<f32>,
    power_out: Vec<f32>,
    power_match: Vec<f32>,
    tilt_db: [f32; NUM_RTA_BANDS],
    /// Smoothed normalized bar heights (`0.0..=1.0`, mapping `-60..0 dB`).
    pub bars: [f32; NUM_RTA_BANDS],
    /// Floating peak-hold cap heights (`0.0..=1.0`).
    pub peaks: [f32; NUM_RTA_BANDS],
    peak_hold_timers: [f32; NUM_RTA_BANDS],
    /// Smoothed normalized loudness-matched dry reference (`0.0..=1.0`).
    pub match_bars: [f32; NUM_RTA_BANDS],
    raw_out_db: [f32; NUM_RTA_BANDS],
    raw_match_db: [f32; NUM_RTA_BANDS],
}

impl Default for SpectrumAnalyzer {
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl SpectrumAnalyzer {
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let fft_size = if sr > 48_000 { 8192 } else { 4096 };
        let half = fft_size / 2 + 1;
        let mut window = vec![0.0_f32; fft_size];
        let mut window_sum = 0.0_f32;
        let denom = (fft_size - 1).max(1) as f32;
        for (i, w) in window.iter_mut().enumerate() {
            let v = 0.5 * (1.0 - (2.0 * PI * i as f32 / denom).cos());
            *w = v;
            window_sum += v;
        }
        // Coherent gain compensation so a unit-amplitude sine reads near 0 dBFS.
        let window_norm = if window_sum > 0.0 {
            2.0 / window_sum
        } else {
            1.0
        };
        let mut tilt_db = [0.0_f32; NUM_RTA_BANDS];
        for (b, &fc) in ISO_THIRD_OCTAVE_HZ.iter().enumerate() {
            tilt_db[b] = 3.0 * (fc / 1000.0).log2();
        }
        Self {
            sample_rate: sr,
            fft_size,
            ring_out: StereoRing::new(fft_size),
            ring_match: StereoRing::new(fft_size),
            write_pos: 0,
            samples_since_fft: 0,
            window,
            window_norm,
            fft_re: vec![0.0; fft_size],
            fft_im: vec![0.0; fft_size],
            power_out: vec![0.0; half],
            power_match: vec![0.0; half],
            tilt_db,
            bars: [0.0; NUM_RTA_BANDS],
            peaks: [0.0; NUM_RTA_BANDS],
            peak_hold_timers: [0.0; NUM_RTA_BANDS],
            match_bars: [0.0; NUM_RTA_BANDS],
            raw_out_db: [RTA_MIN_DB; NUM_RTA_BANDS],
            raw_match_db: [RTA_MIN_DB; NUM_RTA_BANDS],
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(1);
        if sr != self.sample_rate {
            *self = Self::new(sr);
        }
    }

    /// Clears queued history buffers (e.g. on seek or session switch) while letting bars decay.
    pub fn flush_buffers(&mut self) {
        self.ring_out.clear();
        self.ring_match.clear();
        self.write_pos = 0;
        self.samples_since_fft = 0;
        self.raw_out_db.fill(RTA_MIN_DB);
        self.raw_match_db.fill(RTA_MIN_DB);
    }

    #[inline]
    pub fn push_sample(&mut self, tap: PreviewSpectrumTap) {
        let idx = self.write_pos;
        self.ring_out.write(idx, tap.out_l, tap.out_r);
        self.ring_match.write(idx, tap.match_l, tap.match_r);
        self.write_pos = (idx + 1) & (self.fft_size - 1);
        self.samples_since_fft = self.samples_since_fft.saturating_add(1);
    }

    /// Runs FFT if new audio arrived and advances smooth bar/peak ballistics by `dt_sec`.
    pub fn update(&mut self, dt_sec: f32, is_playing: bool, compute_match_ref: bool) {
        let dt = dt_sec.clamp(0.0, 0.2);

        if is_playing && self.samples_since_fft > 0 {
            self.samples_since_fft = 0;
            compute_stereo_fft_power(
                &self.ring_out,
                self.write_pos,
                &self.window,
                self.window_norm,
                &mut self.fft_re,
                &mut self.fft_im,
                &mut self.power_out,
            );
            Self::bin_power_to_db(
                &self.power_out,
                self.sample_rate,
                self.fft_size,
                &self.tilt_db,
                &mut self.raw_out_db,
            );
            if compute_match_ref {
                compute_stereo_fft_power(
                    &self.ring_match,
                    self.write_pos,
                    &self.window,
                    self.window_norm,
                    &mut self.fft_re,
                    &mut self.fft_im,
                    &mut self.power_match,
                );
                Self::bin_power_to_db(
                    &self.power_match,
                    self.sample_rate,
                    self.fft_size,
                    &self.tilt_db,
                    &mut self.raw_match_db,
                );
            }
        } else if !is_playing {
            self.raw_out_db.fill(RTA_MIN_DB);
            self.raw_match_db.fill(RTA_MIN_DB);
        }

        let range = RTA_MAX_DB - RTA_MIN_DB;
        let bar_fall = (DB_DECAY_PER_SEC / range) * dt;
        let peak_fall = (PEAK_FALL_DB_PER_SEC / range) * dt;

        for i in 0..NUM_RTA_BANDS {
            let target = db_to_norm(self.raw_out_db[i]);
            step_bar(&mut self.bars[i], target, bar_fall);

            if self.bars[i] >= self.peaks[i] {
                self.peaks[i] = self.bars[i];
                self.peak_hold_timers[i] = PEAK_HOLD_SEC;
            } else if self.peak_hold_timers[i] > 0.0 {
                self.peak_hold_timers[i] = (self.peak_hold_timers[i] - dt).max(0.0);
            } else {
                self.peaks[i] = (self.peaks[i] - peak_fall).max(self.bars[i]).max(0.0);
                if self.peaks[i] < ACTIVE_EPSILON && self.bars[i] <= 0.0 {
                    self.peaks[i] = 0.0;
                }
            }

            let match_target = if compute_match_ref {
                db_to_norm(self.raw_match_db[i])
            } else {
                0.0
            };
            step_bar(&mut self.match_bars[i], match_target, bar_fall);
        }
    }

    /// Returns `true` while any bar, peak-hold cap, or reference line is still visibly above floor.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.bars.iter().any(|&v| v > ACTIVE_EPSILON)
            || self.peaks.iter().any(|&v| v > ACTIVE_EPSILON)
            || self.match_bars.iter().any(|&v| v > ACTIVE_EPSILON)
    }

    fn bin_power_to_db(
        power: &[f32],
        sample_rate: u32,
        fft_size: usize,
        tilt_db: &[f32; NUM_RTA_BANDS],
        out_db: &mut [f32; NUM_RTA_BANDS],
    ) {
        let bin_hz = sample_rate as f32 / fft_size as f32;
        let max_bin = power.len().saturating_sub(1);
        let half_step = 2.0_f32.powf(1.0 / 6.0);

        for (b, &fc) in ISO_THIRD_OCTAVE_HZ.iter().enumerate() {
            let f_lo = fc / half_step;
            let f_hi = fc * half_step;
            let k_lo_f = f_lo / bin_hz;
            let k_hi_f = f_hi / bin_hz;

            let p = if k_hi_f - k_lo_f < 1.0 {
                // Sub-bin interpolation at very low frequencies (e.g. 20..31.5 Hz).
                let center = (fc / bin_hz).clamp(0.0, max_bin as f32);
                let i0 = center.floor() as usize;
                let i1 = (i0 + 1).min(max_bin);
                let frac = center - i0 as f32;
                power[i0] * (1.0 - frac) + power[i1] * frac
            } else {
                let k_lo = (k_lo_f.floor() as usize).clamp(1, max_bin);
                let k_hi = (k_hi_f.ceil() as usize).clamp(k_lo, max_bin);
                // Sum raw bin power across the ISO 1/3-octave band so total energy is preserved.
                power[k_lo..=k_hi].iter().copied().sum()
            };

            let db = if p > 1e-12 {
                10.0 * p.log10() + tilt_db[b]
            } else {
                RTA_MIN_DB
            };
            out_db[b] = db.clamp(RTA_MIN_DB, RTA_MAX_DB);
        }
    }
}

#[inline]
fn db_to_norm(db: f32) -> f32 {
    ((db - RTA_MIN_DB) / (RTA_MAX_DB - RTA_MIN_DB)).clamp(0.0, 1.0)
}

#[inline]
fn step_bar(value: &mut f32, target: f32, fall: f32) {
    if target >= *value {
        *value = target;
    } else {
        *value = (*value - fall).max(target).max(0.0);
        if *value < ACTIVE_EPSILON && target <= 0.0 {
            *value = 0.0;
        }
    }
}

/// Computes power-averaged stereo L/R magnitude spectrum:
/// `P[k] = 0.5 * (|FFT(L)|^2 + |FFT(R)|^2)`.
fn compute_stereo_fft_power(
    ring: &StereoRing,
    start: usize,
    window: &[f32],
    window_norm: f32,
    fft_re: &mut [f32],
    fft_im: &mut [f32],
    dst: &mut [f32],
) {
    let n = window.len();
    let mask = n - 1;
    let half = n / 2 + 1;
    let norm_sq = window_norm * window_norm;
    dst[..half].fill(0.0);

    for channel in [&ring.l, &ring.r] {
        for (i, &w) in window.iter().enumerate() {
            let idx = (start + i) & mask;
            fft_re[i] = channel[idx] * w;
            fft_im[i] = 0.0;
        }
        fft_in_place(fft_re, fft_im);
        for (k, p) in dst.iter_mut().enumerate().take(half) {
            let re = fft_re[k];
            let im = fft_im[k];
            *p += 0.5 * (re * re + im * im) * norm_sq;
        }
    }
}

/// Iterative in-place radix-2 Cooley-Tukey FFT (`re.len()` must be a power of 2).
fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two());
    debug_assert_eq!(n, im.len());

    // Bit-reversal permutation.
    let mut j = 0_usize;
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

    let mut len = 2_usize;
    while len <= n {
        let half = len / 2;
        let angle = -2.0 * PI / len as f32;
        let w_step_re = angle.cos();
        let w_step_im = angle.sin();
        let mut start = 0_usize;
        while start < n {
            let mut w_re = 1.0_f32;
            let mut w_im = 0.0_f32;
            for k in 0..half {
                let u = start + k;
                let v = u + half;
                let t_re = w_re * re[v] - w_im * im[v];
                let t_im = w_re * im[v] + w_im * re[v];
                re[v] = re[u] - t_re;
                im[v] = im[u] - t_im;
                re[u] += t_re;
                im[u] += t_im;
                let next_re = w_re * w_step_re - w_im * w_step_im;
                w_im = w_re * w_step_im + w_im * w_step_re;
                w_re = next_re;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// Integer-stride layout for the 31 Master RTA bars so every bar width and inter-bar gap is
/// strictly identical (zero sub-pixel rounding beat pattern across widths).
struct RtaBarLayout {
    origin_x: f32,
    bar_w: f32,
    gap: f32,
}

impl RtaBarLayout {
    fn compute(plot_rect: egui::Rect) -> Self {
        let n = NUM_RTA_BANDS as f32;
        let slot_w = plot_rect.width() / n;
        let gap = (slot_w * 0.22).round().clamp(2.0, 4.0);
        let bar_w = ((plot_rect.width() - (n - 1.0) * gap) / n)
            .floor()
            .max(2.0);
        let total_w = n * bar_w + (n - 1.0) * gap;
        let origin_x = (plot_rect.left() + (plot_rect.width() - total_w) * 0.5).round();
        Self {
            origin_x,
            bar_w,
            gap,
        }
    }

    #[inline]
    fn band_x_range(&self, band_idx: usize) -> (f32, f32) {
        let x0 = self.origin_x + band_idx as f32 * (self.bar_w + self.gap);
        (x0, x0 + self.bar_w)
    }

    #[inline]
    fn band_center_x(&self, band_idx: usize) -> f32 {
        let (x0, x1) = self.band_x_range(band_idx);
        (x0 + x1) * 0.5
    }

    fn freq_x(&self, freq_hz: f32, plot_rect: egui::Rect) -> f32 {
        if let Some(idx) = ISO_THIRD_OCTAVE_HZ
            .iter()
            .position(|&fc| (fc - freq_hz).abs() < 0.1)
        {
            return self.band_center_x(idx);
        }
        freq_to_x(freq_hz, plot_rect)
    }
}

fn freq_to_x(freq_hz: f32, plot_rect: egui::Rect) -> f32 {
    let t = (freq_hz.ln() - LOG_MIN_HZ.ln()) / (LOG_MAX_HZ.ln() - LOG_MIN_HZ.ln());
    plot_rect.left() + t.clamp(0.0, 1.0) * plot_rect.width()
}

/// Read-only inputs for rendering the **Master RTA** pane inside the `CentralPanel` glass bezel.
pub struct SpectrumViewProps<'a> {
    pub analyzer: &'a SpectrumAnalyzer,
    pub accent: egui::Color32,
    pub flavor_active: bool,
    pub show_match_ref: bool,
}

/// Actions emitted by [`draw_spectrum_analyzer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpectrumAction {
    ToggleMatchRef,
}

/// Renders the recessed 31-band **Master RTA** with right-aligned dB axis, ISO octave grid,
/// `100 Hz` **Rumble Cut** marker, active **Flavor** gradient bars, floating peak-hold caps,
/// and optional loudness-matched **Match Reference** overlay.
pub fn draw_spectrum_analyzer(
    ui: &mut egui::Ui,
    outer_rect: egui::Rect,
    props: SpectrumViewProps<'_>,
) -> Option<SpectrumAction> {
    let mut action = None;
    let painter = ui.painter();

    let (plot_left, plot_right, axis_right) = scope_horizontal_bounds(outer_rect);
    let plot_rect = egui::Rect::from_min_max(
        egui::pos2(plot_left, outer_rect.top() + 6.0),
        egui::pos2(plot_right, (outer_rect.bottom() - 16.0).max(outer_rect.top() + 40.0)),
    );
    let axis_rect = egui::Rect::from_min_max(
        egui::pos2(plot_rect.right(), plot_rect.top()),
        egui::pos2(axis_right, plot_rect.bottom()),
    );

    // Subtle background well fill consistent with the oscilloscope above.
    painter.rect_filled(outer_rect, egui::Rounding::ZERO, BG_SCOPE);

    // Horizontal dB gridlines + right axis ticks matching the waveform datum.
    let grid_stroke = egui::Stroke::new(1.0_f32, with_alpha(BORDER_SUBTLE, 95));
    let axis_font = egui::FontId::monospace(8.5);
    for db in [0, -12, -24, -36, -48] {
        let norm = db_to_norm(db as f32);
        let y = plot_rect.bottom() - norm * plot_rect.height();
        if db != 0 {
            painter.line_segment([egui::pos2(plot_rect.left(), y), egui::pos2(plot_rect.right(), y)], grid_stroke);
        }
        let label = if db == 0 {
            "0".to_owned()
        } else {
            format!("{db}")
        };
        painter.text(
            egui::pos2(axis_rect.right() - AXIS_LABEL_RIGHT_PAD, y),
            egui::Align2::RIGHT_CENTER,
            label,
            axis_font.clone(),
            with_alpha(TEXT_MUTED, 190),
        );
    }

    // Vertical ISO octave gridlines & bottom frequency labels.
    let bar_layout = RtaBarLayout::compute(plot_rect);
    let vgrid_stroke = egui::Stroke::new(1.0_f32, with_alpha(BORDER_SUBTLE, 70));
    let freq_font = egui::FontId::monospace(8.5);
    for &(hz, label) in &OCTAVE_LABELS {
        let x = bar_layout.freq_x(hz, plot_rect).round();
        painter.line_segment(
            [egui::pos2(x, plot_rect.top()), egui::pos2(x, plot_rect.bottom())],
            vgrid_stroke,
        );
        painter.text(
            egui::pos2(x, outer_rect.bottom() - 3.0),
            egui::Align2::CENTER_BOTTOM,
            label,
            freq_font.clone(),
            with_alpha(TEXT_MUTED, 185),
        );
    }

    // Subtle 100 Hz Rumble Cut reference hairline.
    let hpf_x = bar_layout.freq_x(RUMBLE_CUT_HZ, plot_rect).round();
    painter.line_segment(
        [
            egui::pos2(hpf_x, plot_rect.top()),
            egui::pos2(hpf_x, plot_rect.bottom()),
        ],
        egui::Stroke::new(1.0_f32, with_alpha(AMBER_LED, 70)),
    );

    // 31 hardware-style vertical bars (integer-stride uniform slots + peak-hold cap).
    let clip = painter.clip_rect().intersect(plot_rect);
    let bar_painter = painter.with_clip_rect(clip);
    let bottom_color = with_alpha(blend_color(props.accent, BG_RECESS, 0.58), 215);
    let top_color = with_alpha(props.accent, 235);
    let peak_color = with_alpha(blend_color(props.accent, TEXT_PRIMARY, 0.55), 240);

    let mut mesh = egui::Mesh::default();
    for i in 0..NUM_RTA_BANDS {
        let (x0, x1) = bar_layout.band_x_range(i);
        let bar_h = props.analyzer.bars[i] * plot_rect.height();
        if bar_h > 0.5 {
            let y1 = plot_rect.bottom();
            let y0 = (y1 - bar_h).max(plot_rect.top());
            let base = mesh.vertices.len() as u32;
            mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(x0, y0),
                uv: egui::epaint::WHITE_UV,
                color: top_color,
            });
            mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(x1, y0),
                uv: egui::epaint::WHITE_UV,
                color: top_color,
            });
            mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(x1, y1),
                uv: egui::epaint::WHITE_UV,
                color: bottom_color,
            });
            mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(x0, y1),
                uv: egui::epaint::WHITE_UV,
                color: bottom_color,
            });
            mesh.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }

        let peak_h = props.analyzer.peaks[i] * plot_rect.height();
        if peak_h > 1.5 {
            let py = (plot_rect.bottom() - peak_h).max(plot_rect.top() + 0.75);
            bar_painter.line_segment(
                [egui::pos2(x0, py), egui::pos2(x1, py)],
                egui::Stroke::new(1.5_f32, peak_color),
            );
        }
    }
    if !mesh.vertices.is_empty() {
        bar_painter.add(egui::Shape::mesh(mesh));
    }

    // Optional loudness-matched dry Match Reference hairline (only in FLAVOR mode).
    if props.flavor_active && props.show_match_ref {
        let has_ref = props.analyzer.match_bars.iter().any(|&v| v > ACTIVE_EPSILON);
        if has_ref {
            let pts: Vec<egui::Pos2> = (0..NUM_RTA_BANDS)
                .map(|i| {
                    let x = bar_layout.band_center_x(i);
                    let y = plot_rect.bottom() - props.analyzer.match_bars[i] * plot_rect.height();
                    egui::pos2(x, y.clamp(plot_rect.top(), plot_rect.bottom()))
                })
                .collect();
            bar_painter.add(egui::Shape::line(
                pts,
                egui::Stroke::new(1.25_f32, with_alpha(TEXT_PRIMARY, 145)),
            ));
        }
    }

    // Subtle inline corner label & MATCH toggle (no extra header strip).
    painter.text(
        egui::pos2(plot_rect.left() + 4.0, plot_rect.top() + 2.0),
        egui::Align2::LEFT_TOP,
        "SPECTRUM",
        egui::FontId::monospace(8.5),
        with_alpha(TEXT_MUTED, 190),
    );

    if props.flavor_active {
        let pill_w = 64.0;
        let pill_h = 15.0;
        let pill_rect = egui::Rect::from_min_size(
            egui::pos2(plot_rect.right() - pill_w - 4.0, plot_rect.top() + 2.0),
            egui::vec2(pill_w, pill_h),
        );
        let resp = ui.interact(
            pill_rect,
            ui.make_persistent_id("rta_match_ref_toggle"),
            egui::Sense::click(),
        );
        let active = props.show_match_ref;
        let bg = if active {
            with_alpha(BG_RECESS, 215)
        } else {
            with_alpha(BG_RECESS, 140)
        };
        let border = if resp.hovered() {
            with_alpha(TEXT_PRIMARY, 160)
        } else if active {
            with_alpha(TEXT_PRIMARY, 110)
        } else {
            with_alpha(BORDER_SUBTLE, 140)
        };
        let fg = if active {
            with_alpha(TEXT_PRIMARY, 220)
        } else {
            with_alpha(TEXT_MUTED, 180)
        };
        painter.rect(
            pill_rect,
            egui::Rounding::same(2.0),
            bg,
            egui::Stroke::new(1.0_f32, border),
        );
        painter.text(
            pill_rect.center(),
            egui::Align2::CENTER_CENTER,
            "MATCH REF",
            egui::FontId::monospace(8.0),
            fg,
        );
        if resp.clicked() {
            action = Some(SpectrumAction::ToggleMatchRef);
        }
        resp.on_hover_text("Toggle loudness-matched dry reference overlay");
    }

    action
}

/// Hardware-style top-bar toggle button with a crisp 5-bar vector spectrum icon + `SPECTRUM`.
pub fn draw_spectrum_toggle_button(
    ui: &mut egui::Ui,
    active: bool,
    accent: egui::Color32,
    text_accent: egui::Color32,
) -> egui::Response {
    let size = egui::vec2(96.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let fill = if active {
            with_alpha(accent, 34)
        } else if resp.hovered() {
            with_alpha(BORDER_SUBTLE, 90)
        } else {
            BG_RECESS
        };
        let stroke_color = if active {
            with_alpha(accent, 155)
        } else if resp.hovered() {
            with_alpha(TEXT_PRIMARY, 120)
        } else {
            BORDER_SUBTLE
        };
        p.rect(
            rect,
            egui::Rounding::same(3.0),
            fill,
            egui::Stroke::new(1.0_f32, stroke_color),
        );

        // 5-bar vector spectrum glyph rendered cleanly on any DPI.
        let bar_heights: [f32; 5] = [0.36, 0.72, 1.0, 0.62, 0.30];
        let icon_h = 11.0_f32;
        let bar_w = 2.0_f32;
        let bar_gap = 2.0_f32;
        let icon_x = rect.left() + 8.0;
        let icon_bottom = rect.center().y + icon_h * 0.5;
        let icon_color = if active {
            accent
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        for (i, &frac) in bar_heights.iter().enumerate() {
            let h = (icon_h * frac).max(2.0);
            let x = icon_x + i as f32 * (bar_w + bar_gap);
            let bar_rect = egui::Rect::from_min_max(
                egui::pos2(x, icon_bottom - h),
                egui::pos2(x + bar_w, icon_bottom),
            );
            p.rect_filled(bar_rect, egui::Rounding::same(0.5), icon_color);
        }

        let label_color = if active {
            text_accent
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        p.text(
            egui::pos2(icon_x + 5.0 * (bar_w + bar_gap) + 4.5, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "SPECTRUM",
            egui::FontId::new(10.5, egui::FontFamily::Proportional),
            label_color,
        );
    }
    resp.on_hover_text("Toggle Master RTA (A)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn feed_sine(analyzer: &mut SpectrumAnalyzer, sr: u32, freq_hz: f32, amp_l: f32, amp_r: f32) {
        let n = analyzer.fft_size;
        for i in 0..n {
            let s = (TAU * freq_hz * i as f32 / sr as f32).sin();
            analyzer.push_sample(PreviewSpectrumTap {
                out_l: s * amp_l,
                out_r: s * amp_r,
                match_l: s * amp_l,
                match_r: s * amp_r,
            });
        }
        analyzer.update(0.016, true, true);
    }

    #[test]
    fn fft_detects_1khz_sine_peak_at_iso_band() {
        let mut rta = SpectrumAnalyzer::new(48_000);
        feed_sine(&mut rta, 48_000, 1000.0, 1.0, 1.0);
        let peak_band = rta
            .bars
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, _)| i)
            .expect("non-empty bands");
        let peak_hz = ISO_THIRD_OCTAVE_HZ[peak_band];
        assert!(
            (peak_hz - 1000.0).abs() < 1.0,
            "expected 1 kHz peak band, got {peak_hz} Hz (band {peak_band})"
        );
        assert!(
            rta.bars[peak_band] > 0.9,
            "expected near-0 dB bar height, got {}",
            rta.bars[peak_band]
        );
    }

    #[test]
    fn power_averaged_stereo_preserves_opposite_polarity_energy() {
        let mut rta = SpectrumAnalyzer::new(48_000);
        // L = +sin, R = -sin: a naive L+R mono sum would cancel to zero,
        // while power-averaged L/R retains full energy.
        feed_sine(&mut rta, 48_000, 1000.0, 1.0, -1.0);
        let idx_1k = ISO_THIRD_OCTAVE_HZ
            .iter()
            .position(|&f| (f - 1000.0).abs() < 1.0)
            .expect("1 kHz band exists");
        assert!(
            rta.bars[idx_1k] > 0.9,
            "expected opposite-polarity stereo to stay energetic, got {}",
            rta.bars[idx_1k]
        );
    }

    #[test]
    fn bars_and_peaks_decay_cleanly_to_idle_after_pause() {
        let mut rta = SpectrumAnalyzer::new(48_000);
        feed_sine(&mut rta, 48_000, 1000.0, 1.0, 1.0);
        assert!(rta.is_active());

        // Advance ~8 seconds paused so peak-hold timer expires and falls to floor.
        for _ in 0..80 {
            rta.update(0.1, false, false);
        }
        assert!(
            !rta.is_active(),
            "expected analyzer to settle to inactive idle after pause"
        );
    }

    #[test]
    fn rta_bar_layout_produces_strictly_identical_gaps_across_widths() {
        for width in [320.0_f32, 684.5, 977.3, 1067.0, 1243.7, 1599.2] {
            let plot_rect =
                egui::Rect::from_min_size(egui::pos2(12.0, 6.0), egui::vec2(width, 120.0));
            let layout = RtaBarLayout::compute(plot_rect);
            let mut prev_x1 = None;
            for i in 0..NUM_RTA_BANDS {
                let (x0, x1) = layout.band_x_range(i);
                assert_eq!(x0.fract(), 0.0, "bar {i} x0 must be integer-aligned");
                assert_eq!(x1 - x0, layout.bar_w, "bar {i} width drifted");
                assert!(
                    x0 >= plot_rect.left() - 1.0 && x1 <= plot_rect.right() + 1.0,
                    "bar {i} ({x0}..{x1}) escaped plot_rect ({:?})",
                    plot_rect
                );
                if let Some(px1) = prev_x1 {
                    assert_eq!(
                        x0 - px1,
                        layout.gap,
                        "gap before bar {i} ({}) != layout.gap ({}) at width={width}",
                        x0 - px1,
                        layout.gap
                    );
                }
                prev_x1 = Some(x1);
            }
        }
    }
}
