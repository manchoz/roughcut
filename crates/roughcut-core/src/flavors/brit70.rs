//! `brit-70` (`BRIT 70`) — 1970s UK Transformer & Diode-Bridge Mastering Flavor (`docs/DSP_MATH.md` §3.3, §4).

use super::{sanitize_unit, sign_nonzero};
use crate::config::FlavorEngine;
use crate::dsp::calibrate::flavor_calibration_constants;
use crate::dsp::flavor::{FlavorParams, MasteringFlavor};
use crate::dsp::master_macros::{glue_makeup_gain_db, glue_threshold_shift_db, glue_wet_mix};
use crate::dsp::primitives::{
    db_to_lin, flush_subnormal, lin_to_db, one_pole_coeff, soft_knee_gain_reduction_db,
    CytomicSvf64, DcBlocker1, OnePoleSmoother, OversampleProfile, Oversampler2x, SvfMode,
    SwitchingEnvelope,
};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2};

const PARAM_SMOOTH_SEC: f64 = 0.010;
const TX_SHELF_HZ: f64 = 250.0;
const TX_PRE_EMPHASIS_DB: f64 = 4.5;
const WEIGHT_BELL_HZ: f64 = 280.0;
const WEIGHT_BELL_Q: f64 = 0.85;
const AIR_SHELF_HZ: f64 = 12_000.0;
const AIR_SHELF_GAIN_DB: f64 = 0.8;
const DRIVE_TRIM_SLOPE_DB: f64 = 1.4;
const COMP_BASE_THRESHOLD_DB: f64 = -15.0;
const COMP_RATIO: f64 = 3.0;
const COMP_KNEE_DB: f64 = 12.0;
const COMP_ATTACK_MS: f64 = 12.0;
const COMP_REL_FAST_MS: f64 = 100.0;
const COMP_REL_SLOW_MS: f64 = 450.0;
const MAX_GR_DB: f64 = 24.0;
const STEREO_LINK: f64 = 0.85;

/// Frequency-emphasized iron-nickel core waveshaper (`DSP_MATH.md` §3.3).
///
/// Exhibits exact `1.000000` unity small-signal slope at the origin while blending
/// sinusoidal magnetic bridge saturation with subtle even/odd core asymmetry.
#[inline]
#[must_use]
pub(crate) fn iron_core_shaper(u: f64, g_tx: f64) -> f64 {
    if !u.is_finite() {
        return 0.0;
    }
    let g = if g_tx.is_finite() && g_tx > 1e-12 {
        g_tx
    } else {
        1.0
    };
    let u_d = g * u;
    let u2 = u_d * u_d;
    let even_asym = if u2 < 700.0 {
        0.03 * u2 * (-u2).exp()
    } else {
        0.0
    };
    (0.65 * u_d.clamp(-FRAC_PI_2, FRAC_PI_2).sin() + 0.35 * u_d.tanh() + even_asym) / g
}

/// Post-compressor diode-bridge line-amp saturator (`DSP_MATH.md` §3.3).
///
/// Exhibits exact `1.000000` small-signal origin slope and odd-symmetric cosine softening.
#[inline]
#[must_use]
pub(crate) fn line_amp_shaper(y: f64) -> f64 {
    if !y.is_finite() {
        return 0.0;
    }
    let phi = (y.abs() * 0.45).min(1.0);
    y - sign_nonzero(y) * (1.0 - phi.cos()) * 0.15
}

/// Per-channel `250 Hz` pre/de-emphasized iron-nickel transformer stage (`Stage 1`).
#[derive(Debug, Clone)]
struct BritChannelState {
    pre_shelf: CytomicSvf64,
    os: Oversampler2x,
    dc: DcBlocker1,
    de_shelf: CytomicSvf64,
    drive_smoother: OnePoleSmoother,
    initialized: bool,
}

impl BritChannelState {
    fn new(sample_rate: u32) -> Self {
        Self {
            pre_shelf: CytomicSvf64::new(
                SvfMode::LowShelf,
                sample_rate,
                TX_SHELF_HZ,
                FRAC_1_SQRT_2,
                TX_PRE_EMPHASIS_DB,
            ),
            os: Oversampler2x::new(OversampleProfile::Channel9th, sample_rate),
            dc: DcBlocker1::new(sample_rate),
            de_shelf: CytomicSvf64::new(
                SvfMode::LowShelf,
                sample_rate,
                TX_SHELF_HZ,
                FRAC_1_SQRT_2,
                -TX_PRE_EMPHASIS_DB,
            ),
            drive_smoother: OnePoleSmoother::new(PARAM_SMOOTH_SEC, sample_rate, 0.5),
            initialized: false,
        }
    }

    fn reset(&mut self) {
        self.pre_shelf.reset();
        self.os.reset();
        self.dc.reset();
        self.de_shelf.reset();
        self.drive_smoother.reset(0.5);
        self.initialized = false;
    }

    #[inline]
    fn process(&mut self, sample: f32, target_drive: f64) -> f32 {
        let d = if !self.initialized {
            self.drive_smoother.reset(target_drive);
            self.initialized = true;
            target_drive
        } else {
            self.drive_smoother.set_target(target_drive);
            self.drive_smoother.step()
        };

        let x = if sample.is_finite() {
            f64::from(sample)
        } else {
            0.0
        };
        let g_tx = 0.65 + 0.95 * d;
        let pre = self.pre_shelf.process(x);
        let sat = self.os.process(pre, |u| iron_core_shaper(u, g_tx));
        let dc_clean = self.dc.process(sat);
        self.de_shelf.process(dc_clean) as f32
    }
}

/// 1970s UK Transformer & Diode-Bridge mastering flavor (`brit-70`).
#[derive(Debug, Clone)]
pub struct Brit70Flavor {
    sample_rate_f64: f64,
    channels: Vec<BritChannelState>,
    weight_bell: [CytomicSvf64; 2],
    air_shelf: [CytomicSvf64; 2],
    line_amp_os: [Oversampler2x; 2],
    drive_smoother: OnePoleSmoother,
    glue_smoother: OnePoleSmoother,
    bus_initialized: bool,
    last_bus_drive: f64,
    drive_trim_lin: f64,
    last_bus_glue: f64,
    threshold_db: f64,
    knee_entry_lin: f64,
    makeup_lin: f64,
    last_mix: f64,
    alpha_att: f64,
    comp_env_fast: [SwitchingEnvelope; 2],
    comp_env_slow: [SwitchingEnvelope; 2],
    gr_db: [f64; 2],
    y_wet_prev: [f64; 2],
}

impl Brit70Flavor {
    /// Creates a `Brit70Flavor` initialized at `48_000 Hz` so `process_bus_sample` is safe before `prepare()`.
    #[must_use]
    pub fn new() -> Self {
        Self::build(48_000, 0)
    }

    fn build(sample_rate: u32, num_channel_slots: usize) -> Self {
        let sr = sample_rate.max(1);
        let fs = f64::from(sr);
        let initial_drive = 0.5;
        let initial_glue = 0.5;
        let threshold_db = COMP_BASE_THRESHOLD_DB + glue_threshold_shift_db(initial_glue);
        let knee_entry_lin = db_to_lin(threshold_db - 0.5 * COMP_KNEE_DB);
        let makeup_lin = db_to_lin(glue_makeup_gain_db(initial_glue));
        let last_mix = glue_wet_mix(initial_glue);

        let weight_gain_db = 0.6 + 1.0 * initial_drive;
        let channels = (0..num_channel_slots)
            .map(|_| BritChannelState::new(sr))
            .collect();

        Self {
            sample_rate_f64: fs,
            channels,
            weight_bell: [
                CytomicSvf64::new(
                    SvfMode::Bell,
                    sr,
                    WEIGHT_BELL_HZ,
                    WEIGHT_BELL_Q,
                    weight_gain_db,
                ),
                CytomicSvf64::new(
                    SvfMode::Bell,
                    sr,
                    WEIGHT_BELL_HZ,
                    WEIGHT_BELL_Q,
                    weight_gain_db,
                ),
            ],
            air_shelf: [
                CytomicSvf64::new(
                    SvfMode::HighShelf,
                    sr,
                    AIR_SHELF_HZ,
                    FRAC_1_SQRT_2,
                    AIR_SHELF_GAIN_DB,
                ),
                CytomicSvf64::new(
                    SvfMode::HighShelf,
                    sr,
                    AIR_SHELF_HZ,
                    FRAC_1_SQRT_2,
                    AIR_SHELF_GAIN_DB,
                ),
            ],
            line_amp_os: [
                Oversampler2x::new(OversampleProfile::Master13th, sr),
                Oversampler2x::new(OversampleProfile::Master13th, sr),
            ],
            drive_smoother: OnePoleSmoother::new(PARAM_SMOOTH_SEC, sr, initial_drive),
            glue_smoother: OnePoleSmoother::new(PARAM_SMOOTH_SEC, sr, initial_glue),
            bus_initialized: false,
            last_bus_drive: initial_drive,
            drive_trim_lin: 1.0,
            last_bus_glue: initial_glue,
            threshold_db,
            knee_entry_lin,
            makeup_lin,
            last_mix,
            alpha_att: one_pole_coeff(COMP_ATTACK_MS * 1e-3, fs),
            comp_env_fast: [
                SwitchingEnvelope::new(COMP_ATTACK_MS, COMP_REL_FAST_MS, sr),
                SwitchingEnvelope::new(COMP_ATTACK_MS, COMP_REL_FAST_MS, sr),
            ],
            comp_env_slow: [
                SwitchingEnvelope::new(COMP_ATTACK_MS, COMP_REL_SLOW_MS, sr),
                SwitchingEnvelope::new(COMP_ATTACK_MS, COMP_REL_SLOW_MS, sr),
            ],
            gr_db: [0.0, 0.0],
            y_wet_prev: [0.0, 0.0],
        }
    }

    #[inline]
    fn apply_bus_drive_coeffs(&mut self, d: f64) {
        let weight_gain_db = 0.6 + 1.0 * d;
        self.weight_bell[0].set_params(WEIGHT_BELL_HZ, WEIGHT_BELL_Q, weight_gain_db);
        self.weight_bell[1].set_params(WEIGHT_BELL_HZ, WEIGHT_BELL_Q, weight_gain_db);
        self.drive_trim_lin = db_to_lin(-DRIVE_TRIM_SLOPE_DB * (d - 0.5));
        self.last_bus_drive = d;
    }

    #[inline]
    fn apply_bus_glue_coeffs(&mut self, g: f64) {
        self.threshold_db = COMP_BASE_THRESHOLD_DB + glue_threshold_shift_db(g);
        self.knee_entry_lin = db_to_lin(self.threshold_db - 0.5 * COMP_KNEE_DB);
        self.makeup_lin = db_to_lin(glue_makeup_gain_db(g));
        self.last_mix = glue_wet_mix(g);
        self.last_bus_glue = g;
    }

    #[inline]
    fn step_comp_channel(&mut self, c: usize, x_c: f64, e_link_c: f64) -> f64 {
        if e_link_c <= self.knee_entry_lin
            && self.gr_db[c] == 0.0
            && self.comp_env_fast[c].state() == 0.0
            && self.comp_env_slow[c].state() == 0.0
        {
            let y_wet = flush_subnormal(x_c);
            self.y_wet_prev[c] = y_wet;
            return (1.0 - self.last_mix) * x_c + self.last_mix * self.makeup_lin * y_wet;
        }

        let r_db = if e_link_c > self.knee_entry_lin {
            let u_db = lin_to_db(e_link_c);
            (-soft_knee_gain_reduction_db(u_db, self.threshold_db, COMP_RATIO, COMP_KNEE_DB))
                .max(0.0)
        } else {
            0.0
        };

        let e_fast = self.comp_env_fast[c].process(r_db);
        let e_slow = self.comp_env_slow[c].process(r_db);

        if r_db > self.gr_db[c] {
            self.gr_db[c] =
                flush_subnormal(self.gr_db[c] + self.alpha_att * (r_db - self.gr_db[c]))
                    .clamp(0.0, MAX_GR_DB);
        } else if self.gr_db[c] > 0.0 {
            let lambda = (e_slow / e_fast.max(0.01)).clamp(0.0, 1.0);
            let tau_rel_eff_ms =
                COMP_REL_FAST_MS + lambda * (COMP_REL_SLOW_MS - COMP_REL_FAST_MS);
            let alpha_rel = one_pole_coeff(tau_rel_eff_ms * 1e-3, self.sample_rate_f64);
            self.gr_db[c] = flush_subnormal(self.gr_db[c] + alpha_rel * (r_db - self.gr_db[c]))
                .clamp(0.0, MAX_GR_DB);
        }

        let atten_lin = if self.gr_db[c] == 0.0 {
            1.0
        } else {
            db_to_lin(-self.gr_db[c])
        };
        let y_wet = flush_subnormal(x_c * atten_lin);
        self.y_wet_prev[c] = y_wet;

        (1.0 - self.last_mix) * x_c + self.last_mix * self.makeup_lin * y_wet
    }
}

impl Default for Brit70Flavor {
    fn default() -> Self {
        Self::new()
    }
}

impl MasteringFlavor for Brit70Flavor {
    fn id(&self) -> &'static str {
        FlavorEngine::Brit70.id()
    }

    fn display_name(&self) -> &'static str {
        FlavorEngine::Brit70.display_name()
    }

    fn calibration_ref_lufs(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::Brit70).0
    }

    fn calibration_crest_slope(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::Brit70).1
    }

    fn has_per_channel_stage(&self) -> bool {
        true
    }

    fn prepare(&mut self, sample_rate: u32, num_channel_slots: usize) {
        *self = Self::build(sample_rate, num_channel_slots);
    }

    fn reset(&mut self) {
        for ch in &mut self.channels {
            ch.reset();
        }
        self.weight_bell[0].reset();
        self.weight_bell[1].reset();
        self.air_shelf[0].reset();
        self.air_shelf[1].reset();
        self.line_amp_os[0].reset();
        self.line_amp_os[1].reset();
        self.drive_smoother.reset(0.5);
        self.glue_smoother.reset(0.5);
        self.bus_initialized = false;
        self.apply_bus_drive_coeffs(0.5);
        self.apply_bus_glue_coeffs(0.5);
        self.comp_env_fast[0].reset();
        self.comp_env_fast[1].reset();
        self.comp_env_slow[0].reset();
        self.comp_env_slow[1].reset();
        self.gr_db = [0.0, 0.0];
        self.y_wet_prev = [0.0, 0.0];
    }

    #[inline]
    fn process_channel_sample(
        &mut self,
        channel_slot: usize,
        _track_index: usize,
        _channel_in_track: usize,
        sample: f32,
        params: FlavorParams,
    ) -> f32 {
        let Some(ch) = self.channels.get_mut(channel_slot) else {
            return sample;
        };
        let target_drive = sanitize_unit(params.drive, 0.5);
        ch.process(sample, target_drive)
    }

    #[inline]
    fn process_bus_sample(&mut self, left: f32, right: f32, params: FlavorParams) -> (f32, f32) {
        let target_drive = sanitize_unit(params.drive, 0.5);
        let target_glue = sanitize_unit(params.glue, 0.5);

        if !self.bus_initialized {
            self.drive_smoother.reset(target_drive);
            self.glue_smoother.reset(target_glue);
            self.apply_bus_drive_coeffs(target_drive);
            self.apply_bus_glue_coeffs(target_glue);
            self.bus_initialized = true;
        } else {
            self.drive_smoother.set_target(target_drive);
            self.glue_smoother.set_target(target_glue);
            let d = self.drive_smoother.step();
            let raw_g = self.glue_smoother.step();
            let g = if target_glue == 0.0 && raw_g < 1e-6 {
                0.0
            } else {
                raw_g
            };
            if (d - self.last_bus_drive).abs() > 1e-6 {
                self.apply_bus_drive_coeffs(d);
            }
            if (g - self.last_bus_glue).abs() > 1e-6
                || (g == 0.0 && self.last_bus_glue != 0.0)
            {
                self.apply_bus_glue_coeffs(g);
            }
        }

        let in_l = if left.is_finite() {
            f64::from(left)
        } else {
            0.0
        };
        let in_r = if right.is_finite() {
            f64::from(right)
        } else {
            0.0
        };

        // Stage 2: 280 Hz low-mid weight bell, 12 kHz air shelf, and DRIVE trim compensation.
        let s2_l = self.air_shelf[0].process(self.weight_bell[0].process(in_l)) * self.drive_trim_lin;
        let s2_r = self.air_shelf[1].process(self.weight_bell[1].process(in_r)) * self.drive_trim_lin;

        // Stage 3: Hybrid 50/50 feedforward + z^-1 feedback detector with 85% stereo link.
        let det_raw_l = 0.5 * s2_l.abs() + 0.5 * self.y_wet_prev[0].abs();
        let det_raw_r = 0.5 * s2_r.abs() + 0.5 * self.y_wet_prev[1].abs();
        let det_max = det_raw_l.max(det_raw_r);
        let e_link_l = STEREO_LINK * det_max + (1.0 - STEREO_LINK) * det_raw_l;
        let e_link_r = STEREO_LINK * det_max + (1.0 - STEREO_LINK) * det_raw_r;

        let comp_l = self.step_comp_channel(0, s2_l, e_link_l);
        let comp_r = self.step_comp_channel(1, s2_r, e_link_r);

        // Post-compressor 2x-oversampled line-amp stage.
        let out_l = self.line_amp_os[0].process(comp_l, line_amp_shaper);
        let out_r = self.line_amp_os[1].process(comp_r, line_amp_shaper);

        (out_l as f32, out_r as f32)
    }

    #[inline]
    fn gain_reduction_db(&self) -> f32 {
        (self.last_mix * 0.5 * (self.gr_db[0] + self.gr_db[1])).max(0.0) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::test_utils::{
        dft_mag as tone_mag_at_hz, rms_dbfs, sine_wave as sine_buffer,
    };
    use crate::dsp::primitives::db_to_lin_f32;
    use std::f64::consts::PI;

    fn measure_thd(buf: &[f32], f0_hz: f64, sample_rate: u32) -> f64 {
        let fund = tone_mag_at_hz(buf, f0_hz, sample_rate).max(1e-12);
        let mut harm_sq = 0.0_f64;
        for k in 2..=5 {
            let mag = tone_mag_at_hz(buf, f0_hz * f64::from(k), sample_rate);
            harm_sq += mag * mag;
        }
        harm_sq.sqrt() / fund
    }

    #[test]
    fn metadata_matches_frozen_spec() {
        let flavor = Brit70Flavor::default();
        assert_eq!(flavor.id(), "brit-70");
        assert_eq!(flavor.display_name(), "BRIT 70");
        assert!((flavor.calibration_ref_lufs() - (-16.0)).abs() < 1e-6);
        assert!((flavor.calibration_crest_slope() - 0.30).abs() < 1e-6);
        assert!(flavor.has_per_channel_stage());
        assert_eq!(flavor.gain_reduction_db().to_bits(), 0.0_f32.to_bits());
    }

    #[test]
    fn shapers_exact_origin_slope_and_zero_offset() {
        let eps = 1e-7;
        for drive in [0.0, 0.5, 1.0] {
            let g_tx = 0.65 + 0.95 * drive;
            assert!(
                iron_core_shaper(0.0, g_tx).abs() < 1e-12,
                "non-zero iron_core_shaper(0.0) at drive={drive}"
            );
            let central_slope =
                (iron_core_shaper(eps, g_tx) - iron_core_shaper(-eps, g_tx)) / (2.0 * eps);
            let one_sided_slope = iron_core_shaper(eps, g_tx) / eps;
            assert!(
                (central_slope - 1.0).abs() < 1e-5,
                "iron_core_shaper central slope {central_slope} != 1.0 at drive={drive}"
            );
            assert!(
                (one_sided_slope - 1.0).abs() < 1e-5,
                "iron_core_shaper one-sided slope {one_sided_slope} != 1.0 at drive={drive}"
            );

            assert!(
                line_amp_shaper(0.0).abs() < 1e-12,
                "non-zero line_amp_shaper(0.0)"
            );
            let la_slope = (line_amp_shaper(eps) - line_amp_shaper(-eps)) / (2.0 * eps);
            let la_one_sided = line_amp_shaper(eps) / eps;
            assert!(
                (la_slope - 1.0).abs() < 1e-5,
                "line_amp_shaper central slope {la_slope} != 1.0"
            );
            assert!(
                (la_one_sided - 1.0).abs() < 1e-5,
                "line_amp_shaper one-sided slope {la_one_sided} != 1.0"
            );
        }
    }

    #[test]
    fn stage1_pre_de_emphasis_cancellation_and_lf_saturation() {
        let sr = 48_000_u32;
        let frames = sr as usize;
        let settle = frames / 2;
        let params = FlavorParams {
            drive: 0.5,
            glue: 0.5,
        };

        let mut flavor = Brit70Flavor::new();
        flavor.prepare(sr, 2);

        // Small-signal (-40 dBFS) 80 Hz vs 2 kHz is flat within < 0.1 dB.
        let amp_small = db_to_lin_f32(-40.0);
        let in_80_small = sine_buffer(80.0, amp_small, sr, frames);
        let in_2k_small = sine_buffer(2_000.0, amp_small, sr, frames);
        let out_80_small: Vec<f32> = in_80_small
            .iter()
            .map(|&s| flavor.process_channel_sample(0, 1, 0, s, params))
            .collect();
        let out_2k_small: Vec<f32> = in_2k_small
            .iter()
            .map(|&s| flavor.process_channel_sample(1, 1, 1, s, params))
            .collect();

        let gain_80_db = rms_dbfs(&out_80_small[settle..]) - rms_dbfs(&in_80_small[settle..]);
        let gain_2k_db = rms_dbfs(&out_2k_small[settle..]) - rms_dbfs(&in_2k_small[settle..]);
        assert!(
            (gain_80_db - gain_2k_db).abs() < 0.1,
            "Stage 1 small-signal 80 Hz ({gain_80_db:.4} dB) vs 2 kHz ({gain_2k_db:.4} dB) tilted"
        );

        // Loud 80 Hz exhibits stronger harmonic distortion than loud 2 kHz due to +4.5 dB pre-emphasis.
        flavor.reset();
        let amp_loud = 0.5_f32;
        let in_80_loud = sine_buffer(80.0, amp_loud, sr, frames);
        let in_2k_loud = sine_buffer(2_000.0, amp_loud, sr, frames);
        let out_80_loud: Vec<f32> = in_80_loud
            .iter()
            .map(|&s| flavor.process_channel_sample(0, 1, 0, s, params))
            .collect();
        let out_2k_loud: Vec<f32> = in_2k_loud
            .iter()
            .map(|&s| flavor.process_channel_sample(1, 1, 1, s, params))
            .collect();

        let thd_80 = measure_thd(&out_80_loud[settle..], 80.0, sr);
        let thd_2k = measure_thd(&out_2k_loud[settle..], 2_000.0, sr);
        assert!(
            thd_80 > thd_2k * 1.5,
            "expected stronger LF THD from 250 Hz pre-emphasis: thd_80={thd_80:.5}, thd_2k={thd_2k:.5}"
        );
    }

    #[test]
    fn stability_across_sample_rates_hot_bursts_subnormals_and_oob_slots() {
        // Safe before prepare() and clean pass-through on out-of-bounds channel slot.
        let mut unprepped = Brit70Flavor::default();
        let params = FlavorParams {
            drive: 1.0,
            glue: 1.0,
        };
        assert_eq!(
            unprepped
                .process_channel_sample(0, 1, 0, 0.25, params)
                .to_bits(),
            0.25_f32.to_bits()
        );
        let (bl, br) = unprepped.process_bus_sample(0.2, -0.2, params);
        assert!(bl.is_finite() && br.is_finite());

        for sr in [44_100_u32, 48_000, 96_000] {
            let mut flavor = Brit70Flavor::new();
            flavor.prepare(sr, 2);
            flavor.reset();

            // Out-of-bounds slot returns sample cleanly.
            assert_eq!(
                flavor
                    .process_channel_sample(99, 1, 0, -0.33, params)
                    .to_bits(),
                (-0.33_f32).to_bits()
            );

            // Impulse, +12 dBFS hot burst, subnormal tail, and non-finite guard.
            let mut test_inputs = Vec::with_capacity(6144);
            test_inputs.push(1.0_f32);
            test_inputs.resize(1024, 0.0_f32);
            for i in 0..2048 {
                let burst = 4.0 * (2.0 * PI * 1000.0 * i as f64 / f64::from(sr)).sin() as f32;
                test_inputs.push(burst);
            }
            test_inputs.resize(test_inputs.len() + 1024, 1e-35_f32);
            test_inputs.resize(test_inputs.len() + 1024, 1e-40_f32);
            test_inputs.push(f32::NAN);
            test_inputs.push(f32::INFINITY);
            test_inputs.resize(test_inputs.len() + 1022, 0.0_f32);

            for &s in &test_inputs {
                let ch_l = flavor.process_channel_sample(0, 1, 0, s, params);
                let ch_r = flavor.process_channel_sample(1, 1, 1, -s, params);
                assert!(
                    ch_l.is_finite() && ch_r.is_finite(),
                    "non-finite channel output at {sr} Hz"
                );

                let (bus_l, bus_r) = flavor.process_bus_sample(ch_l, ch_r, params);
                assert!(
                    bus_l.is_finite() && bus_r.is_finite(),
                    "non-finite bus output at {sr} Hz"
                );
                let gr = flavor.gain_reduction_db();
                assert!(
                    gr.is_finite() && (0.0..=24.0).contains(&gr),
                    "invalid GR {gr} at {sr} Hz"
                );
            }
        }
    }

    #[test]
    fn bus_weight_air_eq_and_soft_knee_glue_behavior() {
        let sr = 48_000_u32;
        let frames = sr as usize;
        let settle = frames / 2;

        // 1. 280 Hz weight bell (scaling with DRIVE) & 12 kHz air shelf at small signal with GLUE = 0.0.
        let amp_eq = db_to_lin_f32(-40.0);
        let sig_280 = sine_buffer(280.0, amp_eq, sr, frames);
        let sig_2k = sine_buffer(2_000.0, amp_eq, sr, frames);
        let sig_12k = sine_buffer(12_000.0, amp_eq, sr, frames);
        let sig_16k = sine_buffer(16_000.0, amp_eq, sr, frames);

        let measure_bus_gain_db = |sig: &[f32], drive: f32| -> f64 {
            let mut flavor = Brit70Flavor::new();
            flavor.prepare(sr, 0);
            let p = FlavorParams { drive, glue: 0.0 };
            let out: Vec<f32> = sig
                .iter()
                .map(|&s| flavor.process_bus_sample(s, s, p).0)
                .collect();
            rms_dbfs(&out[settle..]) - rms_dbfs(&sig[settle..])
        };

        let rel_280_d0 = measure_bus_gain_db(&sig_280, 0.0) - measure_bus_gain_db(&sig_2k, 0.0);
        let rel_280_d1 = measure_bus_gain_db(&sig_280, 1.0) - measure_bus_gain_db(&sig_2k, 1.0);
        assert!(
            rel_280_d0 > 0.35 && rel_280_d1 > rel_280_d0 + 0.8,
            "expected 280 Hz weight boost scaling with DRIVE: d0={rel_280_d0:.3} dB, d1={rel_280_d1:.3} dB"
        );

        let g_2k_mid = measure_bus_gain_db(&sig_2k, 0.5);
        let rel_12k = measure_bus_gain_db(&sig_12k, 0.5) - g_2k_mid;
        let rel_16k = measure_bus_gain_db(&sig_16k, 0.5) - g_2k_mid;
        assert!(
            rel_12k > 0.25 && rel_16k > rel_12k && rel_16k > 0.45,
            "expected 12 kHz air shelf boost: 12k={rel_12k:.3} dB, 16k={rel_16k:.3} dB"
        );

        // 2. 12 dB soft-knee engagement (knee entry at -21.0 dBFS when GLUE = 0.5) and GR scaling.
        let run_comp_gr = |amp_db: f32, glue: f32| -> f32 {
            let mut flavor = Brit70Flavor::new();
            flavor.prepare(sr, 0);
            let p = FlavorParams { drive: 0.5, glue };
            let sig = sine_buffer(1_000.0, db_to_lin_f32(amp_db), sr, frames);
            for &s in &sig {
                let _ = flavor.process_bus_sample(s, s, p);
            }
            flavor.gain_reduction_db()
        };

        // Below knee entry (-23 dBFS < -21 dBFS) -> 0.0 dB GR.
        assert_eq!(run_comp_gr(-23.0, 0.5).to_bits(), 0.0_f32.to_bits());
        // GLUE = 0.0 (mix = 0.0) -> 0.0 dB GR even on hot signal.
        assert_eq!(run_comp_gr(-6.0, 0.0).to_bits(), 0.0_f32.to_bits());

        // Inside 12 dB soft knee strictly below -15 dBFS threshold (-18 dBFS = 3 dB below T).
        let gr_knee = run_comp_gr(-18.0, 0.5);
        assert!(
            gr_knee > 0.01 && gr_knee < 1.0,
            "expected gentle 12 dB soft-knee engagement 3 dB below threshold, got {gr_knee} dB"
        );

        // Nominal compression & deeper compression at GLUE = 1.0.
        let gr_half = run_comp_gr(-10.0, 0.5);
        let gr_full = run_comp_gr(-10.0, 1.0);
        assert!(
            gr_half > 1.5 && gr_half < 4.5,
            "expected ~2-4 dB GR at GLUE=0.5 on -10 dBFS peak tone, got {gr_half} dB"
        );
        assert!(
            gr_full > gr_half + 2.0,
            "expected deeper GR at GLUE=1.0 ({gr_full} dB) than GLUE=0.5 ({gr_half} dB)"
        );

        // 85% stereo link: driving only Left channel induces linked GR on Right channel.
        let mut link_flavor = Brit70Flavor::new();
        link_flavor.prepare(sr, 0);
        let hot_l = sine_buffer(1_000.0, db_to_lin_f32(-8.0), sr, frames);
        let p_mid = FlavorParams {
            drive: 0.5,
            glue: 0.5,
        };
        for &l in &hot_l {
            let _ = link_flavor.process_bus_sample(l, 0.0, p_mid);
        }
        assert!(
            link_flavor.gr_db[1] > 0.5 && link_flavor.gr_db[0] > link_flavor.gr_db[1],
            "expected 85% stereo link GR on silent R channel: gr_l={}, gr_r={}",
            link_flavor.gr_db[0],
            link_flavor.gr_db[1]
        );
    }

    #[test]
    fn sample0_snapping_and_smooth_live_macro_sweeps() {
        let sr = 48_000_u32;
        let mut flavor = Brit70Flavor::new();
        flavor.prepare(sr, 1);

        // Sample 0 snaps immediately to target macros (no startup ramp skew from 0.5).
        let p_hot = FlavorParams {
            drive: 1.0,
            glue: 0.0,
        };
        let out_ch = flavor.process_channel_sample(0, 1, 0, 0.1, p_hot);
        assert!(out_ch.is_finite());
        assert!(
            (flavor.channels[0].drive_smoother.current() - 1.0).abs() < 1e-12,
            "channel drive smoother did not snap on sample 0"
        );
        let (bus_l0, bus_r0) = flavor.process_bus_sample(0.1, 0.1, p_hot);
        assert!(bus_l0.is_finite() && bus_r0.is_finite());
        assert!(
            (flavor.drive_smoother.current() - 1.0).abs() < 1e-12
                && (flavor.glue_smoother.current() - 0.0).abs() < 1e-12
                && (flavor.last_bus_drive - 1.0).abs() < 1e-12
                && (flavor.last_bus_glue - 0.0).abs() < 1e-12,
            "bus smoothers did not snap on sample 0"
        );

        flavor.reset();

        // Live macro sweep stays click-free.
        let sig = sine_buffer(440.0, 0.25, sr, 4800);
        let mut prev = 0.0_f32;
        let mut max_step = 0.0_f32;
        for (i, &s) in sig.iter().enumerate() {
            let p = if i < 1200 {
                FlavorParams {
                    drive: 0.0,
                    glue: 0.0,
                }
            } else {
                FlavorParams {
                    drive: 1.0,
                    glue: 1.0,
                }
            };
            let (yl, _) = flavor.process_bus_sample(s, s, p);
            if i > 0 {
                max_step = max_step.max((yl - prev).abs());
            }
            prev = yl;
        }
        assert!(
            max_step < 0.05,
            "detected click during live DRIVE/GLUE sweep: max_step={max_step}"
        );

        // Settling back to GLUE = 0.0 must snap glue_smoother cleanly to 0.0 and zero GR/mix.
        for (i, &s) in sig.iter().cycle().take(10_000).enumerate() {
            let (yl, yr) = flavor.process_bus_sample(
                s,
                s,
                FlavorParams {
                    drive: 0.5,
                    glue: 0.0,
                },
            );
            assert!(
                yl.is_finite() && yr.is_finite(),
                "non-finite output at settle frame {i}"
            );
        }
        assert_eq!(flavor.last_bus_glue.to_bits(), 0.0_f64.to_bits());
        assert_eq!(flavor.last_mix.to_bits(), 0.0_f64.to_bits());
        assert_eq!(flavor.gain_reduction_db().to_bits(), 0.0_f32.to_bits());
    }
}
