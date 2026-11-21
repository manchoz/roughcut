//! Zero-dependency `MasteringFlavor` extension trait & transparent passthrough (`M2` / `M3` boundary).
//!
//! All 5 built-in historical archetypes in Milestone 3 (`swiss-71`, `tube-60`, `brit-70`,
//! `us-2520`, `vca-bus`) implement this trait in isolated modules without touching core pipeline code.

use crate::config::FlavorEngine;
use crate::dsp::calibrate::flavor_calibration_constants;

/// Normalized macro parameters consumed directly by mastering flavor engines (`DSP_MATH.md` §3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlavorParams {
    /// Harmonic/tape/tube/transformer drive (`0.0..=1.0`, default `0.5`).
    pub drive: f32,
    /// Bus compressor threshold & parallel mix (`0.0..=1.0`, default `0.5`).
    pub glue: f32,
}

impl Default for FlavorParams {
    fn default() -> Self {
        Self {
            drive: 0.5,
            glue: 0.5,
        }
    }
}

/// Isolated, real-time-safe contract for mastering flavor processors (`docs/SPECS.md` §3).
///
/// Implementations MUST perform zero heap allocations, locks, or syscalls inside
/// [`MasteringFlavor::process_channel_sample`] and [`MasteringFlavor::process_bus_sample`].
pub trait MasteringFlavor: Send {
    /// Canonical kebab-case identifier (e.g., `"swiss-71"` or `"passthrough"`).
    fn id(&self) -> &'static str;

    /// Hardware faceplate label (e.g., `"SWISS 71"` or `"PASSTHROUGH"`).
    fn display_name(&self) -> &'static str;

    /// Reference target loudness `L_ref` (LUFS) for Pass 2 Auto-Calibrate (`DSP_MATH.md` §2).
    fn calibration_ref_lufs(&self) -> f32;

    /// Crest-factor compensation slope `k_cf` (dB/dB) for Pass 2 Auto-Calibrate (`DSP_MATH.md` §2).
    fn calibration_crest_slope(&self) -> f32;

    /// Returns `true` if this flavor applies per-channel harmonic/console processing before summing.
    fn has_per_channel_stage(&self) -> bool {
        false
    }

    /// Allocates and configures all internal state for `sample_rate` and `num_channel_slots` input channels.
    fn prepare(&mut self, sample_rate: u32, num_channel_slots: usize);

    /// Clears all internal filter, hysteresis, and detector state registers.
    fn reset(&mut self);

    /// Processes one pre-conditioned channel sample prior to stereo summing (only called when `has_per_channel_stage()` is `true`).
    fn process_channel_sample(
        &mut self,
        channel_slot: usize,
        track_index: usize,
        channel_in_track: usize,
        sample: f32,
        params: FlavorParams,
    ) -> f32 {
        let _ = (channel_slot, track_index, channel_in_track, params);
        sample
    }

    /// Processes one auto-calibrated stereo bus frame `(left, right)`.
    fn process_bus_sample(&mut self, left: f32, right: f32, params: FlavorParams) -> (f32, f32);

    /// Instantaneous bus gain reduction in dB (`>= 0.0`) for the 300 ms GR VU meter.
    fn gain_reduction_db(&self) -> f32 {
        0.0
    }
}

/// Transparent unity-gain [`MasteringFlavor`] used in Milestone 2 verification & bypass diagnostics.
#[derive(Debug, Clone)]
pub struct PassthroughFlavor {
    id: &'static str,
    display_name: &'static str,
    cal_ref_lufs: f32,
    cal_crest_slope: f32,
}

impl PassthroughFlavor {
    /// Generic transparent passthrough using nominal `-16.5 LUFS` / `0.25` calibration constants.
    #[must_use]
    pub const fn transparent() -> Self {
        Self {
            id: "passthrough",
            display_name: "PASSTHROUGH",
            cal_ref_lufs: -16.5,
            cal_crest_slope: 0.25,
        }
    }

    /// Transparent passthrough inheriting the closed-form calibration constants of a built-in [`FlavorEngine`].
    #[must_use]
    pub const fn for_engine(engine: FlavorEngine) -> Self {
        let (l_ref, k_cf) = flavor_calibration_constants(engine);
        Self {
            id: engine.id(),
            display_name: engine.display_name(),
            cal_ref_lufs: l_ref,
            cal_crest_slope: k_cf,
        }
    }
}

impl Default for PassthroughFlavor {
    fn default() -> Self {
        Self::transparent()
    }
}

impl MasteringFlavor for PassthroughFlavor {
    fn id(&self) -> &'static str {
        self.id
    }

    fn display_name(&self) -> &'static str {
        self.display_name
    }

    fn calibration_ref_lufs(&self) -> f32 {
        self.cal_ref_lufs
    }

    fn calibration_crest_slope(&self) -> f32 {
        self.cal_crest_slope
    }

    fn prepare(&mut self, _sample_rate: u32, _num_channel_slots: usize) {}

    fn reset(&mut self) {}

    #[inline]
    fn process_bus_sample(&mut self, left: f32, right: f32, _params: FlavorParams) -> (f32, f32) {
        (left, right)
    }
}
