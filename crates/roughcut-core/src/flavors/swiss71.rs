//! `swiss-71` (`SWISS 71`) — 1970s Portable 15-ips Field Tape (`docs/DSP_MATH.md` §3.1, §4).

use super::sign_nonzero;
use crate::config::FlavorEngine;
use crate::dsp::{
    db_to_lin, flavor_calibration_constants, flush_subnormal, glue_makeup_gain_db,
    glue_threshold_shift_db, glue_wet_mix, lin_to_db, one_pole_coeff, soft_knee_gain_reduction_db,
    CytomicSvf64, DcBlocker1, FlavorParams, MasteringFlavor, OnePoleSmoother, OversampleProfile,
    Oversampler2x, SvfMode, SwitchingEnvelope,
};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, PI};

const DEFAULT_SAMPLE_RATE: u32 = 48_000;
const DEFAULT_MACRO: f64 = 0.5;
const SMOOTHER_TAU_SEC: f64 = 0.010;
const PARAM_EPS: f64 = 1e-6;

// Stage 1: HF Magnetic Slew Limiter (1x rate)
const SLEW_SPLIT_HZ: f64 = 5_500.0;
const SLEW_DEPTH: f64 = 0.35;

// Stage 2: 2x-Oversampled Asymmetric Tape Hysteresis
const JA_M_S: f64 = 1.25;
const JA_ALPHA: f64 = 1.6e-3;
const JA_K_PIN: f64 = 0.478_75;
const JA_C: f64 = FRAC_1_SQRT_2 - 0.01;
const JA_BETA_BIAS: f64 = 0.035;
const JA_BIAS_OFFSET: f64 = 0.25;
const JA_ALPHA_D: f64 = 0.75;
const JA_TAYLOR_THRESHOLD: f64 = 1e-3;
const JA_DIV_GUARD: f64 = 1e-12;
const JA_MAX_M: f64 = 20.0;

// Stage 3: 15-ips Head Bump & Gap-Loss HF Roll-Off (1x rate)
const DIP_HZ: f64 = 42.0;
const DIP_Q: f64 = 1.20;
const DIP_GAIN_DB: f64 = -1.1;

const BUMP_HZ: f64 = 82.0;
const BUMP_Q: f64 = 1.45;
const BUMP_BASE_GAIN_DB: f64 = 1.6;
const BUMP_DRIVE_GAIN_DB: f64 = 2.0;

const GAP_LP_HZ: f64 = 15_500.0;
const GAP_LP_Q: f64 = 0.65;

const DRIVE_TRIM_SLOPE_DB: f64 = -1.8;

// Stage 4: Tape Feedback Compression (`GLUE`, 1x stereo)
const COMP_BASE_THRESHOLD_DB: f64 = -14.5;
const COMP_RATIO: f64 = 2.2;
const COMP_KNEE_DB: f64 = 9.0;
const COMP_ATTACK_MS: f64 = 8.0;
const COMP_RELEASE_MS: f64 = 120.0;
const COMP_MAX_GR_DB: f64 = 24.0;
const COMP_STEREO_LINK: f64 = 0.90;

#[inline]
fn sanitize_input(x: f32) -> f64 {
    let v = f64::from(x);
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

/// High-frequency magnetic slew-rate softening shaper (`DSP_MATH.md` §3.1).
#[inline]
#[must_use]
pub(crate) fn slew_limit_shaper(x: f64, h: f64, g_slew: f64) -> f64 {
    let phi = (h.abs() * g_slew * FRAC_PI_2).min(FRAC_PI_2);
    x - sign_nonzero(h) * (1.0 - phi.cos()) * SLEW_DEPTH
}

#[inline]
fn langevin_and_deriv(q: f64) -> (f64, f64) {
    if q.abs() < JA_TAYLOR_THRESHOLD {
        (q / 3.0, 1.0 / 3.0)
    } else {
        let coth = 1.0 / q.tanh();
        let l = coth - 1.0 / q;
        let l_prime = 1.0 / (q * q) - coth * coth + 1.0;
        (l, l_prime)
    }
}

#[inline]
fn f_hyst(m: f64, h: f64, h_d: f64, a: f64) -> f64 {
    let q = (h + JA_ALPHA * m) / a;
    let (l_q, l_prime_q) = langevin_and_deriv(q);
    let m_diff = JA_M_S * l_q - m;

    let delta = if h_d >= 0.0 { 1.0 } else { -1.0 };
    let delta_m = if m_diff != 0.0 && (delta >= 0.0) == (m_diff >= 0.0) {
        1.0
    } else {
        0.0
    };

    let f1_denom = (1.0 - JA_C) * delta * JA_K_PIN - JA_ALPHA * m_diff;
    let inv_a_ms = JA_M_S / a;
    let f2 = JA_C * inv_a_ms * l_prime_q;
    let f3 = 1.0 - JA_C * JA_ALPHA * inv_a_ms * l_prime_q;

    if f1_denom.abs() < JA_DIV_GUARD || f3.abs() < JA_DIV_GUARD {
        return 0.0;
    }

    let f1 = (1.0 - JA_C) * delta_m * m_diff / f1_denom;
    let slope = (f1 + f2) / f3;
    let dm_dt = h_d * slope;
    if dm_dt.is_finite() {
        dm_dt
    } else {
        0.0
    }
}

/// Origin small-signal susceptibility gain `mu_norm * (f2(0) / f3(0))` (`1.000000` at origin).
#[cfg(test)]
#[inline]
#[must_use]
pub(crate) fn hysteresis_origin_gain(drive: f64) -> f64 {
    let d = drive.clamp(0.0, 1.0);
    let a = JA_M_S / (2.0 + 3.0 * d);
    let (_, l_prime_0) = langevin_and_deriv(0.0);
    let inv_a_ms = JA_M_S / a;
    let f2_0 = JA_C * inv_a_ms * l_prime_0;
    let f3_0 = 1.0 - JA_C * JA_ALPHA * inv_a_ms * l_prime_0;
    let mu_norm = (3.0 * a) / (JA_C * JA_M_S) - JA_ALPHA;
    mu_norm * (f2_0 / f3_0)
}

#[derive(Debug, Clone, Copy)]
struct HystParams {
    g_d: f64,
    a: f64,
    mu_norm: f64,
}

impl HystParams {
    #[inline]
    fn from_drive(d: f64) -> Self {
        let a = JA_M_S / (2.0 + 3.0 * d);
        Self {
            g_d: db_to_lin(-3.0 + 9.0 * d),
            a,
            mu_norm: (3.0 * a) / (JA_C * JA_M_S) - JA_ALPHA,
        }
    }
}

#[inline]
fn hysteresis_field(u: f64, g_d: f64) -> f64 {
    let g_u = g_d * u;
    let bias_sgn = ((u + JA_BIAS_OFFSET) * 4.0).tanh();
    g_u + JA_BETA_BIAS * (g_u * g_u) * bias_sgn
}

#[derive(Debug, Clone)]
struct HysteresisState {
    m_prev: f64,
    h_prev: f64,
    h_d_prev: f64,
    dc_os: DcBlocker1,
}

impl HysteresisState {
    fn new(effective_os_sr: u32) -> Self {
        Self {
            m_prev: 0.0,
            h_prev: 0.0,
            h_d_prev: 0.0,
            dc_os: DcBlocker1::new(effective_os_sr),
        }
    }

    #[inline]
    fn step(&mut self, u: f64, dt: f64, p: HystParams) -> f64 {
        let h_cur = hysteresis_field(u, p.g_d);
        let h_d = ((1.0 + JA_ALPHA_D) / dt) * (h_cur - self.h_prev) - JA_ALPHA_D * self.h_d_prev;

        let k1 = dt * f_hyst(self.m_prev, self.h_prev, self.h_d_prev, p.a);
        let k2 = dt
            * f_hyst(
                self.m_prev + 0.5 * k1,
                0.5 * (h_cur + self.h_prev),
                0.5 * (h_d + self.h_d_prev),
                p.a,
            );
        let m_candidate = self.m_prev + k2;
        let (m_next, h_d_next) = if m_candidate.is_finite() && m_candidate.abs() <= JA_MAX_M {
            (m_candidate, h_d)
        } else {
            (0.0, 0.0)
        };

        self.m_prev = flush_subnormal(m_next);
        self.h_prev = flush_subnormal(h_cur);
        self.h_d_prev = flush_subnormal(h_d_next);

        self.dc_os.process(p.mu_norm * m_next / p.g_d)
    }

    fn reset(&mut self) {
        self.m_prev = 0.0;
        self.h_prev = 0.0;
        self.h_d_prev = 0.0;
        self.dc_os.reset();
    }
}

#[derive(Debug, Clone)]
struct TapeChannel {
    slew_lp: f64,
    os: Oversampler2x,
    dt_os: f64,
    hyst: HysteresisState,
    dip_42: CytomicSvf64,
    bump_82: CytomicSvf64,
    lp_15k5: CytomicSvf64,
}

impl TapeChannel {
    fn new(sample_rate: u32, initial_drive: f64) -> Self {
        let sr = sample_rate.max(1);
        let os = Oversampler2x::new(OversampleProfile::Master13th, sr);
        let effective_os_sr = if os.is_bypassed() {
            sr
        } else {
            sr.saturating_mul(2)
        };
        let dt_os = 1.0 / f64::from(effective_os_sr.max(1));

        Self {
            slew_lp: 0.0,
            os,
            dt_os,
            hyst: HysteresisState::new(effective_os_sr),
            dip_42: CytomicSvf64::new(SvfMode::Bell, sr, DIP_HZ, DIP_Q, DIP_GAIN_DB),
            bump_82: CytomicSvf64::new(
                SvfMode::Bell,
                sr,
                BUMP_HZ,
                BUMP_Q,
                BUMP_BASE_GAIN_DB + BUMP_DRIVE_GAIN_DB * initial_drive,
            ),
            lp_15k5: CytomicSvf64::new(SvfMode::LowPass, sr, GAP_LP_HZ, GAP_LP_Q, 0.0),
        }
    }

    #[inline]
    fn set_drive(&mut self, drive: f64) {
        self.bump_82.set_params(
            BUMP_HZ,
            BUMP_Q,
            BUMP_BASE_GAIN_DB + BUMP_DRIVE_GAIN_DB * drive,
        );
    }

    #[inline]
    fn process(
        &mut self,
        x: f64,
        alpha_slew: f64,
        g_slew: f64,
        hyst_params: HystParams,
        drive_trim: f64,
    ) -> f64 {
        // Stage 1: HF Magnetic Slew Limiter (1x rate)
        let l = flush_subnormal(self.slew_lp + alpha_slew * (x - self.slew_lp));
        self.slew_lp = l;
        let after_slew = slew_limit_shaper(x, x - l, g_slew);

        // Stage 2: 2x-Oversampled Asymmetric Tape Hysteresis + OS-rate DC blocker
        let hyst = &mut self.hyst;
        let dt_os = self.dt_os;
        let after_hyst = self
            .os
            .process(after_slew, |os_u| hyst.step(os_u, dt_os, hyst_params));

        // Stage 3: 15-ips Head Bump & Gap-Loss HF Roll-Off + DRIVE trim compensation
        let eq1 = self.dip_42.process(after_hyst);
        let eq2 = self.bump_82.process(eq1);
        let eq3 = self.lp_15k5.process(eq2);
        eq3 * drive_trim
    }

    fn reset(&mut self) {
        self.slew_lp = 0.0;
        self.os.reset();
        self.hyst.reset();
        self.dip_42.reset();
        self.bump_82.reset();
        self.lp_15k5.reset();
    }
}

/// `swiss-71` (`SWISS 71` — 1970s Portable 15-ips Field Tape) mastering flavor processor.
///
/// Stereo-bus-only architecture (`has_per_channel_stage = false`) combining HF magnetic slew
/// limiting, 2x-oversampled RK2 Jiles-Atherton hysteresis, 15-ips head-bump/gap-loss EQ, and a
/// 90% stereo-linked feedback tape compressor.
#[derive(Debug, Clone)]
pub struct Swiss71Flavor {
    alpha_slew: f64,
    channels: [TapeChannel; 2],
    comp_env: [SwitchingEnvelope; 2],
    y_wet_prev: [f64; 2],
    last_gr: [f64; 2],
    last_mix: f64,
    drive_smoother: OnePoleSmoother,
    glue_smoother: OnePoleSmoother,
    last_drive: f64,
    g_slew: f64,
    hyst_params: HystParams,
    drive_trim: f64,
    last_glue: f64,
    threshold_db: f64,
    knee_entry_lin: f64,
    mix: f64,
    makeup_lin: f64,
    initialized: bool,
}

impl Swiss71Flavor {
    /// Creates a new [`Swiss71Flavor`] pre-configured at `48_000 Hz`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_sample_rate(DEFAULT_SAMPLE_RATE)
    }

    fn with_sample_rate(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let fs = f64::from(sr);
        let alpha_slew = one_pole_coeff(1.0 / (2.0 * PI * SLEW_SPLIT_HZ), fs);
        let mut flavor = Self {
            alpha_slew,
            channels: [
                TapeChannel::new(sr, DEFAULT_MACRO),
                TapeChannel::new(sr, DEFAULT_MACRO),
            ],
            comp_env: [
                SwitchingEnvelope::new(COMP_ATTACK_MS, COMP_RELEASE_MS, sr),
                SwitchingEnvelope::new(COMP_ATTACK_MS, COMP_RELEASE_MS, sr),
            ],
            y_wet_prev: [0.0, 0.0],
            last_gr: [0.0, 0.0],
            last_mix: 0.0,
            drive_smoother: OnePoleSmoother::new(SMOOTHER_TAU_SEC, sr, DEFAULT_MACRO),
            glue_smoother: OnePoleSmoother::new(SMOOTHER_TAU_SEC, sr, DEFAULT_MACRO),
            last_drive: DEFAULT_MACRO,
            g_slew: 0.65 + 0.85 * DEFAULT_MACRO,
            hyst_params: HystParams::from_drive(DEFAULT_MACRO),
            drive_trim: 1.0,
            last_glue: DEFAULT_MACRO,
            threshold_db: COMP_BASE_THRESHOLD_DB,
            knee_entry_lin: 0.0,
            mix: 0.0,
            makeup_lin: 1.0,
            initialized: false,
        };
        flavor.update_drive_cache(DEFAULT_MACRO);
        flavor.update_glue_cache(DEFAULT_MACRO);
        flavor
    }

    #[inline]
    fn update_drive_cache(&mut self, drive: f64) {
        self.channels[0].set_drive(drive);
        self.channels[1].set_drive(drive);
        self.g_slew = 0.65 + 0.85 * drive;
        self.hyst_params = HystParams::from_drive(drive);
        self.drive_trim = db_to_lin(DRIVE_TRIM_SLOPE_DB * (drive - 0.5));
        self.last_drive = drive;
    }

    #[inline]
    fn update_glue_cache(&mut self, glue: f64) {
        let threshold_db = COMP_BASE_THRESHOLD_DB + glue_threshold_shift_db(glue);
        self.threshold_db = threshold_db;
        self.knee_entry_lin = db_to_lin(threshold_db - 0.5 * COMP_KNEE_DB);
        self.mix = glue_wet_mix(glue);
        self.makeup_lin = db_to_lin(glue_makeup_gain_db(glue));
        self.last_glue = glue;
    }

    #[inline]
    fn compress_channel(
        &mut self,
        idx: usize,
        x: f64,
        det: f64,
        threshold_db: f64,
        knee_entry_lin: f64,
    ) -> f64 {
        let gr_db = if det <= knee_entry_lin && self.comp_env[idx].state() == 0.0 {
            0.0
        } else {
            let target_gr = if det > knee_entry_lin {
                let det_db = lin_to_db(det);
                (-soft_knee_gain_reduction_db(
                    det_db,
                    threshold_db,
                    COMP_RATIO,
                    COMP_KNEE_DB,
                ))
                .clamp(0.0, COMP_MAX_GR_DB)
            } else {
                0.0
            };
            self.comp_env[idx]
                .process(target_gr)
                .clamp(0.0, COMP_MAX_GR_DB)
        };

        let comp_gain = if gr_db == 0.0 {
            1.0
        } else {
            db_to_lin(-gr_db)
        };
        let y_wet = flush_subnormal(x * comp_gain);
        self.y_wet_prev[idx] = y_wet;
        self.last_gr[idx] = gr_db;
        y_wet
    }
}

impl Default for Swiss71Flavor {
    fn default() -> Self {
        Self::new()
    }
}

impl MasteringFlavor for Swiss71Flavor {
    fn id(&self) -> &'static str {
        FlavorEngine::Swiss71.id()
    }

    fn display_name(&self) -> &'static str {
        FlavorEngine::Swiss71.display_name()
    }

    fn calibration_ref_lufs(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::Swiss71).0
    }

    fn calibration_crest_slope(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::Swiss71).1
    }

    fn has_per_channel_stage(&self) -> bool {
        false
    }

    fn prepare(&mut self, sample_rate: u32, _num_channel_slots: usize) {
        *self = Self::with_sample_rate(sample_rate);
    }

    fn reset(&mut self) {
        self.channels[0].reset();
        self.channels[1].reset();
        self.comp_env[0].reset();
        self.comp_env[1].reset();
        self.y_wet_prev = [0.0, 0.0];
        self.last_gr = [0.0, 0.0];
        self.last_mix = 0.0;
        self.drive_smoother.reset(DEFAULT_MACRO);
        self.glue_smoother.reset(DEFAULT_MACRO);
        self.update_drive_cache(DEFAULT_MACRO);
        self.update_glue_cache(DEFAULT_MACRO);
        self.initialized = false;
    }

    #[inline]
    fn process_bus_sample(&mut self, left: f32, right: f32, params: FlavorParams) -> (f32, f32) {
        let target_drive = if params.drive.is_finite() {
            f64::from(params.drive).clamp(0.0, 1.0)
        } else {
            self.drive_smoother.current()
        };
        let target_glue = if params.glue.is_finite() {
            f64::from(params.glue).clamp(0.0, 1.0)
        } else {
            self.glue_smoother.current()
        };

        if !self.initialized {
            self.initialized = true;
            self.drive_smoother.reset(target_drive);
            self.glue_smoother.reset(target_glue);
            self.update_drive_cache(target_drive);
            self.update_glue_cache(target_glue);
        } else {
            self.drive_smoother.set_target(target_drive);
            self.glue_smoother.set_target(target_glue);
            let d = self.drive_smoother.step();
            let raw_g = self.glue_smoother.step();
            let g = if target_glue == 0.0 && raw_g < PARAM_EPS {
                0.0
            } else {
                raw_g
            };
            if (d - self.last_drive).abs() > PARAM_EPS {
                self.update_drive_cache(d);
            }
            if (g - self.last_glue).abs() > PARAM_EPS || (g == 0.0 && self.last_glue != 0.0) {
                self.update_glue_cache(g);
            }
        }

        let g_slew = self.g_slew;
        let hyst_params = self.hyst_params;
        let drive_trim = self.drive_trim;

        let x_l = self.channels[0].process(
            sanitize_input(left),
            self.alpha_slew,
            g_slew,
            hyst_params,
            drive_trim,
        );
        let x_r = self.channels[1].process(
            sanitize_input(right),
            self.alpha_slew,
            g_slew,
            hyst_params,
            drive_trim,
        );

        // Stage 4: Tape Feedback Compression (`GLUE`, 1x stereo, 90% stereo link)
        let det_l = self.y_wet_prev[0].abs();
        let det_r = self.y_wet_prev[1].abs();
        let det_max = det_l.max(det_r);
        let u_l = COMP_STEREO_LINK * det_max + (1.0 - COMP_STEREO_LINK) * det_l;
        let u_r = COMP_STEREO_LINK * det_max + (1.0 - COMP_STEREO_LINK) * det_r;

        let threshold_db = self.threshold_db;
        let knee_entry_lin = self.knee_entry_lin;

        let y_wet_l = self.compress_channel(0, x_l, u_l, threshold_db, knee_entry_lin);
        let y_wet_r = self.compress_channel(1, x_r, u_r, threshold_db, knee_entry_lin);

        let mix = self.mix;
        let makeup_lin = self.makeup_lin;
        self.last_mix = mix;

        let out_l = (1.0 - mix) * x_l + mix * makeup_lin * y_wet_l;
        let out_r = (1.0 - mix) * x_r + mix * makeup_lin * y_wet_r;
        (out_l as f32, out_r as f32)
    }

    #[inline]
    fn gain_reduction_db(&self) -> f32 {
        (self.last_mix * 0.5 * (self.last_gr[0] + self.last_gr[1])).max(0.0) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::db_to_lin_f32;

    fn sine_rms_db_through_bus(
        flavor: &mut Swiss71Flavor,
        freq_hz: f64,
        amp: f32,
        sample_rate: u32,
        frames: usize,
        params: FlavorParams,
    ) -> f64 {
        let mut sum_sq_out = 0.0_f64;
        let mut sum_sq_in = 0.0_f64;
        let settle = frames / 2;
        for i in 0..frames {
            let s = amp * (2.0 * PI * freq_hz * i as f64 / f64::from(sample_rate)).sin() as f32;
            let (ol, _) = flavor.process_bus_sample(s, s, params);
            if i >= settle {
                let fi = f64::from(s);
                let fo = f64::from(ol);
                sum_sq_in += fi * fi;
                sum_sq_out += fo * fo;
            }
        }
        10.0 * (sum_sq_out / sum_sq_in.max(1e-30)).max(1e-30).log10()
    }

    #[test]
    fn metadata_and_pre_prepare_safety() {
        let mut flavor = Swiss71Flavor::default();
        assert_eq!(flavor.id(), "swiss-71");
        assert_eq!(flavor.display_name(), "SWISS 71");
        assert!((flavor.calibration_ref_lufs() - (-16.5)).abs() < 1e-6);
        assert!((flavor.calibration_crest_slope() - 0.25).abs() < 1e-6);
        assert!(!flavor.has_per_channel_stage());

        let (l, r) = flavor.process_bus_sample(0.1, -0.1, FlavorParams::default());
        assert!(l.is_finite() && r.is_finite());
    }

    #[test]
    fn origin_slopes_and_stage2_small_signal_unity() {
        let eps = 1e-6_f64;
        for drive in [0.0, 0.5, 1.0] {
            let g_slew = 0.65 + 0.85 * drive;
            assert_eq!(slew_limit_shaper(0.0, 0.0, g_slew).to_bits(), 0.0_f64.to_bits());
            let slew_slope = (slew_limit_shaper(eps, eps, g_slew)
                - slew_limit_shaper(-eps, -eps, g_slew))
                / (2.0 * eps);
            assert!(
                (slew_slope - 1.0).abs() < 1e-5,
                "slew_limit_shaper origin slope error at drive={drive}: {slew_slope}"
            );

            let hyst_gain = hysteresis_origin_gain(drive);
            assert!(
                (hyst_gain - 1.0).abs() < 1e-5,
                "hysteresis_origin_gain error at drive={drive}: {hyst_gain}"
            );

            // Stage 2 unity small-signal (-40 dBFS) 1 kHz gain
            let sr = 48_000_u32;
            let frames = sr as usize;
            let amp = db_to_lin(-40.0);
            let mut os = Oversampler2x::new(OversampleProfile::Master13th, sr);
            let os_sr = if os.is_bypassed() { sr } else { sr * 2 };
            let dt = 1.0 / f64::from(os_sr);
            let mut hyst = HysteresisState::new(os_sr);
            let p = HystParams::from_drive(drive);

            let mut in_sq = 0.0_f64;
            let mut out_sq = 0.0_f64;
            for i in 0..frames {
                let x = amp * (2.0 * PI * 1_000.0 * i as f64 / f64::from(sr)).sin();
                let y = os.process(x, |os_u| hyst.step(os_u, dt, p));
                if i >= frames / 2 {
                    in_sq += x * x;
                    out_sq += y * y;
                }
            }
            let gain_db = 10.0 * (out_sq / in_sq).log10();
            assert!(
                gain_db.abs() < 0.25,
                "Stage 2 small-signal 1 kHz gain drift at drive={drive}: {gain_db} dB"
            );
        }
    }

    #[test]
    fn hysteresis_smooth_bias_crossing_and_origin_slope() {
        let eps = 1e-6_f64;
        let os_sr = 96_000_u32;
        let dt = 1.0 / f64::from(os_sr);
        let du = 1e-4_f64;

        for drive in [0.0_f64, 0.5, 1.0] {
            let p = HystParams::from_drive(drive);
            assert!(
                hysteresis_field(0.0, p.g_d).abs() < 1e-12,
                "drive={drive}: expected zero hysteresis_field at origin"
            );

            let field_central_slope =
                ((hysteresis_field(eps, p.g_d) - hysteresis_field(-eps, p.g_d)) / (2.0 * eps))
                    / p.g_d;
            let field_fwd_slope = (hysteresis_field(eps, p.g_d) / eps) / p.g_d;
            assert!(
                (field_central_slope - 1.0).abs() < 1e-5,
                "drive={drive}: expected normalized central origin slope 1.0, got {field_central_slope}"
            );
            assert!(
                (field_fwd_slope - 1.0).abs() < 1e-5,
                "drive={drive}: expected normalized forward origin slope 1.0, got {field_fwd_slope}"
            );
            assert!(
                (field_central_slope * hysteresis_origin_gain(drive) - 1.0).abs() < 1e-5,
                "drive={drive}: expected combined origin slope 1.0"
            );

            let mut hyst = HysteresisState::new(os_sr);
            let mut y = Vec::with_capacity(3_501);
            for k in 0..=3_500_usize {
                let u = -(k as f64) * du;
                y.push(hyst.step(u, dt, p));
            }

            let mut max_first_diff = 0.0_f64;
            let mut max_second_diff = 0.0_f64;
            for k in 2_200..=2_800_usize {
                assert!(
                    y[k].is_finite(),
                    "drive={drive}: non-finite hysteresis output at k={k}"
                );
                let d1 = (y[k] - y[k - 1]).abs();
                let d2 = (y[k] - 2.0 * y[k - 1] + y[k - 2]).abs();
                max_first_diff = max_first_diff.max(d1);
                max_second_diff = max_second_diff.max(d2);
            }
            assert!(
                max_first_diff < 3.0 * du,
                "drive={drive}: step jump across u=-0.25 exceeded smooth bound: {max_first_diff}"
            );
            assert!(
                max_second_diff < 5e-5,
                "drive={drive}: differentiator impulse across u=-0.25: {max_second_diff}"
            );
        }
    }

    #[test]
    fn stability_across_sample_rates_hot_bursts_and_subnormals() {
        for sr in [44_100_u32, 48_000, 96_000] {
            for (drive, glue) in [(0.0, 0.0), (0.5, 0.5), (1.0, 1.0)] {
                let mut flavor = Swiss71Flavor::new();
                flavor.prepare(sr, 4);
                let params = FlavorParams { drive, glue };

                // Impulse + extreme spike + +12 dBFS burst + subnormal tail + silence flush
                let burst_amp = db_to_lin_f32(12.0);
                for i in 0..8_192_usize {
                    let (sl, sr_sample) = match i {
                        0 => (1.0_f32, -1.0_f32),
                        100 => (4.0_f32, 4.0_f32),
                        200 => (64.0_f32, -64.0_f32),
                        500..=3_500 => {
                            let s = burst_amp
                                * (2.0 * PI * 220.0 * i as f64 / f64::from(sr)).sin() as f32;
                            (s, s * 0.8)
                        }
                        3_501..=4_500 => (1e-40_f32, -1e-40_f32),
                        _ => (0.0_f32, 0.0_f32),
                    };

                    let (ol, or) = flavor.process_bus_sample(sl, sr_sample, params);
                    assert!(
                        ol.is_finite() && or.is_finite(),
                        "non-finite output at sr={sr}, drive={drive}, glue={glue}, frame={i}"
                    );
                    let gr = flavor.gain_reduction_db();
                    assert!(
                        gr.is_finite() && (0.0..=24.0).contains(&gr),
                        "invalid GR {gr} at sr={sr}, frame={i}"
                    );
                }

                // NaN/Inf resilience check
                let (nl, nr) = flavor.process_bus_sample(f32::NAN, f32::INFINITY, params);
                assert!(nl.is_finite() && nr.is_finite());

                // Reset determinism check
                flavor.reset();
                let (a_l, a_r) = flavor.process_bus_sample(0.25, -0.25, params);
                flavor.reset();
                let (b_l, b_r) = flavor.process_bus_sample(0.25, -0.25, params);
                assert_eq!(a_l.to_bits(), b_l.to_bits());
                assert_eq!(a_r.to_bits(), b_r.to_bits());
            }
        }
    }

    #[test]
    fn frequency_response_head_bump_and_gap_rolloff() {
        let sr = 48_000_u32;
        let frames = sr as usize;
        let test_amp = db_to_lin_f32(-36.0);

        let mut rel_82_by_drive = Vec::new();
        for drive in [0.0_f32, 0.5, 1.0] {
            let params = FlavorParams { drive, glue: 0.0 };
            let mut flavor = Swiss71Flavor::new();
            flavor.prepare(sr, 2);
            let g_1k = sine_rms_db_through_bus(&mut flavor, 1_000.0, test_amp, sr, frames, params);

            flavor.reset();
            let g_82 = sine_rms_db_through_bus(&mut flavor, 82.0, test_amp, sr, frames, params);

            flavor.reset();
            let g_16k =
                sine_rms_db_through_bus(&mut flavor, 16_000.0, test_amp, sr, frames, params);

            let rel_82 = g_82 - g_1k;
            let rel_16k = g_16k - g_1k;
            assert!(
                rel_82 > 1.0,
                "expected 82 Hz head-bump boost at drive={drive}, got {rel_82} dB"
            );
            assert!(
                rel_16k < -2.5,
                "expected 15.5 kHz LP roll-off at 16 kHz (drive={drive}), got {rel_16k} dB"
            );
            rel_82_by_drive.push(rel_82);
        }

        assert!(
            rel_82_by_drive[1] > rel_82_by_drive[0] + 0.7,
            "82 Hz bump did not rise from drive=0.0 to 0.5: {rel_82_by_drive:?}"
        );
        assert!(
            rel_82_by_drive[2] > rel_82_by_drive[1] + 0.7,
            "82 Hz bump did not rise from drive=0.5 to 1.0: {rel_82_by_drive:?}"
        );
    }

    #[test]
    fn glue_compression_range_stereo_link_and_live_sweep() {
        let sr = 48_000_u32;
        let frames = sr as usize;

        // 12 dB crest factor signal at -16.5 dBFS RMS:
        // 10% duty-cycle -4.5 dBFS burst + 90% -20 dBFS bed -> RMS ~ -16.53 dBFS.
        let bed_amp = db_to_lin_f32(-20.0);
        let burst_amp = db_to_lin_f32(-4.5);
        let mut signal = Vec::with_capacity(frames);
        let mut sq_sum = 0.0_f64;
        for i in 0..frames {
            let phase_in_half_sec = i % (sr as usize / 2);
            let amp = if phase_in_half_sec < (sr as usize / 20) {
                burst_amp
            } else {
                bed_amp
            };
            let s = amp * (2.0 * PI * 400.0 * i as f64 / f64::from(sr)).sin() as f32;
            sq_sum += f64::from(s) * f64::from(s);
            signal.push(s);
        }
        let rms_db = 10.0 * (sq_sum / frames as f64).log10();
        assert!((rms_db - (-16.5)).abs() < 0.25, "test signal RMS {rms_db} dBFS");

        let measure_max_gr = |glue: f32| -> f32 {
            let mut flavor = Swiss71Flavor::new();
            flavor.prepare(sr, 2);
            let params = FlavorParams { drive: 0.5, glue };
            let mut max_gr = 0.0_f32;
            for &s in &signal {
                let _ = flavor.process_bus_sample(s, s, params);
                max_gr = max_gr.max(flavor.gain_reduction_db());
            }
            max_gr
        };

        let gr_0 = measure_max_gr(0.0);
        let gr_05 = measure_max_gr(0.5);
        let gr_10 = measure_max_gr(1.0);

        assert_eq!(gr_0.to_bits(), 0.0_f32.to_bits(), "GLUE=0.0 must yield 0.0 dB GR");
        assert!(
            (1.8..=4.2).contains(&gr_05),
            "expected ~2-4 dB GR at GLUE=0.5 on -16.5 dBFS (12 dB CF) signal, got {gr_05} dB"
        );
        assert!(
            gr_10 > gr_05 + 1.0,
            "expected deeper compression at GLUE=1.0 ({gr_10} dB) vs GLUE=0.5 ({gr_05} dB)"
        );

        // 90% stereo link check: driving only left channel still yields strong linked GR.
        let mut linked = Swiss71Flavor::new();
        linked.prepare(sr, 2);
        let mut max_linked_gr = 0.0_f32;
        for &s in &signal {
            let _ = linked.process_bus_sample(s, 0.0, FlavorParams { drive: 0.5, glue: 0.5 });
            max_linked_gr = max_linked_gr.max(linked.gain_reduction_db());
        }
        assert!(
            max_linked_gr > 1.5,
            "expected strong 90%-linked GR with silent right channel, got {max_linked_gr} dB"
        );

        // Live parameter sweep continuity check (no clicks/discontinuities)
        let mut sweep = Swiss71Flavor::new();
        sweep.prepare(sr, 2);
        let mut prev_l = 0.0_f32;
        let mut max_step = 0.0_f32;
        for i in 0..4_800_usize {
            let t = i as f32 / 4_800.0;
            let s = 0.2 * (2.0 * PI * 440.0 * i as f64 / f64::from(sr)).sin() as f32;
            let (ol, _) = sweep.process_bus_sample(
                s,
                s,
                FlavorParams {
                    drive: t,
                    glue: t,
                },
            );
            if i > 10 {
                max_step = max_step.max((ol - prev_l).abs());
            }
            prev_l = ol;
        }
        assert!(
            max_step < 0.05,
            "unexpected discontinuity during live DRIVE/GLUE sweep: {max_step}"
        );
    }
}
