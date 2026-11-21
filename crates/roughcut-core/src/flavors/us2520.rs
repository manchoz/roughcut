//! `us-2520` mastering flavor (`US 2520` — 1970s Discrete Op-Amp & Thrust Bus) (`docs/DSP_MATH.md` §3.4 & §4).
//!
//! Stage 1 (per-channel, prior to summing):
//! - 2x-oversampled odd-harmonic 9th-order discrete op-amp waveshaper (`opamp_shaper`).
//! - `1800.0 Hz` (`Q = 1.10`) midrange presence bell scaled by `DRIVE` (`0.5 + 1.4 * d` dB).
//!
//! Stage 2 (stereo master bus):
//! - `+3 dB/oct` `Thrust` sidechain filter cascade (`90 Hz` HP -> `180 Hz` `-4.5 dB` LS -> `2.4 kHz` `+4.5 dB` HS).
//! - 100% stereo-linked feedforward gain computer (`R = 3.5:1`, `W = 4.0 dB`, `T0 = -15.5 dBFS`)
//!   with `15 ms` attack / `85 ms` release ballistics and parallel `GLUE` wet/dry + makeup curves.
//! - 2x-oversampled symmetric output transformer saturator (`output_tx_shaper`) with exact `1.0` origin slope.
//! - `DRIVE` post-stage loudness trim compensation (`-1.4 * (d - 0.5)` dB).

use crate::config::FlavorEngine;
use crate::dsp::calibrate::flavor_calibration_constants;
use crate::dsp::flavor::{FlavorParams, MasteringFlavor};
use crate::dsp::master_macros::{glue_makeup_gain_db, glue_threshold_shift_db, glue_wet_mix};
use crate::dsp::primitives::{
    db_to_lin, flush_subnormal, lin_to_db, soft_knee_gain_reduction_db, CytomicSvf64,
    OnePoleSmoother, OversampleProfile, Oversampler2x, SvfMode, SwitchingEnvelope,
};
use std::f64::consts::FRAC_1_SQRT_2;

/// 9th-order odd-harmonic discrete op-amp transfer function with exact `1.0` origin slope (`DSP_MATH.md` §3.4).
#[inline]
#[must_use]
pub(crate) fn opamp_shaper(u: f64, g_op: f64) -> f64 {
    let g = g_op.max(1e-9);
    let u_cl = (g * u).clamp(-1.75, 1.75);
    let u2 = u_cl * u_cl;
    let poly = u_cl
        * (1.0
            + u2 * (-1.0 / 8.0
                + u2 * (1.0 / 128.0 + u2 * (-1.0 / 4096.0 + u2 / 262_144.0))));
    poly / g
}

/// Symmetric odd-harmonic output transformer soft-clipper with exact `1.0` origin slope.
#[inline]
#[must_use]
pub(crate) fn output_tx_shaper(y: f64, g_out: f64) -> f64 {
    let g = g_out.max(1e-9);
    (g * y).tanh() / g
}

#[derive(Debug, Clone)]
struct Us2520ChannelState {
    os: Oversampler2x,
    presence_bell: CytomicSvf64,
    drive_smoother: OnePoleSmoother,
    last_drive: f64,
    initialized: bool,
}

impl Us2520ChannelState {
    const PRESENCE_HZ: f64 = 1800.0;
    const PRESENCE_Q: f64 = 1.10;
    const DEFAULT_DRIVE: f64 = 0.5;

    fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let d = Self::DEFAULT_DRIVE;
        Self {
            os: Oversampler2x::new(OversampleProfile::Channel9th, sr),
            presence_bell: CytomicSvf64::new(
                SvfMode::Bell,
                sr,
                Self::PRESENCE_HZ,
                Self::PRESENCE_Q,
                Self::presence_gain_db(d),
            ),
            drive_smoother: OnePoleSmoother::new(0.010, sr, d),
            last_drive: d,
            initialized: false,
        }
    }

    #[inline]
    fn presence_gain_db(drive: f64) -> f64 {
        0.5 + 1.4 * drive
    }

    #[inline]
    fn process(&mut self, sample: f32, target_drive: f32) -> f32 {
        let x = if sample.is_finite() {
            f64::from(sample)
        } else {
            0.0
        };
        let target_d = if target_drive.is_finite() {
            f64::from(target_drive).clamp(0.0, 1.0)
        } else if self.initialized {
            self.drive_smoother.current()
        } else {
            Self::DEFAULT_DRIVE
        };

        let d = if !self.initialized {
            self.drive_smoother.reset(target_d);
            self.initialized = true;
            target_d
        } else {
            self.drive_smoother.set_target(target_d);
            self.drive_smoother.step()
        };

        if (d - self.last_drive).abs() > 1e-6 {
            self.presence_bell.set_params(
                Self::PRESENCE_HZ,
                Self::PRESENCE_Q,
                Self::presence_gain_db(d),
            );
            self.last_drive = d;
        }

        let g_op = 0.70 + 0.90 * d;
        let sat = self.os.process(x, |u| opamp_shaper(u, g_op));
        let shaped = self.presence_bell.process(sat);
        shaped as f32
    }

    fn reset(&mut self) {
        self.os.reset();
        self.presence_bell.reset();
        if (self.last_drive - Self::DEFAULT_DRIVE).abs() > 1e-6 {
            self.presence_bell.set_params(
                Self::PRESENCE_HZ,
                Self::PRESENCE_Q,
                Self::presence_gain_db(Self::DEFAULT_DRIVE),
            );
            self.last_drive = Self::DEFAULT_DRIVE;
        }
        self.drive_smoother.reset(Self::DEFAULT_DRIVE);
        self.initialized = false;
    }
}

/// `us-2520` mastering flavor (`US 2520` — 1970s Discrete Op-Amp & Thrust Bus).
#[derive(Debug, Clone)]
pub struct Us2520Flavor {
    channels: Vec<Us2520ChannelState>,

    // Stage 2: Thrust pink-tilt sidechain cascade (1x rate)
    sc_hp: CytomicSvf64,
    sc_ls: CytomicSvf64,
    sc_hs: CytomicSvf64,

    // Stage 2: Feedforward compressor ballistics & cached glue law parameters
    det_env: SwitchingEnvelope,
    env: SwitchingEnvelope,
    glue_smoother: OnePoleSmoother,
    last_glue: f64,
    threshold_db: f64,
    knee_entry_lin: f64,
    makeup_lin: f64,
    mix: f64,
    last_gr_db: f64,
    last_mix: f64,

    // Stage 2: Output transformer (2x oversampled per L/R) & drive trim
    os_l: Oversampler2x,
    os_r: Oversampler2x,
    drive_smoother: OnePoleSmoother,
    last_drive: f64,
    drive_trim_lin: f64,

    initialized: bool,
}

impl Us2520Flavor {
    const SC_HP_HZ: f64 = 90.0;
    const SC_LS_HZ: f64 = 180.0;
    const SC_LS_Q: f64 = 0.55;
    const SC_LS_GAIN_DB: f64 = -4.5;
    const SC_HS_HZ: f64 = 2400.0;
    const SC_HS_Q: f64 = 0.55;
    const SC_HS_GAIN_DB: f64 = 4.5;

    const BASE_THRESHOLD_DB: f64 = -15.5;
    const RATIO: f64 = 3.5;
    const KNEE_DB: f64 = 4.0;
    const ATTACK_MS: f64 = 15.0;
    const RELEASE_MS: f64 = 85.0;
    const MAX_GR_DB: f64 = 24.0;

    const DRIVE_TRIM_SLOPE_DB: f64 = -1.4;
    const DEFAULT_PARAM: f64 = 0.5;

    /// Creates a new `US 2520` mastering flavor initialized at `48_000 Hz`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_sample_rate(48_000, 0)
    }

    fn with_sample_rate(sample_rate: u32, num_channel_slots: usize) -> Self {
        let sr = sample_rate.max(1);
        let d = Self::DEFAULT_PARAM;
        let g = Self::DEFAULT_PARAM;
        let threshold_db = Self::BASE_THRESHOLD_DB + glue_threshold_shift_db(g);
        let channels = (0..num_channel_slots)
            .map(|_| Us2520ChannelState::new(sr))
            .collect();

        Self {
            channels,
            sc_hp: CytomicSvf64::new(
                SvfMode::HighPass,
                sr,
                Self::SC_HP_HZ,
                FRAC_1_SQRT_2,
                0.0,
            ),
            sc_ls: CytomicSvf64::new(
                SvfMode::LowShelf,
                sr,
                Self::SC_LS_HZ,
                Self::SC_LS_Q,
                Self::SC_LS_GAIN_DB,
            ),
            sc_hs: CytomicSvf64::new(
                SvfMode::HighShelf,
                sr,
                Self::SC_HS_HZ,
                Self::SC_HS_Q,
                Self::SC_HS_GAIN_DB,
            ),
            det_env: SwitchingEnvelope::new(0.1, 12.0, sr),
            env: SwitchingEnvelope::new(Self::ATTACK_MS, Self::RELEASE_MS, sr),
            glue_smoother: OnePoleSmoother::new(0.010, sr, g),
            last_glue: g,
            threshold_db,
            knee_entry_lin: db_to_lin(threshold_db - 0.5 * Self::KNEE_DB),
            makeup_lin: db_to_lin(glue_makeup_gain_db(g)),
            mix: glue_wet_mix(g),
            last_gr_db: 0.0,
            last_mix: 0.0,
            os_l: Oversampler2x::new(OversampleProfile::Master13th, sr),
            os_r: Oversampler2x::new(OversampleProfile::Master13th, sr),
            drive_smoother: OnePoleSmoother::new(0.010, sr, d),
            last_drive: d,
            drive_trim_lin: db_to_lin(Self::DRIVE_TRIM_SLOPE_DB * (d - 0.5)),
            initialized: false,
        }
    }

    #[inline]
    fn update_glue_params(&mut self, g: f64) {
        let threshold_db = Self::BASE_THRESHOLD_DB + glue_threshold_shift_db(g);
        self.threshold_db = threshold_db;
        self.knee_entry_lin = db_to_lin(threshold_db - 0.5 * Self::KNEE_DB);
        self.makeup_lin = db_to_lin(glue_makeup_gain_db(g));
        self.mix = glue_wet_mix(g);
        self.last_glue = g;
    }

    #[inline]
    fn update_drive_params(&mut self, d: f64) {
        self.drive_trim_lin = db_to_lin(Self::DRIVE_TRIM_SLOPE_DB * (d - 0.5));
        self.last_drive = d;
    }
}

impl Default for Us2520Flavor {
    fn default() -> Self {
        Self::new()
    }
}

impl MasteringFlavor for Us2520Flavor {
    fn id(&self) -> &'static str {
        FlavorEngine::Us2520.id()
    }

    fn display_name(&self) -> &'static str {
        FlavorEngine::Us2520.display_name()
    }

    fn calibration_ref_lufs(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::Us2520).0
    }

    fn calibration_crest_slope(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::Us2520).1
    }

    fn has_per_channel_stage(&self) -> bool {
        true
    }

    fn prepare(&mut self, sample_rate: u32, num_channel_slots: usize) {
        *self = Self::with_sample_rate(sample_rate, num_channel_slots);
    }

    fn reset(&mut self) {
        for ch in &mut self.channels {
            ch.reset();
        }
        self.sc_hp.reset();
        self.sc_ls.reset();
        self.sc_hs.reset();
        self.det_env.reset();
        self.env.reset();
        self.os_l.reset();
        self.os_r.reset();
        self.drive_smoother.reset(Self::DEFAULT_PARAM);
        self.glue_smoother.reset(Self::DEFAULT_PARAM);
        self.update_drive_params(Self::DEFAULT_PARAM);
        self.update_glue_params(Self::DEFAULT_PARAM);
        self.last_gr_db = 0.0;
        self.last_mix = 0.0;
        self.initialized = false;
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
        ch.process(sample, params.drive)
    }

    #[inline]
    fn process_bus_sample(&mut self, left: f32, right: f32, params: FlavorParams) -> (f32, f32) {
        let x_l = if left.is_finite() {
            f64::from(left)
        } else {
            0.0
        };
        let x_r = if right.is_finite() {
            f64::from(right)
        } else {
            0.0
        };

        let target_d = if params.drive.is_finite() {
            f64::from(params.drive).clamp(0.0, 1.0)
        } else if self.initialized {
            self.drive_smoother.current()
        } else {
            Self::DEFAULT_PARAM
        };
        let target_g = if params.glue.is_finite() {
            f64::from(params.glue).clamp(0.0, 1.0)
        } else if self.initialized {
            self.glue_smoother.current()
        } else {
            Self::DEFAULT_PARAM
        };

        let (d, g) = if !self.initialized {
            self.drive_smoother.reset(target_d);
            self.glue_smoother.reset(target_g);
            self.initialized = true;
            (target_d, target_g)
        } else {
            self.drive_smoother.set_target(target_d);
            self.glue_smoother.set_target(target_g);
            let raw_d = self.drive_smoother.step();
            let raw_g = self.glue_smoother.step();
            let snapped_d = if target_d == Self::DEFAULT_PARAM
                && (raw_d - Self::DEFAULT_PARAM).abs() < 1e-6
            {
                Self::DEFAULT_PARAM
            } else {
                raw_d
            };
            let snapped_g = if target_g == 0.0 && raw_g < 1e-6 {
                0.0
            } else {
                raw_g
            };
            (snapped_d, snapped_g)
        };

        if (d - self.last_drive).abs() > 1e-6 {
            self.update_drive_params(d);
        }
        if (g - self.last_glue).abs() > 1e-6 || (g == 0.0 && self.last_glue != 0.0) {
            self.update_glue_params(g);
        }

        // 1. Thrust sidechain cascade on mono sum (always process every sample).
        let x_sc = 0.5 * (x_l + x_r);
        let sc1 = self.sc_hp.process(x_sc);
        let sc2 = self.sc_ls.process(sc1);
        let sc_out = self.sc_hs.process(sc2);

        // 2. Feedforward 100% stereo-linked gain computer & ballistics.
        let raw_det = sc_out.abs();
        let gr_db = if raw_det <= self.knee_entry_lin
            && self.det_env.state() == 0.0
            && self.env.state() == 0.0
        {
            0.0
        } else {
            let det = self.det_env.process(raw_det);
            let target_gr_db = if det > self.knee_entry_lin {
                let sc_db = lin_to_db(det);
                (-soft_knee_gain_reduction_db(
                    sc_db,
                    self.threshold_db,
                    Self::RATIO,
                    Self::KNEE_DB,
                ))
                .clamp(0.0, Self::MAX_GR_DB)
            } else {
                0.0
            };
            self.env.process(target_gr_db).clamp(0.0, Self::MAX_GR_DB)
        };

        let comp_gain = if gr_db == 0.0 {
            1.0
        } else {
            db_to_lin(-gr_db)
        };
        let dry_mix = 1.0 - self.mix;
        let comp_l = dry_mix * x_l + self.mix * self.makeup_lin * (x_l * comp_gain);
        let comp_r = dry_mix * x_r + self.mix * self.makeup_lin * (x_r * comp_gain);

        self.last_gr_db = flush_subnormal(gr_db);
        self.last_mix = flush_subnormal(self.mix);

        // 3. 2x-oversampled output transformer stage & DRIVE trim compensation.
        let g_out = 0.5 + 0.7 * d;
        let tx_l = self.os_l.process(comp_l, |y| output_tx_shaper(y, g_out));
        let tx_r = self.os_r.process(comp_r, |y| output_tx_shaper(y, g_out));

        let out_l = tx_l * self.drive_trim_lin;
        let out_r = tx_r * self.drive_trim_lin;
        (out_l as f32, out_r as f32)
    }

    #[inline]
    fn gain_reduction_db(&self) -> f32 {
        (self.last_mix * self.last_gr_db).max(0.0) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::test_utils::{dft_mag as harmonic_mag, rms_dbfs, sine_wave};
    use crate::dsp::primitives::db_to_lin_f32;

    #[test]
    fn metadata_and_pre_prepare_safety() {
        let flavor_new = Us2520Flavor::new();
        let mut flavor = Us2520Flavor::default();

        assert_eq!(flavor_new.id(), "us-2520");
        assert_eq!(flavor_new.display_name(), "US 2520");
        assert!((flavor_new.calibration_ref_lufs() - (-16.5)).abs() < 1e-6);
        assert!((flavor_new.calibration_crest_slope() - 0.35).abs() < 1e-6);
        assert!(flavor_new.has_per_channel_stage());

        // Safe before prepare(): out-of-range slot returns sample unchanged, bus runs at 48 kHz.
        let ch_out = flavor.process_channel_sample(0, 1, 0, 0.25, FlavorParams::default());
        assert!((ch_out - 0.25).abs() < 1e-7);

        let (bl, br) = flavor.process_bus_sample(0.2, -0.2, FlavorParams::default());
        assert!(bl.is_finite() && br.is_finite());
        assert!(flavor.gain_reduction_db().is_finite() && flavor.gain_reduction_db() >= 0.0);
    }

    #[test]
    fn shapers_exact_origin_slope_and_zero_intercept() {
        let eps = 1e-6_f64;
        for drive in [0.0_f64, 0.5, 1.0] {
            let g_op = 0.70 + 0.90 * drive;
            let g_out = 0.5 + 0.7 * drive;

            assert!(
                opamp_shaper(0.0, g_op).abs() < 1e-12,
                "opamp_shaper(0) != 0 at drive={drive}"
            );
            assert!(
                output_tx_shaper(0.0, g_out).abs() < 1e-12,
                "output_tx_shaper(0) != 0 at drive={drive}"
            );

            let op_slope = (opamp_shaper(eps, g_op) - opamp_shaper(-eps, g_op)) / (2.0 * eps);
            let op_fwd_slope = opamp_shaper(eps, g_op) / eps;
            assert!(
                (op_slope - 1.0).abs() < 1e-5 && (op_fwd_slope - 1.0).abs() < 1e-5,
                "opamp_shaper origin slope error at drive={drive}: {op_slope} / {op_fwd_slope}"
            );

            let tx_slope =
                (output_tx_shaper(eps, g_out) - output_tx_shaper(-eps, g_out)) / (2.0 * eps);
            let tx_fwd_slope = output_tx_shaper(eps, g_out) / eps;
            assert!(
                (tx_slope - 1.0).abs() < 1e-5 && (tx_fwd_slope - 1.0).abs() < 1e-5,
                "output_tx_shaper origin slope error at drive={drive}: {tx_slope} / {tx_fwd_slope}"
            );
        }
    }

    #[test]
    fn opamp_shaper_odd_symmetry_monotonicity_and_zero_even_harmonics() {
        for drive in [0.0_f64, 0.5, 1.0] {
            let g_op = 0.70 + 0.90 * drive;
            for i in -500..=500 {
                let u = i as f64 * 0.01;
                let pos = opamp_shaper(u, g_op);
                let neg = opamp_shaper(-u, g_op);
                assert_eq!(
                    neg.to_bits(),
                    (-pos).to_bits(),
                    "exact odd symmetry failed at drive={drive}, u={u}"
                );
                if i < 500 {
                    let u_next = (i + 1) as f64 * 0.01;
                    let next = opamp_shaper(u_next, g_op);
                    assert!(
                        next >= pos,
                        "opamp_shaper non-monotonic at drive={drive}, u={u}"
                    );
                    if (g_op * u).abs() < 1.74 && (g_op * u_next).abs() < 1.74 {
                        assert!(
                            next > pos,
                            "opamp_shaper not strictly increasing inside clamp at drive={drive}, u={u}"
                        );
                    }
                }
            }
        }

        // Verify Stage 1 produces zero DC offset / zero even harmonics while generating 3rd harmonic.
        let sr = 48_000_u32;
        let frames = sr as usize;
        let sig = sine_wave(1000.0, 0.65, sr, frames);
        let mut flavor = Us2520Flavor::new();
        flavor.prepare(sr, 1);
        let params = FlavorParams {
            drive: 1.0,
            glue: 0.5,
        };
        let out: Vec<f32> = sig
            .iter()
            .map(|&s| flavor.process_channel_sample(0, 1, 0, s, params))
            .collect();

        let steady = &out[sr as usize / 2..];
        let dc = steady.iter().map(|&s| f64::from(s)).sum::<f64>() / steady.len() as f64;
        let h1 = harmonic_mag(steady, 1000.0, sr);
        let h2 = harmonic_mag(steady, 2000.0, sr);
        let h3 = harmonic_mag(steady, 3000.0, sr);

        assert!(dc.abs() < 1e-6, "unexpected DC offset in Stage 1: {dc}");
        assert!(
            h2 < 1e-6 * h1,
            "unexpected 2nd harmonic in odd-symmetric Stage 1: h1={h1}, h2={h2}"
        );
        assert!(
            h3 > 1e-3 * h1,
            "expected substantial 3rd harmonic from op-amp saturation: h1={h1}, h3={h3}"
        );
    }

    #[test]
    fn stability_across_rates_impulses_hot_bursts_and_subnormals() {
        for sr in [44_100_u32, 48_000, 96_000] {
            for params in [
                FlavorParams {
                    drive: 0.0,
                    glue: 0.0,
                },
                FlavorParams {
                    drive: 1.0,
                    glue: 1.0,
                },
            ] {
                let mut flavor = Us2520Flavor::new();
                flavor.prepare(sr, 2);

                // Hot impulse (+18 dBFS) followed by silence.
                for i in 0..4096 {
                    let s = if i == 0 { 8.0_f32 } else { 0.0_f32 };
                    let c0 = flavor.process_channel_sample(0, 1, 0, s, params);
                    let c1 = flavor.process_channel_sample(1, 1, 1, -s, params);
                    let (bl, br) = flavor.process_bus_sample(c0, c1, params);
                    assert!(c0.is_finite() && c1.is_finite() && bl.is_finite() && br.is_finite());
                    let gr = flavor.gain_reduction_db();
                    assert!(gr.is_finite() && (0.0..=24.0).contains(&gr));
                }

                // Hot +12 dBFS tone burst followed by release tail.
                for i in 0..8192 {
                    let s = if i < 4096 {
                        4.0_f32
                            * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr as f32).sin()
                    } else {
                        0.0
                    };
                    let c0 = flavor.process_channel_sample(0, 1, 0, s, params);
                    let c1 = flavor.process_channel_sample(1, 1, 1, s, params);
                    let (bl, br) = flavor.process_bus_sample(c0, c1, params);
                    assert!(c0.is_finite() && c1.is_finite() && bl.is_finite() && br.is_finite());
                    let gr = flavor.gain_reduction_db();
                    assert!(gr.is_finite() && (0.0..=24.0).contains(&gr));
                }

                // Subnormal tail and non-finite guards.
                for _ in 0..1024 {
                    let c0 = flavor.process_channel_sample(0, 1, 0, 1e-40_f32, params);
                    let c1 = flavor.process_channel_sample(1, 1, 1, -1e-40_f32, params);
                    let (bl, br) = flavor.process_bus_sample(c0, c1, params);
                    assert!(c0.is_finite() && c1.is_finite() && bl.is_finite() && br.is_finite());
                }
                let bad_c = flavor.process_channel_sample(0, 1, 0, f32::NAN, params);
                let (bad_l, bad_r) = flavor.process_bus_sample(f32::INFINITY, f32::NAN, params);
                assert!(bad_c.is_finite() && bad_l.is_finite() && bad_r.is_finite());
            }
        }

        // Verify reset() yields bit-identical determinism to a freshly prepared instance.
        let sr = 48_000_u32;
        let sig = sine_wave(440.0, 0.35, sr, 2048);
        let params = FlavorParams {
            drive: 0.75,
            glue: 0.65,
        };
        let mut a = Us2520Flavor::new();
        a.prepare(sr, 1);
        let ref_out: Vec<(f32, f32)> = sig
            .iter()
            .map(|&s| {
                let c = a.process_channel_sample(0, 1, 0, s, params);
                a.process_bus_sample(c, c, params)
            })
            .collect();

        // Warm up with loud hot bursts under different settings, then reset and replay.
        for &s in &sig {
            let c = a.process_channel_sample(
                0,
                1,
                0,
                s * 2.0,
                FlavorParams {
                    drive: 0.1,
                    glue: 1.0,
                },
            );
            let _ = a.process_bus_sample(
                c,
                c,
                FlavorParams {
                    drive: 0.1,
                    glue: 1.0,
                },
            );
        }
        a.reset();
        let replay_out: Vec<(f32, f32)> = sig
            .iter()
            .map(|&s| {
                let c = a.process_channel_sample(0, 1, 0, s, params);
                a.process_bus_sample(c, c, params)
            })
            .collect();

        for (i, (&(rl, rr), &(pl, pr))) in ref_out.iter().zip(replay_out.iter()).enumerate() {
            assert_eq!(rl.to_bits(), pl.to_bits(), "reset mismatch L at {i}");
            assert_eq!(rr.to_bits(), pr.to_bits(), "reset mismatch R at {i}");
        }
    }

    #[test]
    fn presence_bell_1800hz_scales_with_drive_relative_to_200hz() {
        let sr = 48_000_u32;
        let frames = sr as usize;
        let amp = db_to_lin_f32(-40.0);
        let tone_200 = sine_wave(200.0, amp, sr, frames);
        let tone_1800 = sine_wave(1800.0, amp, sr, frames);

        let mut boosts_db = Vec::new();
        for drive in [0.0_f32, 0.5, 1.0] {
            let params = FlavorParams { drive, glue: 0.5 };
            let mut flavor = Us2520Flavor::new();
            flavor.prepare(sr, 2);

            let out_200: Vec<f32> = tone_200
                .iter()
                .map(|&s| flavor.process_channel_sample(0, 1, 0, s, params))
                .collect();
            let out_1800: Vec<f32> = tone_1800
                .iter()
                .map(|&s| flavor.process_channel_sample(1, 2, 0, s, params))
                .collect();

            let boost =
                rms_dbfs(&out_1800[frames / 2..]) - rms_dbfs(&out_200[frames / 2..]);
            let expected = 0.5 + 1.4 * f64::from(drive);
            assert!(
                (boost - expected).abs() < 0.15,
                "1.8 kHz relative boost at drive={drive} expected ~{expected} dB, got {boost} dB"
            );
            boosts_db.push(boost);
        }

        assert!(
            boosts_db[0] < boosts_db[1] && boosts_db[1] < boosts_db[2],
            "expected monotonic presence boost scaling with DRIVE: {boosts_db:?}"
        );
    }

    #[test]
    fn thrust_sidechain_preserves_sub_bass_impact() {
        let sr = 48_000_u32;
        let frames = sr as usize;
        let params = FlavorParams {
            drive: 0.5,
            glue: 0.5,
        };

        for (amp_db, min_diff_db) in [(-10.0_f32, 3.0_f64), (-4.0, 5.0)] {
            let amp = db_to_lin_f32(amp_db);
            let sub_60 = sine_wave(60.0, amp, sr, frames);
            let high_4k = sine_wave(4000.0, amp, sr, frames);

            let mut flavor_60 = Us2520Flavor::new();
            flavor_60.prepare(sr, 0);
            for &s in &sub_60 {
                let _ = flavor_60.process_bus_sample(s, s, params);
            }
            let gr_60 = f64::from(flavor_60.gain_reduction_db());

            let mut flavor_4k = Us2520Flavor::new();
            flavor_4k.prepare(sr, 0);
            for &s in &high_4k {
                let _ = flavor_4k.process_bus_sample(s, s, params);
            }
            let gr_4k = f64::from(flavor_4k.gain_reduction_db());

            assert!(
                gr_4k - gr_60 >= min_diff_db,
                "Thrust failed at {amp_db} dBFS: gr_60={gr_60:.3} dB, gr_4k={gr_4k:.3} dB"
            );
        }
    }

    #[test]
    fn glue_macro_scaling_and_drive_trim_compensation() {
        let sr = 48_000_u32;
        let frames = sr as usize;
        let sig_loud = sine_wave(1000.0, db_to_lin_f32(-10.0), sr, frames);

        let measure_gr = |glue: f32| -> f32 {
            let mut flavor = Us2520Flavor::new();
            flavor.prepare(sr, 0);
            let params = FlavorParams { drive: 0.5, glue };
            for &s in &sig_loud {
                let _ = flavor.process_bus_sample(s, s, params);
            }
            flavor.gain_reduction_db()
        };

        let gr_0 = measure_gr(0.0);
        let gr_05 = measure_gr(0.5);
        let gr_1 = measure_gr(1.0);

        assert!(gr_0.abs() < 1e-6, "GLUE=0.0 must yield 0 dB GR, got {gr_0}");
        assert!(gr_05 > 1.0, "GLUE=0.5 should engage compressor, got {gr_05}");
        assert!(
            gr_1 > gr_05 + 3.0,
            "GLUE=1.0 should compress deeper than GLUE=0.5: {gr_05} vs {gr_1}"
        );

        // Verify DRIVE trim compensation on small-signal 200 Hz bus input (GLUE = 0.0).
        let sig_quiet = sine_wave(200.0, db_to_lin_f32(-40.0), sr, frames);
        let in_db = rms_dbfs(&sig_quiet[frames / 2..]);
        for drive in [0.0_f32, 0.5, 1.0] {
            let mut flavor = Us2520Flavor::new();
            flavor.prepare(sr, 0);
            let params = FlavorParams { drive, glue: 0.0 };
            let out: Vec<f32> = sig_quiet
                .iter()
                .map(|&s| flavor.process_bus_sample(s, s, params).0)
                .collect();
            let gain_db = rms_dbfs(&out[frames / 2..]) - in_db;
            let expected = -1.4 * (f64::from(drive) - 0.5);
            assert!(
                (gain_db - expected).abs() < 0.05,
                "DRIVE trim mismatch at drive={drive}: expected {expected} dB, got {gain_db} dB"
            );
        }

        // Smooth parameter sweep produces no NaNs or large step discontinuities.
        let mut sweep = Us2520Flavor::new();
        sweep.prepare(sr, 1);
        let tone = sine_wave(500.0, 0.25, sr, 4096);
        let mut prev_l = 0.0_f32;
        let mut max_step = 0.0_f32;
        for (i, &s) in tone.iter().enumerate() {
            let p = if i < 1024 {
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
            let c = sweep.process_channel_sample(0, 1, 0, s, p);
            let (l, r) = sweep.process_bus_sample(c, c, p);
            assert!(l.is_finite() && r.is_finite());
            if i >= 1024 {
                max_step = max_step.max((l - prev_l).abs());
            }
            prev_l = l;
        }
        assert!(max_step < 0.1, "detected step click during sweep: {max_step}");
    }
}
