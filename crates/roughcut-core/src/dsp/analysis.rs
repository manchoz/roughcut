//! Pass 1 offline session scan & top-3 energy peak detection (`docs/DSP_MATH.md` §1.1).

use crate::dsp::primitives::EPS_FLOOR;
use crate::dsp::DspError;
use crate::ingest::{MultitrackSession, StemChannels, StemTrack};
use ebur128::{Channel, EbuR128, Mode};
use rayon::prelude::*;
use std::f32::consts::FRAC_1_SQRT_2;

/// Silence threshold in dBFS (`docs/FEASIBILITY.md` §5.4).
pub const SILENCE_THRESHOLD_DBFS: f32 = -70.0;

/// Per-stem metrics computed during Pass 1 offline analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct StemAnalysis {
    pub track_index: usize,
    pub peak_linear: f32,
    pub peak_dbfs: f32,
    pub gated_rms_dbfs: f32,
    pub integrated_lufs: f32,
    pub crest_factor_db: f32,
    pub is_silent: bool,
    /// Closed-form Pass 1 auto-trim (`[-24.0, +24.0]` dB, or `0.0` if silent).
    pub auto_trim_db: f32,
    /// `true` when `!is_silent && crest_factor_db > tame_crest_threshold_db`.
    pub auto_tame_recommended: bool,
}

/// Session-wide Pass 1 scan summary including raw sum metrics and top-3 jump markers.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionAnalysis {
    pub stems: Vec<StemAnalysis>,
    pub raw_sum_lufs: f32,
    pub raw_sum_rms_dbfs: f32,
    pub raw_sum_peak_dbfs: f32,
    pub raw_sum_crest_factor_db: f32,
    /// Up to 3 timestamps (seconds) sorted descending by K-weighted short-term energy.
    pub top_energy_timestamps_sec: Vec<f64>,
}

/// Analyzes a single stem track (`DSP_MATH.md` §1.1 & §1.2).
#[must_use]
pub fn analyze_stem(
    track: &StemTrack,
    sample_rate: u32,
    auto_gain_target_dbfs: f32,
    tame_crest_threshold_db: f32,
) -> StemAnalysis {
    let n_frames = track.audio.len();
    let peak_linear = track.audio.peak_linear();
    let peak_dbfs = if peak_linear <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * (f64::from(peak_linear).max(EPS_FLOOR)).log10() as f32
    };

    let gated_rms_dbfs = compute_gated_rms_dbfs(&track.audio, sample_rate);
    let is_silent = n_frames == 0
        || !gated_rms_dbfs.is_finite()
        || peak_dbfs <= SILENCE_THRESHOLD_DBFS
        || gated_rms_dbfs <= SILENCE_THRESHOLD_DBFS;

    let crest_factor_db = if is_silent {
        0.0
    } else {
        (peak_dbfs - gated_rms_dbfs).max(0.0)
    };

    let integrated_lufs = if is_silent {
        f32::NEG_INFINITY
    } else {
        measure_stem_lufs(&track.audio, sample_rate)
    };

    let auto_trim_db = if is_silent {
        0.0
    } else {
        (auto_gain_target_dbfs - gated_rms_dbfs).clamp(-24.0, 24.0)
    };

    let auto_tame_recommended = !is_silent && crest_factor_db > tame_crest_threshold_db;

    StemAnalysis {
        track_index: track.track_index,
        peak_linear,
        peak_dbfs,
        gated_rms_dbfs,
        integrated_lufs,
        crest_factor_db,
        is_silent,
        auto_trim_db,
        auto_tame_recommended,
    }
}

/// Runs parallel Pass 1 analysis across every stem and computes raw-sum + top-3 peak timestamps.
#[must_use]
pub fn analyze_session(
    session: &MultitrackSession,
    auto_gain_target_dbfs: f32,
    tame_crest_threshold_db: f32,
) -> SessionAnalysis {
    let sr = session.metadata.sample_rate.max(1);
    let stems: Vec<StemAnalysis> = session
        .tracks
        .par_iter()
        .map(|track| analyze_stem(track, sr, auto_gain_target_dbfs, tame_crest_threshold_db))
        .collect();

    let n_frames = session
        .tracks
        .iter()
        .map(|t| t.audio.len())
        .max()
        .unwrap_or(session.metadata.num_frames);

    let (raw_sum_lufs, raw_sum_rms_dbfs, raw_sum_peak_dbfs, top_energy_timestamps_sec) =
        scan_raw_sum_streaming(&session.tracks, n_frames, sr);

    let raw_sum_crest_factor_db = if raw_sum_rms_dbfs.is_finite() && raw_sum_peak_dbfs.is_finite() {
        (raw_sum_peak_dbfs - raw_sum_rms_dbfs).max(0.0)
    } else {
        0.0
    };

    SessionAnalysis {
        stems,
        raw_sum_lufs,
        raw_sum_rms_dbfs,
        raw_sum_peak_dbfs,
        raw_sum_crest_factor_db,
        top_energy_timestamps_sec,
    }
}

fn scan_raw_sum_streaming(
    tracks: &[StemTrack],
    n_frames: usize,
    sample_rate: u32,
) -> (f32, f32, f32, Vec<f64>) {
    if n_frames == 0 || sample_rate == 0 {
        return (
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            Vec::new(),
        );
    }

    let sr_f = f64::from(sample_rate);
    let hop_frames = (sample_rate as usize / 10).max(1);
    let min_window_frames = ((sample_rate as usize * 4) / 10).max(1);
    let block_frames = ((0.050 * sr_f).floor() as usize).max(1);
    let chunk_cap = hop_frames.min(n_frames);
    let mut chunk_l = vec![0.0_f32; chunk_cap];
    let mut chunk_r = vec![0.0_f32; chunk_cap];

    let mut meter = EbuR128::new(2, sample_rate, Mode::I | Mode::M).ok();
    let mut trajectory: Vec<(f64, f64)> = Vec::new();

    let mut raw_sum_peak_lin = 0.0_f32;
    let mut rms_block_sq = 0.0_f64;
    let mut rms_block_count = 0usize;
    let mut rms_active_sum = 0.0_f64;
    let mut rms_active_count = 0usize;
    let mut fallback_max_i = 0usize;
    let mut fallback_max_e = 0.0_f64;
    let silence_thresh = f64::from(SILENCE_THRESHOLD_DBFS);

    let mut pos = 0usize;
    while pos < n_frames {
        let end = (pos + hop_frames).min(n_frames);
        let len = end - pos;
        chunk_l[..len].fill(0.0);
        chunk_r[..len].fill(0.0);

        for track in tracks {
            match &track.audio {
                StemChannels::Mono(ch) => {
                    let avail_end = end.min(ch.len());
                    if pos < avail_end {
                        let count = avail_end - pos;
                        for (i, &s) in ch[pos..avail_end].iter().enumerate().take(count) {
                            let v = s * FRAC_1_SQRT_2;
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
            let sl = chunk_l[i];
            let sr_s = chunk_r[i];
            raw_sum_peak_lin = raw_sum_peak_lin.max(sl.abs()).max(sr_s.abs());

            let vl = f64::from(sl);
            let vr = f64::from(sr_s);
            let e_sum = vl * vl + vr * vr;
            if e_sum > fallback_max_e {
                fallback_max_e = e_sum;
                fallback_max_i = pos + i;
            }

            rms_block_sq += 0.5 * e_sum;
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
            } else if end >= min_window_frames {
                if let Ok(momentary) = m.loudness_momentary() {
                    if momentary.is_finite() {
                        let center_t = (end as f64 / sr_f - 0.200).max(0.0);
                        trajectory.push((center_t, momentary));
                    }
                }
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

    let raw_sum_peak_dbfs = if raw_sum_peak_lin <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * (f64::from(raw_sum_peak_lin).max(EPS_FLOOR)).log10() as f32
    };
    let raw_sum_rms_dbfs = if rms_active_count == 0 {
        f32::NEG_INFINITY
    } else {
        (10.0 * (rms_active_sum / rms_active_count as f64).log10()) as f32
    };
    let raw_sum_lufs = meter
        .as_ref()
        .and_then(|m| m.loudness_global().ok())
        .map_or(f32::NEG_INFINITY, |v| v as f32);

    let markers = select_top_energy_markers(
        trajectory,
        n_frames,
        sample_rate,
        fallback_max_e,
        fallback_max_i,
    );
    (raw_sum_lufs, raw_sum_rms_dbfs, raw_sum_peak_dbfs, markers)
}

/// Computes 50 ms gated RMS (`> -70.0 dBFS` block gate) per `docs/DSP_MATH.md` §1.1.
#[must_use]
pub fn compute_gated_rms_dbfs(audio: &StemChannels, sample_rate: u32) -> f32 {
    match audio {
        StemChannels::Mono(ch) => compute_gated_rms_from_frames(ch.len(), sample_rate, |i| {
            let v = f64::from(ch[i]);
            v * v
        }),
        StemChannels::Stereo([l, r]) => compute_stereo_gated_rms_dbfs(l, r, sample_rate),
    }
}

/// Zero-allocation 50 ms gated RMS (`> -70.0 dBFS` block gate) directly on planar stereo slices.
#[must_use]
pub fn compute_stereo_gated_rms_dbfs(left: &[f32], right: &[f32], sample_rate: u32) -> f32 {
    let n = left.len().min(right.len());
    compute_gated_rms_from_frames(n, sample_rate, |i| {
        let vl = f64::from(left[i]);
        let vr = f64::from(right[i]);
        0.5 * (vl * vl + vr * vr)
    })
}

fn compute_gated_rms_from_frames<F: Fn(usize) -> f64>(
    n_frames: usize,
    sample_rate: u32,
    frame_energy: F,
) -> f32 {
    if n_frames == 0 {
        return f32::NEG_INFINITY;
    }

    let block_frames = ((0.050 * f64::from(sample_rate.max(1))).floor() as usize).max(1);
    let mut active_sum = 0.0_f64;
    let mut active_count = 0usize;

    let mut eval_block = |start: usize, end: usize| {
        let len = end - start;
        if len == 0 {
            return;
        }
        let mut block_sq = 0.0_f64;
        for i in start..end {
            block_sq += frame_energy(i);
        }
        let mean_sq = block_sq / len as f64;
        if mean_sq > 0.0 {
            let block_db = 10.0 * mean_sq.log10();
            if block_db > f64::from(SILENCE_THRESHOLD_DBFS) {
                active_sum += mean_sq;
                active_count += 1;
            }
        }
    };

    if n_frames < block_frames {
        eval_block(0, n_frames);
    } else {
        let mut start = 0usize;
        while start + block_frames <= n_frames {
            eval_block(start, start + block_frames);
            start += block_frames;
        }
    }

    if active_count == 0 {
        f32::NEG_INFINITY
    } else {
        (10.0 * (active_sum / active_count as f64).log10()) as f32
    }
}

/// Measures integrated stereo loudness (`ITU-R BS.1770-4` / `ebur128 Mode::I`).
pub fn measure_stereo_lufs(left: &[f32], right: &[f32], sample_rate: u32) -> Result<f32, DspError> {
    if sample_rate == 0 {
        return Err(DspError::InvalidSampleRate(sample_rate));
    }
    if left.len() != right.len() {
        return Err(DspError::ChannelLengthMismatch);
    }
    if left.is_empty() {
        return Ok(f32::NEG_INFINITY);
    }
    let mut meter = EbuR128::new(2, sample_rate, Mode::I)
        .map_err(|e| DspError::LoudnessMeter(e.to_string()))?;
    let planes: [&[f32]; 2] = [left, right];
    meter
        .add_frames_planar_f32(&planes)
        .map_err(|e| DspError::LoudnessMeter(e.to_string()))?;
    Ok(meter
        .loudness_global()
        .map_or(f32::NEG_INFINITY, |v| v as f32))
}

fn measure_stem_lufs(audio: &StemChannels, sample_rate: u32) -> f32 {
    match audio {
        StemChannels::Mono(ch) => {
            let Ok(mut meter) = EbuR128::new(1, sample_rate, Mode::I) else {
                return f32::NEG_INFINITY;
            };
            let _ = meter.set_channel(0, Channel::Center);
            let planes: [&[f32]; 1] = [ch.as_slice()];
            if meter.add_frames_planar_f32(&planes).is_err() {
                return f32::NEG_INFINITY;
            }
            meter
                .loudness_global()
                .map_or(f32::NEG_INFINITY, |v| v as f32)
        }
        StemChannels::Stereo([l, r]) => {
            let n = l.len().min(r.len());
            measure_stereo_lufs(&l[..n], &r[..n], sample_rate).unwrap_or(f32::NEG_INFINITY)
        }
    }
}

fn select_top_energy_markers(
    trajectory: Vec<(f64, f64)>,
    n_frames: usize,
    sample_rate: u32,
    fallback_max_e: f64,
    fallback_max_i: usize,
) -> Vec<f64> {
    let sr_f = f64::from(sample_rate.max(1));
    if trajectory.is_empty() && n_frames > 0 {
        return if fallback_max_e > 0.0 {
            vec![fallback_max_i as f64 / sr_f]
        } else {
            Vec::new()
        };
    }

    let mut candidates: Vec<(f64, f64)> = Vec::new();
    let m = trajectory.len();
    for i in 0..m {
        let (t, e) = trajectory[i];
        let left_ok = i == 0 || e >= trajectory[i - 1].1;
        let right_ok = i + 1 == m || e > trajectory[i + 1].1;
        if left_ok && right_ok {
            candidates.push((t, e));
        }
    }
    if candidates.is_empty() {
        candidates.extend_from_slice(&trajectory);
    }

    candidates.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
    });

    let duration_sec = n_frames as f64 / sr_f;
    let min_sep = (0.15 * duration_sec).min(15.0);
    let mut selected: Vec<f64> = Vec::with_capacity(3);
    for (t, _e) in candidates {
        if selected.iter().all(|&prev| (t - prev).abs() >= min_sep) {
            selected.push(t);
            if selected.len() == 3 {
                break;
            }
        }
    }

    selected
}
