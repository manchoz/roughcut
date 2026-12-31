//! Real-time zero-allocation preview DSP graph, solo-frozen calibration, cubic output resampler,
//! and dual-layer waveform overview builders (`docs/SPECS.md` §6, `docs/FEASIBILITY.md` §4 & §6).

use crate::config::{FlavorEngine, MacroSettings, ResolvedConfig, ResolvedTrackConfig, UiMode};
use crate::dsp::ab_bypass::{BypassMode, LoudnessMatchedBypass};
use crate::dsp::analysis::{SessionAnalysis, StemAnalysis};
use crate::dsp::calibrate::{
    calc_auto_calibrate_gain_db, StereoSumAccumulator, StereoSumMetrics,
};
use crate::dsp::flavor::{FlavorParams, MasteringFlavor};
use crate::dsp::limiter::{TruePeakLimiter, LOSSLESS_CEILING_DBTP, PREVIEW_LOOKAHEAD_MS};
use crate::dsp::master_macros::{ToneTiltEq, WidthBassMono};
use crate::dsp::pipeline::{build_active_reader_stems, mix_reader_chunk_into_stereo};
use crate::dsp::precondition::{
    balance_gains_stereo, effective_hpf_hz, pan_gains_mono, AutoPeakTamer, ChannelPreconditioner,
};
use crate::dsp::primitives::{
    db_to_lin, db_to_lin_f32, flush_subnormal, one_pole_coeff, CytomicSvf64, OnePoleSmoother,
    SvfMode, VuBallistics,
};
use crate::flavors::create_flavor;
use crate::ingest::{AudioChunk, MultitrackChunkReader, MultitrackSession, SessionProbe, StemChannels};
use std::collections::BTreeMap;
use std::f32::consts::FRAC_1_SQRT_2 as FRAC_1_SQRT_2_F32;
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const STRIP_SMOOTH_SEC: f64 = 0.010;
const CALIBRATION_SMOOTH_SEC: f64 = 0.050;
const MONITOR_SMOOTH_SEC: f64 = 0.015;
const FLAVOR_XFADE_SEC: f64 = 0.020;
const MODE_XFADE_SEC: f64 = 0.015;
const TRANSPORT_FADE_SEC: f64 = 0.008;
const METER_RELEASE_SEC: f64 = 0.150;
const CALIBRATION_CHUNK_FRAMES: usize = 16_384;
const WAVEFORM_CANCEL_STRIDE: usize = 4_096;

/// Maps a [`FlavorEngine`] to its `0..5` array index matching [`FlavorEngine::all`].
#[inline]
#[must_use]
pub const fn flavor_engine_index(engine: FlavorEngine) -> usize {
    match engine {
        FlavorEngine::Swiss71 => 0,
        FlavorEngine::Tube60 => 1,
        FlavorEngine::Brit70 => 2,
        FlavorEngine::Us2520 => 3,
        FlavorEngine::VcaBus => 4,
    }
}

/// Maps a `0..5` index back to its [`FlavorEngine`] (clamped to `Swiss71` if out of bounds).
#[inline]
#[must_use]
pub const fn flavor_engine_from_index(idx: usize) -> FlavorEngine {
    match idx {
        0 => FlavorEngine::Swiss71,
        1 => FlavorEngine::Tube60,
        2 => FlavorEngine::Brit70,
        3 => FlavorEngine::Us2520,
        4 => FlavorEngine::VcaBus,
        _ => FlavorEngine::Swiss71,
    }
}

/// Per-stem real-time control snapshot consumed by [`LiveChannelStrip`] and [`PreviewDspGraph`].
/// Authoritative Pass 1 auto-trim reconciliation state for one live channel strip.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AutoTrimState {
    pub auto_trim_db: f32,
    pub is_silent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveTrackParams {
    pub trim_db: f32,
    pub pan: f32,
    pub tame: bool,
    pub mute: bool,
    pub solo: bool,
    pub polarity_invert: bool,
    pub rumble_cut: bool,
}

impl Default for LiveTrackParams {
    fn default() -> Self {
        Self {
            trim_db: 0.0,
            pan: 0.0,
            tame: false,
            mute: false,
            solo: false,
            polarity_invert: false,
            rumble_cut: false,
        }
    }
}

/// Per-frame real-time master and stem parameters passed to [`PreviewDspGraph::process_session_frame`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LivePreviewFrameParams<'a> {
    pub mode: UiMode,
    pub flavor: FlavorEngine,
    pub macros: MacroSettings,
    pub bypass: BypassMode,
    pub ceiling_dbtp: f32,
    pub monitor_gain_db: f32,
    pub monitor_mono: bool,
    pub tracks: &'a [LiveTrackParams],
}

impl Default for LivePreviewFrameParams<'_> {
    fn default() -> Self {
        Self {
            mode: UiMode::Master,
            flavor: FlavorEngine::Swiss71,
            macros: MacroSettings::default(),
            bypass: BypassMode::Off,
            ceiling_dbtp: LOSSLESS_CEILING_DBTP,
            monitor_gain_db: 0.0,
            monitor_mono: false,
            tracks: &[],
        }
    }
}

/// Equal-power `15 ms` crossfader between `PLAYER` (dry Pass 1 sum, `mix = 0.0`) and
/// `MASTER` (full bus chain, `mix = 1.0`). Separate from [`LoudnessMatchedBypass`].
#[derive(Debug, Clone)]
pub struct ModeCrossfader {
    mix: f64,
    step: f64,
}

impl ModeCrossfader {
    #[must_use]
    pub fn new(sample_rate: u32, initial_mode: UiMode) -> Self {
        let sr = f64::from(sample_rate.max(1));
        Self {
            mix: match initial_mode {
                UiMode::Player => 0.0,
                UiMode::Master => 1.0,
            },
            step: 1.0 / (MODE_XFADE_SEC * sr).max(1.0),
        }
    }

    #[inline]
    #[must_use]
    pub const fn mix(&self) -> f64 {
        self.mix
    }

    #[inline]
    pub fn reset(&mut self, mode: UiMode) {
        self.mix = match mode {
            UiMode::Player => 0.0,
            UiMode::Master => 1.0,
        };
    }

    #[inline]
    pub fn step_toward(&mut self, target_mode: UiMode) -> f64 {
        match target_mode {
            UiMode::Player => self.mix = (self.mix - self.step).max(0.0),
            UiMode::Master => self.mix = (self.mix + self.step).min(1.0),
        }
        self.mix
    }

    #[inline]
    #[must_use]
    pub fn mix_stereo(&self, player_l: f32, player_r: f32, master_l: f32, master_r: f32) -> (f32, f32) {
        let theta = self.mix * FRAC_PI_2;
        let w_player = theta.cos();
        let w_master = theta.sin();
        (
            (w_player * f64::from(player_l) + w_master * f64::from(master_l)) as f32,
            (w_player * f64::from(player_r) + w_master * f64::from(master_r)) as f32,
        )
    }

    // PLAYER and settled RAW carry the very same dry samples. Blend out the
    // equal-power gain bump continuously if bypass changes during a mode fade.
    #[inline]
    fn mix_with_raw(&self, player: (f32, f32), master: (f32, f32), raw: f64) -> (f32, f32) {
        if raw >= 1.0 {
            return player;
        }
        let power = self.mix_stereo(player.0, player.1, master.0, master.1);
        if raw <= 0.0 {
            return power;
        }
        let blend = |p: f32, m: f32, equal_power: f32| {
            let linear = f64::from(p) * (1.0 - self.mix) + f64::from(m) * self.mix;
            (f64::from(equal_power) * (1.0 - raw) + linear * raw) as f32
        };
        (blend(player.0, master.0, power.0), blend(player.1, master.1, power.1))
    }
}

#[inline]
fn sanitize_finite(val: f32, fallback: f32) -> f32 {
    if val.is_finite() {
        val
    } else {
        fallback
    }
}

#[inline]
fn snap_zero_smoother(smoother: &mut OnePoleSmoother, target: f64) -> f64 {
    smoother.set_target(target);
    let raw = smoother.step();
    if target == 0.0 && raw.abs() < 1e-6 {
        smoother.reset(0.0);
        0.0
    } else {
        raw
    }
}

#[inline]
fn mix_stereo_to_mono(left: f32, right: f32, mono_mix: f32) -> (f32, f32) {
    let mono_sum = 0.5 * (left + right);
    (
        left + mono_mix * (mono_sum - left),
        right + mono_mix * (mono_sum - right),
    )
}

#[derive(Debug, Clone, Copy)]
struct StripTargets {
    trim_lin: f64,
    gl: f64,
    gr: f64,
    hpf_mix: f64,
    polarity: f64,
    tame_mix: f64,
}

#[derive(Debug, Clone, Copy)]
struct StripValues {
    trim: f64,
    gl: f32,
    gr: f32,
    hpf_mix: f64,
    polarity: f64,
    tame_mix: f64,
}

/// Zero-allocation per-stem live Pass 1 channel strip (`TRIM` -> HPF/Rumble Cut -> `Ø` -> `TAME` -> Pan/Balance + `M`/`S`).
///
/// The subsonic HPF, `100 Hz` Rumble Cut HPF, and [`AutoPeakTamer`] stay continuously active on
/// every sample so toggling `HPF`, `Ø`, or `TAME` never produces clicks or stale filter states.
#[derive(Debug, Clone)]
pub struct LiveChannelStrip {
    track_index: usize,
    is_stereo: bool,
    sample_rate: u32,
    auto_trim_db: f32,
    is_silent: bool,
    hpf: [CytomicSvf64; 2],
    rumble_hpf: [CytomicSvf64; 2],
    tamer: AutoPeakTamer,
    auto_trim_smoother: OnePoleSmoother,
    trim_smoother: OnePoleSmoother,
    gain_l_smoother: OnePoleSmoother,
    gain_r_smoother: OnePoleSmoother,
    hpf_mix_smoother: OnePoleSmoother,
    polarity_smoother: OnePoleSmoother,
    tame_mix_smoother: OnePoleSmoother,
    peak_release_alpha: f64,
    peak_env_l: f64,
    peak_env_r: f64,
}

impl LiveChannelStrip {
    /// Creates a pre-allocated live Pass 1 strip for one stem track.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        track_index: usize,
        is_stereo: bool,
        auto_trim_db: f32,
        is_silent: bool,
        sample_rate: u32,
        subsonic_hpf_hz: f32,
        initial: LiveTrackParams,
        any_solo: bool,
    ) -> Self {
        let sr = sample_rate.max(1);
        let fc = effective_hpf_hz(sanitize_finite(subsonic_hpf_hz, 35.0), false);
        let rumble_fc = effective_hpf_hz(sanitize_finite(subsonic_hpf_hz, 35.0), true);
        let clean_auto_trim = if is_silent {
            0.0
        } else {
            sanitize_finite(auto_trim_db, 0.0)
        };
        let init = Self::compute_targets(is_stereo, &initial, any_solo);
        let init_auto_trim = db_to_lin(f64::from(clean_auto_trim));

        Self {
            track_index,
            is_stereo,
            sample_rate: sr,
            auto_trim_db: clean_auto_trim,
            is_silent,
            hpf: [
                CytomicSvf64::new(SvfMode::HighPass, sr, fc, FRAC_1_SQRT_2, 0.0),
                CytomicSvf64::new(SvfMode::HighPass, sr, fc, FRAC_1_SQRT_2, 0.0),
            ],
            rumble_hpf: [
                CytomicSvf64::new(SvfMode::HighPass, sr, rumble_fc, FRAC_1_SQRT_2, 0.0),
                CytomicSvf64::new(SvfMode::HighPass, sr, rumble_fc, FRAC_1_SQRT_2, 0.0),
            ],
            tamer: AutoPeakTamer::new(sr),
            auto_trim_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init_auto_trim),
            trim_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init.trim_lin),
            gain_l_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init.gl),
            gain_r_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init.gr),
            hpf_mix_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init.hpf_mix),
            polarity_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init.polarity),
            tame_mix_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init.tame_mix),
            peak_release_alpha: one_pole_coeff(METER_RELEASE_SEC, f64::from(sr)),
            peak_env_l: 0.0,
            peak_env_r: 0.0,
        }
    }

    #[inline]
    fn compute_targets(
        is_stereo: bool,
        params: &LiveTrackParams,
        any_solo: bool,
    ) -> StripTargets {
        let user_trim = sanitize_finite(params.trim_db, 0.0).clamp(-24.0, 24.0);
        let trim_lin = db_to_lin(f64::from(user_trim));

        let active = !(params.mute || (any_solo && !params.solo));
        let (pan_l, pan_r) = if is_stereo {
            balance_gains_stereo(sanitize_finite(params.pan, 0.0))
        } else {
            pan_gains_mono(sanitize_finite(params.pan, 0.0))
        };
        let gate = if active { 1.0 } else { 0.0 };
        StripTargets {
            trim_lin,
            gl: f64::from(pan_l) * gate,
            gr: f64::from(pan_r) * gate,
            hpf_mix: if params.rumble_cut { 1.0 } else { 0.0 },
            polarity: if params.polarity_invert { -1.0 } else { 1.0 },
            tame_mix: if params.tame { 1.0 } else { 0.0 },
        }
    }

    #[inline]
    fn step_smoothers(
        &mut self,
        is_stereo: bool,
        params: &LiveTrackParams,
        any_solo: bool,
    ) -> StripValues {
        let t = Self::compute_targets(is_stereo, params, any_solo);
        self.trim_smoother.set_target(t.trim_lin);
        self.polarity_smoother.set_target(t.polarity);
        StripValues {
            trim: self.auto_trim_smoother.step() * self.trim_smoother.step(),
            gl: snap_zero_smoother(&mut self.gain_l_smoother, t.gl) as f32,
            gr: snap_zero_smoother(&mut self.gain_r_smoother, t.gr) as f32,
            hpf_mix: snap_zero_smoother(&mut self.hpf_mix_smoother, t.hpf_mix),
            polarity: self.polarity_smoother.step(),
            tame_mix: snap_zero_smoother(&mut self.tame_mix_smoother, t.tame_mix),
        }
    }

    /// Snaps conditional smoothers (`HPF` and `Ø`) immediately on silent restart.
    #[inline]
    pub(crate) fn snap_conditioners(&mut self, params: &LiveTrackParams) {
        self.hpf_mix_smoother
            .reset(if params.rumble_cut { 1.0 } else { 0.0 });
        self.polarity_smoother
            .reset(if params.polarity_invert { -1.0 } else { 1.0 });
    }

    /// Processes a mono sample, returning `(pre_pan_sample, gain_l, gain_r)` and updating the stem peak meter.
    #[inline]
    pub fn process_mono_pre_pan(
        &mut self,
        sample: f32,
        params: &LiveTrackParams,
        any_solo: bool,
    ) -> (f32, f32, f32) {
        let s = self.step_smoothers(false, params, any_solo);

        let trimmed = (f64::from(sample) * s.trim) as f32;
        let sub_hp = self.hpf[0].process(f64::from(trimmed));
        let rum_hp = self.rumble_hpf[0].process(f64::from(trimmed));
        let hp = (((1.0 - s.hpf_mix) * sub_hp + s.hpf_mix * rum_hp) * s.polarity) as f32;
        // Keep AutoPeakTamer running continuously so TAME toggles never click or leave stale state.
        let tamed = self.tamer.process_mono(hp);
        let pre_pan = ((1.0 - s.tame_mix) * f64::from(hp) + s.tame_mix * f64::from(tamed)) as f32;

        let post_l = f64::from((pre_pan * s.gl).abs());
        let post_r = f64::from((pre_pan * s.gr).abs());
        self.update_peaks(post_l, post_r);

        (pre_pan, s.gl, s.gr)
    }

    /// Processes a stereo frame, returning `(pre_pan_l, pre_pan_r, gain_l, gain_r)` and updating the stem peak meter.
    #[inline]
    pub fn process_stereo_pre_pan(
        &mut self,
        left: f32,
        right: f32,
        params: &LiveTrackParams,
        any_solo: bool,
    ) -> (f32, f32, f32, f32) {
        let s = self.step_smoothers(true, params, any_solo);

        let tl = (f64::from(left) * s.trim) as f32;
        let tr = (f64::from(right) * s.trim) as f32;
        let sub_l = self.hpf[0].process(f64::from(tl));
        let sub_r = self.hpf[1].process(f64::from(tr));
        let rum_l = self.rumble_hpf[0].process(f64::from(tl));
        let rum_r = self.rumble_hpf[1].process(f64::from(tr));
        let hl = (((1.0 - s.hpf_mix) * sub_l + s.hpf_mix * rum_l) * s.polarity) as f32;
        let hr = (((1.0 - s.hpf_mix) * sub_r + s.hpf_mix * rum_r) * s.polarity) as f32;
        // Keep AutoPeakTamer running continuously so TAME toggles never click or leave stale state.
        let (tamed_l, tamed_r) = self.tamer.process_stereo(hl, hr);
        let pre_l = ((1.0 - s.tame_mix) * f64::from(hl) + s.tame_mix * f64::from(tamed_l)) as f32;
        let pre_r = ((1.0 - s.tame_mix) * f64::from(hr) + s.tame_mix * f64::from(tamed_r)) as f32;

        let post_l = f64::from((pre_l * s.gl).abs());
        let post_r = f64::from((pre_r * s.gr).abs());
        self.update_peaks(post_l, post_r);

        (pre_l, pre_r, s.gl, s.gr)
    }

    /// Processes a mono sample and returns the stereo post-pan/post-mute output `(left, right)`.
    #[inline]
    pub fn process_mono(
        &mut self,
        sample: f32,
        params: &LiveTrackParams,
        any_solo: bool,
    ) -> (f32, f32) {
        let (pre_pan, gl, gr) = self.process_mono_pre_pan(sample, params, any_solo);
        (
            if gl == 0.0 { 0.0 } else { pre_pan * gl },
            if gr == 0.0 { 0.0 } else { pre_pan * gr },
        )
    }

    /// Processes a stereo frame and returns the post-balance/post-mute output `(left, right)`.
    #[inline]
    pub fn process_stereo(
        &mut self,
        left: f32,
        right: f32,
        params: &LiveTrackParams,
        any_solo: bool,
    ) -> (f32, f32) {
        let (pre_l, pre_r, gl, gr) = self.process_stereo_pre_pan(left, right, params, any_solo);
        (
            if gl == 0.0 { 0.0 } else { pre_l * gl },
            if gr == 0.0 { 0.0 } else { pre_r * gr },
        )
    }

    #[inline]
    fn update_peak_env(env: &mut f64, inst_peak: f64, alpha: f64) {
        if inst_peak >= *env {
            *env = flush_subnormal(inst_peak);
        } else {
            *env = flush_subnormal(*env + alpha * (inst_peak - *env));
        }
    }

    #[inline]
    fn update_peaks(&mut self, inst_l: f64, inst_r: f64) {
        Self::update_peak_env(&mut self.peak_env_l, inst_l, self.peak_release_alpha);
        Self::update_peak_env(&mut self.peak_env_r, inst_r, self.peak_release_alpha);
    }

    #[inline]
    fn decay_peak(&mut self) {
        self.peak_env_l =
            flush_subnormal(self.peak_env_l + self.peak_release_alpha * (-self.peak_env_l));
        self.peak_env_r =
            flush_subnormal(self.peak_env_r + self.peak_release_alpha * (-self.peak_env_r));
    }

    /// Smoothed instantaneous post-strip stereo peaks `(left, right)` for the UI stem meter.
    #[inline]
    #[must_use]
    pub fn current_peaks(&self) -> (f32, f32) {
        (self.peak_env_l as f32, self.peak_env_r as f32)
    }

    /// Smoothed instantaneous post-strip peak (`f32`) for the UI stem mini meter.
    #[inline]
    #[must_use]
    pub fn current_peak(&self) -> f32 {
        (self.peak_env_l as f32).max(self.peak_env_r as f32)
    }

    #[inline]
    #[must_use]
    pub const fn track_index(&self) -> usize {
        self.track_index
    }

    #[inline]
    #[must_use]
    pub const fn is_stereo(&self) -> bool {
        self.is_stereo
    }

    #[inline]
    #[must_use]
    pub const fn auto_trim_db(&self) -> f32 {
        self.auto_trim_db
    }

    #[inline]
    #[must_use]
    pub const fn is_silent(&self) -> bool {
        self.is_silent
    }

    /// Updates the strip's Pass 1 `auto_trim_db` while keeping `is_silent` unchanged.
    /// Use [`Self::set_auto_trim_state`] to reconcile both authoritative `is_silent` and
    /// `auto_trim_db` after async Pass 1. When `ramp_ms > 0.0`, adjusts the dedicated
    /// `auto_trim_smoother` time constant for a click-free ramp without slowing manual `trim_db`
    /// edits; when `ramp_ms <= 0.0`, snaps immediately.
    pub fn set_auto_trim_db(&mut self, auto_trim_db: f32, ramp_ms: f32) {
        self.set_auto_trim_state(auto_trim_db, self.is_silent, ramp_ms);
    }

    /// Reconciles both authoritative `is_silent` and `auto_trim_db` from Pass 1 analysis.
    pub fn set_auto_trim_state(&mut self, auto_trim_db: f32, is_silent: bool, ramp_ms: f32) {
        self.is_silent = is_silent;
        let clean = if is_silent {
            0.0
        } else {
            sanitize_finite(auto_trim_db, self.auto_trim_db)
        };
        self.auto_trim_db = clean;
        let target = db_to_lin(f64::from(clean));
        if ramp_ms > 0.0 && ramp_ms.is_finite() {
            self.auto_trim_smoother
                .set_time_constant(f64::from(ramp_ms) * 0.001, self.sample_rate);
            self.auto_trim_smoother.set_target(target);
        } else {
            self.auto_trim_smoother
                .set_time_constant(STRIP_SMOOTH_SEC, self.sample_rate);
            self.auto_trim_smoother.reset(target);
        }
    }

    /// Resets filter, tamer, smoother, and peak envelope states cleanly.
    pub fn reset(&mut self, initial: &LiveTrackParams, any_solo: bool) {
        self.hpf[0].reset();
        self.hpf[1].reset();
        self.rumble_hpf[0].reset();
        self.rumble_hpf[1].reset();
        self.tamer.reset();
        let init = Self::compute_targets(self.is_stereo, initial, any_solo);
        self.auto_trim_smoother
            .reset(db_to_lin(f64::from(self.auto_trim_db)));
        self.trim_smoother.reset(init.trim_lin);
        self.gain_l_smoother.reset(init.gl);
        self.gain_r_smoother.reset(init.gr);
        self.hpf_mix_smoother.reset(init.hpf_mix);
        self.polarity_smoother.reset(init.polarity);
        self.tame_mix_smoother.reset(init.tame_mix);
        self.peak_env_l = 0.0;
        self.peak_env_r = 0.0;
    }
}

/// Pre-computed per-flavor auto-calibrate gain and static `-14 LUFS` preview makeup table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveCalibrationTable {
    pub sum_metrics: StereoSumMetrics,
    pub auto_cal_db: [f32; 5],
    pub preview_makeup_db: [f32; 5],
}

impl Default for LiveCalibrationTable {
    fn default() -> Self {
        Self {
            sum_metrics: StereoSumMetrics {
                integrated_lufs: f32::NEG_INFINITY,
                gated_rms_dbfs: f32::NEG_INFINITY,
                peak_dbfs: f32::NEG_INFINITY,
                crest_factor_db: 0.0,
            },
            auto_cal_db: [0.0; 5],
            preview_makeup_db: [0.0; 5],
        }
    }
}

struct ActiveCalibStem<'a> {
    track: &'a crate::ingest::StemTrack,
    cond: ChannelPreconditioner,
    gain_l: f32,
    gain_r: f32,
}

/// Looks up the [`StemAnalysis`] matching `(idx, track_index)` in `analysis`, falling back to a scan by `track_index`.
#[must_use]
pub fn find_stem_analysis(
    analysis: &SessionAnalysis,
    idx: usize,
    track_index: usize,
) -> Option<&StemAnalysis> {
    analysis
        .stems
        .get(idx)
        .filter(|s| s.track_index == track_index)
        .or_else(|| analysis.stems.iter().find(|s| s.track_index == track_index))
}

fn build_active_stems<'a>(
    session: &'a MultitrackSession,
    analysis: &SessionAnalysis,
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    sample_rate: u32,
    subsonic_hpf_hz: f32,
    ignore_solo: bool,
) -> (Vec<ActiveCalibStem<'a>>, usize) {
    let any_solo = !ignore_solo
        && session
            .tracks
            .iter()
            .any(|t| track_configs.get(&t.track_index).is_some_and(|c| c.solo));

    let mut active_stems: Vec<ActiveCalibStem<'_>> = Vec::with_capacity(session.tracks.len());
    let mut channel_slots = 0usize;

    for (idx, track) in session.tracks.iter().enumerate() {
        let cfg = track_configs.get(&track.track_index);
        let muted = cfg.is_some_and(|c| c.mute);
        let soloed = cfg.is_some_and(|c| c.solo);
        if muted || (any_solo && !soloed) {
            continue;
        }

        let stem_analysis = find_stem_analysis(analysis, idx, track.track_index);
        let is_silent = stem_analysis.is_none_or(|a| a.is_silent);
        let user_trim_db = cfg.map_or(0.0, |c| c.trim_db);
        let pan = cfg.map_or(0.0, |c| c.pan);
        let polarity_invert = cfg.is_some_and(|c| c.polarity_invert);
        let rumble_cut = cfg.is_some_and(|c| c.rumble_cut);
        let tame_active = if is_silent {
            false
        } else {
            let auto_tame = stem_analysis.is_some_and(|a| a.auto_tame_recommended);
            cfg.and_then(|c| c.tame).unwrap_or(auto_tame)
        };
        let applied_trim_db = if is_silent {
            user_trim_db
        } else {
            stem_analysis.map_or(0.0, |a| a.auto_trim_db) + user_trim_db
        };

        let (gain_l, gain_r) = match &track.audio {
            StemChannels::Mono(_) => {
                channel_slots += 1;
                pan_gains_mono(pan)
            }
            StemChannels::Stereo(_) => {
                channel_slots += 2;
                balance_gains_stereo(pan)
            }
        };

        active_stems.push(ActiveCalibStem {
            track,
            cond: ChannelPreconditioner::new(
                sample_rate,
                subsonic_hpf_hz,
                applied_trim_db,
                tame_active,
                pan,
                polarity_invert,
                rumble_cut,
            ),
            gain_l,
            gain_r,
        });
    }

    (active_stems, channel_slots)
}

/// Computes [`LiveCalibrationTable`] by streaming stems in `16_384`-frame chunks through
/// [`ChannelPreconditioner`] with zero full-length stereo allocations.
///
/// When `ignore_solo` is `true`, all non-muted stems are included regardless of `solo`, keeping
/// calibration locked while soloing stems in live preview.
fn calibration_table_from_sum_metrics(
    sum_metrics: StereoSumMetrics,
    target_lufs: f32,
) -> LiveCalibrationTable {
    let integrated_lufs = sum_metrics.integrated_lufs;
    let crest_factor_db = sum_metrics.crest_factor_db;

    let mut auto_cal_db = [0.0_f32; 5];
    let mut preview_makeup_db = [0.0_f32; 5];
    for engine in FlavorEngine::all() {
        let idx = flavor_engine_index(engine);
        let cal_db = calc_auto_calibrate_gain_db(integrated_lufs, crest_factor_db, engine);
        auto_cal_db[idx] = cal_db;
        preview_makeup_db[idx] = if integrated_lufs.is_finite() {
            (target_lufs - (integrated_lufs + cal_db)).clamp(-6.0, 9.0)
        } else {
            0.0
        };
    }

    LiveCalibrationTable {
        sum_metrics,
        auto_cal_db,
        preview_makeup_db,
    }
}

/// Computes solo-frozen live auto-calibration and static preview makeup by streaming chunks from
/// a [`MultitrackChunkReader`] (used for `> 15 min` sessions without holding stems in RAM).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn compute_live_calibration_from_reader(
    reader: &mut dyn MultitrackChunkReader,
    analysis: &SessionAnalysis,
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    subsonic_hpf_hz: f32,
    target_lufs: f32,
    ignore_solo: bool,
    cancel: &AtomicBool,
) -> Option<LiveCalibrationTable> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let probe = reader.probe().clone();
    let sample_rate = probe.metadata.sample_rate.max(1);
    let (mut active_stems, _) = build_active_reader_stems(
        &probe,
        analysis,
        track_configs,
        sample_rate,
        subsonic_hpf_hz,
        ignore_solo,
    );
    if active_stems.is_empty() {
        return Some(LiveCalibrationTable::default());
    }
    if reader.seek_frame(0).is_err() {
        return None;
    }

    let mut chunk_l = vec![0.0_f32; CALIBRATION_CHUNK_FRAMES];
    let mut chunk_r = vec![0.0_f32; CALIBRATION_CHUNK_FRAMES];
    let mut sum_acc = StereoSumAccumulator::new(sample_rate);
    let mut total_frames = 0usize;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let chunk_opt = reader.read_chunk(CALIBRATION_CHUNK_FRAMES).ok()?;
        let Some(chunk) = chunk_opt else {
            break;
        };
        let len = chunk.num_frames;
        if len == 0 {
            continue;
        }
        if chunk_l.len() < len {
            chunk_l.resize(len, 0.0);
            chunk_r.resize(len, 0.0);
        }
        chunk_l[..len].fill(0.0);
        chunk_r[..len].fill(0.0);

        mix_reader_chunk_into_stereo(
            &chunk,
            len,
            &mut active_stems,
            None,
            &mut chunk_l[..len],
            &mut chunk_r[..len],
            None,
        );
        sum_acc.push_chunk(&chunk_l[..len], &chunk_r[..len]);
        total_frames = total_frames.saturating_add(len);
    }

    if total_frames == 0 {
        return Some(LiveCalibrationTable::default());
    }
    let sum_metrics = sum_acc.finish(total_frames);
    Some(calibration_table_from_sum_metrics(sum_metrics, target_lufs))
}

#[must_use]
pub fn compute_live_calibration(
    session: &MultitrackSession,
    analysis: &SessionAnalysis,
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    subsonic_hpf_hz: f32,
    target_lufs: f32,
    ignore_solo: bool,
) -> LiveCalibrationTable {
    let sample_rate = session.metadata.sample_rate.max(1);
    let n_frames = session
        .tracks
        .iter()
        .map(|t| t.audio.len())
        .max()
        .unwrap_or(session.metadata.num_frames);

    let (mut active_stems, _) = build_active_stems(
        session,
        analysis,
        track_configs,
        sample_rate,
        subsonic_hpf_hz,
        ignore_solo,
    );

    if n_frames == 0 || active_stems.is_empty() {
        return LiveCalibrationTable::default();
    }

    let chunk_cap = n_frames.min(CALIBRATION_CHUNK_FRAMES);
    let mut chunk_l = vec![0.0_f32; chunk_cap];
    let mut chunk_r = vec![0.0_f32; chunk_cap];
    let mut sum_acc = StereoSumAccumulator::new(sample_rate);

    let mut pos = 0usize;
    while pos < n_frames {
        let end = (pos + chunk_cap).min(n_frames);
        let len = end - pos;
        chunk_l[..len].fill(0.0);
        chunk_r[..len].fill(0.0);

        for stem in &mut active_stems {
            let gl = stem.gain_l;
            let gr = stem.gain_r;
            match &stem.track.audio {
                StemChannels::Mono(ch) => {
                    let avail_end = end.min(ch.len());
                    if pos < avail_end {
                        for (i, &s) in ch[pos..avail_end].iter().enumerate() {
                            let y = stem.cond.process_mono_sample(s);
                            chunk_l[i] += y * gl;
                            chunk_r[i] += y * gr;
                        }
                    }
                }
                StemChannels::Stereo([l, r]) => {
                    let avail_end = end.min(l.len().min(r.len()));
                    if pos < avail_end {
                        for (i, (&sl, &sr_s)) in l[pos..avail_end]
                            .iter()
                            .zip(&r[pos..avail_end])
                            .enumerate()
                        {
                            let (yl, yr) = stem.cond.process_stereo_sample(sl, sr_s);
                            chunk_l[i] += yl * gl;
                            chunk_r[i] += yr * gr;
                        }
                    }
                }
            }
        }

        sum_acc.push_chunk(&chunk_l[..len], &chunk_r[..len]);
        pos = end;
    }

    let sum_metrics = sum_acc.finish(n_frames);
    calibration_table_from_sum_metrics(sum_metrics, target_lufs)
}

/// Telemetry snapshot read out of [`PreviewDspGraph`] for 60 Hz UI metering.
#[derive(Debug, Clone, Copy)]
pub struct PreviewTelemetrySnapshot<'a> {
    pub playhead_frame: usize,
    pub is_playing: bool,
    pub vu_gr_db: f32,
    pub limiter_gr_db: f32,
    pub out_peak_l: f32,
    pub out_peak_r: f32,
    pub stem_peaks: &'a [f32],
    pub stem_peaks_l: &'a [f32],
    pub stem_peaks_r: &'a [f32],
}

impl<'a> PreviewTelemetrySnapshot<'a> {
    /// Returns the per-stem stereo peak slices `(left, right)`.
    #[inline]
    #[must_use]
    pub fn stem_peaks_stereo(&self) -> (&'a [f32], &'a [f32]) {
        (self.stem_peaks_l, self.stem_peaks_r)
    }
}

/// Pre-allocated, zero-allocation live multi-flavor preview DSP graph.
///
/// Signal order:
/// `LiveChannelStrip` (per stem) -> dry stereo sum & per-channel flavor sum -> `auto_cal` ->
/// active flavor bus (`20 ms` equal-power crossfade on switch) -> `VuBallistics` ->
/// `ToneTiltEq` -> `WidthBassMono` -> static `preview_makeup` ->
/// `LoudnessMatchedBypass(dry, wet, bypass)` -> `TruePeakLimiter(ceiling_dbtp)` ->
/// post-limiter `monitor_gain` -> `8 ms` anti-click transport fade.
/// Per-frame stereo audio tap exposed by [`PreviewDspGraph`] for the monitor-only Master RTA.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PreviewSpectrumTap {
    /// Post-limiter, post-Mono-Check, pre-monitor-gain left output sample.
    pub out_l: f32,
    /// Post-limiter, post-Mono-Check, pre-monitor-gain right output sample.
    pub out_r: f32,
    /// Pre-limiter loudness-matched dry left sample (with Mono Check applied).
    pub match_l: f32,
    /// Pre-limiter loudness-matched dry right sample (with Mono Check applied).
    pub match_r: f32,
}

pub struct PreviewDspGraph {
    sample_rate: u32,
    strips: Vec<LiveChannelStrip>,
    track_indices: Vec<usize>,
    track_is_stereo: Vec<bool>,
    flavors: [Box<dyn MasteringFlavor>; 5],
    active_flavor: usize,
    prev_flavor: Option<usize>,
    flavor_xfade: f64,
    flavor_xfade_step: f64,
    mode_xfade: ModeCrossfader,
    master_branch_active: bool,
    calibration: LiveCalibrationTable,
    auto_cal_smoother: OnePoleSmoother,
    makeup_smoother: OnePoleSmoother,
    cal_ramp_frames_left: usize,
    monitor_gain_smoother: OnePoleSmoother,
    mono_mix_smoother: OnePoleSmoother,
    tone_eq: ToneTiltEq,
    width_ms: WidthBassMono,
    ab_bypass: LoudnessMatchedBypass,
    limiter: TruePeakLimiter,
    last_ceiling_dbtp: f32,
    vu: VuBallistics,
    stem_peaks: Vec<f32>,
    stem_peaks_l: Vec<f32>,
    stem_peaks_r: Vec<f32>,
    out_peak_l: f64,
    out_peak_r: f64,
    out_peak_release_alpha: f64,
    last_spectrum_tap: PreviewSpectrumTap,
    total_frames: usize,
    total_frames_known: bool,
    playhead_frame: usize,
    target_playing: bool,
    loop_range: Option<(usize, usize)>,
    pending_seek: Option<usize>,
    transport_fade: f64,
    transport_fade_step: f64,
    transport_fade_frames: usize,
}

/// Builds initial per-track [`LiveTrackParams`] from a [`ResolvedConfig`] and [`SessionAnalysis`].
#[must_use]
pub fn live_track_params_from_resolved(
    session: &MultitrackSession,
    analysis: &SessionAnalysis,
    config: &ResolvedConfig,
) -> Vec<LiveTrackParams> {
    session
        .tracks
        .iter()
        .enumerate()
        .map(|(i, track)| {
            let cfg = config.tracks.get(&track.track_index);
            let stem_analysis = find_stem_analysis(analysis, i, track.track_index);
            let is_silent = stem_analysis.is_none_or(|a| a.is_silent);
            let auto_tame = !is_silent && stem_analysis.is_some_and(|a| a.auto_tame_recommended);
            LiveTrackParams {
                trim_db: cfg.map_or(0.0, |c| c.trim_db),
                pan: cfg.map_or(0.0, |c| c.pan),
                tame: if is_silent {
                    false
                } else {
                    cfg.and_then(|c| c.tame).unwrap_or(auto_tame)
                },
                mute: cfg.is_some_and(|c| c.mute),
                solo: cfg.is_some_and(|c| c.solo),
                polarity_invert: cfg.is_some_and(|c| c.polarity_invert),
                rumble_cut: cfg.is_some_and(|c| c.rumble_cut),
            }
        })
        .collect()
}

impl PreviewDspGraph {
    /// Allocates and prepares the complete 5-flavor live preview graph off the audio thread.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session: &MultitrackSession,
        analysis: &SessionAnalysis,
        calibration: LiveCalibrationTable,
        subsonic_hpf_hz: f32,
        initial_flavor: FlavorEngine,
        initial_macros: MacroSettings,
        initial_tracks: &[LiveTrackParams],
        ceiling_dbtp: f32,
        initial_frame: usize,
    ) -> Self {
        let sr = session.metadata.sample_rate.max(1);
        let total_frames = session
            .tracks
            .iter()
            .map(|t| t.audio.len())
            .max()
            .unwrap_or(session.metadata.num_frames);

        let track_specs: Vec<(usize, bool, f32, bool)> = session
            .tracks
            .iter()
            .enumerate()
            .map(|(i, track)| {
                let is_stereo = matches!(&track.audio, StemChannels::Stereo(_));
                let stem_analysis = find_stem_analysis(analysis, i, track.track_index);
                let is_silent = stem_analysis.is_none_or(|a| a.is_silent);
                let auto_trim_db = if is_silent {
                    0.0
                } else {
                    stem_analysis.map_or(0.0, |a| a.auto_trim_db)
                };
                (track.track_index, is_stereo, auto_trim_db, is_silent)
            })
            .collect();

        Self::from_track_specs(
            sr,
            total_frames,
            &track_specs,
            calibration,
            subsonic_hpf_hz,
            initial_flavor,
            initial_macros,
            initial_tracks,
            ceiling_dbtp,
            initial_frame,
            UiMode::Master,
        )
    }

    /// Allocates and prepares a live preview graph from a header-only [`SessionProbe`]
    /// (for immediate `rtrb` streaming startup before async Pass 1 completes).
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn from_probe(
        probe: &SessionProbe,
        provisional_auto_trims: &[f32],
        calibration: LiveCalibrationTable,
        subsonic_hpf_hz: f32,
        initial_flavor: FlavorEngine,
        initial_macros: MacroSettings,
        initial_tracks: &[LiveTrackParams],
        ceiling_dbtp: f32,
        initial_frame: usize,
        initial_mode: UiMode,
    ) -> Self {
        let sr = probe.metadata.sample_rate.max(1);
        let total_frames = probe.metadata.num_frames;
        let track_specs: Vec<(usize, bool, f32, bool)> = probe
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let is_silent = t.is_silent.unwrap_or(false);
                let auto_trim_db = if is_silent {
                    0.0
                } else {
                    provisional_auto_trims.get(i).copied().unwrap_or(0.0)
                };
                (t.track_index, t.is_stereo, auto_trim_db, is_silent)
            })
            .collect();

        Self::from_track_specs(
            sr,
            total_frames,
            &track_specs,
            calibration,
            subsonic_hpf_hz,
            initial_flavor,
            initial_macros,
            initial_tracks,
            ceiling_dbtp,
            initial_frame,
            initial_mode,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_track_specs(
        sr: u32,
        total_frames: usize,
        track_specs: &[(usize, bool, f32, bool)],
        calibration: LiveCalibrationTable,
        subsonic_hpf_hz: f32,
        initial_flavor: FlavorEngine,
        initial_macros: MacroSettings,
        initial_tracks: &[LiveTrackParams],
        ceiling_dbtp: f32,
        initial_frame: usize,
        initial_mode: UiMode,
    ) -> Self {
        let sr = sr.max(1);
        let sr_f = f64::from(sr);
        let any_solo = initial_tracks.iter().any(|t| t.solo);
        let mut strips = Vec::with_capacity(track_specs.len());
        let mut track_indices = Vec::with_capacity(track_specs.len());
        let mut track_is_stereo = Vec::with_capacity(track_specs.len());
        let mut channel_slots = 0usize;

        for (i, &(track_index, is_stereo, auto_trim_db, is_silent)) in
            track_specs.iter().enumerate()
        {
            channel_slots += if is_stereo { 2 } else { 1 };
            let init_params = initial_tracks.get(i).copied().unwrap_or_default();
            track_indices.push(track_index);
            track_is_stereo.push(is_stereo);
            strips.push(LiveChannelStrip::new(
                track_index,
                is_stereo,
                auto_trim_db,
                is_silent,
                sr,
                subsonic_hpf_hz,
                init_params,
                any_solo,
            ));
        }

        let mut flavors = [
            create_flavor(FlavorEngine::Swiss71),
            create_flavor(FlavorEngine::Tube60),
            create_flavor(FlavorEngine::Brit70),
            create_flavor(FlavorEngine::Us2520),
            create_flavor(FlavorEngine::VcaBus),
        ];
        for flavor in &mut flavors {
            flavor.prepare(sr, channel_slots);
            flavor.reset();
        }

        let active_flavor = flavor_engine_index(initial_flavor);
        let init_auto_cal = db_to_lin(f64::from(calibration.auto_cal_db[active_flavor]));
        let init_makeup = db_to_lin(f64::from(calibration.preview_makeup_db[active_flavor]));
        let clean_ceiling = sanitize_finite(ceiling_dbtp, LOSSLESS_CEILING_DBTP).clamp(-6.0, 0.0);
        let clamped_macros = initial_macros.clamped();
        let transport_fade_frames = ((TRANSPORT_FADE_SEC * sr_f).round() as usize).max(1);

        let mut tone_eq = ToneTiltEq::new(sr, clamped_macros.tone);
        tone_eq.set_tone_immediate(clamped_macros.tone);
        let mut width_ms = WidthBassMono::new(sr, clamped_macros.width);
        width_ms.set_width_immediate(clamped_macros.width);

        let master_branch_active = matches!(initial_mode, UiMode::Master);

        Self {
            sample_rate: sr,
            stem_peaks: vec![0.0_f32; strips.len()],
            stem_peaks_l: vec![0.0_f32; strips.len()],
            stem_peaks_r: vec![0.0_f32; strips.len()],
            strips,
            track_indices,
            track_is_stereo,
            flavors,
            active_flavor,
            prev_flavor: None,
            flavor_xfade: 1.0,
            flavor_xfade_step: 1.0 / (FLAVOR_XFADE_SEC * sr_f).max(1.0),
            mode_xfade: ModeCrossfader::new(sr, initial_mode),
            master_branch_active,
            calibration,
            auto_cal_smoother: OnePoleSmoother::new(CALIBRATION_SMOOTH_SEC, sr, init_auto_cal),
            makeup_smoother: OnePoleSmoother::new(CALIBRATION_SMOOTH_SEC, sr, init_makeup),
            cal_ramp_frames_left: 0,
            monitor_gain_smoother: OnePoleSmoother::new(MONITOR_SMOOTH_SEC, sr, 1.0),
            mono_mix_smoother: OnePoleSmoother::new(MONITOR_SMOOTH_SEC, sr, 0.0),
            tone_eq,
            width_ms,
            ab_bypass: LoudnessMatchedBypass::new(sr, BypassMode::Off),
            limiter: TruePeakLimiter::new(sr, clean_ceiling, PREVIEW_LOOKAHEAD_MS),
            last_ceiling_dbtp: clean_ceiling,
            vu: VuBallistics::new(sr),
            out_peak_l: 0.0,
            out_peak_r: 0.0,
            out_peak_release_alpha: one_pole_coeff(METER_RELEASE_SEC, sr_f),
            last_spectrum_tap: PreviewSpectrumTap::default(),
            total_frames,
            total_frames_known: total_frames > 0,
            playhead_frame: if total_frames > 0 {
                initial_frame.min(total_frames)
            } else {
                initial_frame
            },
            target_playing: false,
            loop_range: None,
            pending_seek: None,
            transport_fade: 0.0,
            transport_fade_step: 1.0 / transport_fade_frames as f64,
            transport_fade_frames,
        }
    }

    /// Convenience constructor deriving initial track parameters from [`ResolvedConfig`].
    #[must_use]
    pub fn from_resolved_config(
        session: &MultitrackSession,
        analysis: &SessionAnalysis,
        calibration: LiveCalibrationTable,
        config: &ResolvedConfig,
        ceiling_dbtp: f32,
        initial_frame: usize,
    ) -> Self {
        let initial_tracks = live_track_params_from_resolved(session, analysis, config);

        Self::new(
            session,
            analysis,
            calibration,
            config.subsonic_hpf_hz,
            config.flavor_engine,
            config.macros,
            &initial_tracks,
            ceiling_dbtp,
            initial_frame,
        )
    }

    /// Convenience constructor deriving initial track parameters from [`ResolvedConfig`] with
    /// an explicit initial [`UiMode`].
    #[must_use]
    pub fn from_resolved_config_with_mode(
        session: &MultitrackSession,
        analysis: &SessionAnalysis,
        calibration: LiveCalibrationTable,
        config: &ResolvedConfig,
        ceiling_dbtp: f32,
        initial_frame: usize,
        initial_mode: UiMode,
    ) -> Self {
        let sr = session.metadata.sample_rate.max(1);
        let total_frames = session
            .tracks
            .iter()
            .map(|t| t.audio.len())
            .max()
            .unwrap_or(session.metadata.num_frames);
        let initial_tracks = live_track_params_from_resolved(session, analysis, config);
        let track_specs: Vec<(usize, bool, f32, bool)> = session
            .tracks
            .iter()
            .enumerate()
            .map(|(i, track)| {
                let is_stereo = matches!(&track.audio, StemChannels::Stereo(_));
                let stem_analysis = find_stem_analysis(analysis, i, track.track_index);
                let is_silent = stem_analysis.is_none_or(|a| a.is_silent);
                let auto_trim_db = if is_silent {
                    0.0
                } else {
                    stem_analysis.map_or(0.0, |a| a.auto_trim_db)
                };
                (track.track_index, is_stereo, auto_trim_db, is_silent)
            })
            .collect();

        Self::from_track_specs(
            sr,
            total_frames,
            &track_specs,
            calibration,
            config.subsonic_hpf_hz,
            config.flavor_engine,
            config.macros,
            &initial_tracks,
            ceiling_dbtp,
            initial_frame,
            initial_mode,
        )
    }

    /// Backfills the true session length once an unknown-length stream finishes scanning or hits EOF.
    pub fn set_total_frames(&mut self, total_frames: usize) {
        self.total_frames = total_frames;
        self.total_frames_known = true;
        if self.playhead_frame > total_frames {
            self.playhead_frame = total_frames;
        }
        self.loop_range = self.loop_range.and_then(|(start, end)| {
            let s = start.min(total_frames);
            let e = end.min(total_frames);
            (s < e).then_some((s, e))
        });
    }

    /// Starts or pauses transport playback with an `8 ms` anti-click envelope.
    pub fn set_playing(&mut self, playing: bool) {
        if playing && self.total_frames_known && self.total_frames == 0 {
            self.target_playing = false;
            return;
        }
        if playing && !self.target_playing {
            if let Some((start, end)) = self.loop_range {
                if self.playhead_frame < start || self.playhead_frame >= end {
                    self.playhead_frame = start;
                }
            } else if self.total_frames_known && self.playhead_frame >= self.total_frames {
                self.playhead_frame = 0;
            }
        }
        self.target_playing = playing;
    }

    /// Requests a click-free seek (`8 ms` fade-out -> jump -> `8 ms` fade-in when playing).
    pub fn request_seek(&mut self, frame: usize) {
        if self.total_frames_known && self.total_frames == 0 {
            self.playhead_frame = 0;
            self.pending_seek = None;
            return;
        }
        let clamped = if self.total_frames_known {
            frame.min(self.total_frames.saturating_sub(1))
        } else {
            frame
        };
        if !self.target_playing && self.transport_fade <= 0.0 {
            self.playhead_frame = clamped;
            self.pending_seek = None;
            self.reset_transient_tails();
        } else {
            self.pending_seek = Some(clamped);
        }
    }

    /// Sets or clears the transport loop range `(start_frame, end_frame)`.
    pub fn set_loop_range(&mut self, loop_range: Option<(usize, usize)>) {
        self.loop_range = loop_range.and_then(|(start, end)| {
            let s = start.min(self.total_frames);
            let e = end.min(self.total_frames);
            (s < e).then_some((s, e))
        });
    }

    /// Updates the solo-frozen auto-calibration and static preview makeup table (`50 ms` ramp).
    pub fn set_calibration(&mut self, calibration: LiveCalibrationTable) {
        self.set_calibration_with_ramp(calibration, (CALIBRATION_SMOOTH_SEC * 1000.0) as f32);
    }

    /// Updates auto-calibration and static preview makeup with an explicit ramp duration in ms.
    /// When `ramp_ms <= 0.0`, snaps immediately.
    pub fn set_calibration_with_ramp(&mut self, calibration: LiveCalibrationTable, ramp_ms: f32) {
        self.calibration = calibration;
        let auto_target = db_to_lin(f64::from(calibration.auto_cal_db[self.active_flavor]));
        let makeup_target = db_to_lin(f64::from(calibration.preview_makeup_db[self.active_flavor]));
        if ramp_ms > 0.0 && ramp_ms.is_finite() {
            let tau = f64::from(ramp_ms) * 0.001;
            self.auto_cal_smoother.set_time_constant(tau, self.sample_rate);
            self.makeup_smoother.set_time_constant(tau, self.sample_rate);
            self.auto_cal_smoother.set_target(auto_target);
            self.makeup_smoother.set_target(makeup_target);
            self.cal_ramp_frames_left =
                ((tau * 5.0 * f64::from(self.sample_rate)).round() as usize).max(1);
        } else {
            self.auto_cal_smoother
                .set_time_constant(CALIBRATION_SMOOTH_SEC, self.sample_rate);
            self.makeup_smoother
                .set_time_constant(CALIBRATION_SMOOTH_SEC, self.sample_rate);
            self.auto_cal_smoother.reset(auto_target);
            self.makeup_smoother.reset(makeup_target);
            self.cal_ramp_frames_left = 0;
        }
    }

    /// Reconciles both Pass 1 `auto_trim_db` and authoritative `is_silent` flags across live strips.
    pub fn update_auto_trim_states(&mut self, states: &[AutoTrimState], ramp_ms: f32) {
        for (strip, state) in self.strips.iter_mut().zip(states.iter()) {
            strip.set_auto_trim_state(state.auto_trim_db, state.is_silent, ramp_ms);
        }
    }

    #[inline]
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    #[inline]
    #[must_use]
    pub const fn playhead_frame(&self) -> usize {
        self.playhead_frame
    }

    #[inline]
    #[must_use]
    pub const fn is_playing(&self) -> bool {
        self.target_playing
    }

    #[inline]
    #[must_use]
    pub fn vu_gr_db(&self) -> f32 {
        self.vu.value_db() as f32
    }

    #[inline]
    #[must_use]
    pub fn limiter_gr_db(&self) -> f32 {
        self.limiter.current_gr_db()
    }

    #[inline]
    #[must_use]
    pub fn out_peaks(&self) -> (f32, f32) {
        (self.out_peak_l as f32, self.out_peak_r as f32)
    }

    #[inline]
    #[must_use]
    pub fn stem_peaks(&self) -> &[f32] {
        &self.stem_peaks
    }

    #[inline]
    #[must_use]
    pub fn stem_peaks_stereo(&self) -> (&[f32], &[f32]) {
        (&self.stem_peaks_l, &self.stem_peaks_r)
    }

    /// Returns an immutable telemetry snapshot for 60 Hz UI metering.
    #[inline]
    #[must_use]
    pub fn telemetry_snapshot(&self) -> PreviewTelemetrySnapshot<'_> {
        PreviewTelemetrySnapshot {
            playhead_frame: self.playhead_frame,
            is_playing: self.target_playing,
            vu_gr_db: self.vu_gr_db(),
            limiter_gr_db: self.limiter_gr_db(),
            out_peak_l: self.out_peak_l as f32,
            out_peak_r: self.out_peak_r as f32,
            stem_peaks: &self.stem_peaks,
            stem_peaks_l: &self.stem_peaks_l,
            stem_peaks_r: &self.stem_peaks_r,
        }
    }

    /// Returns the most recent per-frame stereo tap for the monitor-only Master RTA.
    #[inline]
    #[must_use]
    pub fn last_spectrum_tap(&self) -> PreviewSpectrumTap {
        self.last_spectrum_tap
    }

    fn reset_transient_tails(&mut self) {
        self.flavors[self.active_flavor].reset();
        if let Some(prev) = self.prev_flavor.take() {
            self.flavors[prev].reset();
        }
        self.flavor_xfade = 1.0;
        self.tone_eq.reset();
        self.width_ms.reset();
        self.limiter.reset();
        self.vu.reset();
        self.last_spectrum_tap = PreviewSpectrumTap::default();
    }

    #[inline]
    fn decay_meters_idle(&mut self) {
        self.out_peak_l =
            flush_subnormal(self.out_peak_l + self.out_peak_release_alpha * (-self.out_peak_l));
        self.out_peak_r =
            flush_subnormal(self.out_peak_r + self.out_peak_release_alpha * (-self.out_peak_r));
        let _ = self.vu.process(0.0);
        for (i, strip) in self.strips.iter_mut().enumerate() {
            strip.decay_peak();
            let (pl, pr) = strip.current_peaks();
            self.stem_peaks_l[i] = pl;
            self.stem_peaks_r[i] = pr;
            self.stem_peaks[i] = pl.max(pr);
        }
    }

    #[inline]
    fn update_out_peaks(&mut self, left: f32, right: f32) {
        let pl = f64::from(left.abs());
        let pr = f64::from(right.abs());
        if pl >= self.out_peak_l {
            self.out_peak_l = flush_subnormal(pl);
        } else {
            self.out_peak_l =
                flush_subnormal(self.out_peak_l + self.out_peak_release_alpha * (pl - self.out_peak_l));
        }
        if pr >= self.out_peak_r {
            self.out_peak_r = flush_subnormal(pr);
        } else {
            self.out_peak_r =
                flush_subnormal(self.out_peak_r + self.out_peak_release_alpha * (pr - self.out_peak_r));
        }
    }

    #[inline]
    fn switch_flavor_if_needed(&mut self, target_flavor: FlavorEngine) {
        let new_idx = flavor_engine_index(target_flavor);
        if new_idx == self.active_flavor {
            return;
        }
        if self.prev_flavor == Some(new_idx) {
            self.prev_flavor = Some(self.active_flavor);
            self.active_flavor = new_idx;
            self.flavor_xfade = 1.0 - self.flavor_xfade;
        } else {
            if let Some(old_prev) = self.prev_flavor.take() {
                self.flavors[old_prev].reset();
            }
            self.flavors[new_idx].reset();
            self.prev_flavor = Some(self.active_flavor);
            self.active_flavor = new_idx;
            self.flavor_xfade = 0.0;
        }
        if self.cal_ramp_frames_left > 0 {
            self.auto_cal_smoother
                .set_time_constant(CALIBRATION_SMOOTH_SEC, self.sample_rate);
            self.makeup_smoother
                .set_time_constant(CALIBRATION_SMOOTH_SEC, self.sample_rate);
            self.cal_ramp_frames_left = 0;
        }
        self.auto_cal_smoother
            .set_target(db_to_lin(f64::from(self.calibration.auto_cal_db[new_idx])));
        self.makeup_smoother.set_target(db_to_lin(f64::from(
            self.calibration.preview_makeup_db[new_idx],
        )));
    }

    /// Processes a single session frame with strictly zero heap allocations, locks, or syscalls.
    #[inline]
    pub fn process_session_frame(
        &mut self,
        session: &MultitrackSession,
        params: &LivePreviewFrameParams<'_>,
    ) -> (f32, f32) {
        let frame_idx = self.playhead_frame;
        let tracks = &session.tracks;
        self.process_frame_with_samples(
            |i, _is_stereo| match tracks.get(i).map(|t| &t.audio) {
                Some(StemChannels::Mono(ch)) => (ch.get(frame_idx).copied().unwrap_or(0.0), 0.0),
                Some(StemChannels::Stereo([l, r])) => (
                    l.get(frame_idx).copied().unwrap_or(0.0),
                    r.get(frame_idx).copied().unwrap_or(0.0),
                ),
                None => (0.0, 0.0),
            },
            params,
        )
    }

    /// Processes a single frame using caller-supplied per-track samples (zero allocs, locks, or syscalls).
    /// Supports both RAM sessions and `rtrb` streaming sources identically.
    #[inline]
    pub fn process_frame_with_samples(
        &mut self,
        mut read_track: impl FnMut(usize, bool) -> (f32, f32),
        params: &LivePreviewFrameParams<'_>,
    ) -> (f32, f32) {
        if (self.total_frames_known && self.total_frames == 0)
            || (!self.target_playing && self.transport_fade <= 0.0)
        {
            if let Some(seek) = self.pending_seek.take() {
                self.playhead_frame = if self.total_frames_known {
                    seek.min(self.total_frames.saturating_sub(1))
                } else {
                    seek
                };
                self.reset_transient_tails();
            }
            self.decay_meters_idle();
            self.last_spectrum_tap = PreviewSpectrumTap::default();
            return (0.0, 0.0);
        }

        // Handle pending seek completion when fade-out has hit zero.
        if let Some(seek) = self.pending_seek {
            if self.transport_fade <= 0.0 {
                self.playhead_frame = if self.total_frames_known {
                    seek.min(self.total_frames.saturating_sub(1))
                } else {
                    seek
                };
                self.pending_seek = None;
                self.reset_transient_tails();
            }
        }

        let frame_idx = self.playhead_frame;

        // Compute transport anti-click envelope for this frame.
        let mut near_loop_end = false;
        if let Some((loop_start, loop_end)) = self.loop_range {
            if frame_idx >= loop_end {
                if self.transport_fade <= 0.0 {
                    self.playhead_frame = loop_start;
                    self.reset_transient_tails();
                } else {
                    self.pending_seek = Some(loop_start);
                }
            } else if frame_idx + self.transport_fade_frames >= loop_end {
                near_loop_end = true;
            }
        }
        let near_eof = self.total_frames_known
            && self.loop_range.is_none()
            && frame_idx + self.transport_fade_frames >= self.total_frames;

        let fading_out =
            !self.target_playing || self.pending_seek.is_some() || near_loop_end || near_eof;
        if fading_out {
            self.transport_fade = (self.transport_fade - self.transport_fade_step).max(0.0);
        } else {
            // The device may skip idle callbacks. Apply the selection on the first
            // frame of the fade-in, before any audio enters the lookahead delay.
            if self.transport_fade == 0.0 {
                let previous_mix = self.mode_xfade.mix();
                self.mode_xfade.reset(params.mode);
                let bypass_changed =
                    params.mode == UiMode::Master && self.ab_bypass.snap_to(params.bypass);
                if previous_mix != self.mode_xfade.mix() || bypass_changed {
                    self.limiter.reset();
                }
                // Snap monitor-only Mono Check and per-stem conditioner smoothers on silent restart
                // so changes made while paused take effect immediately on Play with no sweep.
                self.mono_mix_smoother
                    .reset(if params.monitor_mono { 1.0 } else { 0.0 });
                for (strip, track_params) in self.strips.iter_mut().zip(params.tracks.iter()) {
                    strip.snap_conditioners(track_params);
                }
            }
            self.transport_fade = (self.transport_fade + self.transport_fade_step).min(1.0);
        }
        let transport_gain = self.transport_fade as f32;

        // Mode crossfade lifecycle (`PLAYER` <-> `MASTER`, 15 ms equal-power):
        // - Entering `MASTER` from steady `PLAYER`: reset all skipped stages immediately before fading in.
        // - Returning to `MASTER` mid-fade-out: reverse crossfade without resetting live state.
        if params.mode == UiMode::Master && !self.master_branch_active {
            for flavor in &mut self.flavors {
                flavor.reset();
            }
            self.prev_flavor = None;
            self.flavor_xfade = 1.0;
            self.tone_eq.reset();
            self.width_ms.reset();
            self.ab_bypass.reset(params.bypass);
            self.vu.reset();
            self.master_branch_active = true;
        }
        let run_master = self.master_branch_active;

        let (cur_idx, prev_idx_opt, cur_per_ch, prev_per_ch) = if run_master {
            self.switch_flavor_if_needed(params.flavor);
            let cur_idx = self.active_flavor;
            let prev_idx_opt = self.prev_flavor;
            (
                cur_idx,
                prev_idx_opt,
                self.flavors[cur_idx].has_per_channel_stage(),
                prev_idx_opt.is_some_and(|p| self.flavors[p].has_per_channel_stage()),
            )
        } else {
            (self.active_flavor, None, false, false)
        };

        let macros = params.macros.clamped();
        let flavor_params = FlavorParams {
            drive: macros.drive,
            glue: macros.glue,
        };

        // Strict solo semantics (`AGENTS.md` §3.6): `any_solo` depends strictly on `solo`.
        let strip_count = self.strips.len();
        let mut any_solo = false;
        for i in 0..strip_count {
            if params.tracks.get(i).is_some_and(|t| t.solo) {
                any_solo = true;
                break;
            }
        }

        let mut dry_l = 0.0_f32;
        let mut dry_r = 0.0_f32;
        let mut cur_l = 0.0_f32;
        let mut cur_r = 0.0_f32;
        let mut prev_l = 0.0_f32;
        let mut prev_r = 0.0_f32;
        let mut slot = 0usize;

        for i in 0..strip_count {
            let is_stereo = self.track_is_stereo[i];
            let track_index = self.track_indices[i];
            let strip = &mut self.strips[i];
            let track_params = params.tracks.get(i).copied().unwrap_or_default();
            let (sl, sr_s) = read_track(i, is_stereo);

            if !is_stereo {
                let (pre_pan, gl, gr) = strip.process_mono_pre_pan(sl, &track_params, any_solo);
                dry_l += pre_pan * gl;
                dry_r += pre_pan * gr;

                if run_master {
                    if cur_per_ch {
                        let fc = self.flavors[cur_idx].process_channel_sample(
                            slot,
                            track_index,
                            0,
                            pre_pan,
                            flavor_params,
                        );
                        cur_l += fc * gl;
                        cur_r += fc * gr;
                    } else {
                        cur_l += pre_pan * gl;
                        cur_r += pre_pan * gr;
                    }

                    if let Some(p_idx) = prev_idx_opt {
                        if prev_per_ch {
                            let fp = self.flavors[p_idx].process_channel_sample(
                                slot,
                                track_index,
                                0,
                                pre_pan,
                                flavor_params,
                            );
                            prev_l += fp * gl;
                            prev_r += fp * gr;
                        } else {
                            prev_l += pre_pan * gl;
                            prev_r += pre_pan * gr;
                        }
                    }
                }
                slot += 1;
            } else {
                let (pre_l, pre_r, gl, gr) =
                    strip.process_stereo_pre_pan(sl, sr_s, &track_params, any_solo);
                dry_l += pre_l * gl;
                dry_r += pre_r * gr;

                if run_master {
                    let slot_l = slot;
                    let slot_r = slot + 1;

                    if cur_per_ch {
                        let fl_ch = self.flavors[cur_idx].process_channel_sample(
                            slot_l,
                            track_index,
                            0,
                            pre_l,
                            flavor_params,
                        );
                        let fr_ch = self.flavors[cur_idx].process_channel_sample(
                            slot_r,
                            track_index,
                            1,
                            pre_r,
                            flavor_params,
                        );
                        cur_l += fl_ch * gl;
                        cur_r += fr_ch * gr;
                    } else {
                        cur_l += pre_l * gl;
                        cur_r += pre_r * gr;
                    }

                    if let Some(p_idx) = prev_idx_opt {
                        if prev_per_ch {
                            let pl_ch = self.flavors[p_idx].process_channel_sample(
                                slot_l,
                                track_index,
                                0,
                                pre_l,
                                flavor_params,
                            );
                            let pr_ch = self.flavors[p_idx].process_channel_sample(
                                slot_r,
                                track_index,
                                1,
                                pre_r,
                                flavor_params,
                            );
                            prev_l += pl_ch * gl;
                            prev_r += pr_ch * gr;
                        } else {
                            prev_l += pre_l * gl;
                            prev_r += pre_r * gr;
                        }
                    }
                }
                slot += 2;
            }

            let (pl, pr) = strip.current_peaks();
            self.stem_peaks_l[i] = pl;
            self.stem_peaks_r[i] = pr;
            self.stem_peaks[i] = pl.max(pr);
        }

        let (pre_lim_l, pre_lim_r, raw_match_l, raw_match_r) = if run_master {
            // Auto-calibrate + active flavor bus (with 20 ms equal-power crossfade when switching).
            let auto_cal = self.auto_cal_smoother.step() as f32;
            let (cur_bus_l, cur_bus_r) = self.flavors[cur_idx].process_bus_sample(
                cur_l * auto_cal,
                cur_r * auto_cal,
                flavor_params,
            );
            let cur_gr = self.flavors[cur_idx].gain_reduction_db().max(0.0);

            let (fl, fr, gr_db) = if let Some(p_idx) = prev_idx_opt {
                let (prev_bus_l, prev_bus_r) = self.flavors[p_idx].process_bus_sample(
                    prev_l * auto_cal,
                    prev_r * auto_cal,
                    flavor_params,
                );
                let prev_gr = self.flavors[p_idx].gain_reduction_db().max(0.0);
                self.flavor_xfade = (self.flavor_xfade + self.flavor_xfade_step).min(1.0);
                if self.flavor_xfade >= 1.0 {
                    self.flavors[p_idx].reset();
                    self.prev_flavor = None;
                    (cur_bus_l, cur_bus_r, f64::from(cur_gr))
                } else {
                    let theta = self.flavor_xfade * FRAC_PI_2;
                    let w_prev = theta.cos();
                    let w_cur = theta.sin();
                    (
                        (w_prev * f64::from(prev_bus_l) + w_cur * f64::from(cur_bus_l)) as f32,
                        (w_prev * f64::from(prev_bus_r) + w_cur * f64::from(cur_bus_r)) as f32,
                        w_prev * f64::from(prev_gr) + w_cur * f64::from(cur_gr),
                    )
                }
            } else {
                (cur_bus_l, cur_bus_r, f64::from(cur_gr))
            };

            let _ = self.vu.process(gr_db);

            // Master macros -> static preview makeup -> A/B bypass.
            let (tl, tr) = self.tone_eq.process_stereo(fl, fr, macros.tone);
            let (wl, wr) = self.width_ms.process_stereo(tl, tr, macros.width);

            let makeup = self.makeup_smoother.step() as f32;
            if self.cal_ramp_frames_left > 0 {
                self.cal_ramp_frames_left -= 1;
                if self.cal_ramp_frames_left == 0 {
                    self.auto_cal_smoother
                        .set_time_constant(CALIBRATION_SMOOTH_SEC, self.sample_rate);
                    self.makeup_smoother
                        .set_time_constant(CALIBRATION_SMOOTH_SEC, self.sample_rate);
                }
            }
            let wet_l = wl * makeup;
            let wet_r = wr * makeup;

            let (bl, br) = self
                .ab_bypass
                .process_stereo(dry_l, dry_r, wet_l, wet_r, params.bypass);
            let match_gain = self.ab_bypass.current_match_gain();
            let raw_match_l = dry_l * match_gain;
            let raw_match_r = dry_r * match_gain;

            let mix = self.mode_xfade.step_toward(params.mode);
            let (mixed_l, mixed_r) = self.mode_xfade.mix_with_raw(
                (dry_l, dry_r),
                (bl, br),
                self.ab_bypass.raw_mix(),
            );
            if params.mode == UiMode::Player && mix <= 0.0 {
                self.master_branch_active = false;
                self.vu.reset();
            }
            (mixed_l, mixed_r, raw_match_l, raw_match_r)
        } else {
            let _ = self.vu.process(0.0);
            (dry_l, dry_r, dry_l, dry_r)
        };

        let target_ceiling = if params.mode == UiMode::Player && !self.master_branch_active {
            LOSSLESS_CEILING_DBTP
        } else {
            sanitize_finite(params.ceiling_dbtp, self.last_ceiling_dbtp).clamp(-6.0, 0.0)
        };
        if (target_ceiling - self.last_ceiling_dbtp).abs() > 1e-6 {
            self.limiter.set_ceiling_dbtp(target_ceiling);
            self.last_ceiling_dbtp = target_ceiling;
        }
        let (lim_l, lim_r) = self.limiter.process_sample(pre_lim_l, pre_lim_r);

        let mon_db = f64::from(sanitize_finite(params.monitor_gain_db, 0.0).clamp(-48.0, 12.0));
        self.monitor_gain_smoother.set_target(db_to_lin(mon_db));
        let mon_lin = self.monitor_gain_smoother.step() as f32;

        let mono_target = if params.monitor_mono { 1.0 } else { 0.0 };
        let mono_mix = snap_zero_smoother(&mut self.mono_mix_smoother, mono_target) as f32;
        let (mon_l, mon_r) = mix_stereo_to_mono(lim_l, lim_r, mono_mix);
        let (match_mon_l, match_mon_r) = mix_stereo_to_mono(raw_match_l, raw_match_r, mono_mix);
        self.last_spectrum_tap = PreviewSpectrumTap {
            out_l: mon_l * transport_gain,
            out_r: mon_r * transport_gain,
            match_l: match_mon_l * transport_gain,
            match_r: match_mon_r * transport_gain,
        };

        let out_l = mon_l * mon_lin * transport_gain;
        let out_r = mon_r * mon_lin * transport_gain;
        self.update_out_peaks(out_l, out_r);

        // Advance playhead & handle wraparound / EOF / deferred seek.
        if let Some(seek) = self.pending_seek {
            if self.transport_fade <= 0.0 {
                self.playhead_frame = if self.total_frames_known {
                    seek.min(self.total_frames.saturating_sub(1))
                } else {
                    seek
                };
                self.pending_seek = None;
                self.reset_transient_tails();
            } else {
                self.playhead_frame = if self.total_frames_known {
                    (frame_idx + 1).min(self.total_frames)
                } else {
                    frame_idx + 1
                };
            }
        } else if !self.target_playing && self.transport_fade <= 0.0 {
            // Pause fade finished cleanly.
        } else {
            let next_frame = frame_idx + 1;
            if let Some((loop_start, loop_end)) = self.loop_range {
                if next_frame >= loop_end {
                    self.playhead_frame = loop_start;
                    if self.transport_fade <= 0.0 {
                        self.reset_transient_tails();
                    }
                } else {
                    self.playhead_frame = next_frame;
                }
            } else if self.total_frames_known && next_frame >= self.total_frames {
                self.playhead_frame = self.total_frames;
                self.target_playing = false;
                self.transport_fade = 0.0;
            } else {
                self.playhead_frame = next_frame;
            }
        }

        (out_l, out_r)
    }
}

/// Zero-allocation 4-point Catmull-Rom cubic Hermite stereo output resampler.
///
/// Strictly bypassed (`is_bypassed() == true`) when `session_sr == device_sr`.
#[derive(Debug, Clone)]
pub struct StereoCubicResampler {
    session_sr: u32,
    device_sr: u32,
    bypassed: bool,
    step: f64,
    phase: f64,
    hist: [(f32, f32); 4],
    primed: bool,
}

impl StereoCubicResampler {
    /// Creates a stereo resampler bridging `session_sr` DSP output to `device_sr` hardware playback.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(session_sr: u32, device_sr: u32) -> Self {
        let s_sr = session_sr.max(1);
        let d_sr = device_sr.max(1);
        let bypassed = s_sr == d_sr;
        Self {
            session_sr: s_sr,
            device_sr: d_sr,
            bypassed,
            step: f64::from(s_sr) / f64::from(d_sr),
            phase: 0.0,
            hist: [(0.0, 0.0); 4],
            primed: false,
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_bypassed(&self) -> bool {
        self.bypassed
    }

    #[inline]
    #[must_use]
    pub const fn session_sample_rate(&self) -> u32 {
        self.session_sr
    }

    #[inline]
    #[must_use]
    pub const fn device_sample_rate(&self) -> u32 {
        self.device_sr
    }

    /// Resets the 4-frame stereo history ring and fractional phase accumulator.
    pub fn reset(&mut self) {
        self.phase = 0.0;
        self.hist = [(0.0, 0.0); 4];
        self.primed = false;
    }

    /// Pulls session frames as needed and returns the next interpolated device stereo frame.
    #[inline]
    pub fn next_frame(&mut self, mut pull_frame: impl FnMut() -> (f32, f32)) -> (f32, f32) {
        if self.bypassed {
            return pull_frame();
        }

        if !self.primed {
            self.hist[0] = (0.0, 0.0);
            self.hist[1] = pull_frame();
            self.hist[2] = pull_frame();
            self.hist[3] = pull_frame();
            self.phase = 0.0;
            self.primed = true;
        }

        let t = self.phase;
        let out_l = catmull_rom(
            f64::from(self.hist[0].0),
            f64::from(self.hist[1].0),
            f64::from(self.hist[2].0),
            f64::from(self.hist[3].0),
            t,
        ) as f32;
        let out_r = catmull_rom(
            f64::from(self.hist[0].1),
            f64::from(self.hist[1].1),
            f64::from(self.hist[2].1),
            f64::from(self.hist[3].1),
            t,
        ) as f32;

        self.phase += self.step;
        while self.phase >= 1.0 {
            self.phase -= 1.0;
            self.hist[0] = self.hist[1];
            self.hist[1] = self.hist[2];
            self.hist[2] = self.hist[3];
            self.hist[3] = pull_frame();
        }

        (out_l, out_r)
    }
}

#[inline]
fn catmull_rom(y0: f64, y1: f64, y2: f64, y3: f64, t: f64) -> f64 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * y1)
        + (-y0 + y2) * t
        + (2.0 * y0 - 5.0 * y1 + 4.0 * y2 - y3) * t2
        + (-y0 + 3.0 * y1 - 3.0 * y2 + y3) * t3)
}

/// One visual summary bin (`min`, `max`, `rms`) for the dual-layer waveform overview.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WaveformBin {
    pub min: f32,
    pub max: f32,
    pub rms: f32,
}

/// Complete waveform overview across `total_frames` at `sample_rate`.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveformOverview {
    pub bins: Vec<WaveformBin>,
    pub left_bins: Vec<WaveformBin>,
    pub right_bins: Vec<WaveformBin>,
    pub total_frames: usize,
    pub sample_rate: u32,
}

/// Incremental raw stereo-sum waveform overview builder fed chunk-by-chunk during streaming decode.
#[derive(Debug, Clone)]
pub struct ProgressiveWaveformBuilder {
    accs: Vec<BinAcc>,
    left_accs: Vec<BinAcc>,
    right_accs: Vec<BinAcc>,
    dynamic_chunks: Vec<(usize, usize, BinAcc, BinAcc, BinAcc)>,
    chunk_l: Vec<f32>,
    chunk_r: Vec<f32>,
    total_frames: usize,
    scanned_frames: usize,
    sample_rate: u32,
    num_bins: usize,
}

impl ProgressiveWaveformBuilder {
    #[must_use]
    pub fn new(total_frames: usize, sample_rate: u32, num_bins: usize) -> Self {
        let cap = if total_frames == 0 || num_bins == 0 {
            0
        } else {
            num_bins
        };
        Self {
            accs: vec![BinAcc::default(); cap],
            left_accs: vec![BinAcc::default(); cap],
            right_accs: vec![BinAcc::default(); cap],
            dynamic_chunks: Vec::new(),
            chunk_l: Vec::new(),
            chunk_r: Vec::new(),
            total_frames,
            scanned_frames: 0,
            sample_rate: sample_rate.max(1),
            num_bins: cap,
        }
    }

    pub fn push_chunk(&mut self, chunk: &AudioChunk) {
        if chunk.num_frames == 0 {
            return;
        }
        let len = chunk.num_frames;
        if self.chunk_l.len() < len {
            self.chunk_l.resize(len, 0.0);
            self.chunk_r.resize(len, 0.0);
        }
        self.chunk_l[..len].fill(0.0);
        self.chunk_r[..len].fill(0.0);

        for stem in &chunk.tracks {
            match stem {
                StemChannels::Mono(ch) => {
                    for (i, &s) in ch.iter().take(len).enumerate() {
                        let v = s * FRAC_1_SQRT_2_F32;
                        self.chunk_l[i] += v;
                        self.chunk_r[i] += v;
                    }
                }
                StemChannels::Stereo([l, r]) => {
                    for (i, (&sl, &sr_s)) in l.iter().zip(r.iter()).take(len).enumerate() {
                        self.chunk_l[i] += sl;
                        self.chunk_r[i] += sr_s;
                    }
                }
            }
        }

        self.scanned_frames = self.scanned_frames.max(chunk.start_frame.saturating_add(len));

        if self.total_frames == 0 {
            let mut acc = BinAcc::default();
            let mut l_acc = BinAcc::default();
            let mut r_acc = BinAcc::default();
            for i in 0..len {
                let sl = self.chunk_l[i];
                let sr_s = self.chunk_r[i];
                acc.push(sl, sr_s);
                l_acc.push(sl, sl);
                r_acc.push(sr_s, sr_s);
            }
            self.dynamic_chunks
                .push((chunk.start_frame, len, acc, l_acc, r_acc));
            return;
        }

        if self.num_bins == 0 {
            return;
        }

        for i in 0..len {
            let abs_frame = chunk.start_frame.saturating_add(i);
            let b = frame_to_bin(abs_frame, self.total_frames, self.num_bins);
            let sl = self.chunk_l[i];
            let sr_s = self.chunk_r[i];
            self.accs[b].push(sl, sr_s);
            self.left_accs[b].push(sl, sl);
            self.right_accs[b].push(sr_s, sr_s);
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> WaveformOverview {
        if self.total_frames == 0 {
            let total = self.scanned_frames;
            if total == 0 || self.dynamic_chunks.is_empty() {
                return WaveformOverview {
                    bins: Vec::new(),
                    left_bins: Vec::new(),
                    right_bins: Vec::new(),
                    total_frames: 0,
                    sample_rate: self.sample_rate,
                };
            }
            let num_bins = self.dynamic_chunks.len().clamp(1, 1200);
            let mut accs = vec![BinAcc::default(); num_bins];
            let mut left_accs = vec![BinAcc::default(); num_bins];
            let mut right_accs = vec![BinAcc::default(); num_bins];
            for &(start, len, acc, l_acc, r_acc) in &self.dynamic_chunks {
                let b = frame_to_bin(start.saturating_add(len / 2), total, num_bins);
                accs[b].merge(acc);
                left_accs[b].merge(l_acc);
                right_accs[b].merge(r_acc);
            }
            return WaveformOverview {
                bins: accs.into_iter().map(BinAcc::finish).collect(),
                left_bins: left_accs.into_iter().map(BinAcc::finish).collect(),
                right_bins: right_accs.into_iter().map(BinAcc::finish).collect(),
                total_frames: total,
                sample_rate: self.sample_rate,
            };
        }
        if self.num_bins == 0 {
            return WaveformOverview {
                bins: Vec::new(),
                left_bins: Vec::new(),
                right_bins: Vec::new(),
                total_frames: self.total_frames,
                sample_rate: self.sample_rate,
            };
        }
        WaveformOverview {
            bins: self.accs.iter().copied().map(BinAcc::finish).collect(),
            left_bins: self.left_accs.iter().copied().map(BinAcc::finish).collect(),
            right_bins: self.right_accs.iter().copied().map(BinAcc::finish).collect(),
            total_frames: self.total_frames,
            sample_rate: self.sample_rate,
        }
    }

    #[must_use]
    pub fn finish(mut self) -> WaveformOverview {
        if self.num_bins > 0 && self.total_frames > 0 && self.total_frames < self.num_bins {
            fill_sparse_bins(&mut self.accs);
            fill_sparse_bins(&mut self.left_accs);
            fill_sparse_bins(&mut self.right_accs);
        }
        self.snapshot()
    }
}

#[derive(Debug, Clone, Copy)]
struct BinAcc {
    min: f32,
    max: f32,
    sq_sum: f64,
    count: usize,
}

impl Default for BinAcc {
    fn default() -> Self {
        Self {
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
            sq_sum: 0.0,
            count: 0,
        }
    }
}

impl BinAcc {
    #[inline]
    fn push(&mut self, left: f32, right: f32) {
        self.min = self.min.min(left).min(right);
        self.max = self.max.max(left).max(right);
        let fl = f64::from(left);
        let fr = f64::from(right);
        self.sq_sum += 0.5 * (fl * fl + fr * fr);
        self.count += 1;
    }

    #[inline]
    fn merge(&mut self, other: Self) {
        if other.count == 0 {
            return;
        }
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        self.sq_sum += other.sq_sum;
        self.count += other.count;
    }

    fn finish(self) -> WaveformBin {
        if self.count == 0 || !self.min.is_finite() || !self.max.is_finite() {
            WaveformBin::default()
        } else {
            WaveformBin {
                min: self.min,
                max: self.max,
                rms: (self.sq_sum / self.count as f64).sqrt() as f32,
            }
        }
    }
}

#[inline]
fn frame_to_bin(frame: usize, total_frames: usize, num_bins: usize) -> usize {
    let b = ((frame as u128 * num_bins as u128) / total_frames as u128) as usize;
    b.min(num_bins - 1)
}

/// Computes an immediate single-pass raw stereo-sum waveform overview (`num_bins` bins) without
/// allocating full-length buffers.
#[must_use]
pub fn compute_raw_waveform_overview(
    session: &MultitrackSession,
    num_bins: usize,
) -> WaveformOverview {
    let sample_rate = session.metadata.sample_rate.max(1);
    let total_frames = session
        .tracks
        .iter()
        .map(|t| t.audio.len())
        .max()
        .unwrap_or(session.metadata.num_frames);

    if total_frames == 0 || num_bins == 0 {
        return WaveformOverview {
            bins: Vec::new(),
            left_bins: Vec::new(),
            right_bins: Vec::new(),
            total_frames,
            sample_rate,
        };
    }

    let mut accs = vec![BinAcc::default(); num_bins];
    let mut left_accs = vec![BinAcc::default(); num_bins];
    let mut right_accs = vec![BinAcc::default(); num_bins];
    let chunk_cap = total_frames.min(CALIBRATION_CHUNK_FRAMES);
    let mut chunk_l = vec![0.0_f32; chunk_cap];
    let mut chunk_r = vec![0.0_f32; chunk_cap];

    let mut pos = 0usize;
    while pos < total_frames {
        let end = (pos + chunk_cap).min(total_frames);
        let len = end - pos;
        chunk_l[..len].fill(0.0);
        chunk_r[..len].fill(0.0);

        for track in &session.tracks {
            match &track.audio {
                StemChannels::Mono(ch) => {
                    let avail_end = end.min(ch.len());
                    if pos < avail_end {
                        for (i, &s) in ch[pos..avail_end].iter().enumerate() {
                            let v = s * FRAC_1_SQRT_2_F32;
                            chunk_l[i] += v;
                            chunk_r[i] += v;
                        }
                    }
                }
                StemChannels::Stereo([l, r]) => {
                    let avail_end = end.min(l.len().min(r.len()));
                    if pos < avail_end {
                        for (i, (&sl, &sr_s)) in l[pos..avail_end]
                            .iter()
                            .zip(&r[pos..avail_end])
                            .enumerate()
                        {
                            chunk_l[i] += sl;
                            chunk_r[i] += sr_s;
                        }
                    }
                }
            }
        }

        for i in 0..len {
            let b = frame_to_bin(pos + i, total_frames, num_bins);
            let sl = chunk_l[i];
            let sr_s = chunk_r[i];
            accs[b].push(sl, sr_s);
            left_accs[b].push(sl, sl);
            right_accs[b].push(sr_s, sr_s);
        }

        pos = end;
    }

    if total_frames < num_bins {
        fill_sparse_bins(&mut accs);
        fill_sparse_bins(&mut left_accs);
        fill_sparse_bins(&mut right_accs);
    }

    WaveformOverview {
        bins: accs.into_iter().map(BinAcc::finish).collect(),
        left_bins: left_accs.into_iter().map(BinAcc::finish).collect(),
        right_bins: right_accs.into_iter().map(BinAcc::finish).collect(),
        total_frames,
        sample_rate,
    }
}

/// Computes the exact processed Flavor-colored waveform overview in `4096`-frame cancellable chunks.
///
/// Checks `cancel.load(Ordering::Relaxed)` every `4096` frames and returns `None` promptly if cancelled.
#[must_use]
pub fn compute_processed_waveform_overview(
    session: &MultitrackSession,
    analysis: &SessionAnalysis,
    calibration: &LiveCalibrationTable,
    config: &ResolvedConfig,
    ceiling_dbtp: f32,
    num_bins: usize,
    cancel: &AtomicBool,
) -> Option<WaveformOverview> {
    compute_processed_waveform_overview_streaming(
        session,
        analysis,
        calibration,
        config,
        ceiling_dbtp,
        num_bins,
        cancel,
        |_, _, _, _| {},
    )
}

/// Computes the exact processed Flavor-colored waveform overview in `4096`-frame cancellable chunks,
/// invoking `on_chunk(start_bin, bins, left_bins, right_bins)` progressively as bins finalize
/// left-to-right.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn compute_processed_waveform_overview_streaming(
    session: &MultitrackSession,
    analysis: &SessionAnalysis,
    calibration: &LiveCalibrationTable,
    config: &ResolvedConfig,
    ceiling_dbtp: f32,
    num_bins: usize,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(usize, &[WaveformBin], &[WaveformBin], &[WaveformBin]),
) -> Option<WaveformOverview> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    let sample_rate = session.metadata.sample_rate.max(1);
    let total_frames = session
        .tracks
        .iter()
        .map(|t| t.audio.len())
        .max()
        .unwrap_or(session.metadata.num_frames);

    if total_frames == 0 || num_bins == 0 {
        return Some(WaveformOverview {
            bins: Vec::new(),
            left_bins: Vec::new(),
            right_bins: Vec::new(),
            total_frames,
            sample_rate,
        });
    }

    let (mut active_stems, channel_slots) = build_active_stems(
        session,
        analysis,
        &config.tracks,
        sample_rate,
        config.subsonic_hpf_hz,
        false,
    );

    let flavor_idx = flavor_engine_index(config.flavor_engine);
    let mut flavor = create_flavor(config.flavor_engine);
    flavor.prepare(sample_rate, channel_slots);
    flavor.reset();
    let per_channel = flavor.has_per_channel_stage();

    let macros = config.macros.clamped();
    let flavor_params = FlavorParams {
        drive: macros.drive,
        glue: macros.glue,
    };
    let auto_cal_lin = db_to_lin_f32(calibration.auto_cal_db[flavor_idx]);
    let makeup_lin = db_to_lin_f32(calibration.preview_makeup_db[flavor_idx]);

    let mut tone_eq = ToneTiltEq::new(sample_rate, macros.tone);
    tone_eq.set_tone_immediate(macros.tone);
    let mut width_ms = WidthBassMono::new(sample_rate, macros.width);
    width_ms.set_width_immediate(macros.width);
    let clean_ceiling = sanitize_finite(ceiling_dbtp, LOSSLESS_CEILING_DBTP).clamp(-6.0, 0.0);
    let mut limiter = TruePeakLimiter::new(sample_rate, clean_ceiling, PREVIEW_LOOKAHEAD_MS);

    let mut accs = vec![BinAcc::default(); num_bins];
    let mut left_accs = vec![BinAcc::default(); num_bins];
    let mut right_accs = vec![BinAcc::default(); num_bins];
    let chunk_cap = total_frames.min(WAVEFORM_CANCEL_STRIDE);
    let mut chunk_l = vec![0.0_f32; chunk_cap];
    let mut chunk_r = vec![0.0_f32; chunk_cap];

    let mut pos = 0usize;
    let mut emitted_up_to = 0usize;
    let mut last_emit = Instant::now();
    while pos < total_frames {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }

        let end = (pos + chunk_cap).min(total_frames);
        let len = end - pos;
        chunk_l[..len].fill(0.0);
        chunk_r[..len].fill(0.0);

        let mut slot = 0usize;
        for stem in &mut active_stems {
            let gl = stem.gain_l;
            let gr = stem.gain_r;
            let trk_idx = stem.track.track_index;

            match &stem.track.audio {
                StemChannels::Mono(ch) => {
                    let avail_end = end.min(ch.len());
                    if pos < avail_end {
                        for (i, &s) in ch[pos..avail_end].iter().enumerate() {
                            let pre = stem.cond.process_mono_sample(s);
                            let y = if per_channel {
                                flavor.process_channel_sample(slot, trk_idx, 0, pre, flavor_params)
                            } else {
                                pre
                            };
                            chunk_l[i] += y * gl;
                            chunk_r[i] += y * gr;
                        }
                    }
                    slot += 1;
                }
                StemChannels::Stereo([l, r]) => {
                    let avail_end = end.min(l.len().min(r.len()));
                    let slot_l = slot;
                    let slot_r = slot + 1;
                    if pos < avail_end {
                        for (i, (&sl, &sr_s)) in l[pos..avail_end]
                            .iter()
                            .zip(&r[pos..avail_end])
                            .enumerate()
                        {
                            let (pre_l, pre_r) = stem.cond.process_stereo_sample(sl, sr_s);
                            let (yl, yr) = if per_channel {
                                (
                                    flavor.process_channel_sample(
                                        slot_l,
                                        trk_idx,
                                        0,
                                        pre_l,
                                        flavor_params,
                                    ),
                                    flavor.process_channel_sample(
                                        slot_r,
                                        trk_idx,
                                        1,
                                        pre_r,
                                        flavor_params,
                                    ),
                                )
                            } else {
                                (pre_l, pre_r)
                            };
                            chunk_l[i] += yl * gl;
                            chunk_r[i] += yr * gr;
                        }
                    }
                    slot += 2;
                }
            }
        }

        for i in 0..len {
            let (fl, fr) = flavor.process_bus_sample(
                chunk_l[i] * auto_cal_lin,
                chunk_r[i] * auto_cal_lin,
                flavor_params,
            );
            let (tl, tr) = tone_eq.process_stereo(fl, fr, macros.tone);
            let (wl, wr) = width_ms.process_stereo(tl, tr, macros.width);
            let (lim_l, lim_r) = limiter.process_sample(wl * makeup_lin, wr * makeup_lin);
            let b = frame_to_bin(pos + i, total_frames, num_bins);
            accs[b].push(lim_l, lim_r);
            left_accs[b].push(lim_l, lim_l);
            right_accs[b].push(lim_r, lim_r);
        }

        pos = end;

        if total_frames >= num_bins && !cancel.load(Ordering::Relaxed) {
            let completed_bin = if end >= total_frames {
                num_bins
            } else {
                frame_to_bin(end, total_frames, num_bins)
            };
            if completed_bin > emitted_up_to
                && (completed_bin - emitted_up_to >= 20
                    || end >= total_frames
                    || last_emit.elapsed() >= Duration::from_millis(25))
            {
                let chunk_bins: Vec<WaveformBin> = accs[emitted_up_to..completed_bin]
                    .iter()
                    .copied()
                    .map(BinAcc::finish)
                    .collect();
                let chunk_left: Vec<WaveformBin> = left_accs[emitted_up_to..completed_bin]
                    .iter()
                    .copied()
                    .map(BinAcc::finish)
                    .collect();
                let chunk_right: Vec<WaveformBin> = right_accs[emitted_up_to..completed_bin]
                    .iter()
                    .copied()
                    .map(BinAcc::finish)
                    .collect();
                on_chunk(emitted_up_to, &chunk_bins, &chunk_left, &chunk_right);
                emitted_up_to = completed_bin;
                last_emit = Instant::now();
            }
        }
    }

    if total_frames < num_bins {
        fill_sparse_bins(&mut accs);
        fill_sparse_bins(&mut left_accs);
        fill_sparse_bins(&mut right_accs);
    }

    let overview = WaveformOverview {
        bins: accs.into_iter().map(BinAcc::finish).collect(),
        left_bins: left_accs.into_iter().map(BinAcc::finish).collect(),
        right_bins: right_accs.into_iter().map(BinAcc::finish).collect(),
        total_frames,
        sample_rate,
    };

    if emitted_up_to < overview.bins.len() && !cancel.load(Ordering::Relaxed) {
        on_chunk(
            emitted_up_to,
            &overview.bins[emitted_up_to..],
            &overview.left_bins[emitted_up_to..],
            &overview.right_bins[emitted_up_to..],
        );
    }

    Some(overview)
}

/// Computes the exact processed Flavor-colored waveform overview directly from a
/// [`MultitrackChunkReader`] in `4096`-frame cancellable chunks (for `> 15 min` streaming-only
/// sessions without holding multitrack stems in RAM).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn compute_processed_waveform_overview_from_reader_streaming(
    reader: &mut dyn MultitrackChunkReader,
    analysis: &SessionAnalysis,
    calibration: &LiveCalibrationTable,
    config: &ResolvedConfig,
    ceiling_dbtp: f32,
    num_bins: usize,
    known_total_frames: Option<usize>,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(usize, &[WaveformBin], &[WaveformBin], &[WaveformBin]),
) -> Option<WaveformOverview> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    let probe = reader.probe().clone();
    let sample_rate = probe.metadata.sample_rate.max(1);
    let total_frames = known_total_frames
        .filter(|&n| n > 0)
        .unwrap_or(probe.metadata.num_frames);

    if total_frames == 0 || num_bins == 0 {
        return Some(WaveformOverview {
            bins: Vec::new(),
            left_bins: Vec::new(),
            right_bins: Vec::new(),
            total_frames,
            sample_rate,
        });
    }

    let (mut active_stems, channel_slots) = build_active_reader_stems(
        &probe,
        analysis,
        &config.tracks,
        sample_rate,
        config.subsonic_hpf_hz,
        false,
    );

    reader.seek_frame(0).ok()?;

    let flavor_idx = flavor_engine_index(config.flavor_engine);
    let mut flavor = create_flavor(config.flavor_engine);
    flavor.prepare(sample_rate, channel_slots);
    flavor.reset();
    let per_channel = flavor.has_per_channel_stage();

    let macros = config.macros.clamped();
    let flavor_params = FlavorParams {
        drive: macros.drive,
        glue: macros.glue,
    };
    let auto_cal_lin = db_to_lin_f32(calibration.auto_cal_db[flavor_idx]);
    let makeup_lin = db_to_lin_f32(calibration.preview_makeup_db[flavor_idx]);

    let mut tone_eq = ToneTiltEq::new(sample_rate, macros.tone);
    tone_eq.set_tone_immediate(macros.tone);
    let mut width_ms = WidthBassMono::new(sample_rate, macros.width);
    width_ms.set_width_immediate(macros.width);
    let clean_ceiling = sanitize_finite(ceiling_dbtp, LOSSLESS_CEILING_DBTP).clamp(-6.0, 0.0);
    let mut limiter = TruePeakLimiter::new(sample_rate, clean_ceiling, PREVIEW_LOOKAHEAD_MS);

    let mut accs = vec![BinAcc::default(); num_bins];
    let mut left_accs = vec![BinAcc::default(); num_bins];
    let mut right_accs = vec![BinAcc::default(); num_bins];
    let chunk_cap = total_frames.min(WAVEFORM_CANCEL_STRIDE);
    let mut chunk_l = vec![0.0_f32; chunk_cap];
    let mut chunk_r = vec![0.0_f32; chunk_cap];

    let mut emitted_up_to = 0usize;
    let mut last_emit = Instant::now();

    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let chunk_opt = reader.read_chunk(chunk_cap).ok()?;
        let Some(chunk) = chunk_opt else {
            break;
        };
        let pos = chunk.start_frame;
        if pos >= total_frames {
            break;
        }
        let len = chunk.num_frames.min(total_frames - pos);
        if len == 0 {
            continue;
        }
        let end = pos + len;
        if chunk_l.len() < len {
            chunk_l.resize(len, 0.0);
            chunk_r.resize(len, 0.0);
        }
        chunk_l[..len].fill(0.0);
        chunk_r[..len].fill(0.0);

        mix_reader_chunk_into_stereo(
            &chunk,
            len,
            &mut active_stems,
            Some((flavor.as_mut(), per_channel, flavor_params)),
            &mut chunk_l[..len],
            &mut chunk_r[..len],
            None,
        );

        for i in 0..len {
            let (fl, fr) = flavor.process_bus_sample(
                chunk_l[i] * auto_cal_lin,
                chunk_r[i] * auto_cal_lin,
                flavor_params,
            );
            let (tl, tr) = tone_eq.process_stereo(fl, fr, macros.tone);
            let (wl, wr) = width_ms.process_stereo(tl, tr, macros.width);
            let (lim_l, lim_r) = limiter.process_sample(wl * makeup_lin, wr * makeup_lin);
            let b = frame_to_bin(pos + i, total_frames, num_bins);
            accs[b].push(lim_l, lim_r);
            left_accs[b].push(lim_l, lim_l);
            right_accs[b].push(lim_r, lim_r);
        }

        if total_frames >= num_bins && !cancel.load(Ordering::Relaxed) {
            let completed_bin = if end >= total_frames {
                num_bins
            } else {
                frame_to_bin(end, total_frames, num_bins)
            };
            if completed_bin > emitted_up_to
                && (completed_bin - emitted_up_to >= 20
                    || end >= total_frames
                    || last_emit.elapsed() >= Duration::from_millis(25))
            {
                let chunk_bins: Vec<WaveformBin> = accs[emitted_up_to..completed_bin]
                    .iter()
                    .copied()
                    .map(BinAcc::finish)
                    .collect();
                let chunk_left: Vec<WaveformBin> = left_accs[emitted_up_to..completed_bin]
                    .iter()
                    .copied()
                    .map(BinAcc::finish)
                    .collect();
                let chunk_right: Vec<WaveformBin> = right_accs[emitted_up_to..completed_bin]
                    .iter()
                    .copied()
                    .map(BinAcc::finish)
                    .collect();
                on_chunk(emitted_up_to, &chunk_bins, &chunk_left, &chunk_right);
                emitted_up_to = completed_bin;
                last_emit = Instant::now();
            }
        }
    }

    if total_frames < num_bins {
        fill_sparse_bins(&mut accs);
        fill_sparse_bins(&mut left_accs);
        fill_sparse_bins(&mut right_accs);
    }

    let overview = WaveformOverview {
        bins: accs.into_iter().map(BinAcc::finish).collect(),
        left_bins: left_accs.into_iter().map(BinAcc::finish).collect(),
        right_bins: right_accs.into_iter().map(BinAcc::finish).collect(),
        total_frames,
        sample_rate,
    };

    if emitted_up_to < overview.bins.len() && !cancel.load(Ordering::Relaxed) {
        on_chunk(
            emitted_up_to,
            &overview.bins[emitted_up_to..],
            &overview.left_bins[emitted_up_to..],
            &overview.right_bins[emitted_up_to..],
        );
    }

    Some(overview)
}

fn fill_sparse_bins(accs: &mut [BinAcc]) {
    let mut last_valid: Option<BinAcc> = None;
    for acc in accs.iter_mut() {
        if acc.count > 0 {
            last_valid = Some(*acc);
        } else if let Some(valid) = last_valid {
            *acc = valid;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ExportConfig, ResolvedMetadataConfig, UiConfig};
    use crate::dsp::{
        analyze_session, measure_stereo_sum_metrics, precondition_stems_parallel,
        DEFAULT_TARGET_LUFS,
    };
    use crate::ingest::{SessionMetadata, SourceKind, StemTrack};
    use std::f64::consts::PI;
    use std::path::PathBuf;

    fn make_two_track_session(sr: u32, seconds: usize) -> MultitrackSession {
        let frames = sr as usize * seconds;
        let fs = f64::from(sr);
        let mut mono = Vec::with_capacity(frames);
        let mut st_l = Vec::with_capacity(frames);
        let mut st_r = Vec::with_capacity(frames);

        for i in 0..frames {
            let t = i as f64 / fs;
            let env = 0.4 + 0.6 * (-((i % (sr as usize / 2)) as f64 / fs) / 0.08).exp();
            mono.push((env * 0.25 * (2.0 * PI * 110.0 * t).sin()) as f32);
            st_l.push(
                (env
                    * (0.30 * (2.0 * PI * 330.0 * t).sin()
                        + 0.12 * (2.0 * PI * 1_100.0 * t).sin())) as f32,
            );
            st_r.push(
                (env
                    * (0.28 * (2.0 * PI * 440.0 * t).sin()
                        - 0.10 * (2.0 * PI * 1_320.0 * t).sin())) as f32,
            );
        }

        MultitrackSession {
            source_path: PathBuf::from("test_session"),
            source_kind: SourceKind::StemDirectory,
            name: "test_session".to_owned(),
            metadata: SessionMetadata {
                sample_rate: sr,
                bit_depth: 24,
                num_frames: frames,
                bpm_acid: None,
                bpm_detected: None,
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks: vec![
                StemTrack {
                    track_index: 1,
                    source_channels: (1, 1),
                    name: "Bass".to_owned(),
                    audio: StemChannels::Mono(mono),
                    is_silent: false,
                },
                StemTrack {
                    track_index: 2,
                    source_channels: (2, 3),
                    name: "Keys".to_owned(),
                    audio: StemChannels::Stereo([st_l, st_r]),
                    is_silent: false,
                },
            ],
        }
    }

    fn make_resolved_config(flavor: FlavorEngine) -> ResolvedConfig {
        ResolvedConfig {
            flavor_name: flavor.id().to_owned(),
            flavor_engine: flavor,
            setup_name: None,
            macros: MacroSettings::default(),
            auto_gain_target_dbfs: -18.0,
            auto_trim_mode: crate::config::AutoTrimMode::Linked,
            subsonic_hpf_hz: 35.0,
            tame_crest_threshold_db: 16.0,
            include_silent_tracks: false,
            tracks: BTreeMap::new(),
            export: ExportConfig::default(),
            metadata: ResolvedMetadataConfig {
                title: None,
                artist: None,
                album: None,
                bpm: None,
                comment_prefix: None,
                preserve_riff_chunks: true,
            },
            ui: UiConfig::default(),
        }
    }

    #[test]
    fn live_channel_strip_smooth_trim_pan_tame_and_strict_solo_mute_silence() {
        let sr = 48_000u32;
        let init = LiveTrackParams::default();
        let mut strip = LiveChannelStrip::new(1, false, 0.0, false, sr, 35.0, init, false);

        let mut prev_l = 0.0_f32;
        let mut prev_r = 0.0_f32;
        let mut max_toggle_delta = 0.0_f32;

        // Sweep TRIM, PAN, and toggle TAME mid-stream with zero discontinuities.
        for i in 0..9_600 {
            let t = i as f64 / f64::from(sr);
            let x = (0.75 * (2.0 * PI * 440.0 * t).sin()) as f32;
            let params = LiveTrackParams {
                trim_db: if i < 2_400 { 0.0 } else { 6.0 },
                pan: if i < 4_800 { 0.0 } else { 0.75 },
                tame: (3_200..6_400).contains(&i),
                mute: false,
                solo: true,
                polarity_invert: false,
                rumble_cut: false,
            };
            let (yl, yr) = strip.process_mono(x, &params, true);
            assert!(yl.is_finite() && yr.is_finite());

            if i == 3_200 || i == 6_400 {
                max_toggle_delta = max_toggle_delta.max((yl - prev_l).abs()).max((yr - prev_r).abs());
            }
            prev_l = yl;
            prev_r = yr;
        }
        assert!(
            max_toggle_delta < 0.15,
            "toggling TAME produced step discontinuity: {max_toggle_delta}"
        );
        assert!(strip.current_peak().is_finite() && strip.current_peak() > 0.05);

        // Strict solo+mute silence: muting the only soloed track MUST produce exact silence,
        // never unmuting non-soloed stems.
        let muted_solo = LiveTrackParams {
            trim_db: 0.0,
            pan: 0.0,
            tame: true,
            mute: true,
            solo: true,
            polarity_invert: false,
            rumble_cut: false,
        };
        let mut last = (1.0_f32, 1.0_f32);
        for i in 0..12_000 {
            let t = i as f64 / f64::from(sr);
            let x = (0.5 * (2.0 * PI * 220.0 * t).sin()) as f32;
            last = strip.process_mono(x, &muted_solo, true);
            assert!(last.0.is_finite() && last.1.is_finite());
        }
        assert_eq!(last.0.to_bits(), 0.0_f32.to_bits());
        assert_eq!(last.1.to_bits(), 0.0_f32.to_bits());

        // Non-soloed stem when `any_solo == true` must also reach exact zero.
        let mut other = LiveChannelStrip::new(2, true, 0.0, false, sr, 35.0, init, true);
        let unsoloed = LiveTrackParams {
            solo: false,
            mute: false,
            ..init
        };
        let mut other_out = (1.0_f32, 1.0_f32);
        for i in 0..12_000 {
            let t = i as f64 / f64::from(sr);
            let s = (0.4 * (2.0 * PI * 330.0 * t).sin()) as f32;
            other_out = other.process_stereo(s, s, &unsoloed, true);
        }
        assert_eq!(other_out.0.to_bits(), 0.0_f32.to_bits());
        assert_eq!(other_out.1.to_bits(), 0.0_f32.to_bits());
    }

    #[test]
    fn live_calibration_ignores_solo_and_computes_static_makeup_near_target_lufs() {
        let sr = 48_000u32;
        let session = make_two_track_session(sr, 3);
        let analysis = analyze_session(&session, -18.0, 16.0);

        let base_tracks = BTreeMap::new();
        let cal_base = compute_live_calibration(
            &session,
            &analysis,
            &base_tracks,
            35.0,
            DEFAULT_TARGET_LUFS,
            true,
        );

        let mut solo_tracks = BTreeMap::new();
        solo_tracks.insert(
            1,
            ResolvedTrackConfig {
                solo: true,
                ..ResolvedTrackConfig::new(1)
            },
        );
        let cal_solo_ignored = compute_live_calibration(
            &session,
            &analysis,
            &solo_tracks,
            35.0,
            DEFAULT_TARGET_LUFS,
            true,
        );
        assert_eq!(cal_base, cal_solo_ignored);

        let cal_solo_applied = compute_live_calibration(
            &session,
            &analysis,
            &solo_tracks,
            35.0,
            DEFAULT_TARGET_LUFS,
            false,
        );
        assert_ne!(
            cal_base.sum_metrics.integrated_lufs,
            cal_solo_applied.sum_metrics.integrated_lufs
        );

        // Verify chunked streaming matches offline precondition + measure_stereo_sum_metrics.
        let mut mute_tracks = BTreeMap::new();
        mute_tracks.insert(
            1,
            ResolvedTrackConfig {
                mute: true,
                trim_db: -3.0,
                ..ResolvedTrackConfig::new(1)
            },
        );
        let cal_muted = compute_live_calibration(
            &session,
            &analysis,
            &mute_tracks,
            35.0,
            DEFAULT_TARGET_LUFS,
            true,
        );

        let stems = precondition_stems_parallel(&session.tracks, &analysis.stems, &mute_tracks, sr, 35.0);
        assert_eq!(stems.len(), 1);
        let StemChannels::Stereo([ref l, ref r]) = stems[0].audio else {
            panic!("expected stereo stem 2");
        };
        let offline_metrics = measure_stereo_sum_metrics(l, r, sr);
        assert!((cal_muted.sum_metrics.integrated_lufs - offline_metrics.integrated_lufs).abs() < 1e-4);
        assert!((cal_muted.sum_metrics.peak_dbfs - offline_metrics.peak_dbfs).abs() < 1e-4);
        assert!(
            (cal_muted.sum_metrics.crest_factor_db - offline_metrics.crest_factor_db).abs() < 1e-4
        );

        // Static preview makeup aligns each flavor near -14.0 LUFS.
        for engine in FlavorEngine::all() {
            let idx = flavor_engine_index(engine);
            let post_cal_lufs =
                cal_base.sum_metrics.integrated_lufs + cal_base.auto_cal_db[idx] + cal_base.preview_makeup_db[idx];
            assert!(
                (post_cal_lufs - DEFAULT_TARGET_LUFS).abs() <= 0.1,
                "{}: expected ~{DEFAULT_TARGET_LUFS} LUFS, got {post_cal_lufs}",
                engine.id()
            );
        }
    }

    #[test]
    fn preview_dsp_graph_flavor_crossfade_and_seek_are_click_free() {
        let sr = 48_000u32;
        let session = make_two_track_session(sr, 3);
        let analysis = analyze_session(&session, -18.0, 16.0);
        let cal = compute_live_calibration(
            &session,
            &analysis,
            &BTreeMap::new(),
            35.0,
            DEFAULT_TARGET_LUFS,
            true,
        );
        let cfg = make_resolved_config(FlavorEngine::Swiss71);
        let mut graph =
            PreviewDspGraph::from_resolved_config(&session, &analysis, cal, &cfg, LOSSLESS_CEILING_DBTP, 0);

        let track_params = vec![LiveTrackParams::default(); session.tracks.len()];
        graph.set_playing(true);
        assert!(graph.is_playing());

        let engines = FlavorEngine::all();
        let mut prev_out = (0.0_f32, 0.0_f32);
        let mut max_slew = 0.0_f32;

        for i in 0..16_000 {
            if i == 5_000 {
                graph.request_seek(48_000);
            }
            if i == 10_000 {
                graph.set_loop_range(Some((48_000, 60_000)));
            }
            if i == 14_000 {
                graph.set_playing(false);
            }
            let engine = engines[(i / 2_000) % engines.len()];
            let frame_params = LivePreviewFrameParams {
                mode: UiMode::Master,
                flavor: engine,
                macros: MacroSettings::default(),
                bypass: if (i / 3_500) % 2 == 1 {
                    BypassMode::Matched
                } else {
                    BypassMode::Off
                },
                ceiling_dbtp: LOSSLESS_CEILING_DBTP,
                monitor_gain_db: 0.0,
                monitor_mono: false,
                tracks: &track_params,
            };
            let (ol, or) = graph.process_session_frame(&session, &frame_params);
            assert!(ol.is_finite() && or.is_finite(), "non-finite output at frame {i}");
            assert!(graph.vu_gr_db().is_finite() && graph.vu_gr_db() >= 0.0);
            assert!(graph.limiter_gr_db().is_finite() && graph.limiter_gr_db() >= 0.0);
            let (pl, pr) = graph.out_peaks();
            assert!(pl.is_finite() && pr.is_finite() && pl >= 0.0 && pr >= 0.0);
            assert_eq!(graph.stem_peaks().len(), session.tracks.len());

            if i > 0 {
                max_slew = max_slew.max((ol - prev_out.0).abs()).max((or - prev_out.1).abs());
            }
            prev_out = (ol, or);
        }

        assert!(!graph.is_playing());
        assert!(
            max_slew < 0.25,
            "unexpected click/step spike across flavor crossfade/seek/pause: max_slew={max_slew}"
        );
        // After 2000 frames paused (> 8 ms), playhead must remain frozen and output exact 0.0.
        let frozen_pos = graph.playhead_frame();
        let idle = graph.process_session_frame(&session, &LivePreviewFrameParams::default());
        assert_eq!(idle, (0.0, 0.0));
        assert_eq!(graph.playhead_frame(), frozen_pos);
    }

    #[test]
    fn stereo_cubic_resampler_preserves_pitch_across_44100_48000_96000() {
        fn dft_mag(buf: &[f32], freq_hz: f64, sr: u32) -> f64 {
            let omega = 2.0 * PI * freq_hz / f64::from(sr);
            let mut re = 0.0_f64;
            let mut im = 0.0_f64;
            for (i, &s) in buf.iter().enumerate() {
                let ph = omega * i as f64;
                let x = f64::from(s);
                re += x * ph.cos();
                im -= x * ph.sin();
            }
            2.0 * (re * re + im * im).sqrt() / buf.len().max(1) as f64
        }

        // Exact rate match is strictly bypassed.
        let mut passthrough = StereoCubicResampler::new(48_000, 48_000);
        assert!(passthrough.is_bypassed());
        let mut counter = 0.0_f32;
        let sample = passthrough.next_frame(|| {
            counter += 1.0;
            (counter, -counter)
        });
        assert_eq!(sample, (1.0, -1.0));

        // 44.1 -> 48 kHz and 96 -> 48 kHz pitch & unity-gain preservation.
        for (in_sr, out_sr) in [(44_100_u32, 48_000_u32), (96_000_u32, 48_000_u32)] {
            let mut rs = StereoCubicResampler::new(in_sr, out_sr);
            assert!(!rs.is_bypassed());

            let freq = 1_000.0_f64;
            let mut in_idx = 0usize;
            let mut out_l = Vec::with_capacity(out_sr as usize);
            let mut out_r = Vec::with_capacity(out_sr as usize);

            for _ in 0..out_sr {
                let (l, r) = rs.next_frame(|| {
                    let t = in_idx as f64 / f64::from(in_sr);
                    in_idx += 1;
                    let s = (2.0 * PI * freq * t).sin();
                    ((0.5 * s) as f32, (0.25 * s) as f32)
                });
                out_l.push(l);
                out_r.push(r);
            }

            let analysis_l = &out_l[64..];
            let analysis_r = &out_r[64..];
            let mag_target_l = dft_mag(analysis_l, 1_000.0, out_sr);
            let mag_target_r = dft_mag(analysis_r, 1_000.0, out_sr);
            let mag_low = dft_mag(analysis_l, 995.0, out_sr);
            let mag_high = dft_mag(analysis_l, 1_005.0, out_sr);

            assert!(
                mag_target_l > mag_low * 10.0 && mag_target_l > mag_high * 10.0,
                "{in_sr}->{out_sr}: DFT peak drifted from 1000 Hz (at1k={mag_target_l}, low={mag_low}, high={mag_high})"
            );
            let err_db_l = (20.0 * (mag_target_l / 0.5).log10()).abs();
            let err_db_r = (20.0 * (mag_target_r / 0.25).log10()).abs();
            assert!(
                err_db_l < 0.1 && err_db_r < 0.1,
                "{in_sr}->{out_sr}: gain error > 0.1 dB (L={err_db_l:.4} dB, R={err_db_r:.4} dB)"
            );
        }
    }

    #[test]
    fn waveform_overview_raw_and_cancellable_processed() {
        let sr = 48_000u32;
        let session = make_two_track_session(sr, 2);
        let analysis = analyze_session(&session, -18.0, 16.0);
        let cal = compute_live_calibration(
            &session,
            &analysis,
            &BTreeMap::new(),
            35.0,
            DEFAULT_TARGET_LUFS,
            true,
        );
        let cfg = make_resolved_config(FlavorEngine::Tube60);

        let raw = compute_raw_waveform_overview(&session, 120);
        assert_eq!(raw.bins.len(), 120);
        assert_eq!(raw.total_frames, session.metadata.num_frames);
        assert_eq!(raw.sample_rate, sr);
        assert!(raw
            .bins
            .iter()
            .all(|b| b.min.is_finite() && b.max.is_finite() && b.rms.is_finite() && b.min <= b.max && b.rms >= 0.0));
        assert!(raw.bins.iter().any(|b| b.max > 0.05 && b.rms > 0.01));

        let cancel_false = AtomicBool::new(false);
        let processed = compute_processed_waveform_overview(
            &session,
            &analysis,
            &cal,
            &cfg,
            LOSSLESS_CEILING_DBTP,
            120,
            &cancel_false,
        )
        .expect("uncancelled processed overview should succeed");
        assert_eq!(processed.bins.len(), 120);
        assert_eq!(processed.total_frames, session.metadata.num_frames);
        assert!(processed
            .bins
            .iter()
            .all(|b| b.min.is_finite() && b.max.is_finite() && b.rms.is_finite() && b.min <= b.max && b.max <= 1.0));

        let cancel_true = AtomicBool::new(true);
        let cancelled = compute_processed_waveform_overview(
            &session,
            &analysis,
            &cal,
            &cfg,
            LOSSLESS_CEILING_DBTP,
            120,
            &cancel_true,
        );
        assert!(cancelled.is_none());

        // Streaming callback emits contiguous non-overlapping chunks matching full overview.
        let mut stitched_bins = Vec::new();
        let mut stitched_left = Vec::new();
        let mut stitched_right = Vec::new();
        let mut expected_start = 0usize;
        let streamed = compute_processed_waveform_overview_streaming(
            &session,
            &analysis,
            &cal,
            &cfg,
            LOSSLESS_CEILING_DBTP,
            120,
            &cancel_false,
            |start, b, l, r| {
                assert_eq!(start, expected_start);
                assert_eq!(b.len(), l.len());
                assert_eq!(b.len(), r.len());
                expected_start += b.len();
                stitched_bins.extend_from_slice(b);
                stitched_left.extend_from_slice(l);
                stitched_right.extend_from_slice(r);
            },
        )
        .expect("streamed overview");
        assert_eq!(expected_start, 120);
        assert_eq!(stitched_bins, processed.bins);
        assert_eq!(stitched_left, processed.left_bins);
        assert_eq!(stitched_right, processed.right_bins);
        assert_eq!(streamed, processed);

        let mut cancelled_chunks = 0usize;
        let cancelled_stream = compute_processed_waveform_overview_streaming(
            &session,
            &analysis,
            &cal,
            &cfg,
            LOSSLESS_CEILING_DBTP,
            120,
            &cancel_true,
            |_, _, _, _| {
                cancelled_chunks += 1;
            },
        );
        assert!(cancelled_stream.is_none());
        assert_eq!(cancelled_chunks, 0);
    }

    #[test]
    fn stereo_peaks_and_split_waveform_bins_isolate_hard_left_panned_stem() {
        let sr = 48_000u32;
        let frames = sr as usize;
        let fs = f64::from(sr);
        let mono_src: Vec<f32> = (0..frames)
            .map(|i| (0.5 * (2.0 * PI * 440.0 * (i as f64 / fs)).sin()) as f32)
            .collect();
        let st_l = mono_src.clone();
        let st_r = vec![0.0_f32; frames];

        let left_only_session = MultitrackSession {
            source_path: PathBuf::from("test_left_only"),
            source_kind: SourceKind::StemDirectory,
            name: "test_left_only".to_owned(),
            metadata: SessionMetadata {
                sample_rate: sr,
                bit_depth: 24,
                num_frames: frames,
                bpm_acid: None,
                bpm_detected: None,
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks: vec![StemTrack {
                track_index: 1,
                source_channels: (1, 2),
                name: "LeftOnly".to_owned(),
                audio: StemChannels::Stereo([st_l, st_r]),
                is_silent: false,
            }],
        };

        let raw_left = compute_raw_waveform_overview(&left_only_session, 64);
        assert_eq!(raw_left.left_bins.len(), 64);
        assert_eq!(raw_left.right_bins.len(), 64);
        assert!(raw_left.left_bins.iter().any(|b| b.max > 0.3 && b.rms > 0.2));
        assert!(raw_left
            .right_bins
            .iter()
            .all(|b| b.max.abs() < 1e-6 && b.min.abs() < 1e-6 && b.rms < 1e-6));

        // Now test a mono stem panned hard left (-1.0) through LiveChannelStrip, PreviewDspGraph,
        // and compute_processed_waveform_overview.
        let mono_session = MultitrackSession {
            source_path: PathBuf::from("test_pan_left"),
            source_kind: SourceKind::StemDirectory,
            name: "test_pan_left".to_owned(),
            metadata: left_only_session.metadata.clone(),
            tracks: vec![StemTrack {
                track_index: 1,
                source_channels: (1, 1),
                name: "MonoLeft".to_owned(),
                audio: StemChannels::Mono(mono_src),
                is_silent: false,
            }],
        };
        let analysis = analyze_session(&mono_session, -18.0, 16.0);
        let mut cfg = make_resolved_config(FlavorEngine::Swiss71);
        cfg.macros.width = 1.0;
        cfg.tracks.insert(
            1,
            ResolvedTrackConfig {
                pan: -1.0,
                ..ResolvedTrackConfig::new(1)
            },
        );
        let cal = compute_live_calibration(
            &mono_session,
            &analysis,
            &cfg.tracks,
            35.0,
            DEFAULT_TARGET_LUFS,
            true,
        );

        let hard_left = LiveTrackParams {
            pan: -1.0,
            ..LiveTrackParams::default()
        };
        let mut strip = LiveChannelStrip::new(1, false, 0.0, false, sr, 35.0, hard_left, false);
        for i in 0..4_800 {
            let t = i as f64 / fs;
            let s = (0.5 * (2.0 * PI * 440.0 * t).sin()) as f32;
            let _ = strip.process_mono(s, &hard_left, false);
        }
        let (pl, pr) = strip.current_peaks();
        assert!(pl > 0.25, "expected strong left strip peak, got {pl}");
        assert!(pr < 1e-6, "expected near-zero right strip peak, got {pr}");
        assert!((strip.current_peak() - pl).abs() < 1e-6);

        let mut graph = PreviewDspGraph::from_resolved_config(
            &mono_session,
            &analysis,
            cal,
            &cfg,
            LOSSLESS_CEILING_DBTP,
            0,
        );
        graph.set_playing(true);
        let frame_params = LivePreviewFrameParams {
            mode: UiMode::Master,
            flavor: FlavorEngine::Swiss71,
            macros: cfg.macros,
            bypass: BypassMode::Off,
            ceiling_dbtp: LOSSLESS_CEILING_DBTP,
            monitor_gain_db: 0.0,
            monitor_mono: false,
            tracks: &[hard_left],
        };
        for _ in 0..4_800 {
            let _ = graph.process_session_frame(&mono_session, &frame_params);
        }
        let snap = graph.telemetry_snapshot();
        let (snap_l, snap_r) = snap.stem_peaks_stereo();
        assert_eq!(snap_l.len(), 1);
        assert_eq!(snap_r.len(), 1);
        assert!(snap_l[0] > 0.10, "expected graph left stem peak > 0.10, got {}", snap_l[0]);
        assert!(snap_r[0] < 1e-6, "expected graph right stem peak near zero, got {}", snap_r[0]);

        let cancel_false = AtomicBool::new(false);
        let processed = compute_processed_waveform_overview(
            &mono_session,
            &analysis,
            &cal,
            &cfg,
            LOSSLESS_CEILING_DBTP,
            64,
            &cancel_false,
        )
        .expect("processed waveform overview");
        assert_eq!(processed.left_bins.len(), 64);
        assert_eq!(processed.right_bins.len(), 64);
        let left_rms_max = processed
            .left_bins
            .iter()
            .map(|b| b.rms)
            .fold(0.0_f32, f32::max);
        let right_rms_max = processed
            .right_bins
            .iter()
            .map(|b| b.rms)
            .fold(0.0_f32, f32::max);
        assert!(
            left_rms_max > 0.15 && right_rms_max < 0.02 && left_rms_max > right_rms_max * 20.0,
            "expected left_bins active and right_bins near zero (L={left_rms_max}, R={right_rms_max})"
        );
    }

    #[test]
    fn bypass_starts_and_resumes_on_the_selected_path() {
        let sr = 48_000;
        let session = make_two_track_session(sr, 1);
        let analysis = analyze_session(&session, -18.0, 16.0);
        let tracks = vec![LiveTrackParams::default(); session.tracks.len()];
        let raw = LivePreviewFrameParams {
            mode: UiMode::Master,
            bypass: BypassMode::Raw,
            tracks: &tracks,
            ..Default::default()
        };
        let player = LivePreviewFrameParams { mode: UiMode::Player, ..raw };
        let flavor = LivePreviewFrameParams { bypass: BypassMode::Off, ..raw };
        let matched = LivePreviewFrameParams { bypass: BypassMode::Matched, ..raw };
        let build = |frame| {
            PreviewDspGraph::new(
                &session, &analysis, LiveCalibrationTable::default(), 35.0,
                raw.flavor, raw.macros, &tracks, raw.ceiling_dbtp, frame,
            )
        };

        // A new MASTER graph can start without receiving a single idle callback.
        for frame in [0, 12_000] {
            let mut graph = build(frame);
            let mut reference = build(frame);
            reference.mode_xfade.reset(UiMode::Player);
            reference.master_branch_active = false;
            graph.set_playing(true);
            reference.set_playing(true);
            for _ in 0..1200 {
                assert_eq!(
                    graph.process_session_frame(&session, &raw),
                    reference.process_session_frame(&session, &player),
                );
            }
        }

        // Both graphs keep the same wet and dry history. Only the monitored path differs.
        for (before, after) in [(flavor, raw), (raw, flavor), (raw, matched), (flavor, player)] {
            let mut graph = build(0);
            let mut reference = build(0);
            for (playing, frames) in [(true, 12_000), (false, 600)] {
                graph.set_playing(playing);
                reference.set_playing(playing);
                for _ in 0..frames {
                    graph.process_session_frame(&session, &before);
                    reference.process_session_frame(&session, &after);
                }
            }
            assert_eq!(graph.transport_fade, 0.0);
            // Compare against a settled reference with no pre-pause samples queued.
            reference.limiter.reset();
            graph.set_playing(true);
            reference.set_playing(true);
            for _ in 0..1200 {
                assert_eq!(
                    graph.process_session_frame(&session, &after),
                    reference.process_session_frame(&session, &after),
                );
            }
            if after.mode == UiMode::Master {
                assert_eq!(
                    graph.ab_bypass.current_match_gain(),
                    reference.ab_bypass.current_match_gain()
                );
            }
        }
    }

    #[test]
    fn player_raw_transitions_and_reversals_match_uninterrupted_player() {
        let sr = 48_000;
        let session = make_two_track_session(sr, 1);
        let analysis = analyze_session(&session, -18.0, 16.0);
        let tracks = vec![LiveTrackParams::default(); session.tracks.len()];
        let player = LivePreviewFrameParams {
            mode: UiMode::Player,
            bypass: BypassMode::Raw,
            tracks: &tracks,
            ..Default::default()
        };
        let start = || {
            let mut graph = PreviewDspGraph::new(
                &session, &analysis, LiveCalibrationTable::default(), 35.0,
                player.flavor, player.macros, &tracks, player.ceiling_dbtp, 0,
            );
            graph.mode_xfade.reset(UiMode::Player);
            graph.master_branch_active = false;
            graph.set_playing(true);
            graph
        };
        let mut graph = start();
        let mut reference = start();
        let mut peak = 0.0_f32;
        for (mode, frames) in [
            (UiMode::Player, 1200),
            (UiMode::Master, 1200),
            (UiMode::Player, 360),
            (UiMode::Master, 1200),
            (UiMode::Player, 1200),
        ] {
            let params = LivePreviewFrameParams { mode, ..player };
            for _ in 0..frames {
                let expected = reference.process_session_frame(&session, &player);
                let actual = graph.process_session_frame(&session, &params);
                peak = peak.max(actual.0.abs()).max(actual.1.abs());
                assert_eq!(actual, expected);
                assert_eq!(graph.limiter_gr_db(), 0.0);
            }
            assert_eq!(graph.master_branch_active, mode == UiMode::Master || frames == 360);
        }
        assert!(peak > 0.0);
    }

    #[test]
    fn bypass_changes_during_mode_fade_are_continuous() {
        let mut fade = ModeCrossfader::new(48_000, UiMode::Player);
        let mut bypass = LoudnessMatchedBypass::new(48_000, BypassMode::Raw);
        let dry = (0.2, -0.2);
        let mut prev = dry;
        for i in 0..1440 {
            fade.step_toward(if i < 720 { UiMode::Master } else { UiMode::Player });
            let mode = match i {
                300..450 => BypassMode::Off,
                950..1080 => BypassMode::Matched,
                _ => BypassMode::Raw,
            };
            let master = bypass.process_stereo(dry.0, dry.1, 0.4, -0.4, mode);
            let out = fade.mix_with_raw(dry, master, bypass.raw_mix());
            assert!((out.0 - prev.0).abs() < 0.005 && (out.1 - prev.1).abs() < 0.005);
            prev = out;
        }
    }

    #[test]
    fn mode_crossfader_transitions_and_mid_fade_reversal_are_click_free() {
        let sr = 48_000_u32;
        let session = make_two_track_session(sr, 1);
        let analysis = analyze_session(&session, -18.0, 16.0);
        let cfg = make_resolved_config(FlavorEngine::Tube60);
        let cal = compute_live_calibration(
            &session,
            &analysis,
            &cfg.tracks,
            35.0,
            DEFAULT_TARGET_LUFS,
            true,
        );
        let tracks = vec![LiveTrackParams::default(); session.tracks.len()];

        let mut graph = PreviewDspGraph::new(
            &session,
            &analysis,
            cal,
            35.0,
            FlavorEngine::Tube60,
            MacroSettings {
                drive: 0.85,
                glue: 0.75,
                tone: 0.4,
                width: 1.3,
            },
            &tracks,
            LOSSLESS_CEILING_DBTP,
            0,
        );
        graph.mode_xfade.reset(UiMode::Player);
        graph.master_branch_active = false;
        graph.set_playing(true);

        let player_params = LivePreviewFrameParams {
            mode: UiMode::Player,
            flavor: FlavorEngine::Tube60,
            macros: MacroSettings {
                drive: 0.85,
                glue: 0.75,
                tone: 0.4,
                width: 1.3,
            },
            tracks: &tracks,
            ..Default::default()
        };
        let mut master_params = player_params;
        master_params.mode = UiMode::Master;

        // Warm up in steady PLAYER mode.
        let mut prev_l = 0.0_f32;
        let mut prev_r = 0.0_f32;
        for _ in 0..1_200 {
            let (l, r) = graph.process_session_frame(&session, &player_params);
            prev_l = l;
            prev_r = r;
        }
        assert!(!graph.master_branch_active);
        assert_eq!(graph.vu_gr_db(), 0.0);

        // PLAYER -> MASTER transition (15 ms = 720 samples).
        let mut max_delta = 0.0_f32;
        for _ in 0..1_000 {
            let (l, r) = graph.process_session_frame(&session, &master_params);
            max_delta = max_delta.max((l - prev_l).abs()).max((r - prev_r).abs());
            prev_l = l;
            prev_r = r;
        }
        assert!(graph.master_branch_active);
        assert!(
            max_delta < 0.25,
            "PLAYER->MASTER discontinuity too large: max_delta={max_delta}"
        );

        // MASTER -> PLAYER then mid-fade reversal at < 5 ms (180 samples < 720).
        max_delta = 0.0;
        for i in 0..1_000 {
            let p = if i < 180 {
                &player_params
            } else {
                &master_params
            };
            let (l, r) = graph.process_session_frame(&session, p);
            max_delta = max_delta.max((l - prev_l).abs()).max((r - prev_r).abs());
            prev_l = l;
            prev_r = r;
        }
        assert!(graph.master_branch_active);
        assert!(
            max_delta < 0.25,
            "mid-fade reversal discontinuity too large: max_delta={max_delta}"
        );

        // Complete MASTER -> PLAYER fade-out.
        for _ in 0..1_200 {
            let _ = graph.process_session_frame(&session, &player_params);
        }
        assert!(!graph.master_branch_active);
        assert_eq!(graph.vu_gr_db(), 0.0);
    }

    #[test]
    fn player_mode_limits_eight_hot_stems_and_reports_zero_gr() {
        use crate::ingest::{SessionMetadata, SourceKind, StemTrack};
        use std::path::PathBuf;

        let sr = 48_000_u32;
        let len = 4_800_usize;
        let tracks: Vec<StemTrack> = (1..=8)
            .map(|idx| {
                let sig: Vec<f32> = (0..len)
                    .map(|i| {
                        0.85 * (2.0 * std::f32::consts::PI * (110.0 * idx as f32) * i as f32
                            / sr as f32)
                            .sin()
                    })
                    .collect();
                StemTrack {
                    track_index: idx,
                    source_channels: (idx - 1, idx - 1),
                    name: format!("T{idx}"),
                    audio: StemChannels::Mono(sig),
                    is_silent: false,
                }
            })
            .collect();
        let session = MultitrackSession {
            source_path: PathBuf::from("hot.wav"),
            source_kind: SourceKind::WavFile,
            name: "hot".to_string(),
            metadata: SessionMetadata {
                sample_rate: sr,
                bit_depth: 24,
                num_frames: len,
                bpm_acid: None,
                bpm_detected: None,
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks,
        };
        let analysis = SessionAnalysis {
            stems: (1..=8)
                .map(|idx| StemAnalysis {
                    track_index: idx,
                    is_silent: false,
                    gated_rms_dbfs: -12.0,
                    peak_linear: 0.85,
                    peak_dbfs: -1.4,
                    crest_factor_db: 10.6,
                    integrated_lufs: -12.0,
                    auto_trim_db: 0.0,
                    auto_tame_recommended: false,
                })
                .collect(),
            raw_sum_lufs: -6.0,
            raw_sum_rms_dbfs: -6.0,
            raw_sum_peak_dbfs: 6.0,
            raw_sum_crest_factor_db: 12.0,
            top_energy_timestamps_sec: Vec::new(),
            sum_rms_envelope_dbfs: Vec::new(),
        };
        let cal = LiveCalibrationTable::default();
        let track_params = vec![LiveTrackParams::default(); 8];
        let mut graph = PreviewDspGraph::new(
            &session,
            &analysis,
            cal,
            35.0,
            FlavorEngine::VcaBus,
            MacroSettings {
                drive: 1.0,
                glue: 1.0,
                tone: 0.0,
                width: 1.0,
            },
            &track_params,
            -0.5, // Even if MASTER ceiling is higher, PLAYER enforces -1.0 dBTP.
            0,
        );
        graph.mode_xfade.reset(UiMode::Player);
        graph.master_branch_active = false;
        graph.set_playing(true);

        let params = LivePreviewFrameParams {
            mode: UiMode::Player,
            flavor: FlavorEngine::VcaBus,
            macros: MacroSettings {
                drive: 1.0,
                glue: 1.0,
                tone: 0.0,
                width: 1.0,
            },
            ceiling_dbtp: -0.5,
            monitor_gain_db: 0.0,
            tracks: &track_params,
            ..Default::default()
        };

        let ceiling_lin = db_to_lin_f32(LOSSLESS_CEILING_DBTP) + 0.01;
        let mut peak = 0.0_f32;
        for _ in 0..len {
            let (l, r) = graph.process_session_frame(&session, &params);
            peak = peak.max(l.abs()).max(r.abs());
        }
        assert!(
            peak <= ceiling_lin,
            "8 hot stems in PLAYER exceeded -1.0 dBTP ceiling: peak={peak}, ceil={ceiling_lin}"
        );
        assert_eq!(graph.vu_gr_db(), 0.0);
        assert!(!graph.master_branch_active);
    }

    #[test]
    fn polarity_invert_and_rumble_cut_match_offline_preconditioner() {
        let sr = 48_000;
        let len = 4_800;
        // 50 Hz sine: passes through 35 Hz HPF with minimal attenuation, heavily attenuated by 100 Hz HPF.
        let mut norm_cond = ChannelPreconditioner::new(sr, 35.0, 0.0, false, 0.0, false, false);
        let mut inv_cond = ChannelPreconditioner::new(sr, 35.0, 0.0, false, 0.0, true, false);
        let mut hpf_cond = ChannelPreconditioner::new(sr, 35.0, 0.0, false, 0.0, false, true);

        let mut norm_rms = 0.0_f64;
        let mut hpf_rms = 0.0_f64;
        for i in 0..len {
            let x = (0.5 * (2.0 * std::f64::consts::PI * 50.0 * i as f64 / f64::from(sr)).sin()) as f32;
            let n = norm_cond.process_mono_sample(x);
            let inv = inv_cond.process_mono_sample(x);
            assert!((n + inv).abs() < 1e-6, "polarity invert must negate sample");
            let h = hpf_cond.process_mono_sample(x);
            if i >= 2_400 {
                norm_rms += f64::from(n * n);
                hpf_rms += f64::from(h * h);
            }
        }
        assert!(
            hpf_rms < norm_rms * 0.1,
            "100 Hz rumble cut should strongly attenuate 50 Hz: hpf_rms={hpf_rms}, norm_rms={norm_rms}"
        );

        // Live stereo strip with polarity_invert negates both L and R identically.
        let mut strip_norm = LiveChannelStrip::new(
            1,
            true,
            0.0,
            false,
            sr,
            35.0,
            LiveTrackParams::default(),
            false,
        );
        let inv_params = LiveTrackParams {
            polarity_invert: true,
            ..LiveTrackParams::default()
        };
        let mut strip_inv = LiveChannelStrip::new(1, true, 0.0, false, sr, 35.0, inv_params, false);
        for i in 0..256 {
            let l = (0.3 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / f64::from(sr)).sin()) as f32;
            let r = (0.2 * (2.0 * std::f64::consts::PI * 660.0 * i as f64 / f64::from(sr)).sin()) as f32;
            let (nl, nr) = strip_norm.process_stereo(l, r, &LiveTrackParams::default(), false);
            let (il, ir) = strip_inv.process_stereo(l, r, &inv_params, false);
            assert!((nl + il).abs() < 1e-6 && (nr + ir).abs() < 1e-6);
        }
    }

    #[test]
    fn monitor_mono_folds_stereo_down_post_limiter() {
        let sr = 48_000;
        let len = 16_000;
        let mut left = vec![0.0_f32; len];
        let mut right = vec![0.0_f32; len];
        for i in 0..len {
            let t = i as f64 / f64::from(sr);
            left[i] = (0.4 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) as f32;
            right[i] = -left[i]; // anti-phase L/R cancels to ~0 under Mono Check
        }
        let session = MultitrackSession {
            source_path: PathBuf::from("mono_check_test"),
            source_kind: SourceKind::WavFile,
            name: "mono_check_test".to_owned(),
            metadata: SessionMetadata {
                sample_rate: sr,
                bit_depth: 24,
                num_frames: len,
                bpm_acid: None,
                bpm_detected: None,
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks: vec![StemTrack {
                track_index: 1,
                source_channels: (0, 1),
                name: "AntiPhase".to_owned(),
                audio: StemChannels::Stereo([left, right]),
                is_silent: false,
            }],
        };
        let analysis = SessionAnalysis {
            stems: vec![StemAnalysis {
                track_index: 1,
                is_silent: false,
                gated_rms_dbfs: -12.0,
                peak_linear: 0.4,
                peak_dbfs: -8.0,
                crest_factor_db: 4.0,
                integrated_lufs: -12.0,
                auto_trim_db: 0.0,
                auto_tame_recommended: false,
            }],
            raw_sum_lufs: -12.0,
            raw_sum_rms_dbfs: -12.0,
            raw_sum_peak_dbfs: -8.0,
            raw_sum_crest_factor_db: 4.0,
            top_energy_timestamps_sec: Vec::new(),
            sum_rms_envelope_dbfs: Vec::new(),
        };
        let track_params = vec![LiveTrackParams::default()];
        let mut graph = PreviewDspGraph::new(
            &session,
            &analysis,
            LiveCalibrationTable::default(),
            35.0,
            FlavorEngine::Swiss71,
            MacroSettings::default(),
            &track_params,
            LOSSLESS_CEILING_DBTP,
            0,
        );
        graph.mode_xfade.reset(UiMode::Player);
        graph.master_branch_active = false;
        graph.set_playing(true);
        let params = LivePreviewFrameParams {
            mode: UiMode::Player,
            monitor_mono: true,
            tracks: &track_params,
            ..Default::default()
        };
        let mut peak = 0.0_f32;
        for _ in 0..4_800 {
            let (ol, or) = graph.process_session_frame(&session, &params);
            peak = peak.max(ol.abs()).max(or.abs());
            assert!(
                (ol - or).abs() < 1e-5,
                "mono check must snap on cold start and keep L == R immediately"
            );
        }
        assert!(
            peak < 1e-3,
            "anti-phase stereo signal should cancel under Mono Check immediately on cold start, got {peak}"
        );
    }
}
