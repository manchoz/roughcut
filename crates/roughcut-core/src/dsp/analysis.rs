//! Pass 1 offline session scan & top-3 energy peak detection (`docs/DSP_MATH.md` §1.1).

use crate::config::AutoTrimMode;
use crate::dsp::primitives::EPS_FLOOR;
use crate::dsp::DspError;
use crate::ingest::{AudioChunk, MultitrackSession, SessionProbe, StemChannels, StemTrack};
use ebur128::{Channel, EbuR128, Mode};
use rayon::prelude::*;
use std::f32::consts::FRAC_1_SQRT_2;

/// Silence threshold in dBFS (`docs/FEASIBILITY.md` §5.4).
pub const SILENCE_THRESHOLD_DBFS: f32 = -70.0;

/// Duration (in seconds) of each bin in [`SessionAnalysis::sum_rms_envelope_dbfs`].
pub const RMS_ENVELOPE_BIN_SEC: f64 = 0.1;

/// Soft-knee entry of `AutoPeakTamer` (`-6.0 dBFS` threshold - `6.0 / 2` knee width).
pub const TAME_KNEE_ENTRY_DBFS: f32 = -9.0;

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
    /// `100 ms` RMS envelope of the summed stereo signal in dBFS (`f32::NEG_INFINITY` for silent bins).
    pub sum_rms_envelope_dbfs: Vec<f32>,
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

    let auto_trim_db =
        compute_independent_auto_trim_db(gated_rms_dbfs, auto_gain_target_dbfs, is_silent);

    let auto_tame_recommended = should_auto_tame(
        is_silent,
        peak_dbfs,
        auto_trim_db,
        crest_factor_db,
        tame_crest_threshold_db,
    );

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

/// Computes the clamped independent Pass 1 `auto_trim_db` (`[-24.0, +24.0]` dB, `0.0` if silent).
#[must_use]
#[inline]
pub fn compute_independent_auto_trim_db(
    gated_rms_dbfs: f32,
    auto_gain_target_dbfs: f32,
    is_silent: bool,
) -> f32 {
    if is_silent || !gated_rms_dbfs.is_finite() {
        0.0
    } else {
        (auto_gain_target_dbfs - gated_rms_dbfs).clamp(-24.0, 24.0)
    }
}

/// Computes the shared session-linked Pass 1 `auto_trim_db` anchored to the loudest active stem.
#[must_use]
pub fn linked_auto_trim_db_from_rms<I>(active_rms_values: I, auto_gain_target_dbfs: f32) -> f32
where
    I: IntoIterator<Item = f32>,
{
    let max_rms_dbfs = active_rms_values
        .into_iter()
        .filter(|rms| rms.is_finite())
        .fold(f32::NEG_INFINITY, f32::max);
    compute_independent_auto_trim_db(max_rms_dbfs, auto_gain_target_dbfs, !max_rms_dbfs.is_finite())
}

/// Returns `true` when `TAME` should auto-enable: non-silent, crest exceeds threshold, and the
/// post-auto-trim peak clears the `-9.0 dBFS` soft-knee entry.
#[must_use]
#[inline]
pub fn should_auto_tame(
    is_silent: bool,
    peak_dbfs: f32,
    auto_trim_db: f32,
    crest_factor_db: f32,
    tame_crest_threshold_db: f32,
) -> bool {
    !is_silent
        && crest_factor_db > tame_crest_threshold_db
        && (peak_dbfs + auto_trim_db) > TAME_KNEE_ENTRY_DBFS
}

/// Applies the configured [`AutoTrimMode`] and `TAME` knee-entry gate across session stems.
pub fn apply_auto_trim_policy(
    stems: &mut [StemAnalysis],
    auto_gain_target_dbfs: f32,
    tame_crest_threshold_db: f32,
    mode: AutoTrimMode,
) {
    let linked_trim_db = match mode {
        AutoTrimMode::Linked => linked_auto_trim_db_from_rms(
            stems
                .iter()
                .filter(|s| !s.is_silent)
                .map(|s| s.gated_rms_dbfs),
            auto_gain_target_dbfs,
        ),
        AutoTrimMode::Independent | AutoTrimMode::Off => 0.0,
    };

    for stem in stems.iter_mut() {
        stem.auto_trim_db = if stem.is_silent {
            0.0
        } else {
            match mode {
                AutoTrimMode::Linked => linked_trim_db,
                AutoTrimMode::Independent => compute_independent_auto_trim_db(
                    stem.gated_rms_dbfs,
                    auto_gain_target_dbfs,
                    false,
                ),
                AutoTrimMode::Off => 0.0,
            }
        };
        stem.auto_tame_recommended = should_auto_tame(
            stem.is_silent,
            stem.peak_dbfs,
            stem.auto_trim_db,
            stem.crest_factor_db,
            tame_crest_threshold_db,
        );
    }
}

/// Runs parallel Pass 1 analysis across every stem using the default [`AutoTrimMode::Linked`].
#[must_use]
pub fn analyze_session(
    session: &MultitrackSession,
    auto_gain_target_dbfs: f32,
    tame_crest_threshold_db: f32,
) -> SessionAnalysis {
    analyze_session_with_mode(
        session,
        auto_gain_target_dbfs,
        tame_crest_threshold_db,
        AutoTrimMode::Linked,
    )
}

/// Runs parallel Pass 1 analysis across every stem and applies `auto_trim_mode`.
#[must_use]
pub fn analyze_session_with_mode(
    session: &MultitrackSession,
    auto_gain_target_dbfs: f32,
    tame_crest_threshold_db: f32,
    auto_trim_mode: AutoTrimMode,
) -> SessionAnalysis {
    let sr = session.metadata.sample_rate.max(1);
    let mut stems: Vec<StemAnalysis> = session
        .tracks
        .par_iter()
        .map(|track| analyze_stem(track, sr, auto_gain_target_dbfs, tame_crest_threshold_db))
        .collect();
    apply_auto_trim_policy(
        &mut stems,
        auto_gain_target_dbfs,
        tame_crest_threshold_db,
        auto_trim_mode,
    );

    let n_frames = session
        .tracks
        .iter()
        .map(|t| t.audio.len())
        .max()
        .unwrap_or(session.metadata.num_frames);

    let (
        raw_sum_lufs,
        raw_sum_rms_dbfs,
        raw_sum_peak_dbfs,
        top_energy_timestamps_sec,
        sum_rms_envelope_dbfs,
    ) = scan_raw_sum_streaming(&session.tracks, n_frames, sr);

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
        sum_rms_envelope_dbfs,
    }
}

/// Incremental Pass 1 session analyzer consuming chunked multitrack audio without holding
/// the full session in RAM. Matches [`analyze_session`] metrics (50 ms gated RMS, peak, Crest
/// Factor, `auto_trim_db`, `auto_tame_recommended`, raw-sum LUFS/RMS/peak, and top-3 markers).
pub struct StreamingSessionAnalyzer {
    sample_rate: u32,
    auto_gain_target_dbfs: f32,
    auto_trim_mode: AutoTrimMode,
    tame_crest_threshold_db: f32,
    block_frames: usize,
    hop_frames: usize,
    min_window_frames: usize,
    stems: Vec<StreamingStemAcc>,
    raw_meter: Option<EbuR128>,
    raw_peak_lin: f32,
    raw_block_sq: f64,
    raw_block_count: usize,
    raw_active_sum: f64,
    raw_active_count: usize,
    env_sq_sum: f64,
    env_count: usize,
    sum_rms_envelope_dbfs: Vec<f32>,
    hop_accum: usize,
    total_frames: usize,
    fallback_max_e: f64,
    fallback_max_i: usize,
    trajectory: Vec<(f64, f64)>,
    chunk_l: Vec<f32>,
    chunk_r: Vec<f32>,
}

struct StreamingStemAcc {
    track_index: usize,
    is_stereo: bool,
    peak_linear: f32,
    block_sq: f64,
    block_count: usize,
    active_sum: f64,
    active_count: usize,
    meter: Option<EbuR128>,
    n_frames: usize,
}

impl StreamingStemAcc {
    fn new(track_index: usize, is_stereo: bool, sample_rate: u32) -> Self {
        let ch = if is_stereo { 2 } else { 1 };
        let meter = EbuR128::new(ch, sample_rate, Mode::I).ok();
        Self {
            track_index,
            is_stereo,
            peak_linear: 0.0,
            block_sq: 0.0,
            block_count: 0,
            active_sum: 0.0,
            active_count: 0,
            meter,
            n_frames: 0,
        }
    }

    fn push(&mut self, audio: &StemChannels, block_frames: usize) {
        let silence_thresh = f64::from(SILENCE_THRESHOLD_DBFS);
        match audio {
            StemChannels::Mono(ch) => {
                self.n_frames = self.n_frames.saturating_add(ch.len());
                for &s in ch {
                    self.peak_linear = self.peak_linear.max(s.abs());
                    let v = f64::from(s);
                    self.block_sq += v * v;
                    self.block_count += 1;
                    if self.block_count == block_frames {
                        let mean_sq = self.block_sq / block_frames as f64;
                        if mean_sq > 0.0 && 10.0 * mean_sq.log10() > silence_thresh {
                            self.active_sum += mean_sq;
                            self.active_count += 1;
                        }
                        self.block_sq = 0.0;
                        self.block_count = 0;
                    }
                }
                if let Some(m) = self.meter.as_mut() {
                    let planes: [&[f32]; 1] = [ch.as_slice()];
                    if m.add_frames_planar_f32(&planes).is_err() {
                        self.meter = None;
                    }
                }
            }
            StemChannels::Stereo([l, r]) => {
                let n = l.len().min(r.len());
                self.n_frames = self.n_frames.saturating_add(n);
                for (&sl, &sr_s) in l[..n].iter().zip(&r[..n]) {
                    self.peak_linear = self.peak_linear.max(sl.abs()).max(sr_s.abs());
                    let vl = f64::from(sl);
                    let vr = f64::from(sr_s);
                    self.block_sq += 0.5 * (vl * vl + vr * vr);
                    self.block_count += 1;
                    if self.block_count == block_frames {
                        let mean_sq = self.block_sq / block_frames as f64;
                        if mean_sq > 0.0 && 10.0 * mean_sq.log10() > silence_thresh {
                            self.active_sum += mean_sq;
                            self.active_count += 1;
                        }
                        self.block_sq = 0.0;
                        self.block_count = 0;
                    }
                }
                if let Some(m) = self.meter.as_mut() {
                    let planes: [&[f32]; 2] = [&l[..n], &r[..n]];
                    if m.add_frames_planar_f32(&planes).is_err() {
                        self.meter = None;
                    }
                }
            }
        }
    }

    fn finish(
        mut self,
        block_frames: usize,
        auto_gain_target_dbfs: f32,
        tame_crest_threshold_db: f32,
    ) -> StemAnalysis {
        let _ = self.is_stereo;
        let silence_thresh = f64::from(SILENCE_THRESHOLD_DBFS);
        if self.n_frames < block_frames && self.block_count > 0 {
            let mean_sq = self.block_sq / self.block_count as f64;
            if mean_sq > 0.0 && 10.0 * mean_sq.log10() > silence_thresh {
                self.active_sum += mean_sq;
                self.active_count += 1;
            }
        }
        let peak_dbfs = if self.peak_linear <= 0.0 {
            f32::NEG_INFINITY
        } else {
            20.0 * (f64::from(self.peak_linear).max(EPS_FLOOR)).log10() as f32
        };
        let gated_rms_dbfs = if self.active_count == 0 {
            f32::NEG_INFINITY
        } else {
            (10.0 * (self.active_sum / self.active_count as f64).log10()) as f32
        };
        let is_silent = self.n_frames == 0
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
            self.meter
                .as_ref()
                .and_then(|m| m.loudness_global().ok())
                .map_or(f32::NEG_INFINITY, |v| v as f32)
        };
        let auto_trim_db =
            compute_independent_auto_trim_db(gated_rms_dbfs, auto_gain_target_dbfs, is_silent);
        let auto_tame_recommended = should_auto_tame(
            is_silent,
            peak_dbfs,
            auto_trim_db,
            crest_factor_db,
            tame_crest_threshold_db,
        );

        StemAnalysis {
            track_index: self.track_index,
            peak_linear: self.peak_linear,
            peak_dbfs,
            gated_rms_dbfs,
            integrated_lufs,
            crest_factor_db,
            is_silent,
            auto_trim_db,
            auto_tame_recommended,
        }
    }
}

impl StreamingSessionAnalyzer {
    #[must_use]
    pub fn new(
        probe: &SessionProbe,
        auto_gain_target_dbfs: f32,
        tame_crest_threshold_db: f32,
    ) -> Self {
        Self::with_mode(
            probe,
            auto_gain_target_dbfs,
            tame_crest_threshold_db,
            AutoTrimMode::Linked,
        )
    }

    #[must_use]
    pub fn with_mode(
        probe: &SessionProbe,
        auto_gain_target_dbfs: f32,
        tame_crest_threshold_db: f32,
        auto_trim_mode: AutoTrimMode,
    ) -> Self {
        let sr = probe.metadata.sample_rate.max(1);
        let sr_f = f64::from(sr);
        let stems = probe
            .tracks
            .iter()
            .map(|t| StreamingStemAcc::new(t.track_index, t.is_stereo, sr))
            .collect();
        Self {
            sample_rate: sr,
            auto_gain_target_dbfs,
            auto_trim_mode,
            tame_crest_threshold_db,
            block_frames: ((0.050 * sr_f).floor() as usize).max(1),
            hop_frames: (sr as usize / 10).max(1),
            min_window_frames: ((sr as usize * 4) / 10).max(1),
            stems,
            raw_meter: EbuR128::new(2, sr, Mode::I | Mode::M).ok(),
            raw_peak_lin: 0.0,
            raw_block_sq: 0.0,
            raw_block_count: 0,
            raw_active_sum: 0.0,
            raw_active_count: 0,
            env_sq_sum: 0.0,
            env_count: 0,
            sum_rms_envelope_dbfs: Vec::new(),
            hop_accum: 0,
            total_frames: 0,
            fallback_max_e: 0.0,
            fallback_max_i: 0,
            trajectory: Vec::new(),
            chunk_l: Vec::new(),
            chunk_r: Vec::new(),
        }
    }

    pub fn push_chunk(&mut self, chunk: &AudioChunk) {
        let len = chunk.num_frames;
        if len == 0 {
            return;
        }
        if self.chunk_l.len() < len {
            self.chunk_l.resize(len, 0.0);
            self.chunk_r.resize(len, 0.0);
        }
        self.chunk_l[..len].fill(0.0);
        self.chunk_r[..len].fill(0.0);

        for (stem_acc, track_audio) in self.stems.iter_mut().zip(chunk.tracks.iter()) {
            stem_acc.push(track_audio, self.block_frames);
            match track_audio {
                StemChannels::Mono(ch) => {
                    for (i, &s) in ch.iter().take(len).enumerate() {
                        let v = s * FRAC_1_SQRT_2;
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

        let sr_f = f64::from(self.sample_rate);
        let silence_thresh = f64::from(SILENCE_THRESHOLD_DBFS);
        let mut sub_pos = 0usize;
        while sub_pos < len {
            let take = (self.hop_frames - self.hop_accum).min(len - sub_pos);
            let sub_end = sub_pos + take;
            for i in sub_pos..sub_end {
                let sl = self.chunk_l[i];
                let sr_s = self.chunk_r[i];
                self.raw_peak_lin = self.raw_peak_lin.max(sl.abs()).max(sr_s.abs());
                let vl = f64::from(sl);
                let vr = f64::from(sr_s);
                let e_sum = vl * vl + vr * vr;
                if e_sum > self.fallback_max_e {
                    self.fallback_max_e = e_sum;
                    self.fallback_max_i = chunk.start_frame + i;
                }
                self.raw_block_sq += 0.5 * e_sum;
                self.raw_block_count += 1;
                if self.raw_block_count == self.block_frames {
                    let mean_sq = self.raw_block_sq / self.block_frames as f64;
                    if mean_sq > 0.0 && 10.0 * mean_sq.log10() > silence_thresh {
                        self.raw_active_sum += mean_sq;
                        self.raw_active_count += 1;
                    }
                    self.raw_block_sq = 0.0;
                    self.raw_block_count = 0;
                }
                self.env_sq_sum += 0.5 * e_sum;
                self.env_count += 1;
            }

            if let Some(m) = self.raw_meter.as_mut() {
                let planes: [&[f32]; 2] = [
                    &self.chunk_l[sub_pos..sub_end],
                    &self.chunk_r[sub_pos..sub_end],
                ];
                if m.add_frames_planar_f32(&planes).is_err() {
                    self.raw_meter = None;
                }
            }
            self.total_frames = self.total_frames.saturating_add(take);
            self.hop_accum += take;
            if self.hop_accum == self.hop_frames {
                self.hop_accum = 0;
                if self.env_count > 0 {
                    let mean_sq = self.env_sq_sum / self.env_count as f64;
                    self.sum_rms_envelope_dbfs.push(mean_sq_to_dbfs(mean_sq));
                    self.env_sq_sum = 0.0;
                    self.env_count = 0;
                }
                if self.total_frames >= self.min_window_frames {
                    if let Some(m) = self.raw_meter.as_ref() {
                        if let Ok(momentary) = m.loudness_momentary() {
                            if momentary.is_finite() {
                                let center_t = (self.total_frames as f64 / sr_f - 0.200).max(0.0);
                                self.trajectory.push((center_t, momentary));
                            }
                        }
                    }
                }
            }
            sub_pos = sub_end;
        }
    }

    #[must_use]
    pub fn finish(mut self) -> SessionAnalysis {
        let silence_thresh = f64::from(SILENCE_THRESHOLD_DBFS);
        if self.total_frames < self.block_frames && self.raw_block_count > 0 {
            let mean_sq = self.raw_block_sq / self.raw_block_count as f64;
            if mean_sq > 0.0 && 10.0 * mean_sq.log10() > silence_thresh {
                self.raw_active_sum += mean_sq;
                self.raw_active_count += 1;
            }
        }
        if self.env_count > 0 {
            let mean_sq = self.env_sq_sum / self.env_count as f64;
            self.sum_rms_envelope_dbfs.push(mean_sq_to_dbfs(mean_sq));
            self.env_sq_sum = 0.0;
            self.env_count = 0;
        }
        if self.hop_accum > 0 && self.total_frames >= self.min_window_frames {
            if let Some(m) = self.raw_meter.as_ref() {
                if let Ok(momentary) = m.loudness_momentary() {
                    if momentary.is_finite() {
                        let center_t =
                            (self.total_frames as f64 / f64::from(self.sample_rate) - 0.200)
                                .max(0.0);
                        self.trajectory.push((center_t, momentary));
                    }
                }
            }
        }

        let mut stems: Vec<StemAnalysis> = self
            .stems
            .into_iter()
            .map(|acc| {
                acc.finish(
                    self.block_frames,
                    self.auto_gain_target_dbfs,
                    self.tame_crest_threshold_db,
                )
            })
            .collect();
        apply_auto_trim_policy(
            &mut stems,
            self.auto_gain_target_dbfs,
            self.tame_crest_threshold_db,
            self.auto_trim_mode,
        );

        let raw_sum_peak_dbfs = if self.raw_peak_lin <= 0.0 {
            f32::NEG_INFINITY
        } else {
            20.0 * (f64::from(self.raw_peak_lin).max(EPS_FLOOR)).log10() as f32
        };
        let raw_sum_rms_dbfs = if self.raw_active_count == 0 {
            f32::NEG_INFINITY
        } else {
            (10.0 * (self.raw_active_sum / self.raw_active_count as f64).log10()) as f32
        };
        let raw_sum_lufs = self
            .raw_meter
            .as_ref()
            .and_then(|m| m.loudness_global().ok())
            .map_or(f32::NEG_INFINITY, |v| v as f32);
        let raw_sum_crest_factor_db =
            if raw_sum_rms_dbfs.is_finite() && raw_sum_peak_dbfs.is_finite() {
                (raw_sum_peak_dbfs - raw_sum_rms_dbfs).max(0.0)
            } else {
                0.0
            };
        let top_energy_timestamps_sec = select_top_energy_markers(
            self.trajectory,
            self.total_frames,
            self.sample_rate,
            self.fallback_max_e,
            self.fallback_max_i,
        );

        SessionAnalysis {
            stems,
            raw_sum_lufs,
            raw_sum_rms_dbfs,
            raw_sum_peak_dbfs,
            raw_sum_crest_factor_db,
            top_energy_timestamps_sec,
            sum_rms_envelope_dbfs: self.sum_rms_envelope_dbfs,
        }
    }
}

#[inline]
fn mean_sq_to_dbfs(mean_sq: f64) -> f32 {
    if mean_sq <= 0.0 || !mean_sq.is_finite() {
        f32::NEG_INFINITY
    } else {
        (10.0 * mean_sq.log10()) as f32
    }
}

fn scan_raw_sum_streaming(
    tracks: &[StemTrack],
    n_frames: usize,
    sample_rate: u32,
) -> (f32, f32, f32, Vec<f64>, Vec<f32>) {
    if n_frames == 0 || sample_rate == 0 {
        return (
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            Vec::new(),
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
    let mut sum_rms_envelope_dbfs: Vec<f32> = Vec::with_capacity(n_frames.div_ceil(hop_frames));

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

        let mut bin_sq_sum = 0.0_f64;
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

            bin_sq_sum += 0.5 * e_sum;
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
        sum_rms_envelope_dbfs.push(mean_sq_to_dbfs(bin_sq_sum / len as f64));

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
    (
        raw_sum_lufs,
        raw_sum_rms_dbfs,
        raw_sum_peak_dbfs,
        markers,
        sum_rms_envelope_dbfs,
    )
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
