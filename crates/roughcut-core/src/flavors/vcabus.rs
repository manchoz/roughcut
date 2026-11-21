//! `vca-bus` (`VCA BUS`) — Modern Analog VCA Bus Compressor, Drive & Console Shelves (`docs/DSP_MATH.md` §3.5).

use crate::config::FlavorEngine;
use crate::dsp::calibrate::flavor_calibration_constants;
use crate::dsp::flavor::{FlavorParams, MasteringFlavor};
use crate::dsp::master_macros::{glue_makeup_gain_db, glue_threshold_shift_db, glue_wet_mix};
use crate::dsp::primitives::{
    db_to_lin, flush_subnormal, lin_to_db, one_pole_coeff, soft_knee_gain_reduction_db,
    CytomicSvf64, OnePoleSmoother, OversampleProfile, Oversampler2x, SvfMode, SwitchingEnvelope,
};
use std::f64::consts::FRAC_1_SQRT_2;

const DEFAULT_SAMPLE_RATE: u32 = 48_000;
const PARAM_SMOOTH_SEC: f64 = 0.010;
const PARAM_EPS: f64 = 1e-6;

// Stage 1: Per-channel console micro-tolerance constants (`DSP_MATH.md` §3.5).
const TOLERANCE_DB_MAX: f64 = 0.035;
const TRACK_PHASE_STEP: f64 = 3.17;
#[allow(clippy::approx_constant)]
const CHANNEL_PHASE_STEP: f64 = 1.57;

// Stage 2: Feedforward Quad-VCA compressor with parallel RC auto-release (`DSP_MATH.md` §3.5).
const VCA_BASE_THRESHOLD_DB: f64 = -14.5;
const VCA_KNEE_DB: f64 = 3.0;
const VCA_HALF_KNEE_DB: f64 = 1.5;
const VCA_REL_FAST_MS: f64 = 75.0;
const VCA_CHARGE_SLOW_MS: f64 = 180.0;
const VCA_REL_SLOW_MS: f64 = 800.0;
const VCA_MAX_GR_DB: f64 = 24.0;

// Stage 3: VCA harmonic drive & shelving EQ (`DSP_MATH.md` §3.5, §4.1).
const LOW_SHELF_HZ: f64 = 50.0;
const LOW_SHELF_Q: f64 = 0.75;
const HIGH_SHELF_HZ: f64 = 16_000.0;
const DRIVE_TRIM_SLOPE_DB: f64 = -2.2;

/// VCA harmonic drive waveshaper with exact `1.000000` small-signal origin slope (`DSP_MATH.md` §3.5).
#[inline]
#[must_use]
pub(crate) fn vca_drive_shaper(u: f64, g_vca: f64) -> f64 {
    if g_vca.abs() < 1e-12 {
        u
    } else {
        (g_vca * u).asinh() / g_vca
    }
}

#[inline]
fn compute_tolerance_gain(track_index: usize, channel_in_track: usize) -> f32 {
    let delta_g = TOLERANCE_DB_MAX
        * (TRACK_PHASE_STEP * track_index as f64 + CHANNEL_PHASE_STEP * channel_in_track as f64)
            .cos();
    db_to_lin(delta_g) as f32
}

#[derive(Debug, Clone, Copy, Default)]
struct ToleranceSlot {
    valid: bool,
    track_index: usize,
    channel_in_track: usize,
    gain: f32,
}

impl ToleranceSlot {
    #[inline]
    fn clear(&mut self) {
        self.valid = false;
    }
}

/// Modern analog VCA bus mastering flavor (`vca-bus`).
#[derive(Debug, Clone)]
pub struct VcaBusFlavor {
    fs: f64,
    initialized: bool,
    drive_smoother: OnePoleSmoother,
    glue_smoother: OnePoleSmoother,
    tolerance_slots: Vec<ToleranceSlot>,

    // Stage 2: Feedforward Quad-VCA compressor state & cached `GLUE`-dependent parameters.
    last_glue_coeff: f64,
    threshold_db: f64,
    ratio: f64,
    knee_entry_lin: f64,
    alpha_att: f64,
    alpha_r1: f64,
    alpha_c2: f64,
    alpha_r2: f64,
    makeup_lin: f64,
    mix: f64,
    det_env: SwitchingEnvelope,
    v1: f64,
    v2: f64,
    last_gr_db: f64,
    last_mix: f64,

    // Stage 3: 2x oversampled `asinh` shaper + `50 Hz` / `16 kHz` shelving EQ.
    os: [Oversampler2x; 2],
    low_shelf: [CytomicSvf64; 2],
    high_shelf: [CytomicSvf64; 2],
    last_drive_shelf: f64,
    drive_trim_lin: f64,
}

impl VcaBusFlavor {
    /// Creates a `VcaBusFlavor` pre-initialized at `48_000 Hz` for safe immediate processing.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(DEFAULT_SAMPLE_RATE, 0)
    }

    fn with_config(sample_rate: u32, num_channel_slots: usize) -> Self {
        let sr = sample_rate.max(1);
        let fs = f64::from(sr);
        let default_drive = 0.5;
        let default_glue = 0.5;
        let default_shelf_db = 0.5 + 2.0 * default_drive;
        let default_threshold_db = VCA_BASE_THRESHOLD_DB + glue_threshold_shift_db(default_glue);
        let default_ratio = 2.0 + 2.0 * (2.0 * default_glue - 1.0).max(0.0);
        let default_tau_att_ms = 25.0 - 10.0 * default_glue;

        Self {
            fs,
            initialized: false,
            drive_smoother: OnePoleSmoother::new(PARAM_SMOOTH_SEC, sr, default_drive),
            glue_smoother: OnePoleSmoother::new(PARAM_SMOOTH_SEC, sr, default_glue),
            tolerance_slots: vec![ToleranceSlot::default(); num_channel_slots],

            last_glue_coeff: default_glue,
            threshold_db: default_threshold_db,
            ratio: default_ratio,
            knee_entry_lin: db_to_lin(default_threshold_db - VCA_HALF_KNEE_DB),
            alpha_att: one_pole_coeff(default_tau_att_ms * 1e-3, fs),
            alpha_r1: one_pole_coeff(VCA_REL_FAST_MS * 1e-3, fs),
            alpha_c2: one_pole_coeff(VCA_CHARGE_SLOW_MS * 1e-3, fs),
            alpha_r2: one_pole_coeff(VCA_REL_SLOW_MS * 1e-3, fs),
            makeup_lin: db_to_lin(glue_makeup_gain_db(default_glue)),
            mix: glue_wet_mix(default_glue),
            det_env: SwitchingEnvelope::new(0.1, 12.0, sr),
            v1: 0.0,
            v2: 0.0,
            last_gr_db: 0.0,
            last_mix: 0.0,

            os: [
                Oversampler2x::new(OversampleProfile::Master13th, sr),
                Oversampler2x::new(OversampleProfile::Master13th, sr),
            ],
            low_shelf: [
                CytomicSvf64::new(
                    SvfMode::LowShelf,
                    sr,
                    LOW_SHELF_HZ,
                    LOW_SHELF_Q,
                    default_shelf_db,
                ),
                CytomicSvf64::new(
                    SvfMode::LowShelf,
                    sr,
                    LOW_SHELF_HZ,
                    LOW_SHELF_Q,
                    default_shelf_db,
                ),
            ],
            high_shelf: [
                CytomicSvf64::new(
                    SvfMode::HighShelf,
                    sr,
                    HIGH_SHELF_HZ,
                    FRAC_1_SQRT_2,
                    default_shelf_db,
                ),
                CytomicSvf64::new(
                    SvfMode::HighShelf,
                    sr,
                    HIGH_SHELF_HZ,
                    FRAC_1_SQRT_2,
                    default_shelf_db,
                ),
            ],
            last_drive_shelf: default_drive,
            drive_trim_lin: db_to_lin(DRIVE_TRIM_SLOPE_DB * (default_drive - 0.5)),
        }
    }

    #[inline]
    fn update_glue_params(&mut self, g: f64) {
        let g_clamped = g.clamp(0.0, 1.0);
        let threshold_db = VCA_BASE_THRESHOLD_DB + glue_threshold_shift_db(g_clamped);
        let ratio = 2.0 + 2.0 * (2.0 * g_clamped - 1.0).max(0.0);
        let tau_att_ms = 25.0 - 10.0 * g_clamped;
        self.threshold_db = threshold_db;
        self.ratio = ratio;
        self.knee_entry_lin = db_to_lin(threshold_db - VCA_HALF_KNEE_DB);
        self.alpha_att = one_pole_coeff(tau_att_ms * 1e-3, self.fs);
        self.makeup_lin = db_to_lin(glue_makeup_gain_db(g_clamped));
        self.mix = glue_wet_mix(g_clamped);
        self.last_glue_coeff = g_clamped;
    }

    #[inline]
    fn update_drive_shelves(&mut self, d: f64) {
        let d_clamped = d.clamp(0.0, 1.0);
        let shelf_db = 0.5 + 2.0 * d_clamped;
        self.low_shelf[0].set_params(LOW_SHELF_HZ, LOW_SHELF_Q, shelf_db);
        self.low_shelf[1].set_params(LOW_SHELF_HZ, LOW_SHELF_Q, shelf_db);
        self.high_shelf[0].set_params(HIGH_SHELF_HZ, FRAC_1_SQRT_2, shelf_db);
        self.high_shelf[1].set_params(HIGH_SHELF_HZ, FRAC_1_SQRT_2, shelf_db);
        self.drive_trim_lin = db_to_lin(DRIVE_TRIM_SLOPE_DB * (d_clamped - 0.5));
        self.last_drive_shelf = d_clamped;
    }
}

impl Default for VcaBusFlavor {
    fn default() -> Self {
        Self::new()
    }
}

impl MasteringFlavor for VcaBusFlavor {
    fn id(&self) -> &'static str {
        FlavorEngine::VcaBus.id()
    }

    fn display_name(&self) -> &'static str {
        FlavorEngine::VcaBus.display_name()
    }

    fn calibration_ref_lufs(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::VcaBus).0
    }

    fn calibration_crest_slope(&self) -> f32 {
        flavor_calibration_constants(FlavorEngine::VcaBus).1
    }

    fn has_per_channel_stage(&self) -> bool {
        true
    }

    fn prepare(&mut self, sample_rate: u32, num_channel_slots: usize) {
        *self = Self::with_config(sample_rate, num_channel_slots);
    }

    fn reset(&mut self) {
        for slot in &mut self.tolerance_slots {
            slot.clear();
        }
        self.drive_smoother.reset(0.5);
        self.glue_smoother.reset(0.5);
        self.det_env.reset();
        self.v1 = 0.0;
        self.v2 = 0.0;
        self.last_gr_db = 0.0;
        self.last_mix = 0.0;
        self.os[0].reset();
        self.os[1].reset();
        self.low_shelf[0].reset();
        self.low_shelf[1].reset();
        self.high_shelf[0].reset();
        self.high_shelf[1].reset();
        self.initialized = false;
    }

    #[inline]
    fn process_channel_sample(
        &mut self,
        channel_slot: usize,
        track_index: usize,
        channel_in_track: usize,
        sample: f32,
        _params: FlavorParams,
    ) -> f32 {
        let clean_sample = if sample.is_finite() { sample } else { 0.0 };
        let gain = if let Some(slot) = self.tolerance_slots.get_mut(channel_slot) {
            if !slot.valid
                || slot.track_index != track_index
                || slot.channel_in_track != channel_in_track
            {
                slot.valid = true;
                slot.track_index = track_index;
                slot.channel_in_track = channel_in_track;
                slot.gain = compute_tolerance_gain(track_index, channel_in_track);
            }
            slot.gain
        } else {
            compute_tolerance_gain(track_index, channel_in_track)
        };
        clean_sample * gain
    }

    #[inline]
    fn process_bus_sample(&mut self, left: f32, right: f32, params: FlavorParams) -> (f32, f32) {
        let target_drive = if params.drive.is_finite() {
            f64::from(params.drive.clamp(0.0, 1.0))
        } else {
            0.5
        };
        let target_glue = if params.glue.is_finite() {
            f64::from(params.glue.clamp(0.0, 1.0))
        } else {
            0.5
        };

        let d = if !self.initialized {
            self.initialized = true;
            self.drive_smoother.reset(target_drive);
            self.glue_smoother.reset(target_glue);
            self.update_glue_params(target_glue);
            self.update_drive_shelves(target_drive);
            target_drive
        } else {
            self.drive_smoother.set_target(target_drive);
            self.glue_smoother.set_target(target_glue);
            let d = self.drive_smoother.step();
            let raw_g = self.glue_smoother.step();
            let g = if raw_g < PARAM_EPS && target_glue == 0.0 {
                0.0
            } else {
                raw_g
            };
            if (g - self.last_glue_coeff).abs() > PARAM_EPS
                || (g == 0.0 && self.last_glue_coeff != 0.0)
            {
                self.update_glue_params(g);
            }
            if (d - self.last_drive_shelf).abs() > PARAM_EPS {
                self.update_drive_shelves(d);
            }
            d
        };

        let xl = if left.is_finite() {
            f64::from(left)
        } else {
            0.0
        };
        let xr = if right.is_finite() {
            f64::from(right)
        } else {
            0.0
        };

        // Stage 2: Feedforward Quad-VCA Bus Compressor with Parallel RC Auto-Release.
        let raw_det = (0.5 * (xl * xl + xr * xr)).sqrt();
        let gr_db = if raw_det <= self.knee_entry_lin
            && self.det_env.state() == 0.0
            && self.v1 == 0.0
            && self.v2 == 0.0
        {
            0.0
        } else {
            let det = self.det_env.process(raw_det);
            let r_db = if det > self.knee_entry_lin {
                let det_db = lin_to_db(det);
                (-soft_knee_gain_reduction_db(det_db, self.threshold_db, self.ratio, VCA_KNEE_DB))
                    .max(0.0)
            } else {
                0.0
            };

            let a1 = if r_db > self.v1 {
                self.alpha_att
            } else {
                self.alpha_r1
            };
            self.v1 = flush_subnormal(self.v1 + a1 * (r_db - self.v1)).max(0.0);

            let a2 = if r_db > self.v2 {
                self.alpha_c2
            } else {
                self.alpha_r2
            };
            self.v2 = flush_subnormal(self.v2 + a2 * (r_db - self.v2)).max(0.0);

            self.v1.max(self.v2).clamp(0.0, VCA_MAX_GR_DB)
        };

        self.last_gr_db = gr_db;
        self.last_mix = self.mix;

        let gr_lin = if gr_db == 0.0 {
            1.0
        } else {
            db_to_lin(-gr_db)
        };
        let total_comp_gain = (1.0 - self.mix) + self.mix * self.makeup_lin * gr_lin;
        let comp_l = xl * total_comp_gain;
        let comp_r = xr * total_comp_gain;

        // Stage 3: 2x-Oversampled VCA Harmonic Drive & Musical Shelving EQ (`50 Hz` / `16 kHz`).
        let g_vca = 0.40 + 1.40 * d;
        let drv_l = self.os[0].process(comp_l, |u| vca_drive_shaper(u, g_vca));
        let drv_r = self.os[1].process(comp_r, |u| vca_drive_shaper(u, g_vca));

        let eq_l = self.high_shelf[0].process(self.low_shelf[0].process(drv_l)) * self.drive_trim_lin;
        let eq_r = self.high_shelf[1].process(self.low_shelf[1].process(drv_r)) * self.drive_trim_lin;

        (eq_l as f32, eq_r as f32)
    }

    #[inline]
    fn gain_reduction_db(&self) -> f32 {
        (self.last_mix * self.last_gr_db).max(0.0) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::test_utils::{rms_dbfs, sine_wave};
    use std::f64::consts::{PI, SQRT_2};

    #[test]
    fn metadata_and_pre_prepare_safety() {
        let mut flavor = VcaBusFlavor::default();
        assert_eq!(flavor.id(), "vca-bus");
        assert_eq!(flavor.display_name(), "VCA BUS");
        assert!((flavor.calibration_ref_lufs() - (-16.0)).abs() < 1e-6);
        assert!((flavor.calibration_crest_slope() - 0.30).abs() < 1e-6);
        assert!(flavor.has_per_channel_stage());
        assert_eq!(flavor.gain_reduction_db(), 0.0);

        let params = FlavorParams::default();
        let ch = flavor.process_channel_sample(0, 1, 0, 0.25, params);
        let (bl, br) = flavor.process_bus_sample(0.25, -0.25, params);
        assert!(ch.is_finite() && bl.is_finite() && br.is_finite());
    }

    #[test]
    fn vca_drive_shaper_origin_slope_and_symmetry() {
        let eps = 1e-6;
        for drive in [0.0_f64, 0.5, 1.0] {
            let g_vca = 0.40 + 1.40 * drive;
            let y0 = vca_drive_shaper(0.0, g_vca);
            assert!(
                y0.abs() < 1e-12,
                "drive={drive}: expected zero at origin, got {y0}"
            );

            let slope = (vca_drive_shaper(eps, g_vca) - vca_drive_shaper(-eps, g_vca)) / (2.0 * eps);
            assert!(
                (slope - 1.0).abs() < 1e-5,
                "drive={drive}: expected exact 1.000000 origin slope, got {slope}"
            );

            let u = 0.75;
            let pos = vca_drive_shaper(u, g_vca);
            let neg = vca_drive_shaper(-u, g_vca);
            assert!(
                (pos + neg).abs() < 1e-12,
                "drive={drive}: expected odd symmetry, got pos={pos}, neg={neg}"
            );
            assert!(pos > 0.0 && pos < u);
        }
    }

    #[test]
    fn per_channel_tolerance_bounds_and_distinct_gains() {
        let sr = 48_000;
        let mut flavor = VcaBusFlavor::new();
        flavor.prepare(sr, 6);
        let params = FlavorParams::default();

        let slots = [(0, 1, 0), (1, 1, 1), (2, 2, 0), (3, 2, 1), (4, 3, 0), (5, 3, 1)];
        let mut gains = Vec::with_capacity(slots.len());

        for &(slot, track, ch) in &slots {
            let g1 = flavor.process_channel_sample(slot, track, ch, 1.0, params);
            let g2 = flavor.process_channel_sample(slot, track, ch, 0.5, params);
            assert!(
                (g2 - 0.5 * g1).abs() < 1e-6,
                "slot {slot}: expected linear distortion-free gain"
            );
            let db = 20.0 * f64::from(g1).log10();
            assert!(
                db.abs() <= TOLERANCE_DB_MAX + 1e-4,
                "slot {slot}: tolerance {db} dB exceeded +/-0.035 dB"
            );
            gains.push(g1);
        }

        for i in 0..gains.len() {
            for j in (i + 1)..gains.len() {
                assert!(
                    (gains[i] - gains[j]).abs() > 1e-6,
                    "expected distinct tolerance gains for slots {i} and {j}: {} vs {}",
                    gains[i],
                    gains[j]
                );
            }
        }

        // Out-of-bounds slot falls back cleanly without allocation or panic.
        let oob = flavor.process_channel_sample(99, 4, 0, 1.0, params);
        let oob_db = 20.0 * f64::from(oob).log10();
        assert!(oob.is_finite() && oob_db.abs() <= TOLERANCE_DB_MAX + 1e-4);
    }

    #[test]
    fn dual_rc_auto_release_fast_transient_vs_sustained() {
        let sr = 48_000;
        let params = FlavorParams {
            drive: 0.5,
            glue: 0.5,
        };

        // Case A: Short 15 ms burst releases quickly via C1 (75 ms).
        let burst_len = (sr as usize * 15) / 1000;
        let release_probe_len = (sr as usize * 200) / 1000;
        let burst = sine_wave(1000.0, 0.9, sr, burst_len);

        let mut short_flavor = VcaBusFlavor::new();
        short_flavor.prepare(sr, 2);
        for &s in &burst {
            let _ = short_flavor.process_bus_sample(s, s, params);
        }
        let peak_short = short_flavor.gain_reduction_db();
        for _ in 0..release_probe_len {
            let _ = short_flavor.process_bus_sample(0.0, 0.0, params);
        }
        let tail_short = short_flavor.gain_reduction_db();

        // Case B: Sustained 1.0 s tone charges slow C2 (180 ms charge, 800 ms release).
        let sustained = sine_wave(1000.0, 0.9, sr, sr as usize);
        let mut long_flavor = VcaBusFlavor::new();
        long_flavor.prepare(sr, 2);
        for &s in &sustained {
            let _ = long_flavor.process_bus_sample(s, s, params);
        }
        let peak_long = long_flavor.gain_reduction_db();
        for _ in 0..release_probe_len {
            let _ = long_flavor.process_bus_sample(0.0, 0.0, params);
        }
        let tail_long = long_flavor.gain_reduction_db();

        assert!(peak_short > 1.0, "expected GR on short burst, got {peak_short}");
        assert!(peak_long > peak_short, "expected deeper GR when sustained");

        let short_frac = tail_short / peak_short;
        let long_frac = tail_long / peak_long;
        assert!(
            short_frac < 0.25,
            "expected fast 75 ms recovery after short transient, got remaining frac={short_frac}"
        );
        assert!(
            long_frac > 0.65,
            "expected slow 800 ms tail after sustained signal, got remaining frac={long_frac}"
        );
        assert!(
            long_frac > short_frac + 0.40,
            "expected clear dual-RC release separation: short={short_frac}, long={long_frac}"
        );
    }

    #[test]
    fn glue_ratio_scaling_and_zero_bypass() {
        let sr = 48_000;
        let frames = sr as usize;

        // Verify GLUE = 0.0 yields 0.0 dB GR even on hot signal.
        let mut flavor = VcaBusFlavor::new();
        flavor.prepare(sr, 2);
        let hot = sine_wave(1000.0, 0.8, sr, 4096);
        for &s in &hot {
            let _ = flavor.process_bus_sample(
                s,
                s,
                FlavorParams {
                    drive: 0.5,
                    glue: 0.0,
                },
            );
        }
        assert_eq!(flavor.gain_reduction_db(), 0.0);

        // Quadrature 1 kHz stereo signal maintains constant RMS detector level:
        // stepping detector level by +4.0 dB above knee tests exact 2:1 vs 4:1 slopes.
        let measure_steady_gr = |det_dbfs: f64, glue: f32| -> f32 {
            let mut f = VcaBusFlavor::new();
            f.prepare(sr, 2);
            let amp = (db_to_lin(det_dbfs) * SQRT_2) as f32;
            let params = FlavorParams { drive: 0.5, glue };
            for i in 0..frames {
                let phase = 2.0 * PI * 1000.0 * i as f64 / f64::from(sr);
                let l = amp * phase.cos() as f32;
                let r = amp * phase.sin() as f32;
                let _ = f.process_bus_sample(l, r, params);
            }
            f.gain_reduction_db()
        };

        let gr_half_low = measure_steady_gr(-12.0, 0.5);
        let gr_half_high = measure_steady_gr(-8.0, 0.5);
        let gr_full_low = measure_steady_gr(-12.0, 1.0);
        let gr_full_high = measure_steady_gr(-8.0, 1.0);

        assert!(
            gr_full_low > gr_half_low + 3.0,
            "GLUE=1.0 should compress harder than GLUE=0.5: {gr_full_low} vs {gr_half_low}"
        );
        assert!(
            gr_full_high > gr_half_high + 4.0,
            "GLUE=1.0 should compress harder than GLUE=0.5: {gr_full_high} vs {gr_half_high}"
        );

        let delta_half = gr_half_high - gr_half_low;
        let delta_full = gr_full_high - gr_full_low;
        assert!(
            (delta_half - 2.0).abs() < 0.08,
            "expected 2:1 slope (+2.0 dB GR for +4.0 dB step at GLUE=0.5), got {delta_half}"
        );
        assert!(
            (delta_full - 3.0).abs() < 0.08,
            "expected 4:1 slope (+3.0 dB GR for +4.0 dB step at GLUE=1.0), got {delta_full}"
        );
    }

    #[test]
    fn shelving_eq_response_and_stereo_preservation() {
        let sr = 48_000;
        let frames = sr as usize;
        let settle = frames / 2;
        let amp = 0.02_f32;

        let sig_50 = sine_wave(50.0, amp, sr, frames);
        let sig_1k = sine_wave(1000.0, amp, sr, frames);
        let sig_16k = sine_wave(16_000.0, amp, sr, frames);

        let mut boost_50_by_drive = Vec::new();
        let mut boost_16k_by_drive = Vec::new();

        for drive in [0.0_f32, 0.5, 1.0] {
            let params = FlavorParams { drive, glue: 0.0 };
            let measure_mid = |sig: &[f32]| -> f64 {
                let mut f = VcaBusFlavor::new();
                f.prepare(sr, 2);
                let out: Vec<f32> = sig
                    .iter()
                    .map(|&s| f.process_bus_sample(s, s, params).0)
                    .collect();
                rms_dbfs(&out[settle..])
            };

            let r_50 = measure_mid(&sig_50);
            let r_1k = measure_mid(&sig_1k);
            let r_16k = measure_mid(&sig_16k);
            let b_50 = r_50 - r_1k;
            let b_16k = r_16k - r_1k;

            assert!(
                b_50 > 0.1,
                "drive={drive}: expected 50 Hz shelf boost relative to 1 kHz, got {b_50} dB"
            );
            assert!(
                b_16k > 0.1,
                "drive={drive}: expected 16 kHz shelf boost relative to 1 kHz, got {b_16k} dB"
            );
            boost_50_by_drive.push(b_50);
            boost_16k_by_drive.push(b_16k);
        }

        assert!(
            boost_50_by_drive[1] > boost_50_by_drive[0] + 0.3
                && boost_50_by_drive[2] > boost_50_by_drive[1] + 0.3,
            "expected 50 Hz boost to rise with DRIVE: {boost_50_by_drive:?}"
        );
        assert!(
            boost_16k_by_drive[1] > boost_16k_by_drive[0] + 0.3
                && boost_16k_by_drive[2] > boost_16k_by_drive[1] + 0.3,
            "expected 16 kHz boost to rise with DRIVE: {boost_16k_by_drive:?}"
        );

        // Verify VcaBusFlavor in isolation preserves 60 Hz & 1 kHz Side (pipeline WidthBassMono owns 130 Hz LR4).
        let sig_60 = sine_wave(60.0, 0.05, sr, frames);
        let params = FlavorParams {
            drive: 0.5,
            glue: 0.0,
        };
        let measure_side_atten = |sig: &[f32]| -> f64 {
            let mut f = VcaBusFlavor::new();
            f.prepare(sr, 2);
            let side_out: Vec<f32> = sig
                .iter()
                .map(|&s| {
                    let (ol, or) = f.process_bus_sample(s, -s, params);
                    0.5 * (ol - or)
                })
                .collect();
            rms_dbfs(&side_out[settle..]) - rms_dbfs(&sig[settle..])
        };

        let side_60_atten = measure_side_atten(&sig_60);
        let side_1k_atten = measure_side_atten(&sig_1k);
        assert!(
            side_60_atten > 0.1 && side_60_atten < 1.5,
            "expected VcaBusFlavor 60 Hz Side preserved with 50 Hz shelf boost (+0.1..+1.5 dB), got {side_60_atten} dB"
        );
        assert!(
            side_1k_atten.abs() < 0.5,
            "expected preserved 1 kHz Side, got {side_1k_atten} dB"
        );
    }

    #[test]
    fn stability_across_sample_rates_and_extremes() {
        for sr in [44_100_u32, 48_000, 96_000] {
            for (drive, glue) in [(0.0_f32, 0.0_f32), (0.5, 0.5), (1.0, 1.0)] {
                let mut flavor = VcaBusFlavor::new();
                flavor.prepare(sr, 4);
                let params = FlavorParams { drive, glue };

                // Channel tolerance pass.
                let ch = flavor.process_channel_sample(0, 1, 0, 1.5, params);
                assert!(ch.is_finite());

                // Impulse + zero tail.
                let (imp_l, imp_r) = flavor.process_bus_sample(4.0, -4.0, params);
                assert!(imp_l.is_finite() && imp_r.is_finite());
                for _ in 0..1024 {
                    let (zl, zr) = flavor.process_bus_sample(0.0, 0.0, params);
                    assert!(zl.is_finite() && zr.is_finite());
                }

                // Hot +12 dBFS asymmetric burst.
                for i in 0..2048 {
                    let p = 2.0 * PI * 440.0 * i as f64 / f64::from(sr);
                    let l = (4.0 * p.sin()) as f32;
                    let r = (-3.5 * (2.3 * p).cos()) as f32;
                    let (ol, or) = flavor.process_bus_sample(l, r, params);
                    assert!(ol.is_finite() && or.is_finite());
                    let gr = flavor.gain_reduction_db();
                    assert!(gr.is_finite() && (0.0..=24.0).contains(&gr));
                }

                // Subnormal tail.
                for _ in 0..512 {
                    let (sl, sr_out) = flavor.process_bus_sample(1e-40_f32, -1e-40_f32, params);
                    assert!(sl.is_finite() && sr_out.is_finite());
                }

                // Non-finite inputs are guarded without poisoning subsequent finite audio.
                let (nl, nr) = flavor.process_bus_sample(f32::NAN, f32::INFINITY, params);
                assert!(nl.is_finite() && nr.is_finite());
                let (fl, fr) = flavor.process_bus_sample(0.1, -0.1, params);
                assert!(fl.is_finite() && fr.is_finite());
            }

            // Reset determinism check.
            let mut det_flavor = VcaBusFlavor::new();
            det_flavor.prepare(sr, 2);
            let input = sine_wave(330.0, 0.6, sr, 1024);
            let params = FlavorParams {
                drive: 0.75,
                glue: 0.65,
            };
            let run1: Vec<(f32, f32)> = input
                .iter()
                .map(|&s| det_flavor.process_bus_sample(s, -0.5 * s, params))
                .collect();
            det_flavor.reset();
            let run2: Vec<(f32, f32)> = input
                .iter()
                .map(|&s| det_flavor.process_bus_sample(s, -0.5 * s, params))
                .collect();
            assert_eq!(run1, run2);
        }
    }
}
