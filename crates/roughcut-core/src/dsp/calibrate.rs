//! Pass 2 crest-aware Auto-Calibrate (`calc_auto_calibrate_gain`) (`docs/DSP_MATH.md` §2).

use crate::config::FlavorEngine;
use crate::dsp::analysis::SILENCE_THRESHOLD_DBFS;
use crate::dsp::primitives::{db_to_lin_f32, EPS_FLOOR};
use ebur128::{EbuR128, Mode};

/// Post-summing stereo bus loudness & crest metrics fed into Auto-Calibrate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StereoSumMetrics {
    pub integrated_lufs: f32,
    pub gated_rms_dbfs: f32,
    pub peak_dbfs: f32,
    pub crest_factor_db: f32,
}

/// Returns `(L_ref_lufs, k_cf)` for each of the 5 built-in archetypes (`docs/DSP_MATH.md` §2).
#[must_use]
pub const fn flavor_calibration_constants(flavor: FlavorEngine) -> (f32, f32) {
    match flavor {
        FlavorEngine::Swiss71 => (-16.5, 0.25),
        FlavorEngine::Tube60 => (-17.0, 0.20),
        FlavorEngine::Brit70 => (-16.0, 0.30),
        FlavorEngine::Us2520 => (-16.5, 0.35),
        FlavorEngine::VcaBus => (-16.0, 0.30),
    }
}

/// Closed-form Auto-Calibrate gain in dB using explicit `(L_ref, k_cf)` flavor constants (`DSP_MATH.md` §2).
#[must_use]
pub fn calc_auto_calibrate_gain_db_with_params(
    integrated_lufs: f32,
    crest_factor_db: f32,
    l_ref: f32,
    k_cf: f32,
) -> f32 {
    if !integrated_lufs.is_finite() {
        return 0.0;
    }
    let cf = if crest_factor_db.is_finite() {
        crest_factor_db
    } else {
        12.0
    };
    let cf_offset = (cf - 12.0).clamp(-4.0, 8.0);
    (l_ref - integrated_lufs - k_cf * cf_offset).clamp(-15.0, 15.0)
}

/// Closed-form Auto-Calibrate gain in dB for a built-in [`FlavorEngine`] (`DSP_MATH.md` §2).
#[must_use]
pub fn calc_auto_calibrate_gain_db(
    integrated_lufs: f32,
    crest_factor_db: f32,
    flavor: FlavorEngine,
) -> f32 {
    let (l_ref, k_cf) = flavor_calibration_constants(flavor);
    calc_auto_calibrate_gain_db_with_params(integrated_lufs, crest_factor_db, l_ref, k_cf)
}

/// Closed-form linear Auto-Calibrate multiplier (`G_cal`) (`docs/DSP_MATH.md` §2).
#[must_use]
pub fn calc_auto_calibrate_gain(
    integrated_lufs: f32,
    crest_factor_db: f32,
    flavor: FlavorEngine,
) -> f32 {
    db_to_lin_f32(calc_auto_calibrate_gain_db(
        integrated_lufs,
        crest_factor_db,
        flavor,
    ))
}

/// Streaming accumulator for post-summing stereo bus loudness, gated RMS, sample peak, and crest factor.
pub(crate) struct StereoSumAccumulator {
    meter: Option<EbuR128>,
    block_frames: usize,
    silence_thresh_db: f64,
    peak_lin: f32,
    rms_block_sq: f64,
    rms_block_count: usize,
    rms_active_sum: f64,
    rms_active_count: usize,
}

impl StereoSumAccumulator {
    #[must_use]
    pub(crate) fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        Self {
            meter: if sample_rate > 0 {
                EbuR128::new(2, sample_rate, Mode::I).ok()
            } else {
                None
            },
            block_frames: ((0.050 * f64::from(sr)).floor() as usize).max(1),
            silence_thresh_db: f64::from(SILENCE_THRESHOLD_DBFS),
            peak_lin: 0.0_f32,
            rms_block_sq: 0.0_f64,
            rms_block_count: 0,
            rms_active_sum: 0.0_f64,
            rms_active_count: 0,
        }
    }

    pub(crate) fn push_chunk(&mut self, left: &[f32], right: &[f32]) {
        let len = left.len().min(right.len());
        if len == 0 {
            return;
        }

        for (&sl, &sr_s) in left[..len].iter().zip(&right[..len]) {
            self.peak_lin = self.peak_lin.max(sl.abs()).max(sr_s.abs());

            let vl = f64::from(sl);
            let vr = f64::from(sr_s);
            self.rms_block_sq += 0.5 * (vl * vl + vr * vr);
            self.rms_block_count += 1;
            if self.rms_block_count == self.block_frames {
                let mean_sq = self.rms_block_sq / self.block_frames as f64;
                if mean_sq > 0.0 && 10.0 * mean_sq.log10() > self.silence_thresh_db {
                    self.rms_active_sum += mean_sq;
                    self.rms_active_count += 1;
                }
                self.rms_block_sq = 0.0;
                self.rms_block_count = 0;
            }
        }

        if let Some(m) = self.meter.as_mut() {
            let planes: [&[f32]; 2] = [&left[..len], &right[..len]];
            if m.add_frames_planar_f32(&planes).is_err() {
                self.meter = None;
            }
        }
    }

    #[must_use]
    pub(crate) fn finish(mut self, total_frames: usize) -> StereoSumMetrics {
        if total_frames == 0 {
            return StereoSumMetrics {
                integrated_lufs: f32::NEG_INFINITY,
                gated_rms_dbfs: f32::NEG_INFINITY,
                peak_dbfs: f32::NEG_INFINITY,
                crest_factor_db: 0.0,
            };
        }

        if total_frames < self.block_frames && self.rms_block_count > 0 {
            let mean_sq = self.rms_block_sq / self.rms_block_count as f64;
            if mean_sq > 0.0 && 10.0 * mean_sq.log10() > self.silence_thresh_db {
                self.rms_active_sum += mean_sq;
                self.rms_active_count += 1;
            }
        }

        let peak_dbfs = if self.peak_lin <= 0.0 {
            f32::NEG_INFINITY
        } else {
            20.0 * (f64::from(self.peak_lin).max(EPS_FLOOR)).log10() as f32
        };
        let gated_rms_dbfs = if self.rms_active_count == 0 {
            f32::NEG_INFINITY
        } else {
            (10.0 * (self.rms_active_sum / self.rms_active_count as f64).log10()) as f32
        };
        let integrated_lufs = self
            .meter
            .as_ref()
            .and_then(|m| m.loudness_global().ok())
            .map_or(f32::NEG_INFINITY, |v| v as f32);
        let crest_factor_db = if peak_dbfs.is_finite() && gated_rms_dbfs.is_finite() {
            (peak_dbfs - gated_rms_dbfs).max(0.0)
        } else {
            0.0
        };

        StereoSumMetrics {
            integrated_lufs,
            gated_rms_dbfs,
            peak_dbfs,
            crest_factor_db,
        }
    }
}

/// Measures integrated LUFS, gated RMS, sample peak, and crest factor on a summed stereo bus.
#[must_use]
pub fn measure_stereo_sum_metrics(
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
) -> StereoSumMetrics {
    let n = left.len().min(right.len());
    let mut acc = StereoSumAccumulator::new(sample_rate);
    acc.push_chunk(&left[..n], &right[..n]);
    acc.finish(n)
}
