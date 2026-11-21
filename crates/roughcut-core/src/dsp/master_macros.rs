//! Master macro controls (`GLUE` curves, `TONE` Tilt EQ, `WIDTH` 130 Hz LR4 Bass-Monoing) (`docs/DSP_MATH.md` §4).

use crate::dsp::primitives::{CytomicSvf64, OnePoleSmoother, SvfMode};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2};

/// Universal `GLUE` threshold offset relative to a flavor's base threshold `T0` (`DSP_MATH.md` §4.2).
#[inline]
#[must_use]
pub fn glue_threshold_shift_db(glue: f64) -> f64 {
    let g = glue.clamp(0.0, 1.0);
    if g <= 0.5 {
        4.0 * (1.0 - 2.0 * g)
    } else {
        -12.0 * (g - 0.5)
    }
}

/// Universal `GLUE` automatic makeup gain in dB (`DSP_MATH.md` §4.2).
#[inline]
#[must_use]
pub fn glue_makeup_gain_db(glue: f64) -> f64 {
    let g = glue.clamp(0.0, 1.0);
    if g <= 0.5 {
        2.6 * (2.0 * g)
    } else {
        2.6 + 3.4 * (2.0 * g - 1.0)
    }
}

/// Universal `GLUE` parallel wet/dry mix factor (`0.0..=1.0`) (`DSP_MATH.md` §4.2).
#[inline]
#[must_use]
pub fn glue_wet_mix(glue: f64) -> f64 {
    let g = glue.clamp(0.0, 1.0);
    (FRAC_PI_2 * (g / 0.5).min(1.0)).sin()
}

/// Symmetric Baxandall tilt EQ (`TONE` in `[-1.0, +1.0]`, pivot `650.0 Hz`, `Q = 0.55`) (`DSP_MATH.md` §4.3).
#[derive(Debug, Clone)]
pub struct ToneTiltEq {
    ls_l: CytomicSvf64,
    ls_r: CytomicSvf64,
    hs_l: CytomicSvf64,
    hs_r: CytomicSvf64,
    smoother: OnePoleSmoother,
    last_tone: f64,
}

impl ToneTiltEq {
    const PIVOT_HZ: f64 = 650.0;
    const Q_TILT: f64 = 0.55;
    const MAX_GAIN_DB: f64 = 4.5;

    #[must_use]
    pub fn new(sample_rate: u32, initial_tone: f32) -> Self {
        let t = f64::from(initial_tone.clamp(-1.0, 1.0));
        let mut eq = Self {
            ls_l: CytomicSvf64::new(
                SvfMode::LowShelf,
                sample_rate,
                Self::PIVOT_HZ,
                Self::Q_TILT,
                -Self::MAX_GAIN_DB * t,
            ),
            ls_r: CytomicSvf64::new(
                SvfMode::LowShelf,
                sample_rate,
                Self::PIVOT_HZ,
                Self::Q_TILT,
                -Self::MAX_GAIN_DB * t,
            ),
            hs_l: CytomicSvf64::new(
                SvfMode::HighShelf,
                sample_rate,
                Self::PIVOT_HZ,
                Self::Q_TILT,
                Self::MAX_GAIN_DB * t,
            ),
            hs_r: CytomicSvf64::new(
                SvfMode::HighShelf,
                sample_rate,
                Self::PIVOT_HZ,
                Self::Q_TILT,
                Self::MAX_GAIN_DB * t,
            ),
            smoother: OnePoleSmoother::new(0.010, sample_rate, t),
            last_tone: t,
        };
        eq.apply_coeffs(t);
        eq
    }

    pub fn set_tone_immediate(&mut self, tone: f32) {
        let t = f64::from(tone.clamp(-1.0, 1.0));
        self.smoother.reset(t);
        self.apply_coeffs(t);
    }

    #[inline]
    pub fn process_stereo(&mut self, left: f32, right: f32, target_tone: f32) -> (f32, f32) {
        self.smoother
            .set_target(f64::from(target_tone.clamp(-1.0, 1.0)));
        let raw_t = self.smoother.step();
        let t = if raw_t.abs() < 1e-6 { 0.0 } else { raw_t };
        if (t - self.last_tone).abs() > 1e-6 || (t == 0.0 && self.last_tone != 0.0) {
            self.apply_coeffs(t);
        }
        let l1 = self.ls_l.process(f64::from(left));
        let r1 = self.ls_r.process(f64::from(right));
        let l2 = self.hs_l.process(l1);
        let r2 = self.hs_r.process(r1);
        (l2 as f32, r2 as f32)
    }

    fn apply_coeffs(&mut self, t: f64) {
        let g = Self::MAX_GAIN_DB * t;
        self.ls_l.set_params(Self::PIVOT_HZ, Self::Q_TILT, -g);
        self.ls_r.set_params(Self::PIVOT_HZ, Self::Q_TILT, -g);
        self.hs_l.set_params(Self::PIVOT_HZ, Self::Q_TILT, g);
        self.hs_r.set_params(Self::PIVOT_HZ, Self::Q_TILT, g);
        self.last_tone = t;
    }

    pub fn reset(&mut self) {
        self.ls_l.reset();
        self.ls_r.reset();
        self.hs_l.reset();
        self.hs_r.reset();
    }
}

/// M/S stereo width processor with `130.0 Hz` LR4 Bass-Monoing and Side air shelf (`DSP_MATH.md` §4.4).
#[derive(Debug, Clone)]
pub struct WidthBassMono {
    mid_ap: CytomicSvf64,
    side_hp1: CytomicSvf64,
    side_hp2: CytomicSvf64,
    side_air: CytomicSvf64,
    smoother: OnePoleSmoother,
    last_air_gain_db: f64,
}

impl WidthBassMono {
    const XOVER_HZ: f64 = 130.0;
    const AIR_HZ: f64 = 8500.0;

    #[must_use]
    pub fn new(sample_rate: u32, initial_width: f32) -> Self {
        let w = f64::from(initial_width.clamp(0.0, 2.0));
        let air_db = 3.0 * (w - 1.0).max(0.0);
        Self {
            mid_ap: CytomicSvf64::new(
                SvfMode::AllPass,
                sample_rate,
                Self::XOVER_HZ,
                FRAC_1_SQRT_2,
                0.0,
            ),
            side_hp1: CytomicSvf64::new(
                SvfMode::HighPass,
                sample_rate,
                Self::XOVER_HZ,
                FRAC_1_SQRT_2,
                0.0,
            ),
            side_hp2: CytomicSvf64::new(
                SvfMode::HighPass,
                sample_rate,
                Self::XOVER_HZ,
                FRAC_1_SQRT_2,
                0.0,
            ),
            side_air: CytomicSvf64::new(
                SvfMode::HighShelf,
                sample_rate,
                Self::AIR_HZ,
                FRAC_1_SQRT_2,
                air_db,
            ),
            smoother: OnePoleSmoother::new(0.010, sample_rate, w),
            last_air_gain_db: air_db,
        }
    }

    pub fn set_width_immediate(&mut self, width: f32) {
        let w = f64::from(width.clamp(0.0, 2.0));
        self.smoother.reset(w);
        let air_db = 3.0 * (w - 1.0).max(0.0);
        if (air_db - self.last_air_gain_db).abs() > 1e-6 {
            self.side_air
                .set_params(Self::AIR_HZ, FRAC_1_SQRT_2, air_db);
            self.last_air_gain_db = air_db;
        }
    }

    #[inline]
    pub fn process_stereo(&mut self, left: f32, right: f32, target_width: f32) -> (f32, f32) {
        self.smoother
            .set_target(f64::from(target_width.clamp(0.0, 2.0)));
        let w = self.smoother.step();
        let raw_air_db = 3.0 * (w - 1.0).max(0.0);
        let air_db = if raw_air_db <= 1e-6 { 0.0 } else { raw_air_db };
        if (air_db - self.last_air_gain_db).abs() > 1e-6
            || (air_db == 0.0 && self.last_air_gain_db != 0.0)
        {
            self.side_air
                .set_params(Self::AIR_HZ, FRAC_1_SQRT_2, air_db);
            self.last_air_gain_db = air_db;
        }

        let l = f64::from(left);
        let r = f64::from(right);
        let mid = 0.5 * (l + r);
        let side = 0.5 * (l - r);

        let mid_ap = self.mid_ap.process(mid);
        let side_lr4 = self.side_hp2.process(self.side_hp1.process(side));
        let side_air = self.side_air.process(side_lr4);
        let side_out = w * side_air;

        ((mid_ap + side_out) as f32, (mid_ap - side_out) as f32)
    }

    pub fn reset(&mut self) {
        self.mid_ap.reset();
        self.side_hp1.reset();
        self.side_hp2.reset();
        self.side_air.reset();
    }
}
