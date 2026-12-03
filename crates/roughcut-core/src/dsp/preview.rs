//! Real-time zero-allocation preview DSP graph, solo-frozen calibration, cubic output resampler,
//! and dual-layer waveform overview builders (`docs/SPECS.md` §6, `docs/FEASIBILITY.md` §4 & §6).

use crate::config::{FlavorEngine, MacroSettings, ResolvedConfig, ResolvedTrackConfig};
use crate::dsp::ab_bypass::LoudnessMatchedBypass;
use crate::dsp::analysis::{SessionAnalysis, StemAnalysis, SILENCE_THRESHOLD_DBFS};
use crate::dsp::calibrate::{calc_auto_calibrate_gain_db, StereoSumMetrics};
use crate::dsp::flavor::{FlavorParams, MasteringFlavor};
use crate::dsp::limiter::{TruePeakLimiter, LOSSLESS_CEILING_DBTP, PREVIEW_LOOKAHEAD_MS};
use crate::dsp::master_macros::{ToneTiltEq, WidthBassMono};
use crate::dsp::precondition::{
    balance_gains_stereo, pan_gains_mono, AutoPeakTamer, ChannelPreconditioner,
};
use crate::dsp::primitives::{
    db_to_lin, db_to_lin_f32, flush_subnormal, one_pole_coeff, CytomicSvf64, OnePoleSmoother,
    SvfMode, VuBallistics, EPS_FLOOR,
};
use crate::flavors::create_flavor;
use crate::ingest::{MultitrackSession, StemChannels};
use ebur128::{EbuR128, Mode};
use std::collections::BTreeMap;
use std::f32::consts::FRAC_1_SQRT_2 as FRAC_1_SQRT_2_F32;
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const STRIP_SMOOTH_SEC: f64 = 0.010;
const CALIBRATION_SMOOTH_SEC: f64 = 0.050;
const MONITOR_SMOOTH_SEC: f64 = 0.015;
const FLAVOR_XFADE_SEC: f64 = 0.020;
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
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveTrackParams {
    pub trim_db: f32,
    pub pan: f32,
    pub tame: bool,
    pub mute: bool,
    pub solo: bool,
}

impl Default for LiveTrackParams {
    fn default() -> Self {
        Self {
            trim_db: 0.0,
            pan: 0.0,
            tame: false,
            mute: false,
            solo: false,
        }
    }
}

/// Per-frame real-time master and stem parameters passed to [`PreviewDspGraph::process_session_frame`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LivePreviewFrameParams<'a> {
    pub flavor: FlavorEngine,
    pub macros: MacroSettings,
    pub bypass: bool,
    pub ceiling_dbtp: f32,
    pub monitor_gain_db: f32,
    pub tracks: &'a [LiveTrackParams],
}

impl Default for LivePreviewFrameParams<'_> {
    fn default() -> Self {
        Self {
            flavor: FlavorEngine::Swiss71,
            macros: MacroSettings::default(),
            bypass: false,
            ceiling_dbtp: LOSSLESS_CEILING_DBTP,
            monitor_gain_db: 0.0,
            tracks: &[],
        }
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

/// Zero-allocation per-stem live Pass 1 channel strip (`TRIM` -> `35 Hz` HPF -> `TAME` -> Pan/Balance + `M`/`S`).
///
/// Both the `35 Hz` [`CytomicSvf64`] HPF and [`AutoPeakTamer`] stay continuously active on every
/// sample so toggling `TAME` or sweeping controls never produces clicks or stale filter states.
#[derive(Debug, Clone)]
pub struct LiveChannelStrip {
    track_index: usize,
    is_stereo: bool,
    auto_trim_db: f32,
    is_silent: bool,
    hpf: [CytomicSvf64; 2],
    tamer: AutoPeakTamer,
    trim_smoother: OnePoleSmoother,
    gain_l_smoother: OnePoleSmoother,
    gain_r_smoother: OnePoleSmoother,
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
        let fc = f64::from(sanitize_finite(subsonic_hpf_hz, 35.0).clamp(10.0, 120.0));
        let clean_auto_trim = if is_silent {
            0.0
        } else {
            sanitize_finite(auto_trim_db, 0.0)
        };
        let (init_trim, init_gl, init_gr, init_tame) =
            Self::compute_targets(clean_auto_trim, is_stereo, &initial, any_solo);

        Self {
            track_index,
            is_stereo,
            auto_trim_db: clean_auto_trim,
            is_silent,
            hpf: [
                CytomicSvf64::new(SvfMode::HighPass, sr, fc, FRAC_1_SQRT_2, 0.0),
                CytomicSvf64::new(SvfMode::HighPass, sr, fc, FRAC_1_SQRT_2, 0.0),
            ],
            tamer: AutoPeakTamer::new(sr),
            trim_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init_trim),
            gain_l_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init_gl),
            gain_r_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init_gr),
            tame_mix_smoother: OnePoleSmoother::new(STRIP_SMOOTH_SEC, sr, init_tame),
            peak_release_alpha: one_pole_coeff(METER_RELEASE_SEC, f64::from(sr)),
            peak_env_l: 0.0,
            peak_env_r: 0.0,
        }
    }

    #[inline]
    fn compute_targets(
        auto_trim_db: f32,
        is_stereo: bool,
        params: &LiveTrackParams,
        any_solo: bool,
    ) -> (f64, f64, f64, f64) {
        let user_trim = sanitize_finite(params.trim_db, 0.0).clamp(-24.0, 24.0);
        let total_trim_db = f64::from(auto_trim_db + user_trim);
        let trim_lin = db_to_lin(total_trim_db);

        let active = !(params.mute || (any_solo && !params.solo));
        let (pan_l, pan_r) = if is_stereo {
            balance_gains_stereo(sanitize_finite(params.pan, 0.0))
        } else {
            pan_gains_mono(sanitize_finite(params.pan, 0.0))
        };
        let gate = if active { 1.0 } else { 0.0 };
        let gl = f64::from(pan_l) * gate;
        let gr = f64::from(pan_r) * gate;
        let tame_mix = if params.tame { 1.0 } else { 0.0 };

        (trim_lin, gl, gr, tame_mix)
    }

    /// Processes a mono sample, returning `(pre_pan_sample, gain_l, gain_r)` and updating the stem peak meter.
    #[inline]
    pub fn process_mono_pre_pan(
        &mut self,
        sample: f32,
        params: &LiveTrackParams,
        any_solo: bool,
    ) -> (f32, f32, f32) {
        let (trim_target, gl_target, gr_target, tame_target) =
            Self::compute_targets(self.auto_trim_db, false, params, any_solo);
        self.trim_smoother.set_target(trim_target);
        let trim = self.trim_smoother.step();
        let gl = snap_zero_smoother(&mut self.gain_l_smoother, gl_target) as f32;
        let gr = snap_zero_smoother(&mut self.gain_r_smoother, gr_target) as f32;
        let tame_mix = snap_zero_smoother(&mut self.tame_mix_smoother, tame_target);

        let trimmed = (f64::from(sample) * trim) as f32;
        let hp = self.hpf[0].process(f64::from(trimmed)) as f32;
        // Keep AutoPeakTamer running continuously so TAME toggles never click or leave stale state.
        let tamed = self.tamer.process_mono(hp);
        let pre_pan = ((1.0 - tame_mix) * f64::from(hp) + tame_mix * f64::from(tamed)) as f32;

        let post_l = f64::from((pre_pan * gl).abs());
        let post_r = f64::from((pre_pan * gr).abs());
        self.update_peaks(post_l, post_r);

        (pre_pan, gl, gr)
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
        let (trim_target, gl_target, gr_target, tame_target) =
            Self::compute_targets(self.auto_trim_db, true, params, any_solo);
        self.trim_smoother.set_target(trim_target);
        let trim = self.trim_smoother.step();
        let gl = snap_zero_smoother(&mut self.gain_l_smoother, gl_target) as f32;
        let gr = snap_zero_smoother(&mut self.gain_r_smoother, gr_target) as f32;
        let tame_mix = snap_zero_smoother(&mut self.tame_mix_smoother, tame_target);

        let tl = (f64::from(left) * trim) as f32;
        let tr = (f64::from(right) * trim) as f32;
        let hl = self.hpf[0].process(f64::from(tl)) as f32;
        let hr = self.hpf[1].process(f64::from(tr)) as f32;
        // Keep AutoPeakTamer running continuously so TAME toggles never click or leave stale state.
        let (tamed_l, tamed_r) = self.tamer.process_stereo(hl, hr);
        let pre_l = ((1.0 - tame_mix) * f64::from(hl) + tame_mix * f64::from(tamed_l)) as f32;
        let pre_r = ((1.0 - tame_mix) * f64::from(hr) + tame_mix * f64::from(tamed_r)) as f32;

        let post_l = f64::from((pre_l * gl).abs());
        let post_r = f64::from((pre_r * gr).abs());
        self.update_peaks(post_l, post_r);

        (pre_l, pre_r, gl, gr)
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

    /// Resets filter, tamer, smoother, and peak envelope states cleanly.
    pub fn reset(&mut self, initial: &LiveTrackParams, any_solo: bool) {
        self.hpf[0].reset();
        self.hpf[1].reset();
        self.tamer.reset();
        let (trim_lin, gl, gr, tame_mix) =
            Self::compute_targets(self.auto_trim_db, self.is_stereo, initial, any_solo);
        self.trim_smoother.reset(trim_lin);
        self.gain_l_smoother.reset(gl);
        self.gain_r_smoother.reset(gr);
        self.tame_mix_smoother.reset(tame_mix);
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

fn find_stem_analysis(analysis: &SessionAnalysis, idx: usize, track_index: usize) -> Option<&StemAnalysis> {
    analysis
        .stems
        .get(idx)
        .filter(|s| s.track_index == track_index)
        .or_else(|| analysis.stems.iter().find(|s| s.track_index == track_index))
}

/// Computes [`LiveCalibrationTable`] by streaming stems in `16_384`-frame chunks through
/// [`ChannelPreconditioner`] with zero full-length stereo allocations.
///
/// When `ignore_solo` is `true`, all non-muted stems are included regardless of `solo`, keeping
/// calibration locked while soloing stems in live preview.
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

    let any_solo = !ignore_solo
        && session
            .tracks
            .iter()
            .any(|t| track_configs.get(&t.track_index).is_some_and(|c| c.solo));

    let mut active_stems: Vec<ActiveCalibStem<'_>> = Vec::with_capacity(session.tracks.len());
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
            StemChannels::Mono(_) => pan_gains_mono(pan),
            StemChannels::Stereo(_) => balance_gains_stereo(pan),
        };

        active_stems.push(ActiveCalibStem {
            track,
            cond: ChannelPreconditioner::new(
                sample_rate,
                subsonic_hpf_hz,
                applied_trim_db,
                tame_active,
                pan,
            ),
            gain_l,
            gain_r,
        });
    }

    if n_frames == 0 || active_stems.is_empty() {
        return LiveCalibrationTable::default();
    }

    let chunk_cap = n_frames.min(CALIBRATION_CHUNK_FRAMES);
    let mut chunk_l = vec![0.0_f32; chunk_cap];
    let mut chunk_r = vec![0.0_f32; chunk_cap];

    let mut meter = EbuR128::new(2, sample_rate, Mode::I).ok();
    let block_frames = ((0.050 * f64::from(sample_rate)).floor() as usize).max(1);
    let silence_thresh = f64::from(SILENCE_THRESHOLD_DBFS);
    let mut peak_lin = 0.0_f32;
    let mut rms_block_sq = 0.0_f64;
    let mut rms_block_count = 0usize;
    let mut rms_active_sum = 0.0_f64;
    let mut rms_active_count = 0usize;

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

        for i in 0..len {
            let sl = chunk_l[i];
            let sr_s = chunk_r[i];
            peak_lin = peak_lin.max(sl.abs()).max(sr_s.abs());

            let vl = f64::from(sl);
            let vr = f64::from(sr_s);
            rms_block_sq += 0.5 * (vl * vl + vr * vr);
            rms_block_count += 1;
            if rms_block_count == block_frames {
                let mean_sq = rms_block_sq / block_frames as f64;
                if mean_sq > 0.0 && 10.0 * mean_sq.log10() > silence_thresh {
                    rms_active_sum += mean_sq;
                    rms_active_count += 1;
                }
                rms_block_sq = 0.0;
                rms_block_count = 0;
            }
        }

        if let Some(m) = meter.as_mut() {
            let planes: [&[f32]; 2] = [&chunk_l[..len], &chunk_r[..len]];
            if m.add_frames_planar_f32(&planes).is_err() {
                meter = None;
            }
        }

        pos = end;
    }

    if n_frames < block_frames && rms_block_count > 0 {
        let mean_sq = rms_block_sq / rms_block_count as f64;
        if mean_sq > 0.0 && 10.0 * mean_sq.log10() > silence_thresh {
            rms_active_sum += mean_sq;
            rms_active_count += 1;
        }
    }

    let peak_dbfs = if peak_lin <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * (f64::from(peak_lin).max(EPS_FLOOR)).log10() as f32
    };
    let gated_rms_dbfs = if rms_active_count == 0 {
        f32::NEG_INFINITY
    } else {
        (10.0 * (rms_active_sum / rms_active_count as f64).log10()) as f32
    };
    let integrated_lufs = meter
        .as_ref()
        .and_then(|m| m.loudness_global().ok())
        .map_or(f32::NEG_INFINITY, |v| v as f32);
    let crest_factor_db = if peak_dbfs.is_finite() && gated_rms_dbfs.is_finite() {
        (peak_dbfs - gated_rms_dbfs).max(0.0)
    } else {
        0.0
    };

    let sum_metrics = StereoSumMetrics {
        integrated_lufs,
        gated_rms_dbfs,
        peak_dbfs,
        crest_factor_db,
    };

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
pub struct PreviewDspGraph {
    sample_rate: u32,
    strips: Vec<LiveChannelStrip>,
    flavors: [Box<dyn MasteringFlavor>; 5],
    active_flavor: usize,
    prev_flavor: Option<usize>,
    flavor_xfade: f64,
    flavor_xfade_step: f64,
    calibration: LiveCalibrationTable,
    auto_cal_smoother: OnePoleSmoother,
    makeup_smoother: OnePoleSmoother,
    monitor_gain_smoother: OnePoleSmoother,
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
    total_frames: usize,
    playhead_frame: usize,
    target_playing: bool,
    loop_range: Option<(usize, usize)>,
    pending_seek: Option<usize>,
    transport_fade: f64,
    transport_fade_step: f64,
    transport_fade_frames: usize,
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
        let sr_f = f64::from(sr);
        let total_frames = session
            .tracks
            .iter()
            .map(|t| t.audio.len())
            .max()
            .unwrap_or(session.metadata.num_frames);

        let any_solo = initial_tracks.iter().any(|t| t.solo);
        let mut strips = Vec::with_capacity(session.tracks.len());
        let mut channel_slots = 0usize;

        for (i, track) in session.tracks.iter().enumerate() {
            let is_stereo = match &track.audio {
                StemChannels::Mono(_) => {
                    channel_slots += 1;
                    false
                }
                StemChannels::Stereo(_) => {
                    channel_slots += 2;
                    true
                }
            };
            let stem_analysis = find_stem_analysis(analysis, i, track.track_index);
            let is_silent = stem_analysis.is_none_or(|a| a.is_silent);
            let auto_trim_db = if is_silent {
                0.0
            } else {
                stem_analysis.map_or(0.0, |a| a.auto_trim_db)
            };
            let init_params = initial_tracks.get(i).copied().unwrap_or_else(|| {
                LiveTrackParams {
                    tame: !is_silent && stem_analysis.is_some_and(|a| a.auto_tame_recommended),
                    ..LiveTrackParams::default()
                }
            });

            strips.push(LiveChannelStrip::new(
                track.track_index,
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

        Self {
            sample_rate: sr,
            stem_peaks: vec![0.0_f32; strips.len()],
            stem_peaks_l: vec![0.0_f32; strips.len()],
            stem_peaks_r: vec![0.0_f32; strips.len()],
            strips,
            flavors,
            active_flavor,
            prev_flavor: None,
            flavor_xfade: 1.0,
            flavor_xfade_step: 1.0 / (FLAVOR_XFADE_SEC * sr_f).max(1.0),
            calibration,
            auto_cal_smoother: OnePoleSmoother::new(CALIBRATION_SMOOTH_SEC, sr, init_auto_cal),
            makeup_smoother: OnePoleSmoother::new(CALIBRATION_SMOOTH_SEC, sr, init_makeup),
            monitor_gain_smoother: OnePoleSmoother::new(MONITOR_SMOOTH_SEC, sr, 1.0),
            tone_eq,
            width_ms,
            ab_bypass: LoudnessMatchedBypass::new(sr, false),
            limiter: TruePeakLimiter::new(sr, clean_ceiling, PREVIEW_LOOKAHEAD_MS),
            last_ceiling_dbtp: clean_ceiling,
            vu: VuBallistics::new(sr),
            out_peak_l: 0.0,
            out_peak_r: 0.0,
            out_peak_release_alpha: one_pole_coeff(METER_RELEASE_SEC, sr_f),
            total_frames,
            playhead_frame: initial_frame.min(total_frames),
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
        let initial_tracks: Vec<LiveTrackParams> = session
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
                }
            })
            .collect();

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

    /// Starts or pauses transport playback with an `8 ms` anti-click envelope.
    pub fn set_playing(&mut self, playing: bool) {
        if playing && self.total_frames == 0 {
            self.target_playing = false;
            return;
        }
        if playing && !self.target_playing {
            if let Some((start, end)) = self.loop_range {
                if self.playhead_frame < start || self.playhead_frame >= end {
                    self.playhead_frame = start;
                }
            } else if self.playhead_frame >= self.total_frames {
                self.playhead_frame = 0;
            }
        }
        self.target_playing = playing;
    }

    /// Requests a click-free seek (`8 ms` fade-out -> jump -> `8 ms` fade-in when playing).
    pub fn request_seek(&mut self, frame: usize) {
        let clamped = frame.min(self.total_frames.saturating_sub(1));
        if self.total_frames == 0 {
            self.playhead_frame = 0;
            self.pending_seek = None;
            return;
        }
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
        self.calibration = calibration;
        self.auto_cal_smoother
            .set_target(db_to_lin(f64::from(calibration.auto_cal_db[self.active_flavor])));
        self.makeup_smoother.set_target(db_to_lin(f64::from(
            calibration.preview_makeup_db[self.active_flavor],
        )));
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
        if self.total_frames == 0 || (!self.target_playing && self.transport_fade <= 0.0) {
            if let Some(seek) = self.pending_seek.take() {
                self.playhead_frame = seek.min(self.total_frames.saturating_sub(1));
                self.reset_transient_tails();
            }
            self.decay_meters_idle();
            return (0.0, 0.0);
        }

        // Handle pending seek completion when fade-out has hit zero.
        if let Some(seek) = self.pending_seek {
            if self.transport_fade <= 0.0 {
                self.playhead_frame = seek.min(self.total_frames.saturating_sub(1));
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
        let near_eof =
            self.loop_range.is_none() && frame_idx + self.transport_fade_frames >= self.total_frames;

        let fading_out =
            !self.target_playing || self.pending_seek.is_some() || near_loop_end || near_eof;
        if fading_out {
            self.transport_fade = (self.transport_fade - self.transport_fade_step).max(0.0);
        } else {
            self.transport_fade = (self.transport_fade + self.transport_fade_step).min(1.0);
        }
        let transport_gain = self.transport_fade as f32;

        // Flavor crossfade switch check & smoothers.
        self.switch_flavor_if_needed(params.flavor);

        let cur_idx = self.active_flavor;
        let prev_idx_opt = self.prev_flavor;
        let cur_per_ch = self.flavors[cur_idx].has_per_channel_stage();
        let prev_per_ch = prev_idx_opt.is_some_and(|p| self.flavors[p].has_per_channel_stage());

        let macros = params.macros.clamped();
        let flavor_params = FlavorParams {
            drive: macros.drive,
            glue: macros.glue,
        };

        // Strict solo semantics (`AGENTS.md` §3.6): `any_solo` depends strictly on `solo`.
        let strip_count = self.strips.len().min(session.tracks.len());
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
            let track = &session.tracks[i];
            let strip = &mut self.strips[i];
            let track_params = params.tracks.get(i).copied().unwrap_or_default();

            match &track.audio {
                StemChannels::Mono(ch) => {
                    let s = ch.get(frame_idx).copied().unwrap_or(0.0);
                    let (pre_pan, gl, gr) = strip.process_mono_pre_pan(s, &track_params, any_solo);
                    dry_l += pre_pan * gl;
                    dry_r += pre_pan * gr;

                    if cur_per_ch {
                        let fc = self.flavors[cur_idx].process_channel_sample(
                            slot,
                            track.track_index,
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
                                track.track_index,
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

                    slot += 1;
                }
                StemChannels::Stereo([l, r]) => {
                    let sl = l.get(frame_idx).copied().unwrap_or(0.0);
                    let sr_s = r.get(frame_idx).copied().unwrap_or(0.0);
                    let (pre_l, pre_r, gl, gr) =
                        strip.process_stereo_pre_pan(sl, sr_s, &track_params, any_solo);
                    dry_l += pre_l * gl;
                    dry_r += pre_r * gr;

                    let slot_l = slot;
                    let slot_r = slot + 1;

                    if cur_per_ch {
                        let fl_ch = self.flavors[cur_idx].process_channel_sample(
                            slot_l,
                            track.track_index,
                            0,
                            pre_l,
                            flavor_params,
                        );
                        let fr_ch = self.flavors[cur_idx].process_channel_sample(
                            slot_r,
                            track.track_index,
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
                                track.track_index,
                                0,
                                pre_l,
                                flavor_params,
                            );
                            let pr_ch = self.flavors[p_idx].process_channel_sample(
                                slot_r,
                                track.track_index,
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

                    slot += 2;
                }
            }

            let (pl, pr) = strip.current_peaks();
            self.stem_peaks_l[i] = pl;
            self.stem_peaks_r[i] = pr;
            self.stem_peaks[i] = pl.max(pr);
        }

        // Auto-calibrate + active flavor bus (with 20 ms equal-power crossfade when switching).
        let auto_cal = self.auto_cal_smoother.step() as f32;
        let (cur_bus_l, cur_bus_r) =
            self.flavors[cur_idx].process_bus_sample(cur_l * auto_cal, cur_r * auto_cal, flavor_params);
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

        // Master macros -> static preview makeup -> A/B bypass -> True-Peak limiter -> monitor gain -> transport fade.
        let (tl, tr) = self.tone_eq.process_stereo(fl, fr, macros.tone);
        let (wl, wr) = self.width_ms.process_stereo(tl, tr, macros.width);

        let makeup = self.makeup_smoother.step() as f32;
        let wet_l = wl * makeup;
        let wet_r = wr * makeup;

        let (bl, br) = self
            .ab_bypass
            .process_stereo(dry_l, dry_r, wet_l, wet_r, params.bypass);

        let clean_ceiling =
            sanitize_finite(params.ceiling_dbtp, self.last_ceiling_dbtp).clamp(-6.0, 0.0);
        if (clean_ceiling - self.last_ceiling_dbtp).abs() > 1e-6 {
            self.limiter.set_ceiling_dbtp(clean_ceiling);
            self.last_ceiling_dbtp = clean_ceiling;
        }
        let (lim_l, lim_r) = self.limiter.process_sample(bl, br);

        let mon_db = f64::from(sanitize_finite(params.monitor_gain_db, 0.0).clamp(-48.0, 12.0));
        self.monitor_gain_smoother.set_target(db_to_lin(mon_db));
        let mon_lin = self.monitor_gain_smoother.step() as f32;

        let out_l = lim_l * mon_lin * transport_gain;
        let out_r = lim_r * mon_lin * transport_gain;
        self.update_out_peaks(out_l, out_r);

        // Advance playhead & handle wraparound / EOF / deferred seek.
        if let Some(seek) = self.pending_seek {
            if self.transport_fade <= 0.0 {
                self.playhead_frame = seek.min(self.total_frames.saturating_sub(1));
                self.pending_seek = None;
                self.reset_transient_tails();
            } else {
                self.playhead_frame = (frame_idx + 1).min(self.total_frames);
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
            } else if next_frame >= self.total_frames {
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

#[derive(Debug, Clone, Copy)]
struct MonoBinAcc {
    min: f32,
    max: f32,
    sq_sum: f64,
    count: usize,
}

impl Default for MonoBinAcc {
    fn default() -> Self {
        Self {
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
            sq_sum: 0.0,
            count: 0,
        }
    }
}

impl MonoBinAcc {
    #[inline]
    fn push(&mut self, sample: f32) {
        self.min = self.min.min(sample);
        self.max = self.max.max(sample);
        let fs = f64::from(sample);
        self.sq_sum += fs * fs;
        self.count += 1;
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

trait SparseBin: Copy {
    fn count(&self) -> usize;
}

impl SparseBin for BinAcc {
    #[inline]
    fn count(&self) -> usize {
        self.count
    }
}

impl SparseBin for MonoBinAcc {
    #[inline]
    fn count(&self) -> usize {
        self.count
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
    let mut left_accs = vec![MonoBinAcc::default(); num_bins];
    let mut right_accs = vec![MonoBinAcc::default(); num_bins];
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
            left_accs[b].push(sl);
            right_accs[b].push(sr_s);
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
        left_bins: left_accs.into_iter().map(MonoBinAcc::finish).collect(),
        right_bins: right_accs.into_iter().map(MonoBinAcc::finish).collect(),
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

    let any_solo = session
        .tracks
        .iter()
        .any(|t| config.tracks.get(&t.track_index).is_some_and(|c| c.solo));

    let mut active_stems: Vec<ActiveCalibStem<'_>> = Vec::with_capacity(session.tracks.len());
    let mut channel_slots = 0usize;

    for (idx, track) in session.tracks.iter().enumerate() {
        let cfg = config.tracks.get(&track.track_index);
        let muted = cfg.is_some_and(|c| c.mute);
        let soloed = cfg.is_some_and(|c| c.solo);
        if muted || (any_solo && !soloed) {
            continue;
        }

        let stem_analysis = find_stem_analysis(analysis, idx, track.track_index);
        let is_silent = stem_analysis.is_none_or(|a| a.is_silent);
        let user_trim_db = cfg.map_or(0.0, |c| c.trim_db);
        let pan = cfg.map_or(0.0, |c| c.pan);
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
                config.subsonic_hpf_hz,
                applied_trim_db,
                tame_active,
                pan,
            ),
            gain_l,
            gain_r,
        });
    }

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
    let mut left_accs = vec![MonoBinAcc::default(); num_bins];
    let mut right_accs = vec![MonoBinAcc::default(); num_bins];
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
            left_accs[b].push(lim_l);
            right_accs[b].push(lim_r);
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
                    .map(MonoBinAcc::finish)
                    .collect();
                let chunk_right: Vec<WaveformBin> = right_accs[emitted_up_to..completed_bin]
                    .iter()
                    .copied()
                    .map(MonoBinAcc::finish)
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
        left_bins: left_accs.into_iter().map(MonoBinAcc::finish).collect(),
        right_bins: right_accs.into_iter().map(MonoBinAcc::finish).collect(),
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

fn fill_sparse_bins<T: SparseBin>(accs: &mut [T]) {
    let mut last_valid: Option<T> = None;
    for acc in accs.iter_mut() {
        if acc.count() > 0 {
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
                flavor: engine,
                macros: MacroSettings::default(),
                bypass: (i / 3_500) % 2 == 1,
                ceiling_dbtp: LOSSLESS_CEILING_DBTP,
                monitor_gain_db: 0.0,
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
            flavor: FlavorEngine::Swiss71,
            macros: cfg.macros,
            bypass: false,
            ceiling_dbtp: LOSSLESS_CEILING_DBTP,
            monitor_gain_db: 0.0,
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
}
