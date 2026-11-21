//! `tube-60` (`TUBE 60`) mastering flavor: per-channel asymmetric triode & stereo feedback vari-mu (`docs/DSP_MATH.md` §3.2, §4).

use super::sanitize_unit;
use crate::config::FlavorEngine;
use crate::dsp::calibrate::flavor_calibration_constants;
use crate::dsp::flavor::{FlavorParams, MasteringFlavor};
use crate::dsp::master_macros::{
    glue_makeup_gain_db, glue_threshold_shift_db, glue_wet_mix,
};
use crate::dsp::primitives::{
    db_to_lin, flush_subnormal, lin_to_db, one_pole_coeff, DcBlocker1, OnePoleSmoother,
    OversampleProfile, Oversampler2x, SwitchingEnvelope,
};
use std::f64::consts::PI;

const DEFAULT_SAMPLE_RATE: u32 = 48_000;
const SMOOTH_TAU_SEC: f64 = 0.010;
const GOLDEN_ANGLE_RAD: f64 = 2.39996;
const CH_DISPERSION_DEPTH: f64 = 0.015;
const CH_BIAS_NOMINAL: f64 = 0.085;
const BUS_BIAS: f64 = 0.05;
const HF_ROLLOFF_HZ: f64 = 18_500.0;
const DRIVE_TRIM_SLOPE_DB: f64 = -1.8;
const VARI_MU_BASE_THRESHOLD_DB: f64 = -17.5;
const VARI_MU_KNEE_OFFSET_DB: f64 = 5.0;
const VARI_MU_ATTACK_MS: f64 = 22.0;
const VARI_MU_REL_FAST_MS: f64 = 160.0;
const VARI_MU_REL_SLOW_MS: f64 = 580.0;
const VARI_MU_SLOW_SCALE_DB: f64 = 6.0;
const VARI_MU_MAX_GR_DB: f64 = 18.0;
const STEREO_RMS_LINK: f64 = 0.95;
const STEREO_INDIV_WEIGHT: f64 = 0.05;

#[inline]
fn hf_one_pole_coeff(cutoff_hz: f64, sample_rate: f64) -> f64 {
    // Compute `-expm1(-2*pi*fc/fs)` directly because `one_pole_coeff` clamps `tau >= 1e-5` (15.9 kHz).
    -(-2.0 * PI * cutoff_hz / sample_rate.max(1.0)).exp_m1()
}

/// Per-channel asymmetric vacuum-tube triode transfer curve with exact `1.000000` origin slope (`DSP_MATH.md` §3.2).
#[cfg(test)]
#[inline]
#[must_use]
pub(crate) fn triode_shaper(u: f64, g_ch: f64, b0: f64) -> f64 {
    let tanh_b0 = b0.tanh();
    let sech2_b0 = 1.0 - tanh_b0 * tanh_b0;
    triode_shaper_precomputed(u, g_ch, b0, tanh_b0, sech2_b0)
}

#[inline]
#[must_use]
fn triode_shaper_precomputed(
    u: f64,
    g_ch: f64,
    b0: f64,
    tanh_b0: f64,
    sech2_b0: f64,
) -> f64 {
    let norm = (g_ch * sech2_b0).max(1e-12);
    let asym = ((g_ch * u + b0).tanh() - tanh_b0) / norm;
    let warm = 0.045 * g_ch * u * u.abs() * (-u * u).exp();
    asym + warm
}

/// Stereo bus push-pull vacuum-tube transfer curve with exact `1.000000` origin slope (`DSP_MATH.md` §3.2).
#[cfg(test)]
#[inline]
#[must_use]
pub(crate) fn bus_tube_shaper(u: f64, g_bus: f64) -> f64 {
    let tanh_b0 = BUS_BIAS.tanh();
    let sech2_b0 = 1.0 - tanh_b0 * tanh_b0;
    bus_tube_shaper_precomputed(u, g_bus, tanh_b0, sech2_b0)
}

#[inline]
#[must_use]
fn bus_tube_shaper_precomputed(u: f64, g_bus: f64, tanh_b0: f64, sech2_b0: f64) -> f64 {
    let norm = (g_bus * sech2_b0).max(1e-12);
    ((g_bus * u + BUS_BIAS).tanh() - tanh_b0) / norm
}

/// Progressive $C^2$ vari-mu gain reduction target in dB (`[0.0, 18.0]`) (`DSP_MATH.md` §3.2).
#[inline]
#[must_use]
pub(crate) fn vari_mu_target_gr_db(det_db: f64, threshold_db: f64) -> f64 {
    let e_over = (det_db - threshold_db + VARI_MU_KNEE_OFFSET_DB).max(0.0);
    (0.05 * e_over * e_over + 0.008 * e_over * e_over * e_over).min(VARI_MU_MAX_GR_DB)
}

#[derive(Debug, Clone)]
struct TubeChannelState {
    b0: f64,
    tanh_b0: f64,
    sech2_b0: f64,
    os: Oversampler2x,
    dc: DcBlocker1,
    drive_smoother: OnePoleSmoother,
    initialized: bool,
}

impl TubeChannelState {
    fn new(sample_rate: u32, slot: usize) -> Self {
        // 1-based slot index gives channel 0..N non-zero golden-angle dispersion.
        let delta = CH_DISPERSION_DEPTH * (((slot + 1) as f64) * GOLDEN_ANGLE_RAD).sin();
        let b0 = CH_BIAS_NOMINAL * (1.0 + delta);
        let tanh_b0 = b0.tanh();
        let sech2_b0 = 1.0 - tanh_b0 * tanh_b0;
        Self {
            b0,
            tanh_b0,
            sech2_b0,
            os: Oversampler2x::new(OversampleProfile::Channel9th, sample_rate),
            dc: DcBlocker1::new(sample_rate),
            drive_smoother: OnePoleSmoother::new(SMOOTH_TAU_SEC, sample_rate, 0.5),
            initialized: false,
        }
    }

    fn reset(&mut self) {
        self.os.reset();
        self.dc.reset();
        self.drive_smoother.reset(0.5);
        self.initialized = false;
    }
}

/// 1960s Vacuum Tube Console & Feedback Vari-Mu Mastering Flavor (`tube-60` / `TUBE 60`).
#[derive(Debug, Clone)]
pub struct Tube60Flavor {
    fs: f64,
    channels: Vec<TubeChannelState>,
    drive_smoother: OnePoleSmoother,
    glue_smoother: OnePoleSmoother,
    bus_os: [Oversampler2x; 2],
    bus_dc: [DcBlocker1; 2],
    tanh_b0_bus: f64,
    sech2_b0_bus: f64,
    alpha_hf: f64,
    lp_state: [f64; 2],
    y_wet_prev: [f64; 2],
    alpha_att: f64,
    gr_slow: [SwitchingEnvelope; 2],
    gr_db: [f64; 2],
    last_mix: f64,
    cached_drive: f64,
    cached_trim_comp: f64,
    cached_glue: f64,
    cached_threshold_db: f64,
    cached_knee_entry_lin: f64,
    cached_makeup_lin: f64,
    cached_mix: f64,
    initialized: bool,
}

impl Tube60Flavor {
    /// Creates a `TUBE 60` processor initialized at `48_000 Hz` for immediate bus processing.
    #[must_use]
    pub fn new() -> Self {
        let sr = DEFAULT_SAMPLE_RATE;
        let fs = f64::from(sr);
        let tanh_b0_bus = BUS_BIAS.tanh();
        let sech2_b0_bus = 1.0 - tanh_b0_bus * tanh_b0_bus;
        let mut flavor = Self {
            fs,
            channels: Vec::new(),
            drive_smoother: OnePoleSmoother::new(SMOOTH_TAU_SEC, sr, 0.5),
            glue_smoother: OnePoleSmoother::new(SMOOTH_TAU_SEC, sr, 0.5),
            bus_os: [
                Oversampler2x::new(OversampleProfile::Master13th, sr),
                Oversampler2x::new(OversampleProfile::Master13th, sr),
            ],
            bus_dc: [DcBlocker1::new(sr), DcBlocker1::new(sr)],
            tanh_b0_bus,
            sech2_b0_bus,
            alpha_hf: hf_one_pole_coeff(HF_ROLLOFF_HZ, fs),
            lp_state: [0.0; 2],
            y_wet_prev: [0.0; 2],
            alpha_att: one_pole_coeff(VARI_MU_ATTACK_MS * 1e-3, fs),
            gr_slow: [
                SwitchingEnvelope::new(VARI_MU_ATTACK_MS, VARI_MU_REL_SLOW_MS, sr),
                SwitchingEnvelope::new(VARI_MU_ATTACK_MS, VARI_MU_REL_SLOW_MS, sr),
            ],
            gr_db: [0.0; 2],
            last_mix: 0.0,
            cached_drive: 0.5,
            cached_trim_comp: 1.0,
            cached_glue: 0.5,
            cached_threshold_db: VARI_MU_BASE_THRESHOLD_DB,
            cached_knee_entry_lin: db_to_lin(VARI_MU_BASE_THRESHOLD_DB - VARI_MU_KNEE_OFFSET_DB),
            cached_makeup_lin: db_to_lin(glue_makeup_gain_db(0.5)),
            cached_mix: glue_wet_mix(0.5),
            initialized: false,
        };
        flavor.update_drive_cache(0.5);
        flavor.update_glue_cache(0.5);
        flavor
    }

    #[inline]
    fn update_drive_cache(&mut self, drive: f64) {
        self.cached_drive = drive;
        self.cached_trim_comp = db_to_lin(DRIVE_TRIM_SLOPE_DB * (drive - 0.5));
    }

    #[inline]
    fn update_glue_cache(&mut self, glue: f64) {
        self.cached_glue = glue;
        let threshold_db = VARI_MU_BASE_THRESHOLD_DB + glue_threshold_shift_db(glue);
        self.cached_threshold_db = threshold_db;
        self.cached_knee_entry_lin = db_to_lin(threshold_db - VARI_MU_KNEE_OFFSET_DB);
        self.cached_makeup_lin = db_to_lin(glue_makeup_gain_db(glue));
        self.cached_mix = glue_wet_mix(glue);
    }
}

impl Default for Tube60Flavor {
    fn default() -> Self {
        Self::new()
    }
}

impl MasteringFlavor for Tube60Flavor {
    fn id(&self) -> &'static str {
        FlavorEngine::Tube60.id()
    }

    fn display_name(&self) -> &'static str {
        FlavorEngine::Tube60.display_name()
    }

    fn calibration_ref_lufs(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::Tube60).0
    }

    fn calibration_crest_slope(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::Tube60).1
    }

    fn has_per_channel_stage(&self) -> bool {
        true
    }

    fn prepare(&mut self, sample_rate: u32, num_channel_slots: usize) {
        let sr = sample_rate.max(1);
        let fs = f64::from(sr);
        self.fs = fs;

        self.channels.clear();
        self.channels.reserve_exact(num_channel_slots);
        for slot in 0..num_channel_slots {
            self.channels.push(TubeChannelState::new(sr, slot));
        }

        self.drive_smoother = OnePoleSmoother::new(SMOOTH_TAU_SEC, sr, 0.5);
        self.glue_smoother = OnePoleSmoother::new(SMOOTH_TAU_SEC, sr, 0.5);
        self.bus_os = [
            Oversampler2x::new(OversampleProfile::Master13th, sr),
            Oversampler2x::new(OversampleProfile::Master13th, sr),
        ];
        self.bus_dc = [DcBlocker1::new(sr), DcBlocker1::new(sr)];
        self.alpha_hf = hf_one_pole_coeff(HF_ROLLOFF_HZ, fs);
        self.lp_state = [0.0; 2];
        self.y_wet_prev = [0.0; 2];
        self.alpha_att = one_pole_coeff(VARI_MU_ATTACK_MS * 1e-3, fs);
        self.gr_slow = [
            SwitchingEnvelope::new(VARI_MU_ATTACK_MS, VARI_MU_REL_SLOW_MS, sr),
            SwitchingEnvelope::new(VARI_MU_ATTACK_MS, VARI_MU_REL_SLOW_MS, sr),
        ];
        self.gr_db = [0.0; 2];
        self.last_mix = 0.0;
        self.update_drive_cache(0.5);
        self.update_glue_cache(0.5);
        self.initialized = false;
    }

    fn reset(&mut self) {
        for ch in &mut self.channels {
            ch.reset();
        }
        self.drive_smoother.reset(0.5);
        self.glue_smoother.reset(0.5);
        self.bus_os[0].reset();
        self.bus_os[1].reset();
        self.bus_dc[0].reset();
        self.bus_dc[1].reset();
        self.lp_state = [0.0; 2];
        self.y_wet_prev = [0.0; 2];
        self.gr_slow[0].reset();
        self.gr_slow[1].reset();
        self.gr_db = [0.0; 2];
        self.last_mix = 0.0;
        self.update_drive_cache(0.5);
        self.update_glue_cache(0.5);
        self.initialized = false;
    }

    #[inline]
    fn process_channel_sample(
        &mut self,
        channel_slot: usize,
        track_index: usize,
        channel_in_track: usize,
        sample: f32,
        params: FlavorParams,
    ) -> f32 {
        let _ = (track_index, channel_in_track);
        let Some(ch) = self.channels.get_mut(channel_slot) else {
            return sample;
        };

        let x = if sample.is_finite() {
            f64::from(sample)
        } else {
            0.0
        };
        let target_drive = sanitize_unit(params.drive, 0.5);
        let d = if !ch.initialized {
            ch.drive_smoother.reset(target_drive);
            ch.initialized = true;
            target_drive
        } else {
            ch.drive_smoother.set_target(target_drive);
            ch.drive_smoother.step()
        };

        let g_ch = 0.6 + 0.9 * d;
        let b0 = ch.b0;
        let tanh_b0 = ch.tanh_b0;
        let sech2_b0 = ch.sech2_b0;
        let shaped = ch.os.process(x, |u| {
            triode_shaper_precomputed(u, g_ch, b0, tanh_b0, sech2_b0)
        });
        ch.dc.process(shaped) as f32
    }

    #[inline]
    fn process_bus_sample(&mut self, left: f32, right: f32, params: FlavorParams) -> (f32, f32) {
        let xl_in = if left.is_finite() {
            f64::from(left)
        } else {
            0.0
        };
        let xr_in = if right.is_finite() {
            f64::from(right)
        } else {
            0.0
        };

        let target_drive = sanitize_unit(params.drive, 0.5);
        let target_glue = sanitize_unit(params.glue, 0.5);

        let d = if !self.initialized {
            self.drive_smoother.reset(target_drive);
            self.glue_smoother.reset(target_glue);
            self.update_drive_cache(target_drive);
            self.update_glue_cache(target_glue);
            self.initialized = true;
            target_drive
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
            if (d - self.cached_drive).abs() > 1e-6 {
                self.update_drive_cache(d);
            }
            if (g - self.cached_glue).abs() > 1e-6 || (g == 0.0 && self.cached_glue != 0.0) {
                self.update_glue_cache(g);
            }
            d
        };

        // Stage 2: 2x-oversampled push-pull tube stage + 10 Hz DC blocker + 18.5 kHz HF roll-off.
        let g_bus = 0.75 + 1.10 * d;
        let tanh_b0_bus = self.tanh_b0_bus;
        let sech2_b0_bus = self.sech2_b0_bus;
        let sat_l = self.bus_os[0].process(xl_in, |u| {
            bus_tube_shaper_precomputed(u, g_bus, tanh_b0_bus, sech2_b0_bus)
        });
        let sat_r = self.bus_os[1].process(xr_in, |u| {
            bus_tube_shaper_precomputed(u, g_bus, tanh_b0_bus, sech2_b0_bus)
        });

        let dc_l = self.bus_dc[0].process(sat_l);
        let dc_r = self.bus_dc[1].process(sat_r);

        self.lp_state[0] =
            flush_subnormal(self.lp_state[0] + self.alpha_hf * (dc_l - self.lp_state[0]));
        self.lp_state[1] =
            flush_subnormal(self.lp_state[1] + self.alpha_hf * (dc_r - self.lp_state[1]));

        let trim_comp = self.cached_trim_comp;
        let x_bus = [self.lp_state[0] * trim_comp, self.lp_state[1] * trim_comp];

        // Stage 3: Feedback vari-mu compressor reading strict z^-1 unit-delayed y_wet_prev.
        let y0_prev = self.y_wet_prev[0];
        let y1_prev = self.y_wet_prev[1];
        let y_rms = (0.5 * (y0_prev * y0_prev + y1_prev * y1_prev)).sqrt();
        let det = [
            STEREO_RMS_LINK * y_rms + STEREO_INDIV_WEIGHT * y0_prev.abs(),
            STEREO_RMS_LINK * y_rms + STEREO_INDIV_WEIGHT * y1_prev.abs(),
        ];

        let threshold_db = self.cached_threshold_db;
        let knee_entry_lin = self.cached_knee_entry_lin;
        let makeup_lin = self.cached_makeup_lin;
        let mix = self.cached_mix;
        self.last_mix = mix;

        let mut out = [0.0_f64; 2];
        for c in 0..2 {
            let det_c = det[c];
            if det_c <= knee_entry_lin && self.gr_db[c] == 0.0 && self.gr_slow[c].state() == 0.0 {
                let y_wet_c = flush_subnormal(x_bus[c]);
                self.y_wet_prev[c] = y_wet_c;
                out[c] = (1.0 - mix) * x_bus[c] + mix * makeup_lin * y_wet_c;
                continue;
            }

            let target_gr = if det_c > knee_entry_lin {
                vari_mu_target_gr_db(lin_to_db(det_c), threshold_db)
            } else {
                0.0
            };

            let slow = self.gr_slow[c]
                .process(target_gr)
                .clamp(0.0, VARI_MU_MAX_GR_DB);
            if target_gr > self.gr_db[c] {
                let next_gr = self.gr_db[c] + self.alpha_att * (target_gr - self.gr_db[c]);
                self.gr_db[c] = flush_subnormal(next_gr).clamp(0.0, VARI_MU_MAX_GR_DB);
            } else if self.gr_db[c] > 0.0 {
                let frac = (slow / VARI_MU_SLOW_SCALE_DB).clamp(0.0, 1.0);
                let tau_rel_eff_ms =
                    VARI_MU_REL_FAST_MS + (VARI_MU_REL_SLOW_MS - VARI_MU_REL_FAST_MS) * frac;
                let alpha_rel = one_pole_coeff(tau_rel_eff_ms * 1e-3, self.fs);
                let next_gr = self.gr_db[c] + alpha_rel * (target_gr - self.gr_db[c]);
                self.gr_db[c] = flush_subnormal(next_gr).clamp(0.0, VARI_MU_MAX_GR_DB);
            }

            let atten_lin = if self.gr_db[c] == 0.0 {
                1.0
            } else {
                db_to_lin(-self.gr_db[c])
            };
            let y_wet_c = flush_subnormal(x_bus[c] * atten_lin);
            self.y_wet_prev[c] = y_wet_c;

            out[c] = (1.0 - mix) * x_bus[c] + mix * makeup_lin * y_wet_c;
        }

        (out[0] as f32, out[1] as f32)
    }

    #[inline]
    fn gain_reduction_db(&self) -> f32 {
        (self.last_mix * 0.5 * (self.gr_db[0] + self.gr_db[1])).max(0.0) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::test_utils::{dft_mag, rms_dbfs, sine_wave};

    #[test]
    fn metadata_and_unprepared_safety() {
        let mut flavor = Tube60Flavor::default();
        assert_eq!(flavor.id(), "tube-60");
        assert_eq!(flavor.display_name(), "TUBE 60");
        assert!((flavor.calibration_ref_lufs() - (-17.0)).abs() < 1e-6);
        assert!((flavor.calibration_crest_slope() - 0.20).abs() < 1e-6);
        assert!(flavor.has_per_channel_stage());

        // Out-of-bounds slot returns sample cleanly without allocating or panicking.
        let oob = flavor.process_channel_sample(0, 1, 0, 0.321, FlavorParams::default());
        assert_eq!(oob.to_bits(), 0.321_f32.to_bits());

        // Bus processing is safe at default 48 kHz prior to prepare().
        let (l, r) = flavor.process_bus_sample(0.25, -0.25, FlavorParams::default());
        assert!(l.is_finite() && r.is_finite());
        assert!(flavor.gain_reduction_db() >= 0.0);
    }

    #[test]
    fn shapers_origin_slope_and_zero_crossing() {
        let eps = 1e-6_f64;
        for drive in [0.0, 0.5, 1.0] {
            let g_ch = 0.6 + 0.9 * drive;
            for slot in [0usize, 1, 5] {
                let delta = CH_DISPERSION_DEPTH * (((slot + 1) as f64) * GOLDEN_ANGLE_RAD).sin();
                let b0 = CH_BIAS_NOMINAL * (1.0 + delta);
                assert!(
                    triode_shaper(0.0, g_ch, b0).abs() < 1e-12,
                    "non-zero triode origin for drive={drive}, slot={slot}"
                );
                let slope =
                    (triode_shaper(eps, g_ch, b0) - triode_shaper(-eps, g_ch, b0)) / (2.0 * eps);
                assert!(
                    (slope - 1.0).abs() < 1e-5,
                    "triode origin slope error for drive={drive}, slot={slot}: {slope}"
                );
            }

            let g_bus = 0.75 + 1.10 * drive;
            assert!(
                bus_tube_shaper(0.0, g_bus).abs() < 1e-12,
                "non-zero bus_tube origin for drive={drive}"
            );
            let slope =
                (bus_tube_shaper(eps, g_bus) - bus_tube_shaper(-eps, g_bus)) / (2.0 * eps);
            assert!(
                (slope - 1.0).abs() < 1e-5,
                "bus_tube origin slope error for drive={drive}: {slope}"
            );
        }
    }

    #[test]
    fn channel_triode_even_harmonics_dc_removal_and_slot_dispersion() {
        let sr = 48_000u32;
        let frames = sr as usize * 2;
        let sig = sine_wave(1_000.0, 0.5, sr, frames);
        let params = FlavorParams {
            drive: 1.0,
            glue: 0.5,
        };

        // Raw triode without DC blocker develops a clear asymmetric DC shift on steady sine.
        let b0_slot0 =
            CH_BIAS_NOMINAL * (1.0 + CH_DISPERSION_DEPTH * (1.0 * GOLDEN_ANGLE_RAD).sin());
        let raw_mean = sig[sr as usize..]
            .iter()
            .map(|&s| triode_shaper(f64::from(s), 1.5, b0_slot0))
            .sum::<f64>()
            / sr as f64;
        assert!(
            raw_mean.abs() > 0.005,
            "expected asymmetric DC shift before DC blocker, got {raw_mean}"
        );

        let mut flavor = Tube60Flavor::new();
        flavor.prepare(sr, 2);

        let mut out0 = Vec::with_capacity(frames);
        let mut out1 = Vec::with_capacity(frames);
        for &s in &sig {
            out0.push(flavor.process_channel_sample(0, 1, 0, s, params));
            out1.push(flavor.process_channel_sample(1, 1, 1, s, params));
        }

        // Steady-state 10 Hz DC blocker strips DC offset well below 1e-4.
        let steady0 = &out0[sr as usize..];
        let steady1 = &out1[sr as usize..];
        let dc_residual = steady0.iter().map(|&s| f64::from(s)).sum::<f64>() / steady0.len() as f64;
        assert!(
            dc_residual.abs() < 1e-4,
            "DC residual after 10 Hz blocker too large: {dc_residual}"
        );

        // Even-harmonic (2nd harmonic at 2 kHz) generation is clearly present.
        let h1 = dft_mag(steady0, 1_000.0, sr);
        let h2 = dft_mag(steady0, 2_000.0, sr);
        assert!(
            h2 / h1 > 0.005,
            "expected strong 2nd harmonic from asymmetric triode, got h2/h1={}",
            h2 / h1
        );

        // Golden-angle ±1.5% bias dispersion gives distinct yet tightly matched channels.
        let max_slot_diff = steady0
            .iter()
            .zip(steady1.iter())
            .map(|(&a, &b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_slot_diff > 1e-5 && max_slot_diff < 0.01,
            "unexpected golden-angle dispersion difference: {max_slot_diff}"
        );

        // Out-of-bounds slot stays safe after prepare().
        let oob = flavor.process_channel_sample(2, 2, 0, -0.45, params);
        assert_eq!(oob.to_bits(), (-0.45_f32).to_bits());
    }

    #[test]
    fn stability_overdrive_and_18db_gr_clamp_across_sample_rates() {
        let hot_amp = db_to_lin(24.0) as f32;
        let hot_params = FlavorParams {
            drive: 1.0,
            glue: 1.0,
        };

        for sr in [44_100u32, 48_000, 96_000] {
            let mut flavor = Tube60Flavor::new();
            flavor.prepare(sr, 2);

            // GLUE = 0.0 guarantees 0.0 dB GR even on hot signal.
            let zero_glue = FlavorParams {
                drive: 0.5,
                glue: 0.0,
            };
            for i in 0..2048 {
                let s = 0.7 * (2.0 * PI * 1_000.0 * i as f64 / f64::from(sr)).sin() as f32;
                let (l, r) = flavor.process_bus_sample(s, s, zero_glue);
                assert!(l.is_finite() && r.is_finite());
                assert!(flavor.gain_reduction_db().abs() < 1e-12);
            }
            flavor.reset();

            // Unit impulse + silence.
            for i in 0..1024 {
                let s = if i == 0 { 1.0 } else { 0.0 };
                let ch = flavor.process_channel_sample(0, 1, 0, s, hot_params);
                let (l, r) = flavor.process_bus_sample(ch, -ch, hot_params);
                assert!(ch.is_finite() && l.is_finite() && r.is_finite());
                let gr = flavor.gain_reduction_db();
                assert!((0.0..=18.0).contains(&gr), "sr={sr}: GR out of bounds: {gr}");
            }

            // +24 dBFS overdrive burst through channel + bus must remain finite and <= 18.0 dB GR.
            let frames = sr as usize / 2;
            let mut max_gr = 0.0_f32;
            for i in 0..frames {
                let s =
                    hot_amp * (2.0 * PI * 1_000.0 * i as f64 / f64::from(sr)).sin() as f32;
                let ch_l = flavor.process_channel_sample(0, 1, 0, s, hot_params);
                let ch_r = flavor.process_channel_sample(1, 1, 1, s, hot_params);
                let (l, r) = flavor.process_bus_sample(ch_l, ch_r, hot_params);
                assert!(ch_l.is_finite() && ch_r.is_finite() && l.is_finite() && r.is_finite());
                let gr = flavor.gain_reduction_db();
                assert!(
                    (0.0..=18.0).contains(&gr),
                    "sr={sr}: +24 dBFS overdrive exceeded 18 dB clamp: {gr}"
                );
                max_gr = max_gr.max(gr);
            }
            assert!(
                max_gr > 10.0 && max_gr <= 18.0,
                "sr={sr}: expected heavy clamped-safe GR under +24 dBFS overdrive, got {max_gr}"
            );

            // Direct +24 dBFS bus overdrive (drive=0.0 headroom, glue=1.0) hits near-18 dB clamp cleanly.
            flavor.reset();
            let bus_hot_params = FlavorParams {
                drive: 0.0,
                glue: 1.0,
            };
            let mut max_bus_gr = 0.0_f32;
            for i in 0..frames {
                let s =
                    hot_amp * (2.0 * PI * 1_000.0 * i as f64 / f64::from(sr)).sin() as f32;
                let (l, r) = flavor.process_bus_sample(s, s, bus_hot_params);
                assert!(l.is_finite() && r.is_finite());
                let gr = flavor.gain_reduction_db();
                assert!(
                    (0.0..=18.0).contains(&gr),
                    "sr={sr}: +24 dBFS bus overdrive exceeded 18 dB clamp: {gr}"
                );
                max_bus_gr = max_bus_gr.max(gr);
            }
            assert!(
                max_bus_gr > 14.5 && max_bus_gr <= 18.0,
                "sr={sr}: expected near-18 dB GR clamp under +24 dBFS bus overdrive, got {max_bus_gr}"
            );

            // Subnormal tail and non-finite input guard.
            for _ in 0..2048 {
                let ch = flavor.process_channel_sample(0, 1, 0, 1e-35, hot_params);
                let (l, r) = flavor.process_bus_sample(ch, 1e-35, hot_params);
                assert!(ch.is_finite() && l.is_finite() && r.is_finite());
            }
            let (nl, nr) = flavor.process_bus_sample(f32::NAN, f32::INFINITY, hot_params);
            assert!(nl.is_finite() && nr.is_finite());

            flavor.reset();
            assert!(flavor.gain_reduction_db().abs() < 1e-12);
        }
    }

    #[test]
    fn bus_hf_rolloff_18_5khz_at_16khz() {
        let sr = 48_000u32;
        let frames = sr as usize / 2;
        let amp = db_to_lin(-30.0) as f32;
        let params = FlavorParams::default();

        let sig_1k = sine_wave(1_000.0, amp, sr, frames);
        let sig_16k = sine_wave(16_000.0, amp, sr, frames);

        let mut flavor = Tube60Flavor::new();
        flavor.prepare(sr, 2);

        let mut out_1k = Vec::with_capacity(frames);
        for &s in &sig_1k {
            out_1k.push(flavor.process_bus_sample(s, s, params).0);
        }
        assert!(flavor.gain_reduction_db().abs() < 1e-12);

        flavor.reset();
        let mut out_16k = Vec::with_capacity(frames);
        for &s in &sig_16k {
            out_16k.push(flavor.process_bus_sample(s, s, params).0);
        }

        let rolloff_db = rms_dbfs(&out_16k[frames / 2..]) - rms_dbfs(&out_1k[frames / 2..]);
        assert!(
            (-1.5..=-1.0).contains(&rolloff_db),
            "expected ~1.0-1.5 dB HF roll-off at 16 kHz (48 kHz), got {rolloff_db} dB"
        );
    }

    #[test]
    fn vari_mu_22ms_attack_transient_bloom() {
        let sr = 48_000u32;
        let frames = sr as usize / 4; // 250 ms
        let amp = db_to_lin(-4.0) as f32;
        let sig = sine_wave(1_000.0, amp, sr, frames);
        let params = FlavorParams::default();

        let mut flavor = Tube60Flavor::new();
        flavor.prepare(sr, 2);

        let mut out_l = Vec::with_capacity(frames);
        let mut gr_at_2ms = 0.0_f32;
        let mut gr_at_250ms = 0.0_f32;
        for (i, &s) in sig.iter().enumerate() {
            let (l, _) = flavor.process_bus_sample(s, s, params);
            out_l.push(l);
            if i == 95 {
                gr_at_2ms = flavor.gain_reduction_db();
            }
            if i + 1 == frames {
                gr_at_250ms = flavor.gain_reduction_db();
            }
        }

        let early_peak = out_l[..144]
            .iter()
            .map(|s| s.abs())
            .fold(0.0_f32, f32::max);
        let late_peak = out_l[frames - 2400..]
            .iter()
            .map(|s| s.abs())
            .fold(0.0_f32, f32::max);

        assert!(
            gr_at_2ms < 2.0 && gr_at_250ms > gr_at_2ms + 3.0,
            "expected 22 ms attack bloom progression: gr_2ms={gr_at_2ms}, gr_250ms={gr_at_250ms}"
        );
        assert!(
            early_peak > late_peak * 1.4,
            "expected initial transient bloom before 22 ms attack settles: early={early_peak}, late={late_peak}"
        );
    }

    #[test]
    fn vari_mu_progressive_ratio_and_dual_stage_release_slowing() {
        // 1. Verify C^2 progressive ratio law R_eff = 1 + d(GR)/d(y_dB) increases with level.
        let t0 = VARI_MU_BASE_THRESHOLD_DB;
        assert!(vari_mu_target_gr_db(t0 - 5.0, t0).abs() < 1e-12);
        assert!(vari_mu_target_gr_db(t0 - 8.0, t0).abs() < 1e-12);

        let eps = 1e-4_f64;
        let eff_ratio = |y_db: f64| -> f64 {
            let dgr = (vari_mu_target_gr_db(y_db + eps, t0)
                - vari_mu_target_gr_db(y_db - eps, t0))
                / (2.0 * eps);
            1.0 + dgr
        };
        let r_knee = eff_ratio(t0 - 3.0);
        let r_thresh = eff_ratio(t0);
        let r_heavy = eff_ratio(t0 + 6.0);
        assert!(
            r_knee > 1.1 && r_thresh > r_knee + 0.5 && r_heavy > 4.0,
            "expected progressive vari-mu ratio: knee={r_knee}, thresh={r_thresh}, heavy={r_heavy}"
        );
        assert!((vari_mu_target_gr_db(t0 + 10.0, t0) - 18.0).abs() < 1e-12);

        // 2. Verify steady-state bus compression deepens progressively with input level.
        let sr = 48_000u32;
        let params = FlavorParams::default();
        let mut flavor = Tube60Flavor::new();
        flavor.prepare(sr, 2);

        let measure_steady_gr = |fl: &mut Tube60Flavor, level_db: f64| -> f32 {
            fl.reset();
            let amp = db_to_lin(level_db) as f32;
            for i in 0..(sr as usize / 2) {
                let s = amp * (2.0 * PI * 1_000.0 * i as f64 / f64::from(sr)).sin() as f32;
                let _ = fl.process_bus_sample(s, s, params);
            }
            fl.gain_reduction_db()
        };
        let gr_low = measure_steady_gr(&mut flavor, -21.0);
        let gr_mid = measure_steady_gr(&mut flavor, -14.0);
        let gr_high = measure_steady_gr(&mut flavor, -6.0);
        assert!(
            gr_low < gr_mid && gr_mid < gr_high && gr_low < 1.5 && gr_high > 5.0,
            "expected progressive bus GR across levels: low={gr_low}, mid={gr_mid}, high={gr_high}"
        );

        // 3. Dual-stage release: sustained compression charges slow envelope and releases slower than brief burst.
        let silence_frames = (sr as usize * 200) / 1000; // 200 ms

        flavor.reset();
        let burst_amp = db_to_lin(-4.0) as f32;
        for i in 0..((sr as usize * 4) / 1000) {
            let s = burst_amp * (2.0 * PI * 1_000.0 * i as f64 / f64::from(sr)).sin() as f32;
            let _ = flavor.process_bus_sample(s, s, params);
        }
        let gr_peak_short = flavor.gain_reduction_db();
        for _ in 0..silence_frames {
            let _ = flavor.process_bus_sample(0.0, 0.0, params);
        }
        let gr_after_short = flavor.gain_reduction_db();
        let frac_short = gr_after_short / gr_peak_short.max(1e-6);

        flavor.reset();
        let sustained_amp = db_to_lin(-2.0) as f32;
        for i in 0..((sr as usize * 300) / 1000) {
            let s =
                sustained_amp * (2.0 * PI * 1_000.0 * i as f64 / f64::from(sr)).sin() as f32;
            let _ = flavor.process_bus_sample(s, s, params);
        }
        let gr_peak_sustained = flavor.gain_reduction_db();
        for _ in 0..silence_frames {
            let _ = flavor.process_bus_sample(0.0, 0.0, params);
        }
        let gr_after_sustained = flavor.gain_reduction_db();
        let frac_sustained = gr_after_sustained / gr_peak_sustained.max(1e-6);

        assert!(
            gr_peak_short > 0.3 && gr_peak_sustained > 6.0,
            "insufficient GR excitation: short={gr_peak_short}, sustained={gr_peak_sustained}"
        );
        assert!(
            frac_sustained > frac_short + 0.15,
            "expected slower dual-stage release after sustained compression: short_frac={frac_short}, sustained_frac={frac_sustained}"
        );
    }

    #[test]
    fn smoother_snaps_on_sample_zero_and_sweeps_cleanly() {
        let sr = 48_000u32;
        let mut a = Tube60Flavor::new();
        let mut b = Tube60Flavor::new();
        a.prepare(sr, 1);
        b.prepare(sr, 1);

        // First sample with non-default drive=1.0 vs drive=0.0 snaps immediately (zero startup ramp skew).
        let high_drive = FlavorParams {
            drive: 1.0,
            glue: 0.0,
        };
        let low_drive = FlavorParams {
            drive: 0.0,
            glue: 0.0,
        };
        let ca = a.process_channel_sample(0, 1, 0, 0.4, high_drive);
        let cb = b.process_channel_sample(0, 1, 0, 0.4, low_drive);
        assert!((a.channels[0].drive_smoother.current() - 1.0).abs() < 1e-12);
        assert!(b.channels[0].drive_smoother.current().abs() < 1e-12);
        assert!(
            (ca - cb).abs() > 1e-5,
            "expected immediate sample-0 channel drive snap: ca={ca}, cb={cb}"
        );
        let (ba_l, ba_r) = a.process_bus_sample(0.4, -0.4, high_drive);
        let (bb_l, bb_r) = b.process_bus_sample(0.4, -0.4, low_drive);
        assert!((a.drive_smoother.current() - 1.0).abs() < 1e-12);
        assert!(a.glue_smoother.current().abs() < 1e-12);
        assert!(b.drive_smoother.current().abs() < 1e-12);
        assert!(
            (ba_l - bb_l).abs() > 1e-5 && (ba_r - bb_r).abs() > 1e-5,
            "expected immediate sample-0 bus snap: ({ba_l}, {ba_r}) vs ({bb_l}, {bb_r})"
        );
        // Once the polyphase oversampler group delay settles (~15 samples), divergence exceeds 0.01.
        let mut settled_ca = 0.0_f32;
        let mut settled_cb = 0.0_f32;
        let mut settled_ba = 0.0_f32;
        let mut settled_bb = 0.0_f32;
        for i in 1..16 {
            let s = 0.5 * (2.0 * PI * 1_000.0 * i as f64 / f64::from(sr)).sin() as f32;
            settled_ca = a.process_channel_sample(0, 1, 0, s, high_drive);
            settled_cb = b.process_channel_sample(0, 1, 0, s, low_drive);
            settled_ba = a.process_bus_sample(s, -s, high_drive).0;
            settled_bb = b.process_bus_sample(s, -s, low_drive).0;
        }
        assert!((settled_ca - settled_cb).abs() > 0.01);
        assert!((settled_ba - settled_bb).abs() > 0.01);
        assert!(a.gain_reduction_db().abs() < 1e-12);

        // Live parameter sweep from drive=0.0 to drive=1.0 stays click-free.
        a.reset();
        let mut prev = 0.0_f32;
        let mut max_step = 0.0_f32;
        for i in 0..2400 {
            let s = 0.25 * (2.0 * PI * 440.0 * i as f64 / f64::from(sr)).sin() as f32;
            let p = FlavorParams {
                drive: if i < 1200 { 0.0 } else { 1.0 },
                glue: if i < 1200 { 0.0 } else { 1.0 },
            };
            let (yl, _) = a.process_bus_sample(s, s, p);
            if i >= 1200 {
                max_step = max_step.max((yl - prev).abs());
            }
            prev = yl;
        }
        assert!(
            max_step < 0.05,
            "detected step discontinuity during live macro sweep: {max_step}"
        );

        // Sweeping GLUE from 0.5 down to 0.0 under active audio clears cached_mix and GR to exact 0.0.
        a.reset();
        for i in 0..4_800 {
            let s = 0.5 * (2.0 * PI * 440.0 * i as f64 / f64::from(sr)).sin() as f32;
            let _ = a.process_bus_sample(s, s, FlavorParams { drive: 0.5, glue: 0.5 });
        }
        assert!(
            a.gain_reduction_db() > 1.0,
            "expected engaged vari-mu GR before sweeping GLUE to zero, got {}",
            a.gain_reduction_db()
        );
        for i in 0..12_000 {
            let s = 0.5 * (2.0 * PI * 440.0 * i as f64 / f64::from(sr)).sin() as f32;
            let _ = a.process_bus_sample(s, s, FlavorParams { drive: 0.5, glue: 0.0 });
        }
        assert_eq!(a.cached_mix, 0.0, "cached_mix must snap to exact 0.0");
        assert_eq!(
            a.gain_reduction_db().to_bits(),
            0.0_f32.to_bits(),
            "gain_reduction_db must reach exact 0.0 after sweeping GLUE to 0.0"
        );
    }
}
