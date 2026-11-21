//! Pass 2 crest-aware Auto-Calibrate (`calc_auto_calibrate_gain`) (`docs/DSP_MATH.md` §2).

use crate::config::FlavorEngine;
use crate::dsp::analysis::{compute_stereo_gated_rms_dbfs, measure_stereo_lufs};
use crate::dsp::primitives::{db_to_lin_f32, EPS_FLOOR};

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

/// Measures integrated LUFS, gated RMS, sample peak, and crest factor on a summed stereo bus.
#[must_use]
pub fn measure_stereo_sum_metrics(
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
) -> StereoSumMetrics {
    let n = left.len().min(right.len());
    if n == 0 {
        return StereoSumMetrics {
            integrated_lufs: f32::NEG_INFINITY,
            gated_rms_dbfs: f32::NEG_INFINITY,
            peak_dbfs: f32::NEG_INFINITY,
            crest_factor_db: 0.0,
        };
    }

    let mut peak = 0.0_f32;
    for (&l, &r) in left[..n].iter().zip(right[..n].iter()) {
        peak = peak.max(l.abs()).max(r.abs());
    }
    let peak_dbfs = if peak <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * (f64::from(peak).max(EPS_FLOOR)).log10() as f32
    };

    let gated_rms_dbfs = compute_stereo_gated_rms_dbfs(&left[..n], &right[..n], sample_rate);
    let integrated_lufs = measure_stereo_lufs(&left[..n], &right[..n], sample_rate)
        .unwrap_or(f32::NEG_INFINITY);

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
