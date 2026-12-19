//! Numerical DSP building blocks (`docs/DSP_MATH.md` §0, §5.2).
//!
//! Precision policy (`AGENTS.md` §2):
//! - Audio sample buffers are `f32`.
//! - All IIR/SVF state registers (`s1`, `s2`), DC blockers, oversampler all-pass states,
//!   and envelope accumulators operate in `f64` with subnormal flushing (`|s| < 1e-30 -> 0.0`).

use std::f64::consts::PI;

/// Floor constant preventing `-inf` or `NaN` in dB conversions (`-200.0 dBFS`).
pub const EPS_FLOOR: f64 = 1e-10;

/// Magnitude below which floating-point filter/envelope state is flushed to `0.0`.
pub const SUBNORMAL_THRESHOLD: f64 = 1e-30;

/// Flushes denormals/subnormals and non-finite state values to `0.0`.
#[inline]
#[must_use]
pub fn flush_subnormal(x: f64) -> f64 {
    if x.abs() < SUBNORMAL_THRESHOLD || !x.is_finite() {
        0.0
    } else {
        x
    }
}

/// Converts decibels to linear amplitude (`10^(dB / 20)`).
#[inline]
#[must_use]
pub fn db_to_lin(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

/// `f32` convenience wrapper for [`db_to_lin`].
#[inline]
#[must_use]
pub fn db_to_lin_f32(db: f32) -> f32 {
    db_to_lin(f64::from(db)) as f32
}

/// Converts linear amplitude to decibels (`20 * log10(max(|x|, EPS_FLOOR))`).
#[inline]
#[must_use]
pub fn lin_to_db(x: f64) -> f64 {
    20.0 * x.abs().max(EPS_FLOOR).log10()
}

/// One-pole exponential step coefficient `1 - exp(-1 / (tau * fs))` via `-expm1` (`DSP_MATH.md` §0.5).
#[inline]
#[must_use]
pub fn one_pole_coeff(tau_sec: f64, sample_rate: f64) -> f64 {
    let denom = tau_sec.max(1e-5) * sample_rate.max(1.0);
    -(-1.0 / denom).exp_m1()
}

/// One-pole `f64` parameter smoother preventing zipper noise on real-time controls (`tau = 10 ms`).
#[derive(Debug, Clone)]
pub struct OnePoleSmoother {
    alpha: f64,
    value: f64,
    target: f64,
}

impl OnePoleSmoother {
    #[must_use]
    pub fn new(tau_sec: f64, sample_rate: u32, initial: f64) -> Self {
        Self {
            alpha: one_pole_coeff(tau_sec, f64::from(sample_rate.max(1))),
            value: initial,
            target: initial,
        }
    }

    #[inline]
    pub fn set_target(&mut self, target: f64) {
        self.target = if target.is_finite() { target } else { self.target };
    }

    #[inline]
    pub fn set_time_constant(&mut self, tau_sec: f64, sample_rate: u32) {
        self.alpha = one_pole_coeff(tau_sec, f64::from(sample_rate.max(1)));
    }

    pub fn reset(&mut self, value: f64) {
        let v = if value.is_finite() { value } else { 0.0 };
        self.value = v;
        self.target = v;
    }

    #[inline]
    pub fn step(&mut self) -> f64 {
        self.value = flush_subnormal(self.value + self.alpha * (self.target - self.value));
        self.value
    }

    #[inline]
    #[must_use]
    pub fn current(&self) -> f64 {
        self.value
    }
}

/// Decoupled attack/release one-pole envelope follower (`f64` state, subnormal-flushed).
#[derive(Debug, Clone)]
pub struct SwitchingEnvelope {
    alpha_att: f64,
    alpha_rel: f64,
    state: f64,
}

impl SwitchingEnvelope {
    #[must_use]
    pub fn new(attack_ms: f64, release_ms: f64, sample_rate: u32) -> Self {
        let fs = f64::from(sample_rate.max(1));
        Self {
            alpha_att: one_pole_coeff(attack_ms * 1e-3, fs),
            alpha_rel: one_pole_coeff(release_ms * 1e-3, fs),
            state: 0.0,
        }
    }

    #[inline]
    pub fn process(&mut self, input: f64) -> f64 {
        let alpha = if input > self.state {
            self.alpha_att
        } else {
            self.alpha_rel
        };
        self.state = flush_subnormal(self.state + alpha * (input - self.state));
        self.state
    }

    #[inline]
    #[must_use]
    pub fn state(&self) -> f64 {
        self.state
    }

    pub fn reset(&mut self) {
        self.state = 0.0;
    }
}

/// Quadratic soft-knee gain computer returning target attenuation in dB (`<= 0.0`) (`DSP_MATH.md` §0.5).
#[inline]
#[must_use]
pub fn soft_knee_gain_reduction_db(
    x_db: f64,
    threshold_db: f64,
    ratio: f64,
    knee_db: f64,
) -> f64 {
    let strength = 1.0 - 1.0 / ratio.max(1.0);
    let over = x_db - threshold_db;
    if knee_db <= 0.0 {
        if over <= 0.0 {
            0.0
        } else {
            -strength * over
        }
    } else {
        let half_w = 0.5 * knee_db;
        if over <= -half_w {
            0.0
        } else if over < half_w {
            let delta = over + half_w;
            -strength * (delta * delta) / (2.0 * knee_db)
        } else {
            -strength * over
        }
    }
}

/// Filter response mode for [`CytomicSvf64`] (`DSP_MATH.md` §0.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvfMode {
    LowPass,
    BandPass,
    HighPass,
    AllPass,
    Bell,
    LowShelf,
    HighShelf,
}

/// Highpass-first Cytomic trapezoidal state-variable filter with `f64` state registers (`DSP_MATH.md` §0.2).
#[derive(Debug, Clone)]
pub struct CytomicSvf64 {
    mode: SvfMode,
    sample_rate: f64,
    g: f64,
    k: f64,
    d: f64,
    m0: f64,
    m1: f64,
    m2: f64,
    s1: f64,
    s2: f64,
}

impl CytomicSvf64 {
    /// Creates and configures a [`CytomicSvf64`] instance.
    #[must_use]
    pub fn new(mode: SvfMode, sample_rate: u32, cutoff_hz: f64, q: f64, gain_db: f64) -> Self {
        let mut svf = Self {
            mode,
            sample_rate: f64::from(sample_rate.max(1)),
            g: 0.0,
            k: 0.0,
            d: 1.0,
            m0: 1.0,
            m1: 0.0,
            m2: 0.0,
            s1: 0.0,
            s2: 0.0,
        };
        svf.set_params(cutoff_hz, q, gain_db);
        svf
    }

    /// Recomputes bilinear prewarped coefficients without clearing filter state (`s1`, `s2`).
    pub fn set_params(&mut self, cutoff_hz: f64, q: f64, gain_db: f64) {
        let fc = cutoff_hz.clamp(0.1, 0.499 * self.sample_rate);
        let q = q.max(1e-4);
        let amp = 10.0_f64.powf(gain_db / 40.0);
        let w0 = (PI * fc / self.sample_rate).tan();

        let (g, k, m0, m1, m2) = match self.mode {
            SvfMode::LowPass => (w0, 1.0 / q, 0.0, 0.0, 1.0),
            SvfMode::BandPass => (w0, 1.0 / q, 0.0, 1.0, 0.0),
            SvfMode::HighPass => {
                let k = 1.0 / q;
                (w0, k, 1.0, -k, -1.0)
            }
            SvfMode::AllPass => {
                let k = 1.0 / q;
                (w0, k, 1.0, -2.0 * k, 0.0)
            }
            SvfMode::Bell => {
                let k = 1.0 / (q * amp);
                (w0, k, 1.0, k * (amp * amp - 1.0), 0.0)
            }
            SvfMode::LowShelf => {
                let k = 1.0 / q;
                (w0 / amp.sqrt(), k, 1.0, k * (amp - 1.0), amp * amp - 1.0)
            }
            SvfMode::HighShelf => {
                let k = 1.0 / q;
                (
                    w0 * amp.sqrt(),
                    k,
                    amp * amp,
                    k * amp * (1.0 - amp),
                    1.0 - amp * amp,
                )
            }
        };

        self.g = g;
        self.k = k;
        self.d = 1.0 / (1.0 + g * (g + k));
        self.m0 = m0;
        self.m1 = m1;
        self.m2 = m2;
    }

    /// Processes a single sample through the filter in `f64`.
    #[inline]
    pub fn process(&mut self, v0: f64) -> f64 {
        let hp = (v0 - (self.g + self.k) * self.s1 - self.s2) * self.d;
        let v1 = self.g * hp + self.s1;
        let v2 = self.g * v1 + self.s2;
        self.s1 = flush_subnormal(v1 + self.g * hp);
        self.s2 = flush_subnormal(v2 + self.g * v1);

        if self.mode == SvfMode::HighPass {
            hp
        } else {
            self.m0 * v0 + self.m1 * v1 + self.m2 * v2
        }
    }

    pub fn reset(&mut self) {
        self.s1 = 0.0;
        self.s2 = 0.0;
    }
}

/// First-order bilinear DC blocker at `10.0 Hz` (`DSP_MATH.md` §0.3).
#[derive(Debug, Clone)]
pub struct DcBlocker1 {
    b0: f64,
    p: f64,
    x_prev: f64,
    y_prev: f64,
}

impl DcBlocker1 {
    /// Creates a DC blocker at the standard `10.0 Hz` break frequency.
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        Self::with_cutoff(sample_rate, 10.0)
    }

    #[must_use]
    pub fn with_cutoff(sample_rate: u32, break_hz: f64) -> Self {
        let fs = f64::from(sample_rate.max(1));
        let wn = PI * break_hz / fs;
        let denom = 1.0 + wn;
        Self {
            b0: 1.0 / denom,
            p: (1.0 - wn) / denom,
            x_prev: 0.0,
            y_prev: 0.0,
        }
    }

    #[inline]
    pub fn process(&mut self, x: f64) -> f64 {
        let y = flush_subnormal(self.b0 * (x - self.x_prev) + self.p * self.y_prev);
        self.x_prev = flush_subnormal(x);
        self.y_prev = y;
        y
    }

    pub fn reset(&mut self) {
        self.x_prev = 0.0;
        self.y_prev = 0.0;
    }
}

/// Polyphase elliptic order profile for [`Oversampler2x`] (`DSP_MATH.md` §0.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OversampleProfile {
    /// Per-channel real-time profile (`N_c = 4`, 9th-order elliptic, `-70.04 dB` stopband).
    Channel9th,
    /// Master bus & offline render profile (`N_c = 6`, 13th-order elliptic, `-90.16 dB` stopband).
    Master13th,
}

#[derive(Debug, Clone, Copy, Default)]
struct AllPassStage {
    a: f64,
    x_prev: f64,
    y_prev: f64,
}

impl AllPassStage {
    const fn new(a: f64) -> Self {
        Self {
            a,
            x_prev: 0.0,
            y_prev: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let y = flush_subnormal(self.a * (x - self.y_prev) + self.x_prev);
        self.x_prev = flush_subnormal(x);
        self.y_prev = y;
        y
    }

    fn reset(&mut self) {
        self.x_prev = 0.0;
        self.y_prev = 0.0;
    }
}

const CH_A0: [f64; 2] = [0.079_866_426_236_357_51, 0.545_323_651_182_585_1];
const CH_A1: [f64; 2] = [0.283_829_344_874_109_93, 0.834_411_891_480_737_9];

const MASTER_A0: [f64; 3] = [
    0.049_356_994_747_094_03,
    0.358_326_992_243_341_86,
    0.727_328_656_817_974_8,
];
const MASTER_A1: [f64; 3] = [
    0.181_156_408_621_818_12,
    0.546_107_572_977_930_9,
    0.905_523_234_589_342_7,
];

/// Zero-allocation 2x Polyphase IIR Half-Band Oversampler (`DSP_MATH.md` §0.4).
///
/// Automatically bypasses to 1x when `sample_rate >= 88_200 Hz` (`docs/FEASIBILITY.md` §4.2).
#[derive(Debug, Clone)]
pub struct Oversampler2x {
    stages_per_branch: usize,
    bypass: bool,
    up_0: [AllPassStage; 3],
    up_1: [AllPassStage; 3],
    down_0: [AllPassStage; 3],
    down_1: [AllPassStage; 3],
}

impl Oversampler2x {
    #[must_use]
    pub fn new(profile: OversampleProfile, sample_rate: u32) -> Self {
        let bypass = sample_rate >= 88_200;
        let (stages_per_branch, a0, a1) = match profile {
            OversampleProfile::Channel9th => (
                2,
                [
                    AllPassStage::new(CH_A0[0]),
                    AllPassStage::new(CH_A0[1]),
                    AllPassStage::default(),
                ],
                [
                    AllPassStage::new(CH_A1[0]),
                    AllPassStage::new(CH_A1[1]),
                    AllPassStage::default(),
                ],
            ),
            OversampleProfile::Master13th => (
                3,
                [
                    AllPassStage::new(MASTER_A0[0]),
                    AllPassStage::new(MASTER_A0[1]),
                    AllPassStage::new(MASTER_A0[2]),
                ],
                [
                    AllPassStage::new(MASTER_A1[0]),
                    AllPassStage::new(MASTER_A1[1]),
                    AllPassStage::new(MASTER_A1[2]),
                ],
            ),
        };
        Self {
            stages_per_branch,
            bypass,
            up_0: a0,
            up_1: a1,
            down_0: a0,
            down_1: a1,
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_bypassed(&self) -> bool {
        self.bypass
    }

    /// Upsamples `x` to 2x (`u0`, `u1`), runs `waveshaper` at `2*fs`, and downsamples via odd-phase commutation.
    #[inline]
    pub fn process<F: FnMut(f64) -> f64>(&mut self, x: f64, mut waveshaper: F) -> f64 {
        if self.bypass {
            return waveshaper(x);
        }
        let k = self.stages_per_branch;
        let mut u0 = x;
        let mut u1 = x;
        for stage in &mut self.up_0[..k] {
            u0 = stage.process(u0);
        }
        for stage in &mut self.up_1[..k] {
            u1 = stage.process(u1);
        }

        let w0 = waveshaper(u0);
        let w1 = waveshaper(u1);

        let mut d0 = w1;
        let mut d1 = w0;
        for stage in &mut self.down_0[..k] {
            d0 = stage.process(d0);
        }
        for stage in &mut self.down_1[..k] {
            d1 = stage.process(d1);
        }
        0.5 * (d0 + d1)
    }

    pub fn reset(&mut self) {
        for s in &mut self.up_0 {
            s.reset();
        }
        for s in &mut self.up_1 {
            s.reset();
        }
        for s in &mut self.down_0 {
            s.reset();
        }
        for s in &mut self.down_1 {
            s.reset();
        }
    }
}

/// ANSI C16.5 `300.0 ms` Gain Reduction VU meter ballistics (`DSP_MATH.md` §5.2).
#[derive(Debug, Clone)]
pub struct VuBallistics {
    alpha: f64,
    value_db: f64,
}

impl VuBallistics {
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        Self {
            alpha: one_pole_coeff(0.300, f64::from(sample_rate.max(1))),
            value_db: 0.0,
        }
    }

    #[inline]
    pub fn process(&mut self, instant_gr_db: f64) -> f64 {
        let target = instant_gr_db.max(0.0);
        self.value_db = flush_subnormal(self.value_db + self.alpha * (target - self.value_db));
        self.value_db
    }

    #[inline]
    #[must_use]
    pub fn value_db(&self) -> f64 {
        self.value_db
    }

    pub fn reset(&mut self) {
        self.value_db = 0.0;
    }
}
