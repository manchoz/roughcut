//! Final `-14.0 LUFS` normalizer & zero-allocation ITU-R BS.1770-4 4x True-Peak lookahead limiter (`docs/DSP_MATH.md` §5, `AGENTS.md` §3.3).

use crate::dsp::primitives::{
    db_to_lin, db_to_lin_f32, flush_subnormal, one_pole_coeff, EPS_FLOOR,
};
use crate::dsp::DspError;
use ebur128::{EbuR128, Mode};

/// Default integrated loudness target (`docs/SPECS.md` §4).
pub const DEFAULT_TARGET_LUFS: f32 = -14.0;
/// Lossless (`wav`, `flac`) True-Peak ceiling (`docs/SPECS.md` §4).
pub const LOSSLESS_CEILING_DBTP: f32 = -1.0;
/// Lossy (`mp3-*`, `aac`) True-Peak ceiling (`docs/SPECS.md` §4).
pub const LOSSY_CEILING_DBTP: f32 = -1.5;
/// Offline export lookahead window duration (`docs/FEASIBILITY.md` §4.3).
pub const OFFLINE_LOOKAHEAD_MS: f32 = 5.0;
/// Real-time preview lookahead window duration (`docs/FEASIBILITY.md` §4.3).
pub const PREVIEW_LOOKAHEAD_MS: f32 = 1.5;

const RELEASE_MS: f64 = 65.0;
// -0.05 dB safety pad aligns our 12-tap Annex 2 Table 3 FIR strictly below `ebur128`'s resampler.
const CEILING_GUARD_DB: f64 = 0.05;

/// Standardized ITU-R BS.1770-4 Annex 2 Table 3 4x polyphase 12-tap FIR coefficients (`DSP_MATH.md` §5.1).
pub const ITU_BS1770_COEFFS: [[f64; 12]; 4] = [
    [
        0.0017089843750,
        0.0109863281250,
        -0.0196533203125,
        0.0332031250000,
        -0.0594482421875,
        0.1373291015625,
        0.9721679687500,
        -0.1022949218750,
        0.0476074218750,
        -0.0266113281250,
        0.0148925781250,
        -0.0083007812500,
    ],
    [
        -0.0291748046875,
        0.0292968750000,
        -0.0517578125000,
        0.0891113281250,
        -0.1665039062500,
        0.4650878906250,
        0.7797851562500,
        -0.2003173828125,
        0.0915527343750,
        -0.0502929687500,
        0.0273437500000,
        -0.0189208984375,
    ],
    [
        -0.0189208984375,
        0.0273437500000,
        -0.0502929687500,
        0.0915527343750,
        -0.2003173828125,
        0.7797851562500,
        0.4650878906250,
        -0.1665039062500,
        0.0891113281250,
        -0.0517578125000,
        0.0292968750000,
        -0.0291748046875,
    ],
    [
        -0.0083007812500,
        0.0148925781250,
        -0.0266113281250,
        0.0476074218750,
        -0.1022949218750,
        0.9721679687500,
        0.1373291015625,
        -0.0594482421875,
        0.0332031250000,
        -0.0196533203125,
        0.0109863281250,
        0.0017089843750,
    ],
];

/// Zero-allocation 4x oversampled stereo True-Peak detector (`ITU-R BS.1770-4` Annex 2 Table 3).
#[derive(Debug, Clone)]
pub struct TruePeakDetector4x {
    hist_l: [f64; 12],
    hist_r: [f64; 12],
    pos: usize,
}

impl Default for TruePeakDetector4x {
    fn default() -> Self {
        Self::new()
    }
}

impl TruePeakDetector4x {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            hist_l: [0.0; 12],
            hist_r: [0.0; 12],
            pos: 0,
        }
    }

    #[inline]
    pub fn process_stereo(&mut self, left: f32, right: f32) -> f64 {
        let p = self.pos;
        self.hist_l[p] = f64::from(left);
        self.hist_r[p] = f64::from(right);

        let mut peak_l = f64::from(left).abs();
        let mut peak_r = f64::from(right).abs();

        for coeffs in &ITU_BS1770_COEFFS {
            let mut acc_l = 0.0_f64;
            let mut acc_r = 0.0_f64;
            let mut idx = p;
            for &c in coeffs {
                acc_l += c * self.hist_l[idx];
                acc_r += c * self.hist_r[idx];
                idx = if idx == 0 { 11 } else { idx - 1 };
            }
            peak_l = peak_l.max(acc_l.abs());
            peak_r = peak_r.max(acc_r.abs());
        }

        self.pos = if p == 11 { 0 } else { p + 1 };
        peak_l.max(peak_r)
    }

    pub fn reset(&mut self) {
        self.hist_l.fill(0.0);
        self.hist_r.fill(0.0);
        self.pos = 0;
    }
}

/// Pre-allocated fixed-capacity monotonic deque computing sliding minima in strictly $O(1)$ amortized time (`AGENTS.md` §3.3).
#[derive(Debug, Clone)]
pub struct FixedMonotonicMinDeque {
    values: Box<[f64]>,
    indices: Box<[u64]>,
    cap: usize,
    window_len: usize,
    head: usize,
    tail: usize,
    sample_idx: u64,
}

impl FixedMonotonicMinDeque {
    /// Allocates ring arrays of fixed capacity `window_len + 1`.
    #[must_use]
    pub fn new(window_len: usize) -> Self {
        let w = window_len.max(1);
        let cap = w + 1;
        Self {
            values: vec![1.0; cap].into_boxed_slice(),
            indices: vec![0; cap].into_boxed_slice(),
            cap,
            window_len: w,
            head: 0,
            tail: 0,
            sample_idx: 0,
        }
    }

    #[inline]
    fn next_idx(&self, i: usize) -> usize {
        if i + 1 == self.cap {
            0
        } else {
            i + 1
        }
    }

    #[inline]
    fn prev_idx(&self, i: usize) -> usize {
        if i == 0 {
            self.cap - 1
        } else {
            i - 1
        }
    }

    /// Pushes `val` into the sliding window and returns the current minimum in $O(1)$ amortized time.
    #[inline]
    pub fn push(&mut self, val: f64) -> f64 {
        let cur = self.sample_idx;
        let win = self.window_len as u64;

        while self.head != self.tail && self.indices[self.head] + win <= cur {
            self.head = self.next_idx(self.head);
        }

        while self.head != self.tail {
            let back = self.prev_idx(self.tail);
            if self.values[back] >= val {
                self.tail = back;
            } else {
                break;
            }
        }

        self.values[self.tail] = val;
        self.indices[self.tail] = cur;
        self.tail = self.next_idx(self.tail);
        self.sample_idx = cur + 1;

        self.values[self.head]
    }

    pub fn reset(&mut self, fill: f64) {
        self.values.fill(fill);
        self.indices.fill(0);
        self.head = 0;
        self.tail = 0;
        self.sample_idx = 0;
    }
}

/// Pre-allocated fixed-point (`i64`) $O(1)$ moving average filter preventing drift in attack smoothing.
#[derive(Debug, Clone)]
struct FixedMovingAverage {
    ring: Box<[i64]>,
    len: usize,
    pos: usize,
    sum: i64,
}

impl FixedMovingAverage {
    const SCALE: f64 = (1u64 << 40) as f64;
    const UNIT_FIXED: i64 = 1i64 << 40;

    fn new(len: usize) -> Self {
        let n = len.max(1);
        Self {
            ring: vec![Self::UNIT_FIXED; n].into_boxed_slice(),
            len: n,
            pos: 0,
            sum: (n as i64) * Self::UNIT_FIXED,
        }
    }

    #[inline]
    fn push(&mut self, val: f64) -> f64 {
        let q = (val.clamp(0.0, 2.0) * Self::SCALE).round() as i64;
        self.sum -= self.ring[self.pos];
        self.ring[self.pos] = q;
        self.sum += q;
        self.pos = if self.pos + 1 == self.len {
            0
        } else {
            self.pos + 1
        };
        (self.sum as f64 / (self.len as f64 * Self::SCALE)).min(1.0)
    }

    fn reset(&mut self) {
        self.ring.fill(Self::UNIT_FIXED);
        self.pos = 0;
        self.sum = (self.len as i64) * Self::UNIT_FIXED;
    }
}

/// Zero-allocation lookahead True-Peak limiter (`docs/DSP_MATH.md` §5.1, §5.3).
#[derive(Debug, Clone)]
pub struct TruePeakLimiter {
    detector: TruePeakDetector4x,
    min_deque: FixedMonotonicMinDeque,
    attack_ma: FixedMovingAverage,
    delay_l: Box<[f32]>,
    delay_r: Box<[f32]>,
    delay_pos: usize,
    delay_samples: usize,
    ceiling_lin: f64,
    alpha_rel: f64,
    g_rel: f64,
    current_gr_db: f64,
    max_gr_db: f64,
}

impl TruePeakLimiter {
    /// Creates a pre-allocated limiter for `sample_rate`, `ceiling_dbtp`, and `lookahead_ms`.
    #[must_use]
    pub fn new(sample_rate: u32, ceiling_dbtp: f32, lookahead_ms: f32) -> Self {
        let fs = f64::from(sample_rate.max(1));
        let n_la = ((f64::from(lookahead_ms.max(0.5)) * 1e-3 * fs).floor() as usize).max(24);
        let delay_samples = n_la - 6;
        let n_att = if n_la >= 48 {
            n_la / 2
        } else {
            (n_la / 3).max(1)
        };

        Self {
            detector: TruePeakDetector4x::new(),
            min_deque: FixedMonotonicMinDeque::new(n_la),
            attack_ma: FixedMovingAverage::new(n_att),
            delay_l: vec![0.0; delay_samples].into_boxed_slice(),
            delay_r: vec![0.0; delay_samples].into_boxed_slice(),
            delay_pos: 0,
            delay_samples,
            ceiling_lin: db_to_lin(f64::from(ceiling_dbtp) - CEILING_GUARD_DB),
            alpha_rel: one_pole_coeff(RELEASE_MS * 1e-3, fs),
            g_rel: 1.0,
            current_gr_db: 0.0,
            max_gr_db: 0.0,
        }
    }

    #[inline]
    #[must_use]
    pub const fn latency_samples(&self) -> usize {
        self.delay_samples
    }

    pub fn set_ceiling_dbtp(&mut self, ceiling_dbtp: f32) {
        self.ceiling_lin = db_to_lin(f64::from(ceiling_dbtp) - CEILING_GUARD_DB);
    }

    /// Processes a single stereo frame with strictly zero heap allocations.
    #[inline]
    pub fn process_sample(&mut self, left: f32, right: f32) -> (f32, f32) {
        let e_tp = self.detector.process_stereo(left, right);
        let g_target = (self.ceiling_lin / e_tp.max(EPS_FLOOR)).min(1.0);
        let g_min = self.min_deque.push(g_target);

        if g_min < self.g_rel {
            self.g_rel = g_min;
        } else {
            self.g_rel = 1.0 - flush_subnormal((1.0 - self.g_rel) * (1.0 - self.alpha_rel) + (1.0 - g_min) * self.alpha_rel);
        }

        let g_lim = self.attack_ma.push(self.g_rel);
        let gr_db = (-20.0 * g_lim.max(EPS_FLOOR).log10()).max(0.0);
        self.current_gr_db = gr_db;
        if gr_db > self.max_gr_db {
            self.max_gr_db = gr_db;
        }

        let p = self.delay_pos;
        let dl = self.delay_l[p];
        let dr = self.delay_r[p];
        self.delay_l[p] = left;
        self.delay_r[p] = right;
        self.delay_pos = if p + 1 == self.delay_samples {
            0
        } else {
            p + 1
        };

        ((f64::from(dl) * g_lim) as f32, (f64::from(dr) * g_lim) as f32)
    }

    /// Latency-compensated offline stereo limiting in place (preserves exact frame count & alignment).
    pub fn process_stereo_in_place(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        if n == 0 {
            return;
        }
        self.reset();
        let d = self.delay_samples;
        for i in 0..(n + d) {
            let (in_l, in_r) = if i < n { (left[i], right[i]) } else { (0.0, 0.0) };
            let (out_l, out_r) = self.process_sample(in_l, in_r);
            if i >= d {
                let out_idx = i - d;
                left[out_idx] = out_l;
                right[out_idx] = out_r;
            }
        }
        let max_gr = self.max_gr_db;
        self.reset();
        self.max_gr_db = max_gr;
    }

    #[inline]
    #[must_use]
    pub fn current_gr_db(&self) -> f32 {
        self.current_gr_db as f32
    }

    #[inline]
    #[must_use]
    pub fn max_gr_db(&self) -> f32 {
        self.max_gr_db as f32
    }

    pub fn reset(&mut self) {
        self.detector.reset();
        self.min_deque.reset(1.0);
        self.attack_ma.reset();
        self.delay_l.fill(0.0);
        self.delay_r.fill(0.0);
        self.delay_pos = 0;
        self.g_rel = 1.0;
        self.current_gr_db = 0.0;
        self.max_gr_db = 0.0;
    }
}

/// Summary metrics produced by [`normalize_and_limit_stereo`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FinalizerReport {
    pub pre_lufs: f32,
    pub norm_gain_db: f32,
    pub final_lufs: f32,
    pub final_true_peak_dbtp: f32,
    pub max_limiter_gr_db: f32,
}

fn measure_lufs_and_tp_lin(
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
) -> Result<(f32, f64), DspError> {
    let mut meter = EbuR128::new(2, sample_rate, Mode::I | Mode::TRUE_PEAK)
        .map_err(|e| DspError::LoudnessMeter(e.to_string()))?;
    let planes: [&[f32]; 2] = [left, right];
    meter
        .add_frames_planar_f32(&planes)
        .map_err(|e| DspError::LoudnessMeter(e.to_string()))?;
    let lufs = meter
        .loudness_global()
        .map_or(f32::NEG_INFINITY, |v| v as f32);
    let tp_lin = meter
        .true_peak(0)
        .unwrap_or(0.0)
        .max(meter.true_peak(1).unwrap_or(0.0));
    Ok((lufs, tp_lin))
}

/// Normalizes a stereo master buffer in place to `target_lufs` (clamped `[-12, +18] dB`).
///
/// Returns `(pre_lufs, norm_gain_db)` for subsequent limiting via [`limit_normalized_stereo`].
pub fn normalize_stereo_lufs(
    left: &mut [f32],
    right: &mut [f32],
    sample_rate: u32,
    target_lufs: f32,
) -> Result<(f32, f32), DspError> {
    if sample_rate == 0 {
        return Err(DspError::InvalidSampleRate(sample_rate));
    }
    if left.len() != right.len() {
        return Err(DspError::ChannelLengthMismatch);
    }
    if left.is_empty() {
        return Err(DspError::EmptyInput);
    }

    let pre_lufs = crate::dsp::analysis::measure_stereo_lufs(left, right, sample_rate)?;

    let norm_gain_db = if pre_lufs.is_finite() {
        (target_lufs - pre_lufs).clamp(-12.0, 18.0)
    } else {
        0.0
    };
    let norm_lin = db_to_lin_f32(norm_gain_db);
    if (norm_lin - 1.0).abs() > 1e-6 {
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            *l *= norm_lin;
            *r *= norm_lin;
        }
    }

    Ok((pre_lufs, norm_gain_db))
}

/// Applies lookahead True-Peak limiting to an already-normalized stereo buffer (`FEASIBILITY.md` §3.1).
pub fn limit_normalized_stereo(
    left: &mut [f32],
    right: &mut [f32],
    sample_rate: u32,
    ceiling_dbtp: f32,
    lookahead_ms: f32,
    pre_lufs: f32,
    norm_gain_db: f32,
) -> Result<FinalizerReport, DspError> {
    if sample_rate == 0 {
        return Err(DspError::InvalidSampleRate(sample_rate));
    }
    if left.len() != right.len() {
        return Err(DspError::ChannelLengthMismatch);
    }
    if left.is_empty() {
        return Err(DspError::EmptyInput);
    }

    let mut limiter = TruePeakLimiter::new(sample_rate, ceiling_dbtp, lookahead_ms);
    limiter.process_stereo_in_place(left, right);

    let (mut final_lufs, mut tp_max) = measure_lufs_and_tp_lin(left, right, sample_rate)?;
    let mut max_limiter_gr_db = limiter.max_gr_db();
    let ceiling_target_lin = db_to_lin(f64::from(ceiling_dbtp));

    if tp_max > ceiling_target_lin {
        let overshoot_db = 20.0 * (tp_max / ceiling_target_lin).log10();
        limiter.set_ceiling_dbtp(ceiling_dbtp - overshoot_db as f32 - 0.05);
        limiter.process_stereo_in_place(left, right);
        max_limiter_gr_db += limiter.max_gr_db();

        (final_lufs, tp_max) = measure_lufs_and_tp_lin(left, right, sample_rate)?;

        // Hard linear safety floor if any residual near-Nyquist or un-triggered peak still sits over ceiling.
        if tp_max > ceiling_target_lin {
            let trim = db_to_lin(f64::from(ceiling_dbtp) - 0.005) / tp_max;
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                *l = (f64::from(*l) * trim) as f32;
                *r = (f64::from(*r) * trim) as f32;
            }
            let trim_db = 20.0 * trim.max(EPS_FLOOR).log10();
            if final_lufs.is_finite() {
                final_lufs += trim_db as f32;
            }
            tp_max *= trim;
            max_limiter_gr_db += (-trim_db).max(0.0) as f32;
        }
    }

    let final_true_peak_dbtp = if tp_max <= 0.0 {
        f32::NEG_INFINITY
    } else {
        (20.0 * tp_max.max(EPS_FLOOR).log10()) as f32
    };

    Ok(FinalizerReport {
        pre_lufs,
        norm_gain_db,
        final_lufs,
        final_true_peak_dbtp,
        max_limiter_gr_db,
    })
}

/// Normalizes a stereo master buffer to `target_lufs` (clamped `[-12, +18] dB`) and enforces `ceiling_dbtp` (`FEASIBILITY.md` §3.1).
pub fn normalize_and_limit_stereo(
    left: &mut [f32],
    right: &mut [f32],
    sample_rate: u32,
    target_lufs: f32,
    ceiling_dbtp: f32,
    lookahead_ms: f32,
) -> Result<FinalizerReport, DspError> {
    let (pre_lufs, norm_gain_db) = normalize_stereo_lufs(left, right, sample_rate, target_lufs)?;
    limit_normalized_stereo(
        left,
        right,
        sample_rate,
        ceiling_dbtp,
        lookahead_ms,
        pre_lufs,
        norm_gain_db,
    )
}
