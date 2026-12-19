//! Loudness-matched `A/B BYPASS` with 400 ms power tracking and 15 ms equal-power crossfade (`docs/FEASIBILITY.md` §4.1).

use crate::dsp::analysis::measure_stereo_lufs;
use crate::dsp::primitives::{db_to_lin_f32, flush_subnormal, one_pole_coeff};
use crate::dsp::DspError;
use std::f64::consts::FRAC_PI_2;

/// Operating mode for the 3-way A/B bypass switch (`MATCH | FLAVOR | RAW`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum BypassMode {
    /// Processed wet master bus (`FLAVOR`).
    #[default]
    Off = 0,
    /// Loudness-matched dry bus (`MATCH`).
    Matched = 1,
    /// Unity-gain dry bus without loudness compensation (`RAW`).
    Raw = 2,
}

impl BypassMode {
    #[inline]
    #[must_use]
    pub const fn is_bypassed(self) -> bool {
        !matches!(self, Self::Off)
    }

    #[inline]
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Matched,
            2 => Self::Raw,
            _ => Self::Off,
        }
    }
}

/// Zero-allocation real-time 3-way A/B bypass crossfader (`docs/FEASIBILITY.md` §4.1).
#[derive(Debug, Clone)]
pub struct LoudnessMatchedBypass {
    alpha_power: f64,
    alpha_gain: f64,
    xfade_step: f64,
    p_dry: f64,
    p_wet: f64,
    g_ab: f64,
    /// Equal-power blend position: `0.0` = wet (`FLAVOR`), `1.0` = dry (`MATCH`/`RAW`).
    xfade_dry: f64,
    /// Coherent linear dry gain blend: `0.0` = `g_ab` (`MATCH`), `1.0` = `1.0` (`RAW`).
    xfade_raw: f64,
}

impl LoudnessMatchedBypass {
    const POWER_TAU_SEC: f64 = 0.400;
    const GAIN_SMOOTH_TAU_SEC: f64 = 0.020;
    const XFADE_SEC: f64 = 0.015;
    // -55 dBFS stereo sum power gate (`10^(-55 / 10)`): holds `g_ab` across silent gaps/reverb tails.
    const ACTIVE_POWER_GATE: f64 = 3.162_277_660_168_379_5e-6;

    #[must_use]
    pub fn new(sample_rate: u32, initial_mode: BypassMode) -> Self {
        let fs = f64::from(sample_rate.max(1));
        Self {
            alpha_power: one_pole_coeff(Self::POWER_TAU_SEC, fs),
            alpha_gain: one_pole_coeff(Self::GAIN_SMOOTH_TAU_SEC, fs),
            xfade_step: 1.0 / (Self::XFADE_SEC * fs).max(1.0),
            p_dry: 0.0,
            p_wet: 0.0,
            g_ab: 1.0,
            xfade_dry: if initial_mode.is_bypassed() {
                1.0
            } else {
                0.0
            },
            xfade_raw: if initial_mode == BypassMode::Raw {
                1.0
            } else {
                0.0
            },
        }
    }

    /// Updates dry/wet short-term power trackers and blends the 3-way A/B output sample-by-sample.
    #[inline]
    pub fn process_stereo(
        &mut self,
        dry_l: f32,
        dry_r: f32,
        wet_l: f32,
        wet_r: f32,
        mode: BypassMode,
    ) -> (f32, f32) {
        let dl = f64::from(dry_l);
        let dr = f64::from(dry_r);
        let wl = f64::from(wet_l);
        let wr = f64::from(wet_r);

        let e_dry = dl * dl + dr * dr;
        let e_wet = wl * wl + wr * wr;

        self.p_dry = flush_subnormal(self.p_dry + self.alpha_power * (e_dry - self.p_dry));
        self.p_wet = flush_subnormal(self.p_wet + self.alpha_power * (e_wet - self.p_wet));

        if self.p_dry >= Self::ACTIVE_POWER_GATE && self.p_wet >= Self::ACTIVE_POWER_GATE {
            let target_gain = (self.p_wet / self.p_dry).sqrt().clamp(0.0625, 16.0);
            self.g_ab = flush_subnormal(self.g_ab + self.alpha_gain * (target_gain - self.g_ab));
        }

        // When dry weight is strictly zero, snap `xfade_raw` so `Off -> Raw` fades directly to
        // unity dry without passing through `g_ab`.
        if self.xfade_dry <= 0.0 && mode.is_bypassed() {
            self.xfade_raw = if mode == BypassMode::Raw { 1.0 } else { 0.0 };
        }

        let target_dry = if mode.is_bypassed() { 1.0 } else { 0.0 };
        if self.xfade_dry < target_dry {
            self.xfade_dry = (self.xfade_dry + self.xfade_step).min(1.0);
        } else if self.xfade_dry > target_dry {
            self.xfade_dry = (self.xfade_dry - self.xfade_step).max(0.0);
        }

        // Hold `xfade_raw` when returning to `Off` so the fade back to wet stays on the active dry signal.
        if mode.is_bypassed() {
            let target_raw = if mode == BypassMode::Raw { 1.0 } else { 0.0 };
            if self.xfade_raw < target_raw {
                self.xfade_raw = (self.xfade_raw + self.xfade_step).min(1.0);
            } else if self.xfade_raw > target_raw {
                self.xfade_raw = (self.xfade_raw - self.xfade_step).max(0.0);
            }
        }

        // Coherent linear gain ramp between phase-identical `MATCH` (`g_ab`) and `RAW` (`1.0`).
        let dry_gain = self.g_ab + self.xfade_raw * (1.0 - self.g_ab);
        let dry_out_l = dl * dry_gain;
        let dry_out_r = dr * dry_gain;

        if self.xfade_dry <= 0.0 {
            return (wet_l, wet_r);
        }
        if self.xfade_dry >= 1.0 {
            return (dry_out_l as f32, dry_out_r as f32);
        }

        let theta = self.xfade_dry * FRAC_PI_2;
        let w_wet = theta.cos();
        let w_dry = theta.sin();
        (
            (w_wet * wl + w_dry * dry_out_l) as f32,
            (w_wet * wr + w_dry * dry_out_r) as f32,
        )
    }

    /// Continuous RAW participation, including interrupted transitions to or from FLAVOR.
    #[inline]
    pub(super) fn raw_mix(&self) -> f64 {
        self.xfade_dry * self.xfade_raw
    }

    #[inline]
    #[must_use]
    pub fn current_match_gain(&self) -> f32 {
        self.g_ab as f32
    }

    pub fn reset(&mut self, mode: BypassMode) {
        self.p_dry = 0.0;
        self.p_wet = 0.0;
        self.g_ab = 1.0;
        self.snap_to(mode);
    }

    /// Settle a silent transport without losing the learned match gain.
    /// Returns whether the audible path changed, so queued samples can be discarded.
    pub(super) fn snap_to(&mut self, mode: BypassMode) -> bool {
        let dry = if mode.is_bypassed() { 1.0 } else { 0.0 };
        let raw = if mode == BypassMode::Raw { 1.0 } else { 0.0 };
        let changed = self.xfade_dry != dry || (mode.is_bypassed() && self.xfade_raw != raw);
        self.xfade_dry = dry;
        self.xfade_raw = raw;
        changed
    }
}

/// Offline helper scaling `dry` to match `wet`'s integrated LUFS (`ebur128 Mode::I`).
pub fn match_dry_buffer_to_wet_lufs(
    dry_l: &mut [f32],
    dry_r: &mut [f32],
    wet_l: &[f32],
    wet_r: &[f32],
    sample_rate: u32,
) -> Result<f32, DspError> {
    if sample_rate == 0 {
        return Err(DspError::InvalidSampleRate(sample_rate));
    }
    if dry_l.len() != dry_r.len() || wet_l.len() != wet_r.len() || dry_l.len() != wet_l.len() {
        return Err(DspError::ChannelLengthMismatch);
    }
    if dry_l.is_empty() {
        return Ok(0.0);
    }

    let dry_lufs = measure_stereo_lufs(dry_l, dry_r, sample_rate)?;
    let wet_lufs = measure_stereo_lufs(wet_l, wet_r, sample_rate)?;

    let match_db = if dry_lufs.is_finite() && wet_lufs.is_finite() {
        (wet_lufs - dry_lufs).clamp(-24.0, 24.0)
    } else {
        0.0
    };
    let gain = db_to_lin_f32(match_db);
    if (gain - 1.0).abs() > 1e-6 {
        for (l, r) in dry_l.iter_mut().zip(dry_r.iter_mut()) {
            *l *= gain;
            *r *= gain;
        }
    }
    Ok(match_db)
}
