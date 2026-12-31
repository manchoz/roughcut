//! Two-pass offline session processor and real-time stereo master bus processor (`docs/SPECS.md` §3).

use crate::config::{AutoTrimMode, MacroSettings, ResolvedConfig, ResolvedTrackConfig};
use crate::dsp::ab_bypass::{match_dry_buffer_to_wet_lufs, BypassMode, LoudnessMatchedBypass};
use crate::dsp::analysis::{analyze_session_with_mode, measure_stereo_lufs, SessionAnalysis};
use crate::dsp::calibrate::{
    calc_auto_calibrate_gain_db_with_params, measure_stereo_sum_metrics, StereoSumAccumulator,
    StereoSumMetrics,
};
use crate::dsp::flavor::{FlavorParams, MasteringFlavor};
use crate::dsp::limiter::{
    limit_normalized_stereo, normalize_and_limit_stereo, FinalizerReport, TruePeakLimiter,
    DEFAULT_TARGET_LUFS, LOSSLESS_CEILING_DBTP, OFFLINE_LOOKAHEAD_MS,
};
use crate::dsp::master_macros::{ToneTiltEq, WidthBassMono};
use crate::dsp::precondition::{
    balance_gains_stereo, pan_gains_mono, precondition_stems_in_place, precondition_stems_parallel,
    ChannelPreconditioner, PreconditionedStem,
};
use crate::dsp::preview::find_stem_analysis;
use crate::dsp::primitives::{db_to_lin_f32, VuBallistics};
use crate::dsp::DspError;
use crate::ingest::{MultitrackChunkReader, MultitrackSession, StemChannels, StemTrack};
use crate::progress::{emit_progress, ProgressCallback, ProgressEvent, ProgressStage};
use std::collections::BTreeMap;

/// Frame-level bounds for single-range Pass 2 rendering with pre-roll settling.
///
/// Pre-bus preconditioners and any per-channel flavor stage process
/// `[preroll_start_frame, start_frame)` to settle filter/detector state while discarding
/// those frames from the output buffer and loudness/calibration measurements.
/// Only `[start_frame, end_frame)` is captured into the rendered stereo bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRange {
    pub preroll_start_frame: usize,
    pub start_frame: usize,
    pub end_frame: usize,
}

/// Configuration parameters for a two-pass [`process_session`] run.
#[derive(Debug, Clone, PartialEq)]
pub struct PipelineOptions {
    pub auto_gain_target_dbfs: f32,
    pub auto_trim_mode: AutoTrimMode,
    pub subsonic_hpf_hz: f32,
    pub tame_crest_threshold_db: f32,
    pub macros: MacroSettings,
    pub target_lufs: f32,
    pub true_peak_ceiling_dbtp: f32,
    pub limiter_lookahead_ms: f32,
    pub bypass: BypassMode,
    pub tracks: BTreeMap<usize, ResolvedTrackConfig>,
    pub range: Option<FrameRange>,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            auto_gain_target_dbfs: -18.0,
            auto_trim_mode: AutoTrimMode::default(),
            subsonic_hpf_hz: 35.0,
            tame_crest_threshold_db: 16.0,
            macros: MacroSettings::default(),
            target_lufs: DEFAULT_TARGET_LUFS,
            true_peak_ceiling_dbtp: LOSSLESS_CEILING_DBTP,
            limiter_lookahead_ms: OFFLINE_LOOKAHEAD_MS,
            bypass: BypassMode::Off,
            tracks: BTreeMap::new(),
            range: None,
        }
    }
}

impl PipelineOptions {
    /// Builds [`PipelineOptions`] directly from a resolved configuration and target True-Peak ceiling.
    #[must_use]
    pub fn from_resolved_config(cfg: &ResolvedConfig, ceiling_dbtp: f32) -> Self {
        Self {
            auto_gain_target_dbfs: cfg.auto_gain_target_dbfs,
            auto_trim_mode: cfg.auto_trim_mode,
            subsonic_hpf_hz: cfg.subsonic_hpf_hz,
            tame_crest_threshold_db: cfg.tame_crest_threshold_db,
            macros: cfg.macros,
            target_lufs: cfg.export.target_lufs,
            true_peak_ceiling_dbtp: ceiling_dbtp,
            limiter_lookahead_ms: OFFLINE_LOOKAHEAD_MS,
            bypass: BypassMode::Off,
            tracks: cfg.tracks.clone(),
            range: None,
        }
    }
}

/// Complete output of an offline two-pass [`process_session`] run.
#[derive(Debug, Clone, PartialEq)]
pub struct PipelineOutput {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub analysis: SessionAnalysis,
    pub sum_metrics: StereoSumMetrics,
    pub auto_calibrate_gain_db: f32,
    pub finalizer: FinalizerReport,
    pub max_flavor_gr_db: f32,
    pub avg_flavor_gr_db: f32,
}

/// Reusable Pass 1 analysis and pre-conditioned stems for multi-flavor Pass 2 rendering.
#[derive(Debug, Clone)]
pub struct PreparedSession {
    pub sample_rate: u32,
    pub num_frames: usize,
    pub analysis: SessionAnalysis,
    pub stems: Vec<PreconditionedStem>,
}

fn validate_session_for_prepare(session: &MultitrackSession) -> Result<(u32, usize), DspError> {
    let sr = session.metadata.sample_rate;
    if sr == 0 {
        return Err(DspError::InvalidSampleRate(sr));
    }
    let n_frames = session
        .tracks
        .iter()
        .map(|t| t.audio.len())
        .max()
        .unwrap_or(session.metadata.num_frames);
    if session.tracks.is_empty() || n_frames == 0 {
        return Err(DspError::EmptyInput);
    }
    Ok((sr, n_frames))
}

/// Runs Pass 1 analysis and parallel stem pre-conditioning into a reusable [`PreparedSession`].
pub fn prepare_session(
    session: &MultitrackSession,
    options: &PipelineOptions,
) -> Result<PreparedSession, DspError> {
    prepare_session_with_progress(session, options, None)
}

/// Runs Pass 1 analysis and parallel stem pre-conditioning while reporting stage progress.
pub fn prepare_session_with_progress(
    session: &MultitrackSession,
    options: &PipelineOptions,
    progress: Option<&ProgressCallback>,
) -> Result<PreparedSession, DspError> {
    let (sr, n_frames) = validate_session_for_prepare(session)?;
    emit_progress(
        progress,
        ProgressEvent::indeterminate(
            ProgressStage::Analysis,
            format!("{} tracks", session.tracks.len()),
        ),
    );
    let analysis = analyze_session_with_mode(
        session,
        options.auto_gain_target_dbfs,
        options.tame_crest_threshold_db,
        options.auto_trim_mode,
    );
    emit_progress(
        progress,
        ProgressEvent::indeterminate(
            ProgressStage::Precondition,
            format!("{} tracks", session.tracks.len()),
        ),
    );
    let stems = precondition_stems_parallel(
        &session.tracks,
        &analysis.stems,
        &options.tracks,
        sr,
        options.subsonic_hpf_hz,
    );
    Ok(PreparedSession {
        sample_rate: sr,
        num_frames: n_frames,
        analysis,
        stems,
    })
}

/// Consumes `session` and executes Pass 1 pre-conditioning in-place to avoid duplicating stem buffers.
pub fn prepare_session_owned(
    session: MultitrackSession,
    options: &PipelineOptions,
) -> Result<PreparedSession, DspError> {
    prepare_session_owned_with_progress(session, options, None)
}

/// Consumes `session` and executes Pass 1 pre-conditioning in-place while reporting stage progress.
pub fn prepare_session_owned_with_progress(
    session: MultitrackSession,
    options: &PipelineOptions,
    progress: Option<&ProgressCallback>,
) -> Result<PreparedSession, DspError> {
    let (sr, n_frames) = validate_session_for_prepare(&session)?;
    emit_progress(
        progress,
        ProgressEvent::indeterminate(
            ProgressStage::Analysis,
            format!("{} tracks", session.tracks.len()),
        ),
    );
    let analysis = analyze_session_with_mode(
        &session,
        options.auto_gain_target_dbfs,
        options.tame_crest_threshold_db,
        options.auto_trim_mode,
    );
    emit_progress(
        progress,
        ProgressEvent::indeterminate(
            ProgressStage::Precondition,
            format!("{} tracks", session.tracks.len()),
        ),
    );
    let stems = precondition_stems_in_place(
        session.tracks,
        &analysis.stems,
        &options.tracks,
        sr,
        options.subsonic_hpf_hz,
    );
    Ok(PreparedSession {
        sample_rate: sr,
        num_frames: n_frames,
        analysis,
        stems,
    })
}

/// Executes Pass 1 (analysis + pre-conditioning) and Pass 2 (summing + auto-calibrate + flavor + macros + limiter).
pub fn process_session(
    session: &MultitrackSession,
    flavor: &mut dyn MasteringFlavor,
    options: &PipelineOptions,
) -> Result<PipelineOutput, DspError> {
    process_session_with_progress(session, flavor, options, None)
}

/// Executes Pass 1 and Pass 2 while emitting [`ProgressEvent`] updates.
pub fn process_session_with_progress(
    session: &MultitrackSession,
    flavor: &mut dyn MasteringFlavor,
    options: &PipelineOptions,
    progress: Option<&ProgressCallback>,
) -> Result<PipelineOutput, DspError> {
    let mut rendered =
        render_master_bus_streaming_with_progress(session, None, flavor, options, progress)?;
    emit_progress(
        progress,
        ProgressEvent::indeterminate(ProgressStage::Finalize, "LUFS & True-Peak"),
    );
    let finalizer = if options.bypass == BypassMode::Raw {
        let pre_lufs =
            measure_stereo_lufs(&rendered.left, &rendered.right, session.metadata.sample_rate)?;
        limit_normalized_stereo(
            &mut rendered.left,
            &mut rendered.right,
            session.metadata.sample_rate,
            options.true_peak_ceiling_dbtp,
            options.limiter_lookahead_ms,
            pre_lufs,
            0.0,
        )?
    } else {
        normalize_and_limit_stereo(
            &mut rendered.left,
            &mut rendered.right,
            session.metadata.sample_rate,
            options.target_lufs,
            options.true_peak_ceiling_dbtp,
            options.limiter_lookahead_ms,
        )?
    };

    Ok(PipelineOutput {
        left: rendered.left,
        right: rendered.right,
        analysis: rendered.analysis,
        sum_metrics: rendered.sum_metrics,
        auto_calibrate_gain_db: rendered.auto_calibrate_gain_db,
        finalizer,
        max_flavor_gr_db: rendered.max_flavor_gr_db,
        avg_flavor_gr_db: rendered.avg_flavor_gr_db,
    })
}

/// Unnormalized, un-limited output of Pass 2 master bus processing (summing + flavor + macros).
#[derive(Debug, Clone, PartialEq)]
pub struct MasterBusRender {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub analysis: SessionAnalysis,
    pub sum_metrics: StereoSumMetrics,
    pub auto_calibrate_gain_db: f32,
    pub max_flavor_gr_db: f32,
    pub avg_flavor_gr_db: f32,
}

/// Executes Pass 2 master bus processing (summing + auto-calibrate + flavor + macros) without final normalization/limiting.
pub fn render_master_bus(
    prepared: &PreparedSession,
    flavor: &mut dyn MasteringFlavor,
    options: &PipelineOptions,
) -> Result<MasterBusRender, DspError> {
    render_master_bus_with_progress(prepared, flavor, options, None)
}

const STREAM_CHUNK_FRAMES: usize = 16_384;

struct StreamingStem<'a> {
    track: &'a StemTrack,
    cond: ChannelPreconditioner,
    gain_l: f32,
    gain_r: f32,
}

/// Streams borrowed session tracks in `16_384`-frame chunks through Pass 1 pre-conditioning
/// directly into the Pass 2 stereo bus, optionally reusing an existing [`SessionAnalysis`].
pub fn render_master_bus_streaming_with_progress(
    session: &MultitrackSession,
    existing_analysis: Option<&SessionAnalysis>,
    flavor: &mut dyn MasteringFlavor,
    options: &PipelineOptions,
    progress: Option<&ProgressCallback>,
) -> Result<MasterBusRender, DspError> {
    let (sr, n_frames) = validate_session_for_prepare(session)?;
    let analysis = if let Some(existing) = existing_analysis {
        existing.clone()
    } else {
        emit_progress(
            progress,
            ProgressEvent::indeterminate(
                ProgressStage::Analysis,
                format!("{} tracks", session.tracks.len()),
            ),
        );
        analyze_session_with_mode(
            session,
            options.auto_gain_target_dbfs,
            options.tame_crest_threshold_db,
            options.auto_trim_mode,
        )
    };

    let any_solo = session
        .tracks
        .iter()
        .any(|t| options.tracks.get(&t.track_index).is_some_and(|c| c.solo));

    let mut active_stems: Vec<StreamingStem<'_>> = Vec::with_capacity(session.tracks.len());
    let mut channel_slots = 0usize;
    for (idx, track) in session.tracks.iter().enumerate() {
        let cfg = options.tracks.get(&track.track_index);
        let muted = cfg.is_some_and(|c| c.mute);
        let soloed = cfg.is_some_and(|c| c.solo);
        if muted || (any_solo && !soloed) {
            continue;
        }

        let stem_analysis = find_stem_analysis(&analysis, idx, track.track_index);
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

        active_stems.push(StreamingStem {
            track,
            cond: ChannelPreconditioner::new(
                sr,
                options.subsonic_hpf_hz,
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

    emit_progress(
        progress,
        ProgressEvent::determinate(ProgressStage::MasterBus, 0.0, flavor.display_name()),
    );

    flavor.prepare(sr, channel_slots);
    flavor.reset();

    let flavor_params = FlavorParams {
        drive: options.macros.drive.clamp(0.0, 1.0),
        glue: options.macros.glue.clamp(0.0, 1.0),
    };
    let per_channel = options.bypass != BypassMode::Raw && flavor.has_per_channel_stage();

    let (preroll_start, range_start, range_end) = match options.range {
        Some(r) => {
            let start = r.start_frame.min(n_frames);
            let end = r.end_frame.min(n_frames);
            if end <= start {
                return Err(DspError::EmptyInput);
            }
            let pre = r.preroll_start_frame.min(start);
            (pre, start, end)
        }
        None => (0, 0, n_frames),
    };
    let out_frames = range_end - range_start;

    let mut bus_l = vec![0.0_f32; out_frames];
    let mut bus_r = vec![0.0_f32; out_frames];
    let mut dry_buf = (options.bypass == BypassMode::Matched && per_channel)
        .then(|| (vec![0.0_f32; out_frames], vec![0.0_f32; out_frames]));
    let mut pre_channel_acc = (per_channel && dry_buf.is_none() && options.bypass != BypassMode::Raw)
        .then(|| StereoSumAccumulator::new(sr));
    let mut pre_scratch_l = if pre_channel_acc.is_some() {
        vec![0.0_f32; STREAM_CHUNK_FRAMES.min(out_frames)]
    } else {
        Vec::new()
    };
    let mut pre_scratch_r = if pre_channel_acc.is_some() {
        vec![0.0_f32; STREAM_CHUNK_FRAMES.min(out_frames)]
    } else {
        Vec::new()
    };

    // Advance pre-bus preconditioners and any per-channel flavor stage over `[preroll_start, range_start)`
    // without recording those samples into the output bus or loudness/calibration accumulators.
    let mut pre_pos = preroll_start;
    while pre_pos < range_start {
        let end = (pre_pos + STREAM_CHUNK_FRAMES).min(range_start);
        let mut slot = 0usize;
        for stem in &mut active_stems {
            let trk_idx = stem.track.track_index;
            match &stem.track.audio {
                StemChannels::Mono(ch) => {
                    let avail_end = end.min(ch.len());
                    if pre_pos < avail_end {
                        for &s in &ch[pre_pos..avail_end] {
                            let pre = stem.cond.process_mono_sample(s);
                            if per_channel {
                                let _ = flavor.process_channel_sample(
                                    slot,
                                    trk_idx,
                                    0,
                                    pre,
                                    flavor_params,
                                );
                            }
                        }
                    }
                    slot += 1;
                }
                StemChannels::Stereo([l, r]) => {
                    let avail_end = end.min(l.len().min(r.len()));
                    let slot_l = slot;
                    let slot_r = slot + 1;
                    if pre_pos < avail_end {
                        for (&sl, &sr_s) in l[pre_pos..avail_end].iter().zip(&r[pre_pos..avail_end])
                        {
                            let (pre_l, pre_r) = stem.cond.process_stereo_sample(sl, sr_s);
                            if per_channel {
                                let _ = flavor.process_channel_sample(
                                    slot_l,
                                    trk_idx,
                                    0,
                                    pre_l,
                                    flavor_params,
                                );
                                let _ = flavor.process_channel_sample(
                                    slot_r,
                                    trk_idx,
                                    1,
                                    pre_r,
                                    flavor_params,
                                );
                            }
                        }
                    }
                    slot += 2;
                }
            }
        }
        pre_pos = end;
    }

    let mut pos = range_start;
    while pos < range_end {
        let end = (pos + STREAM_CHUNK_FRAMES).min(range_end);
        let chunk_len = end - pos;
        let out_pos = pos - range_start;
        if pre_channel_acc.is_some() {
            pre_scratch_l[..chunk_len].fill(0.0);
            pre_scratch_r[..chunk_len].fill(0.0);
        }
        let mut slot = 0usize;
        for stem in &mut active_stems {
            let gl = stem.gain_l;
            let gr = stem.gain_r;
            let trk_idx = stem.track.track_index;
            match &stem.track.audio {
                StemChannels::Mono(ch) => {
                    let avail_end = end.min(ch.len());
                    if pos < avail_end {
                        let sub_len = avail_end - pos;
                        let out_l = &mut bus_l[out_pos..out_pos + sub_len];
                        let out_r = &mut bus_r[out_pos..out_pos + sub_len];
                        if let Some((ref mut dry_l, ref mut dry_r)) = dry_buf {
                            let dl = &mut dry_l[out_pos..out_pos + sub_len];
                            let dr = &mut dry_r[out_pos..out_pos + sub_len];
                            for (i, &s) in ch[pos..avail_end].iter().enumerate() {
                                let pre = stem.cond.process_mono_sample(s);
                                dl[i] += pre * gl;
                                dr[i] += pre * gr;
                                let y = if per_channel {
                                    flavor.process_channel_sample(
                                        slot,
                                        trk_idx,
                                        0,
                                        pre,
                                        flavor_params,
                                    )
                                } else {
                                    pre
                                };
                                out_l[i] += y * gl;
                                out_r[i] += y * gr;
                            }
                        } else if pre_channel_acc.is_some() {
                            let dl = &mut pre_scratch_l[..sub_len];
                            let dr = &mut pre_scratch_r[..sub_len];
                            for (i, &s) in ch[pos..avail_end].iter().enumerate() {
                                let pre = stem.cond.process_mono_sample(s);
                                dl[i] += pre * gl;
                                dr[i] += pre * gr;
                                let y = flavor.process_channel_sample(
                                    slot,
                                    trk_idx,
                                    0,
                                    pre,
                                    flavor_params,
                                );
                                out_l[i] += y * gl;
                                out_r[i] += y * gr;
                            }
                        } else {
                            for (i, &s) in ch[pos..avail_end].iter().enumerate() {
                                let pre = stem.cond.process_mono_sample(s);
                                let y = if per_channel {
                                    flavor.process_channel_sample(
                                        slot,
                                        trk_idx,
                                        0,
                                        pre,
                                        flavor_params,
                                    )
                                } else {
                                    pre
                                };
                                out_l[i] += y * gl;
                                out_r[i] += y * gr;
                            }
                        }
                    }
                    slot += 1;
                }
                StemChannels::Stereo([l, r]) => {
                    let avail_end = end.min(l.len().min(r.len()));
                    let slot_l = slot;
                    let slot_r = slot + 1;
                    if pos < avail_end {
                        let sub_len = avail_end - pos;
                        let out_l = &mut bus_l[out_pos..out_pos + sub_len];
                        let out_r = &mut bus_r[out_pos..out_pos + sub_len];
                        if let Some((ref mut dry_l, ref mut dry_r)) = dry_buf {
                            let dl = &mut dry_l[out_pos..out_pos + sub_len];
                            let dr = &mut dry_r[out_pos..out_pos + sub_len];
                            for (i, (&sl, &sr_s)) in l[pos..avail_end]
                                .iter()
                                .zip(&r[pos..avail_end])
                                .enumerate()
                            {
                                let (pre_l, pre_r) = stem.cond.process_stereo_sample(sl, sr_s);
                                dl[i] += pre_l * gl;
                                dr[i] += pre_r * gr;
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
                                out_l[i] += yl * gl;
                                out_r[i] += yr * gr;
                            }
                        } else if pre_channel_acc.is_some() {
                            let dl = &mut pre_scratch_l[..sub_len];
                            let dr = &mut pre_scratch_r[..sub_len];
                            for (i, (&sl, &sr_s)) in l[pos..avail_end]
                                .iter()
                                .zip(&r[pos..avail_end])
                                .enumerate()
                            {
                                let (pre_l, pre_r) = stem.cond.process_stereo_sample(sl, sr_s);
                                dl[i] += pre_l * gl;
                                dr[i] += pre_r * gr;
                                let yl = flavor.process_channel_sample(
                                    slot_l,
                                    trk_idx,
                                    0,
                                    pre_l,
                                    flavor_params,
                                );
                                let yr = flavor.process_channel_sample(
                                    slot_r,
                                    trk_idx,
                                    1,
                                    pre_r,
                                    flavor_params,
                                );
                                out_l[i] += yl * gl;
                                out_r[i] += yr * gr;
                            }
                        } else {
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
                                out_l[i] += yl * gl;
                                out_r[i] += yr * gr;
                            }
                        }
                    }
                    slot += 2;
                }
            }
        }
        if let Some(acc) = pre_channel_acc.as_mut() {
            acc.push_chunk(&pre_scratch_l[..chunk_len], &pre_scratch_r[..chunk_len]);
        }
        pos = end;
    }

    if options.bypass == BypassMode::Matched && !per_channel {
        dry_buf = Some((bus_l.clone(), bus_r.clone()));
    }

    // Measure Auto-Calibrate on the pre-conditioned sum before per-channel flavor stages
    // (100% parity with live preview `compute_live_calibration`).
    let sum_metrics = if let Some(acc) = pre_channel_acc {
        acc.finish(out_frames)
    } else if let Some((ref dl, ref dr)) = dry_buf {
        measure_stereo_sum_metrics(dl, dr, sr)
    } else {
        measure_stereo_sum_metrics(&bus_l, &bus_r, sr)
    };

    finish_master_bus_render(
        sr,
        out_frames,
        analysis,
        sum_metrics,
        bus_l,
        bus_r,
        dry_buf,
        flavor,
        flavor_params,
        options,
        progress,
    )
}

pub(crate) struct ActiveReaderStem {
    pub(crate) probe_idx: usize,
    pub(crate) track_index: usize,
    pub(crate) slot_start: usize,
    pub(crate) gain_l: f32,
    pub(crate) gain_r: f32,
    pub(crate) cond: ChannelPreconditioner,
}

pub(crate) fn build_active_reader_stems(
    probe: &crate::ingest::SessionProbe,
    analysis: &SessionAnalysis,
    track_configs: &BTreeMap<usize, crate::config::ResolvedTrackConfig>,
    sample_rate: u32,
    subsonic_hpf_hz: f32,
    ignore_solo: bool,
) -> (Vec<ActiveReaderStem>, usize) {
    let any_solo = !ignore_solo
        && probe
            .tracks
            .iter()
            .any(|t| track_configs.get(&t.track_index).is_some_and(|c| c.solo));

    let mut active_stems: Vec<ActiveReaderStem> = Vec::with_capacity(probe.tracks.len());
    let mut channel_slots = 0usize;
    for (idx, tp) in probe.tracks.iter().enumerate() {
        let cfg = track_configs.get(&tp.track_index);
        let muted = cfg.is_some_and(|c| c.mute);
        let soloed = cfg.is_some_and(|c| c.solo);
        if muted || (any_solo && !soloed) {
            continue;
        }
        let stem_analysis = find_stem_analysis(analysis, idx, tp.track_index);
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
        let slot_start = channel_slots;
        let (gain_l, gain_r) = if tp.is_stereo {
            channel_slots += 2;
            balance_gains_stereo(pan)
        } else {
            channel_slots += 1;
            pan_gains_mono(pan)
        };
        active_stems.push(ActiveReaderStem {
            probe_idx: idx,
            track_index: tp.track_index,
            slot_start,
            gain_l,
            gain_r,
            cond: ChannelPreconditioner::new(
                sample_rate,
                subsonic_hpf_hz,
                applied_trim_db,
                tame_active,
                pan,
                polarity_invert,
                rumble_cut,
            ),
        });
    }
    (active_stems, channel_slots)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mix_reader_chunk_into_stereo(
    chunk: &crate::ingest::AudioChunk,
    len: usize,
    active_stems: &mut [ActiveReaderStem],
    flavor: Option<(&mut dyn MasteringFlavor, bool, FlavorParams)>,
    out_l: &mut [f32],
    out_r: &mut [f32],
    mut dry_out: Option<(&mut [f32], &mut [f32])>,
) {
    let mut flavor_opt = flavor;
    for stem in active_stems {
        let Some(audio) = chunk.tracks.get(stem.probe_idx) else {
            continue;
        };
        let gl = stem.gain_l;
        let gr = stem.gain_r;
        let trk_idx = stem.track_index;

        match audio {
            StemChannels::Mono(ch) => {
                let slot = stem.slot_start;
                for (i, &s) in ch.iter().take(len).enumerate() {
                    let pre = stem.cond.process_mono_sample(s);
                    if let Some((ref mut dl, ref mut dr)) = dry_out {
                        dl[i] += pre * gl;
                        dr[i] += pre * gr;
                    }
                    let y = match flavor_opt.as_mut() {
                        Some((fl, true, params)) => {
                            fl.process_channel_sample(slot, trk_idx, 0, pre, *params)
                        }
                        _ => pre,
                    };
                    out_l[i] += y * gl;
                    out_r[i] += y * gr;
                }
            }
            StemChannels::Stereo([l, r]) => {
                let slot_l = stem.slot_start;
                let slot_r = stem.slot_start + 1;
                for (i, (&sl, &sr_s)) in l.iter().zip(r.iter()).take(len).enumerate() {
                    let (pre_l, pre_r) = stem.cond.process_stereo_sample(sl, sr_s);
                    if let Some((ref mut dl, ref mut dr)) = dry_out {
                        dl[i] += pre_l * gl;
                        dr[i] += pre_r * gr;
                    }
                    let (yl, yr) = match flavor_opt.as_mut() {
                        Some((fl, true, params)) => (
                            fl.process_channel_sample(slot_l, trk_idx, 0, pre_l, *params),
                            fl.process_channel_sample(slot_r, trk_idx, 1, pre_r, *params),
                        ),
                        _ => (pre_l, pre_r),
                    };
                    out_l[i] += yl * gl;
                    out_r[i] += yr * gr;
                }
            }
        }
    }
}

/// Streams a multitrack source chunk-by-chunk from `reader` through Pass 1 preconditioners and
/// Pass 2 flavor processing, buffering only the rendered stereo `f32` master (`~11.5 MB/min` at
/// 48 kHz) in RAM for final LUFS normalization, silence trimming, True-Peak limiting, and encoding.
pub fn render_master_bus_from_reader_with_progress(
    reader: &mut dyn MultitrackChunkReader,
    analysis: &SessionAnalysis,
    flavor: &mut dyn MasteringFlavor,
    options: &PipelineOptions,
    progress: Option<&ProgressCallback>,
) -> Result<MasterBusRender, DspError> {
    let probe = reader.probe().clone();
    let sr = probe.metadata.sample_rate;
    if sr == 0 {
        return Err(DspError::InvalidSampleRate(0));
    }
    let known_frames = probe.metadata.num_frames;

    let (mut active_stems, channel_slots) = build_active_reader_stems(
        &probe,
        analysis,
        &options.tracks,
        sr,
        options.subsonic_hpf_hz,
        false,
    );

    let flavor_params = FlavorParams {
        drive: options.macros.drive.clamp(0.0, 1.0),
        glue: options.macros.glue.clamp(0.0, 1.0),
    };
    flavor.prepare(sr, channel_slots);
    flavor.reset();
    let per_channel = options.bypass != BypassMode::Raw && flavor.has_per_channel_stage();

    let (preroll_start, range_start, range_end_opt) = match options.range {
        Some(r) => {
            let start = if known_frames > 0 {
                r.start_frame.min(known_frames)
            } else {
                r.start_frame
            };
            let end = if known_frames > 0 {
                r.end_frame.min(known_frames)
            } else {
                r.end_frame
            };
            if end <= start {
                return Err(DspError::EmptyInput);
            }
            (r.preroll_start_frame.min(start), start, Some(end))
        }
        None => (0, 0, (known_frames > 0).then_some(known_frames)),
    };
    let expected_frames = range_end_opt
        .map(|end| end.saturating_sub(range_start))
        .unwrap_or(0);

    let mut bus_l = Vec::with_capacity(expected_frames);
    let mut bus_r = Vec::with_capacity(expected_frames);
    let mut dry_buf = (options.bypass == BypassMode::Matched && per_channel)
        .then(|| (Vec::with_capacity(expected_frames), Vec::with_capacity(expected_frames)));

    // Empty active stems with known length produce stereo silence (`AGENTS.md` §3.6).
    if active_stems.is_empty() && expected_frames > 0 {
        bus_l.resize(expected_frames, 0.0);
        bus_r.resize(expected_frames, 0.0);
        if let Some((ref mut dl, ref mut dr)) = dry_buf {
            dl.resize(expected_frames, 0.0);
            dr.resize(expected_frames, 0.0);
        }
        let sum_metrics = measure_stereo_sum_metrics(&bus_l, &bus_r, sr);
        return finish_master_bus_render(
            sr,
            expected_frames,
            analysis.clone(),
            sum_metrics,
            bus_l,
            bus_r,
            dry_buf,
            flavor,
            flavor_params,
            options,
            progress,
        );
    }

    reader
        .seek_frame(preroll_start)
        .map_err(|e| DspError::LoudnessMeter(format!("stream rewind failed: {e}")))?;

    const CHUNK_FRAMES: usize = 16_384;
    let mut pre_channel_acc = (per_channel && dry_buf.is_none() && options.bypass != BypassMode::Raw)
        .then(|| StereoSumAccumulator::new(sr));
    let mut pre_scratch_l = if pre_channel_acc.is_some() {
        vec![0.0_f32; CHUNK_FRAMES]
    } else {
        Vec::new()
    };
    let mut pre_scratch_r = if pre_channel_acc.is_some() {
        vec![0.0_f32; CHUNK_FRAMES]
    } else {
        Vec::new()
    };
    let flavor_label = flavor.display_name();
    emit_progress(
        progress,
        ProgressEvent::determinate(ProgressStage::MasterBus, 0.0, flavor_label),
    );

    // Pre-roll settling loop: read up to `range_start`, advancing preconditioners and any
    // per-channel flavor stage while discarding output samples.
    let mut pos = reader.current_frame();
    if pos < range_start {
        let mut discard_l = vec![0.0_f32; CHUNK_FRAMES.min(range_start - pos)];
        let mut discard_r = vec![0.0_f32; CHUNK_FRAMES.min(range_start - pos)];
        while pos < range_start {
            let want = CHUNK_FRAMES.min(range_start - pos);
            let Some(chunk) = reader
                .read_chunk(want)
                .map_err(|e| DspError::LoudnessMeter(format!("stream read failed: {e}")))?
            else {
                break;
            };
            let len = chunk.num_frames.min(range_start - pos);
            if len == 0 {
                continue;
            }
            discard_l[..len].fill(0.0);
            discard_r[..len].fill(0.0);
            mix_reader_chunk_into_stereo(
                &chunk,
                len,
                &mut active_stems,
                (options.bypass != BypassMode::Raw).then_some((flavor, per_channel, flavor_params)),
                &mut discard_l[..len],
                &mut discard_r[..len],
                None,
            );
            pos += len;
        }
    }

    loop {
        let want = match range_end_opt {
            Some(end_frame) => {
                let remaining = end_frame.saturating_sub(range_start + bus_l.len());
                if remaining == 0 {
                    break;
                }
                CHUNK_FRAMES.min(remaining)
            }
            None => CHUNK_FRAMES,
        };
        let Some(chunk) = reader
            .read_chunk(want)
            .map_err(|e| DspError::LoudnessMeter(format!("stream read failed: {e}")))?
        else {
            break;
        };
        let len = match range_end_opt {
            Some(end_frame) => chunk
                .num_frames
                .min(end_frame.saturating_sub(range_start + bus_l.len())),
            None => chunk.num_frames,
        };
        if len == 0 {
            continue;
        }
        let start = bus_l.len();
        let end = start + len;
        bus_l.resize(end, 0.0);
        bus_r.resize(end, 0.0);
        if pre_channel_acc.is_some() {
            pre_scratch_l[..len].fill(0.0);
            pre_scratch_r[..len].fill(0.0);
            mix_reader_chunk_into_stereo(
                &chunk,
                len,
                &mut active_stems,
                (options.bypass != BypassMode::Raw).then_some((flavor, per_channel, flavor_params)),
                &mut bus_l[start..end],
                &mut bus_r[start..end],
                Some((&mut pre_scratch_l[..len], &mut pre_scratch_r[..len])),
            );
            if let Some(acc) = pre_channel_acc.as_mut() {
                acc.push_chunk(&pre_scratch_l[..len], &pre_scratch_r[..len]);
            }
        } else {
            let dry_slices = dry_buf.as_mut().map(|(dl, dr)| {
                dl.resize(end, 0.0);
                dr.resize(end, 0.0);
                (&mut dl[start..end], &mut dr[start..end])
            });

            mix_reader_chunk_into_stereo(
                &chunk,
                len,
                &mut active_stems,
                (options.bypass != BypassMode::Raw).then_some((flavor, per_channel, flavor_params)),
                &mut bus_l[start..end],
                &mut bus_r[start..end],
                dry_slices,
            );
        }

        if expected_frames > 0 {
            let frac = (end as f32 / expected_frames as f32).clamp(0.0, 1.0);
            emit_progress(
                progress,
                ProgressEvent::determinate(ProgressStage::MasterBus, frac, flavor_label),
            );
        }
    }

    let n_frames = bus_l.len();
    if n_frames == 0 {
        return Err(DspError::EmptyInput);
    }

    if options.bypass == BypassMode::Matched && !per_channel {
        dry_buf = Some((bus_l.clone(), bus_r.clone()));
    }

    let sum_metrics = if let Some(acc) = pre_channel_acc {
        acc.finish(n_frames)
    } else if let Some((ref dl, ref dr)) = dry_buf {
        measure_stereo_sum_metrics(dl, dr, sr)
    } else {
        measure_stereo_sum_metrics(&bus_l, &bus_r, sr)
    };

    finish_master_bus_render(
        sr,
        n_frames,
        analysis.clone(),
        sum_metrics,
        bus_l,
        bus_r,
        dry_buf,
        flavor,
        flavor_params,
        options,
        progress,
    )
}

/// Executes Pass 2 master bus processing while reporting determinate frame progress.
pub fn render_master_bus_with_progress(
    prepared: &PreparedSession,
    flavor: &mut dyn MasteringFlavor,
    options: &PipelineOptions,
    progress: Option<&ProgressCallback>,
) -> Result<MasterBusRender, DspError> {
    let sr = prepared.sample_rate;
    if sr == 0 {
        return Err(DspError::InvalidSampleRate(sr));
    }
    let n_frames = prepared.num_frames;
    if n_frames == 0 {
        return Err(DspError::EmptyInput);
    }

    emit_progress(
        progress,
        ProgressEvent::determinate(ProgressStage::MasterBus, 0.0, flavor.display_name()),
    );

    // Optional per-channel flavor stage prior to summing; avoid redundant dry buffers when not bypassing.
    let channel_slots: usize = prepared.stems.iter().map(|s| s.audio.num_channels()).sum();
    flavor.prepare(sr, channel_slots);
    flavor.reset();

    let flavor_params = FlavorParams {
        drive: options.macros.drive.clamp(0.0, 1.0),
        glue: options.macros.glue.clamp(0.0, 1.0),
    };

    let (bus_l, bus_r, dry_buf, sum_metrics) = if options.bypass == BypassMode::Raw {
        let sum = sum_preconditioned_stems(&prepared.stems, n_frames);
        let metrics = measure_stereo_sum_metrics(&sum.0, &sum.1, sr);
        (sum.0, sum.1, None, metrics)
    } else if flavor.has_per_channel_stage() {
        let pre_sum = sum_preconditioned_stems(&prepared.stems, n_frames);
        let metrics = measure_stereo_sum_metrics(&pre_sum.0, &pre_sum.1, sr);
        let dry = (options.bypass == BypassMode::Matched).then_some(pre_sum);
        let (bl, br) =
            sum_with_per_channel_flavor(&prepared.stems, n_frames, flavor, flavor_params);
        (bl, br, dry, metrics)
    } else {
        let sum = sum_preconditioned_stems(&prepared.stems, n_frames);
        let metrics = measure_stereo_sum_metrics(&sum.0, &sum.1, sr);
        if options.bypass == BypassMode::Matched {
            let dry = sum.clone();
            (sum.0, sum.1, Some(dry), metrics)
        } else {
            (sum.0, sum.1, None, metrics)
        }
    };

    finish_master_bus_render(
        sr,
        n_frames,
        prepared.analysis.clone(),
        sum_metrics,
        bus_l,
        bus_r,
        dry_buf,
        flavor,
        flavor_params,
        options,
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_master_bus_render(
    sr: u32,
    n_frames: usize,
    analysis: SessionAnalysis,
    sum_metrics: StereoSumMetrics,
    mut bus_l: Vec<f32>,
    mut bus_r: Vec<f32>,
    mut dry_buf: Option<(Vec<f32>, Vec<f32>)>,
    flavor: &mut dyn MasteringFlavor,
    flavor_params: FlavorParams,
    options: &PipelineOptions,
    progress: Option<&ProgressCallback>,
) -> Result<MasterBusRender, DspError> {
    let flavor_label = flavor.display_name();

    if options.bypass == BypassMode::Raw {
        emit_progress(
            progress,
            ProgressEvent::determinate(ProgressStage::MasterBus, 1.0, "RAW"),
        );
        return Ok(MasterBusRender {
            left: bus_l,
            right: bus_r,
            analysis,
            sum_metrics,
            auto_calibrate_gain_db: 0.0,
            max_flavor_gr_db: 0.0,
            avg_flavor_gr_db: 0.0,
        });
    }

    let auto_cal_db = calc_auto_calibrate_gain_db_with_params(
        sum_metrics.integrated_lufs,
        sum_metrics.crest_factor_db,
        flavor.calibration_ref_lufs(),
        flavor.calibration_crest_slope(),
    );
    let cal_lin = db_to_lin_f32(auto_cal_db);
    let mut tone_eq = ToneTiltEq::new(sr, options.macros.tone);
    tone_eq.set_tone_immediate(options.macros.tone);
    let mut width_ms = WidthBassMono::new(sr, options.macros.width);
    width_ms.set_width_immediate(options.macros.width);

    let mut max_flavor_gr_db = 0.0_f32;
    let mut gr_sum = 0.0_f64;
    let report_stride = (n_frames / 50).max(4096);

    for i in 0..n_frames {
        let in_l = bus_l[i] * cal_lin;
        let in_r = bus_r[i] * cal_lin;
        let (fl, fr) = flavor.process_bus_sample(in_l, in_r, flavor_params);
        let gr = flavor.gain_reduction_db().max(0.0);
        max_flavor_gr_db = max_flavor_gr_db.max(gr);
        gr_sum += f64::from(gr);

        let (tl, tr) = tone_eq.process_stereo(fl, fr, options.macros.tone);
        let (wl, wr) = width_ms.process_stereo(tl, tr, options.macros.width);
        bus_l[i] = wl;
        bus_r[i] = wr;

        if progress.is_some() && i > 0 && i % report_stride == 0 {
            emit_progress(
                progress,
                ProgressEvent::determinate(
                    ProgressStage::MasterBus,
                    i as f32 / n_frames as f32,
                    flavor_label,
                ),
            );
        }
    }

    emit_progress(
        progress,
        ProgressEvent::determinate(ProgressStage::MasterBus, 1.0, flavor_label),
    );

    let avg_flavor_gr_db = (gr_sum / n_frames as f64) as f32;

    if let Some((mut dry_l, mut dry_r)) = dry_buf.take() {
        match_dry_buffer_to_wet_lufs(&mut dry_l, &mut dry_r, &bus_l, &bus_r, sr)?;
        bus_l = dry_l;
        bus_r = dry_r;
    }

    Ok(MasterBusRender {
        left: bus_l,
        right: bus_r,
        analysis,
        sum_metrics,
        auto_calibrate_gain_db: auto_cal_db,
        max_flavor_gr_db,
        avg_flavor_gr_db,
    })
}

/// Executes Pass 2 (summing + auto-calibrate + flavor + macros + limiter) on a [`PreparedSession`].
pub fn process_prepared_session(
    prepared: &PreparedSession,
    flavor: &mut dyn MasteringFlavor,
    options: &PipelineOptions,
) -> Result<PipelineOutput, DspError> {
    let mut rendered = render_master_bus(prepared, flavor, options)?;

    let finalizer = if options.bypass == BypassMode::Raw {
        let pre_lufs = measure_stereo_lufs(&rendered.left, &rendered.right, prepared.sample_rate)?;
        limit_normalized_stereo(
            &mut rendered.left,
            &mut rendered.right,
            prepared.sample_rate,
            options.true_peak_ceiling_dbtp,
            options.limiter_lookahead_ms,
            pre_lufs,
            0.0,
        )?
    } else {
        normalize_and_limit_stereo(
            &mut rendered.left,
            &mut rendered.right,
            prepared.sample_rate,
            options.target_lufs,
            options.true_peak_ceiling_dbtp,
            options.limiter_lookahead_ms,
        )?
    };

    Ok(PipelineOutput {
        left: rendered.left,
        right: rendered.right,
        analysis: rendered.analysis,
        sum_metrics: rendered.sum_metrics,
        auto_calibrate_gain_db: rendered.auto_calibrate_gain_db,
        finalizer,
        max_flavor_gr_db: rendered.max_flavor_gr_db,
        avg_flavor_gr_db: rendered.avg_flavor_gr_db,
    })
}

fn sum_preconditioned_stems(stems: &[PreconditionedStem], n_frames: usize) -> (Vec<f32>, Vec<f32>) {
    let mut sum_l = vec![0.0_f32; n_frames];
    let mut sum_r = vec![0.0_f32; n_frames];
    for stem in stems {
        match &stem.audio {
            StemChannels::Mono(ch) => {
                let (gl, gr) = pan_gains_mono(stem.pan);
                for (i, &s) in ch.iter().enumerate() {
                    sum_l[i] += s * gl;
                    sum_r[i] += s * gr;
                }
            }
            StemChannels::Stereo([l, r]) => {
                let (gl, gr) = balance_gains_stereo(stem.pan);
                for (i, (&sl, &sr)) in l.iter().zip(r.iter()).enumerate() {
                    sum_l[i] += sl * gl;
                    sum_r[i] += sr * gr;
                }
            }
        }
    }
    (sum_l, sum_r)
}

fn sum_with_per_channel_flavor(
    stems: &[PreconditionedStem],
    n_frames: usize,
    flavor: &mut dyn MasteringFlavor,
    params: FlavorParams,
) -> (Vec<f32>, Vec<f32>) {
    let mut sum_l = vec![0.0_f32; n_frames];
    let mut sum_r = vec![0.0_f32; n_frames];
    let mut slot = 0usize;

    for stem in stems {
        match &stem.audio {
            StemChannels::Mono(ch) => {
                let (gl, gr) = pan_gains_mono(stem.pan);
                for (i, &s) in ch.iter().enumerate() {
                    let y = flavor.process_channel_sample(slot, stem.track_index, 0, s, params);
                    sum_l[i] += y * gl;
                    sum_r[i] += y * gr;
                }
                slot += 1;
            }
            StemChannels::Stereo([l, r]) => {
                let (gl, gr) = balance_gains_stereo(stem.pan);
                let slot_l = slot;
                let slot_r = slot + 1;
                for (i, (&sl, &sr)) in l.iter().zip(r.iter()).enumerate() {
                    let yl =
                        flavor.process_channel_sample(slot_l, stem.track_index, 0, sl, params);
                    let yr =
                        flavor.process_channel_sample(slot_r, stem.track_index, 1, sr, params);
                    sum_l[i] += yl * gl;
                    sum_r[i] += yr * gr;
                }
                slot += 2;
            }
        }
    }

    (sum_l, sum_r)
}

/// Zero-allocation real-time master bus chain for `cpal` preview (`docs/FEASIBILITY.md` §4.1).
pub struct MasterBusProcessor {
    flavor: Box<dyn MasteringFlavor>,
    auto_cal_lin: f32,
    tone_eq: ToneTiltEq,
    width_ms: WidthBassMono,
    ab_bypass: LoudnessMatchedBypass,
    limiter: TruePeakLimiter,
    vu: VuBallistics,
}

impl MasterBusProcessor {
    #[must_use]
    pub fn new(
        mut flavor: Box<dyn MasteringFlavor>,
        sample_rate: u32,
        num_channel_slots: usize,
        initial_macros: MacroSettings,
        ceiling_dbtp: f32,
        lookahead_ms: f32,
    ) -> Self {
        flavor.prepare(sample_rate, num_channel_slots);
        Self {
            flavor,
            auto_cal_lin: 1.0,
            tone_eq: ToneTiltEq::new(sample_rate, initial_macros.tone),
            width_ms: WidthBassMono::new(sample_rate, initial_macros.width),
            ab_bypass: LoudnessMatchedBypass::new(sample_rate, BypassMode::Off),
            limiter: TruePeakLimiter::new(sample_rate, ceiling_dbtp, lookahead_ms),
            vu: VuBallistics::new(sample_rate),
        }
    }

    pub fn set_auto_calibrate_gain_db(&mut self, gain_db: f32) {
        self.auto_cal_lin = db_to_lin_f32(gain_db);
    }

    pub fn set_ceiling_dbtp(&mut self, ceiling_dbtp: f32) {
        self.limiter.set_ceiling_dbtp(ceiling_dbtp);
    }

    pub fn flavor_mut(&mut self) -> &mut dyn MasteringFlavor {
        self.flavor.as_mut()
    }

    /// Processes a single stereo frame with zero heap allocations.
    #[inline]
    pub fn process_stereo_frame(
        &mut self,
        dry_l: f32,
        dry_r: f32,
        flavor_in_l: f32,
        flavor_in_r: f32,
        macros: MacroSettings,
        bypass: BypassMode,
    ) -> (f32, f32) {
        let params = FlavorParams {
            drive: macros.drive.clamp(0.0, 1.0),
            glue: macros.glue.clamp(0.0, 1.0),
        };
        let cal_l = flavor_in_l * self.auto_cal_lin;
        let cal_r = flavor_in_r * self.auto_cal_lin;
        let (fl, fr) = self.flavor.process_bus_sample(cal_l, cal_r, params);
        let _ = self.vu.process(f64::from(self.flavor.gain_reduction_db()));

        let (tl, tr) = self.tone_eq.process_stereo(fl, fr, macros.tone);
        let (wl, wr) = self.width_ms.process_stereo(tl, tr, macros.width);
        let (bl, br) = self
            .ab_bypass
            .process_stereo(dry_l, dry_r, wl, wr, bypass);
        self.limiter.process_sample(bl, br)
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

    pub fn reset(&mut self, bypass: BypassMode) {
        self.flavor.reset();
        self.tone_eq.reset();
        self.width_ms.reset();
        self.ab_bypass.reset(bypass);
        self.limiter.reset();
        self.vu.reset();
    }
}

struct CutChunk<'a> {
    start: usize,
    left: &'a [f32],
    right: &'a [f32],
    dry: Option<(&'a [f32], &'a [f32])>,
    sr: u32,
    want_dry: bool,
    want_pre_acc: bool,
}

struct CutFinalizeCtx<'a> {
    sr: u32,
    channel_slots: usize,
    analysis: &'a SessionAnalysis,
    per_channel: bool,
    flavor_params: FlavorParams,
    options: &'a PipelineOptions,
    progress: Option<&'a ProgressCallback>,
}

/// Per-Cut streaming accumulator shared by the RAM and chunk-reader multi-Cut fan-out loops.
struct CutAccumulator {
    orig_index: usize,
    start_frame: usize,
    end_frame: usize,
    bus_l: Vec<f32>,
    bus_r: Vec<f32>,
    dry_buf: Option<(Vec<f32>, Vec<f32>)>,
    pre_channel_acc: Option<StereoSumAccumulator>,
    finished: bool,
}

impl CutAccumulator {
    fn new(orig_index: usize, range: FrameRange) -> Self {
        Self {
            orig_index,
            start_frame: range.start_frame,
            end_frame: range.end_frame,
            bus_l: Vec::new(),
            bus_r: Vec::new(),
            dry_buf: None,
            pre_channel_acc: None,
            finished: false,
        }
    }

    fn ensure_allocated(&mut self, sr: u32, want_dry: bool, want_pre_acc: bool) {
        if !self.bus_l.is_empty() || !self.bus_r.is_empty() {
            return;
        }
        let cap = self.end_frame.saturating_sub(self.start_frame);
        self.bus_l = Vec::with_capacity(cap);
        self.bus_r = Vec::with_capacity(cap);
        if want_dry {
            self.dry_buf = Some((Vec::with_capacity(cap), Vec::with_capacity(cap)));
        }
        if want_pre_acc {
            self.pre_channel_acc = Some(StereoSumAccumulator::new(sr));
        }
    }

    fn push_overlap(&mut self, chunk: &CutChunk<'_>) {
        if self.finished {
            return;
        }
        let chunk_end = chunk.start + chunk.left.len();
        if chunk_end <= self.start_frame || chunk.start >= self.end_frame {
            return;
        }
        self.ensure_allocated(chunk.sr, chunk.want_dry, chunk.want_pre_acc);
        let ov_start = chunk.start.max(self.start_frame);
        let ov_end = chunk_end.min(self.end_frame);
        let src_start = ov_start - chunk.start;
        let src_end = ov_end - chunk.start;
        self.bus_l.extend_from_slice(&chunk.left[src_start..src_end]);
        self.bus_r.extend_from_slice(&chunk.right[src_start..src_end]);
        if let Some((cdl, cdr)) = chunk.dry {
            if let Some((ref mut dl, ref mut dr)) = self.dry_buf {
                dl.extend_from_slice(&cdl[src_start..src_end]);
                dr.extend_from_slice(&cdr[src_start..src_end]);
            }
            if let Some(ref mut acc) = self.pre_channel_acc {
                acc.push_chunk(&cdl[src_start..src_end], &cdr[src_start..src_end]);
            }
        }
    }

    fn finalize_if_complete<E: From<DspError>>(
        &mut self,
        stream_end: usize,
        force_eof: bool,
        ctx: &CutFinalizeCtx<'_>,
        make_flavor: &mut dyn FnMut() -> Box<dyn MasteringFlavor>,
        on_cut_ready: &mut dyn FnMut(usize, MasterBusRender) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.finished || (!force_eof && stream_end < self.end_frame) {
            return Ok(());
        }
        self.finished = true;
        let n_frames = self.bus_l.len();
        if n_frames == 0 {
            return Err(DspError::EmptyInput.into());
        }

        let bus_l = std::mem::take(&mut self.bus_l);
        let bus_r = std::mem::take(&mut self.bus_r);
        let mut dry_buf = self.dry_buf.take();
        let pre_channel_acc = self.pre_channel_acc.take();

        if ctx.options.bypass == BypassMode::Matched && !ctx.per_channel {
            dry_buf = Some((bus_l.clone(), bus_r.clone()));
        }

        let sum_metrics = if let Some(acc) = pre_channel_acc {
            acc.finish(n_frames)
        } else if let Some((ref dl, ref dr)) = dry_buf {
            measure_stereo_sum_metrics(dl, dr, ctx.sr)
        } else {
            measure_stereo_sum_metrics(&bus_l, &bus_r, ctx.sr)
        };

        // Run each Cut's bus stage on a fresh flavor instance so overlapping Cuts never
        // share bus state or reset the streaming per-channel stage mid-pass.
        let mut bus_flavor = make_flavor();
        bus_flavor.prepare(ctx.sr, ctx.channel_slots);
        bus_flavor.reset();

        let rendered = finish_master_bus_render(
            ctx.sr,
            n_frames,
            ctx.analysis.clone(),
            sum_metrics,
            bus_l,
            bus_r,
            dry_buf,
            bus_flavor.as_mut(),
            ctx.flavor_params,
            ctx.options,
            ctx.progress,
        )?;
        on_cut_ready(self.orig_index, rendered)
    }
}

/// Streams borrowed in-memory session tracks in a single forward pass, fanning decoded chunks
/// across multiple (possibly overlapping) `ranges` and invoking `on_cut_ready` immediately as
/// the stream passes each Cut's `end_frame`.
///
/// Matches [`render_cuts_from_reader_with_progress`] bit-for-bit.
pub fn render_cuts_streaming_with_progress<E: From<DspError>>(
    session: &MultitrackSession,
    existing_analysis: Option<&SessionAnalysis>,
    ranges: &[FrameRange],
    make_flavor: &mut dyn FnMut() -> Box<dyn MasteringFlavor>,
    options: &PipelineOptions,
    progress: Option<&ProgressCallback>,
    on_cut_ready: &mut dyn FnMut(usize, MasterBusRender) -> Result<(), E>,
) -> Result<SessionAnalysis, E> {
    if ranges.is_empty() {
        return Err(DspError::EmptyInput.into());
    }
    let (sr, n_frames) = validate_session_for_prepare(session)?;
    let analysis = if let Some(existing) = existing_analysis {
        existing.clone()
    } else {
        emit_progress(
            progress,
            ProgressEvent::indeterminate(
                ProgressStage::Analysis,
                format!("{} tracks", session.tracks.len()),
            ),
        );
        analyze_session_with_mode(
            session,
            options.auto_gain_target_dbfs,
            options.tame_crest_threshold_db,
            options.auto_trim_mode,
        )
    };

    let any_solo = session
        .tracks
        .iter()
        .any(|t| options.tracks.get(&t.track_index).is_some_and(|c| c.solo));

    let mut active_stems: Vec<StreamingStem<'_>> = Vec::with_capacity(session.tracks.len());
    let mut channel_slots = 0usize;
    for (idx, track) in session.tracks.iter().enumerate() {
        let cfg = options.tracks.get(&track.track_index);
        let muted = cfg.is_some_and(|c| c.mute);
        let soloed = cfg.is_some_and(|c| c.solo);
        if muted || (any_solo && !soloed) {
            continue;
        }

        let stem_analysis = find_stem_analysis(&analysis, idx, track.track_index);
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

        active_stems.push(StreamingStem {
            track,
            cond: ChannelPreconditioner::new(
                sr,
                options.subsonic_hpf_hz,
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

    let mut stream_flavor = make_flavor();
    stream_flavor.prepare(sr, channel_slots);
    stream_flavor.reset();
    let flavor_params = FlavorParams {
        drive: options.macros.drive.clamp(0.0, 1.0),
        glue: options.macros.glue.clamp(0.0, 1.0),
    };
    let per_channel = options.bypass != BypassMode::Raw && stream_flavor.has_per_channel_stage();
    let want_dry = options.bypass == BypassMode::Matched && per_channel;
    let want_pre_acc = per_channel && !want_dry && options.bypass != BypassMode::Raw;
    let flavor_label = stream_flavor.display_name().to_owned();

    let mut clamped_ranges = Vec::with_capacity(ranges.len());
    for (idx, r) in ranges.iter().enumerate() {
        let start = r.start_frame.min(n_frames);
        let end = r.end_frame.min(n_frames);
        if end <= start {
            return Err(DspError::EmptyInput.into());
        }
        clamped_ranges.push((
            idx,
            FrameRange {
                preroll_start_frame: r.preroll_start_frame.min(start),
                start_frame: start,
                end_frame: end,
            },
        ));
    }

    let first_preroll = clamped_ranges
        .iter()
        .map(|(_, r)| r.preroll_start_frame)
        .min()
        .unwrap_or(0);
    let first_start = clamped_ranges
        .iter()
        .map(|(_, r)| r.start_frame)
        .min()
        .unwrap_or(0);
    let max_end = clamped_ranges
        .iter()
        .map(|(_, r)| r.end_frame)
        .max()
        .unwrap_or(0);
    let span_frames = max_end.saturating_sub(first_start).max(1);

    let mut accs: Vec<CutAccumulator> = clamped_ranges
        .into_iter()
        .map(|(orig_idx, r)| CutAccumulator::new(orig_idx, r))
        .collect();

    emit_progress(
        progress,
        ProgressEvent::determinate(ProgressStage::MasterBus, 0.0, flavor_label.clone()),
    );

    // Pre-roll settling from `first_preroll` up to `first_start`.
    let mut pos = first_preroll;
    while pos < first_start {
        let end = (pos + STREAM_CHUNK_FRAMES).min(first_start);
        let mut slot = 0usize;
        for stem in &mut active_stems {
            let trk_idx = stem.track.track_index;
            match &stem.track.audio {
                StemChannels::Mono(src) => {
                    let s_end = end.min(src.len());
                    for &raw in &src[pos.min(s_end)..s_end] {
                        let y = stem.cond.process_mono_sample(raw);
                        if per_channel {
                            let _ = stream_flavor.process_channel_sample(
                                slot,
                                trk_idx,
                                0,
                                y,
                                flavor_params,
                            );
                        }
                    }
                    slot += 1;
                }
                StemChannels::Stereo([src_l, src_r]) => {
                    let s_end = end.min(src_l.len().min(src_r.len()));
                    for i in pos.min(s_end)..s_end {
                        let (yl, yr) = stem.cond.process_stereo_sample(src_l[i], src_r[i]);
                        if per_channel {
                            let _ = stream_flavor.process_channel_sample(
                                slot,
                                trk_idx,
                                0,
                                yl,
                                flavor_params,
                            );
                            let _ = stream_flavor.process_channel_sample(
                                slot + 1,
                                trk_idx,
                                1,
                                yr,
                                flavor_params,
                            );
                        }
                    }
                    slot += 2;
                }
            }
        }
        pos = end;
    }

    let mut chunk_l = vec![0.0_f32; STREAM_CHUNK_FRAMES];
    let mut chunk_r = vec![0.0_f32; STREAM_CHUNK_FRAMES];
    let mut chunk_dry_l = if per_channel {
        vec![0.0_f32; STREAM_CHUNK_FRAMES]
    } else {
        Vec::new()
    };
    let mut chunk_dry_r = if per_channel {
        vec![0.0_f32; STREAM_CHUNK_FRAMES]
    } else {
        Vec::new()
    };

    while pos < max_end {
        let end = (pos + STREAM_CHUNK_FRAMES).min(max_end);
        let len = end - pos;
        chunk_l[..len].fill(0.0);
        chunk_r[..len].fill(0.0);
        if per_channel {
            chunk_dry_l[..len].fill(0.0);
            chunk_dry_r[..len].fill(0.0);
        }

        let mut slot = 0usize;
        for stem in &mut active_stems {
            let trk_idx = stem.track.track_index;
            let gl = stem.gain_l;
            let gr = stem.gain_r;
            match &stem.track.audio {
                StemChannels::Mono(src) => {
                    let s_end = end.min(src.len());
                    for (local, &raw) in src[pos.min(s_end)..s_end].iter().enumerate() {
                        let y = stem.cond.process_mono_sample(raw);
                        if per_channel {
                            chunk_dry_l[local] += y * gl;
                            chunk_dry_r[local] += y * gr;
                            let wet = stream_flavor.process_channel_sample(
                                slot,
                                trk_idx,
                                0,
                                y,
                                flavor_params,
                            );
                            chunk_l[local] += wet * gl;
                            chunk_r[local] += wet * gr;
                        } else {
                            chunk_l[local] += y * gl;
                            chunk_r[local] += y * gr;
                        }
                    }
                    slot += 1;
                }
                StemChannels::Stereo([src_l, src_r]) => {
                    let s_end = end.min(src_l.len().min(src_r.len()));
                    for i in pos.min(s_end)..s_end {
                        let local = i - pos;
                        let (yl, yr) = stem.cond.process_stereo_sample(src_l[i], src_r[i]);
                        if per_channel {
                            chunk_dry_l[local] += yl * gl;
                            chunk_dry_r[local] += yr * gr;
                            let wl = stream_flavor.process_channel_sample(
                                slot,
                                trk_idx,
                                0,
                                yl,
                                flavor_params,
                            );
                            let wr = stream_flavor.process_channel_sample(
                                slot + 1,
                                trk_idx,
                                1,
                                yr,
                                flavor_params,
                            );
                            chunk_l[local] += wl * gl;
                            chunk_r[local] += wr * gr;
                        } else {
                            chunk_l[local] += yl * gl;
                            chunk_r[local] += yr * gr;
                        }
                    }
                    slot += 2;
                }
            }
        }

        let cut_chunk = CutChunk {
            start: pos,
            left: &chunk_l[..len],
            right: &chunk_r[..len],
            dry: per_channel.then(|| (&chunk_dry_l[..len], &chunk_dry_r[..len])),
            sr,
            want_dry,
            want_pre_acc,
        };
        let fctx = CutFinalizeCtx {
            sr,
            channel_slots,
            analysis: &analysis,
            per_channel,
            flavor_params,
            options,
            progress,
        };
        for acc in &mut accs {
            acc.push_overlap(&cut_chunk);
            acc.finalize_if_complete(end, false, &fctx, make_flavor, on_cut_ready)?;
        }

        pos = end;
        let frac = (pos.saturating_sub(first_start) as f32 / span_frames as f32).clamp(0.0, 1.0);
        emit_progress(
            progress,
            ProgressEvent::determinate(ProgressStage::MasterBus, frac, flavor_label.clone()),
        );
    }

    let fctx = CutFinalizeCtx {
        sr,
        channel_slots,
        analysis: &analysis,
        per_channel,
        flavor_params,
        options,
        progress,
    };
    for acc in &mut accs {
        acc.finalize_if_complete(pos, true, &fctx, make_flavor, on_cut_ready)?;
    }

    Ok(analysis)
}

/// Streams multitrack stems from `reader` in a single forward pass, seeking/skipping to
/// `max(0, first_cut.start - 0.5s)`, fanning chunks across multiple (possibly overlapping)
/// `ranges`, finalizing/releasing each Cut immediately upon passing its `end_frame`, and
/// stopping at `max(cut.end)`.
///
/// Matches [`render_cuts_streaming_with_progress`] bit-for-bit.
pub fn render_cuts_from_reader_with_progress<E: From<DspError>>(
    reader: &mut dyn MultitrackChunkReader,
    analysis: &SessionAnalysis,
    ranges: &[FrameRange],
    make_flavor: &mut dyn FnMut() -> Box<dyn MasteringFlavor>,
    options: &PipelineOptions,
    progress: Option<&ProgressCallback>,
    on_cut_ready: &mut dyn FnMut(usize, MasterBusRender) -> Result<(), E>,
) -> Result<(), E> {
    if ranges.is_empty() {
        return Err(DspError::EmptyInput.into());
    }
    let probe = reader.probe().clone();
    let sr = probe.metadata.sample_rate;
    if sr == 0 {
        return Err(DspError::InvalidSampleRate(0).into());
    }
    let known_frames = probe.metadata.num_frames;

    let (mut active_stems, channel_slots) = build_active_reader_stems(
        &probe,
        analysis,
        &options.tracks,
        sr,
        options.subsonic_hpf_hz,
        false,
    );

    let mut stream_flavor = make_flavor();
    stream_flavor.prepare(sr, channel_slots);
    stream_flavor.reset();
    let flavor_params = FlavorParams {
        drive: options.macros.drive.clamp(0.0, 1.0),
        glue: options.macros.glue.clamp(0.0, 1.0),
    };
    let per_channel = options.bypass != BypassMode::Raw && stream_flavor.has_per_channel_stage();
    let want_dry = options.bypass == BypassMode::Matched && per_channel;
    let want_pre_acc = per_channel && !want_dry && options.bypass != BypassMode::Raw;
    let flavor_label = stream_flavor.display_name().to_owned();

    let mut clamped_ranges = Vec::with_capacity(ranges.len());
    for (idx, r) in ranges.iter().enumerate() {
        let start = if known_frames > 0 {
            r.start_frame.min(known_frames)
        } else {
            r.start_frame
        };
        let end = if known_frames > 0 {
            r.end_frame.min(known_frames)
        } else {
            r.end_frame
        };
        if end <= start {
            return Err(DspError::EmptyInput.into());
        }
        clamped_ranges.push((
            idx,
            FrameRange {
                preroll_start_frame: r.preroll_start_frame.min(start),
                start_frame: start,
                end_frame: end,
            },
        ));
    }

    let first_preroll = clamped_ranges
        .iter()
        .map(|(_, r)| r.preroll_start_frame)
        .min()
        .unwrap_or(0);
    let first_start = clamped_ranges
        .iter()
        .map(|(_, r)| r.start_frame)
        .min()
        .unwrap_or(0);
    let max_end = clamped_ranges
        .iter()
        .map(|(_, r)| r.end_frame)
        .max()
        .unwrap_or(0);
    let span_frames = max_end.saturating_sub(first_start).max(1);

    let mut accs: Vec<CutAccumulator> = clamped_ranges
        .into_iter()
        .map(|(orig_idx, r)| CutAccumulator::new(orig_idx, r))
        .collect();

    // Empty active stems produce stereo silence for every Cut.
    if active_stems.is_empty() {
        for acc in &mut accs {
            let n_frames = acc.end_frame.saturating_sub(acc.start_frame);
            if n_frames == 0 {
                return Err(DspError::EmptyInput.into());
            }
            let bus_l = vec![0.0_f32; n_frames];
            let bus_r = vec![0.0_f32; n_frames];
            let dry_buf = (options.bypass == BypassMode::Matched && per_channel)
                .then(|| (vec![0.0_f32; n_frames], vec![0.0_f32; n_frames]));
            let sum_metrics = measure_stereo_sum_metrics(&bus_l, &bus_r, sr);
            let mut bus_flavor = make_flavor();
            bus_flavor.prepare(sr, channel_slots);
            bus_flavor.reset();
            let rendered = finish_master_bus_render(
                sr,
                n_frames,
                analysis.clone(),
                sum_metrics,
                bus_l,
                bus_r,
                dry_buf,
                bus_flavor.as_mut(),
                flavor_params,
                options,
                progress,
            )?;
            on_cut_ready(acc.orig_index, rendered)?;
        }
        return Ok(());
    }

    reader
        .seek_frame(first_preroll)
        .map_err(|e| DspError::LoudnessMeter(format!("stream rewind failed: {e}")))?;

    emit_progress(
        progress,
        ProgressEvent::determinate(ProgressStage::MasterBus, 0.0, flavor_label.clone()),
    );

    // Pre-roll settling up to `first_start`.
    let mut pos = reader.current_frame();
    if pos < first_start {
        let mut discard_l = vec![0.0_f32; STREAM_CHUNK_FRAMES.min(first_start - pos)];
        let mut discard_r = vec![0.0_f32; STREAM_CHUNK_FRAMES.min(first_start - pos)];
        while pos < first_start {
            let want = STREAM_CHUNK_FRAMES.min(first_start - pos);
            let Some(chunk) = reader
                .read_chunk(want)
                .map_err(|e| DspError::LoudnessMeter(format!("stream read failed: {e}")))?
            else {
                break;
            };
            let len = chunk.num_frames.min(first_start - pos);
            if len == 0 {
                continue;
            }
            discard_l[..len].fill(0.0);
            discard_r[..len].fill(0.0);
            mix_reader_chunk_into_stereo(
                &chunk,
                len,
                &mut active_stems,
                (options.bypass != BypassMode::Raw).then_some((
                    stream_flavor.as_mut(),
                    per_channel,
                    flavor_params,
                )),
                &mut discard_l[..len],
                &mut discard_r[..len],
                None,
            );
            pos += len;
        }
    }

    let mut chunk_l = vec![0.0_f32; STREAM_CHUNK_FRAMES];
    let mut chunk_r = vec![0.0_f32; STREAM_CHUNK_FRAMES];
    let mut chunk_dry_l = if per_channel {
        vec![0.0_f32; STREAM_CHUNK_FRAMES]
    } else {
        Vec::new()
    };
    let mut chunk_dry_r = if per_channel {
        vec![0.0_f32; STREAM_CHUNK_FRAMES]
    } else {
        Vec::new()
    };

    while pos < max_end {
        let want = STREAM_CHUNK_FRAMES.min(max_end - pos);
        let Some(chunk) = reader
            .read_chunk(want)
            .map_err(|e| DspError::LoudnessMeter(format!("stream read failed: {e}")))?
        else {
            break;
        };
        let len = chunk.num_frames.min(max_end - pos);
        if len == 0 {
            continue;
        }
        chunk_l[..len].fill(0.0);
        chunk_r[..len].fill(0.0);
        let dry_mut = if per_channel {
            chunk_dry_l[..len].fill(0.0);
            chunk_dry_r[..len].fill(0.0);
            Some((&mut chunk_dry_l[..len], &mut chunk_dry_r[..len]))
        } else {
            None
        };

        mix_reader_chunk_into_stereo(
            &chunk,
            len,
            &mut active_stems,
            (options.bypass != BypassMode::Raw).then_some((
                stream_flavor.as_mut(),
                per_channel,
                flavor_params,
            )),
            &mut chunk_l[..len],
            &mut chunk_r[..len],
            dry_mut,
        );

        let end = pos + len;
        let cut_chunk = CutChunk {
            start: pos,
            left: &chunk_l[..len],
            right: &chunk_r[..len],
            dry: per_channel.then(|| (&chunk_dry_l[..len], &chunk_dry_r[..len])),
            sr,
            want_dry,
            want_pre_acc,
        };
        let fctx = CutFinalizeCtx {
            sr,
            channel_slots,
            analysis,
            per_channel,
            flavor_params,
            options,
            progress,
        };
        for acc in &mut accs {
            acc.push_overlap(&cut_chunk);
            acc.finalize_if_complete(end, false, &fctx, make_flavor, on_cut_ready)?;
        }

        pos = end;
        let frac = (pos.saturating_sub(first_start) as f32 / span_frames as f32).clamp(0.0, 1.0);
        emit_progress(
            progress,
            ProgressEvent::determinate(ProgressStage::MasterBus, frac, flavor_label.clone()),
        );
    }

    let fctx = CutFinalizeCtx {
        sr,
        channel_slots,
        analysis,
        per_channel,
        flavor_params,
        options,
        progress,
    };
    for acc in &mut accs {
        acc.finalize_if_complete(pos, true, &fctx, make_flavor, on_cut_ready)?;
    }

    Ok(())
}
