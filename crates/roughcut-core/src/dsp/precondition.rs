//! Pass 1 deterministic pre-conditioning: `TRIM`, `35 Hz` Subsonic HPF, `TAME`, and Pan/Balance (`docs/DSP_MATH.md` §1.2–1.5).

use crate::config::ResolvedTrackConfig;
use crate::dsp::analysis::StemAnalysis;
use crate::dsp::primitives::{
    db_to_lin_f32, flush_subnormal, lin_to_db, one_pole_coeff, soft_knee_gain_reduction_db,
    CytomicSvf64, SvfMode, SwitchingEnvelope,
};
use crate::ingest::{StemChannels, StemTrack};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::f32::consts::FRAC_PI_4;
use std::f64::consts::FRAC_1_SQRT_2;

/// Zero-allocation adaptive peak tamer (`TAME`) per `docs/DSP_MATH.md` §1.4.
///
/// Soft-knee (`T = -6.0 dBFS`, `R = 2.0:1`, `W = 6.0 dB`) with dual-envelope adaptive release
/// (`tau_att = 1.5 ms`, `tau_rel_fast = 40.0 ms`, `tau_rel_slow = 250.0 ms`).
#[derive(Debug, Clone)]
pub struct AutoPeakTamer {
    alpha_att: f64,
    sample_rate: f64,
    env_fast: SwitchingEnvelope,
    env_slow: SwitchingEnvelope,
    gr_db: f64,
}

impl AutoPeakTamer {
    const THRESHOLD_DB: f64 = -6.0;
    const RATIO: f64 = 2.0;
    const KNEE_DB: f64 = 6.0;
    // Lower knee edge is `THRESHOLD_DB - 0.5 * KNEE_DB = -9.0 dBFS`.
    const KNEE_ENTRY_LIN: f64 = 0.354_813_389_233_575_4;
    const ATTACK_MS: f64 = 1.5;
    const REL_FAST_MS: f64 = 40.0;
    const REL_SLOW_MS: f64 = 250.0;

    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let fs = f64::from(sample_rate.max(1));
        Self {
            alpha_att: one_pole_coeff(Self::ATTACK_MS * 1e-3, fs),
            sample_rate: fs,
            env_fast: SwitchingEnvelope::new(Self::ATTACK_MS, Self::REL_FAST_MS, sample_rate),
            env_slow: SwitchingEnvelope::new(Self::ATTACK_MS, Self::REL_SLOW_MS, sample_rate),
            gr_db: 0.0,
        }
    }

    #[inline]
    fn step_gain(&mut self, abs_peak: f64) -> f64 {
        if abs_peak <= Self::KNEE_ENTRY_LIN
            && self.gr_db == 0.0
            && self.env_fast.state() == 0.0
            && self.env_slow.state() == 0.0
        {
            return 1.0;
        }

        let r_db = if abs_peak > Self::KNEE_ENTRY_LIN {
            let u_db = lin_to_db(abs_peak);
            (-soft_knee_gain_reduction_db(
                u_db,
                Self::THRESHOLD_DB,
                Self::RATIO,
                Self::KNEE_DB,
            ))
            .max(0.0)
        } else {
            0.0
        };

        let e_fast = self.env_fast.process(r_db);
        let e_slow = self.env_slow.process(r_db);

        if r_db > self.gr_db {
            self.gr_db = flush_subnormal(self.gr_db + self.alpha_att * (r_db - self.gr_db));
        } else if self.gr_db > 0.0 {
            let lambda = (e_slow / e_fast.max(0.01)).clamp(0.0, 1.0);
            let tau_rel_eff_ms =
                Self::REL_FAST_MS + lambda * (Self::REL_SLOW_MS - Self::REL_FAST_MS);
            let alpha_tame = one_pole_coeff(tau_rel_eff_ms * 1e-3, self.sample_rate);
            self.gr_db = flush_subnormal(self.gr_db + alpha_tame * (r_db - self.gr_db));
        }

        if self.gr_db == 0.0 {
            1.0
        } else {
            10.0_f64.powf(-self.gr_db / 20.0)
        }
    }

    /// Processes a single mono sample in-place without allocating.
    #[inline]
    pub fn process_mono(&mut self, x: f32) -> f32 {
        let gain = self.step_gain(f64::from(x).abs());
        (f64::from(x) * gain) as f32
    }

    /// Processes a stereo sample pair with stereo-linked peak detection (`DSP_MATH.md` §1.4).
    #[inline]
    pub fn process_stereo(&mut self, left: f32, right: f32) -> (f32, f32) {
        let peak = f64::from(left).abs().max(f64::from(right).abs());
        let gain = self.step_gain(peak);
        (
            (f64::from(left) * gain) as f32,
            (f64::from(right) * gain) as f32,
        )
    }

    #[inline]
    #[must_use]
    pub fn current_gr_db(&self) -> f32 {
        self.gr_db as f32
    }

    pub fn reset(&mut self) {
        self.env_fast.reset();
        self.env_slow.reset();
        self.gr_db = 0.0;
    }
}

/// Constant-power sine/cosine pan law for mono stems (`-3.01 dB` at center) (`DSP_MATH.md` §1.5).
#[inline]
#[must_use]
pub fn pan_gains_mono(pan: f32) -> (f32, f32) {
    let p = pan.clamp(-1.0, 1.0);
    let theta = FRAC_PI_4 * (p + 1.0);
    (theta.cos(), theta.sin())
}

/// Unity-center stereo balance law for stereo stems (`0.0 dB` at center) (`DSP_MATH.md` §1.5).
#[inline]
#[must_use]
pub fn balance_gains_stereo(pan: f32) -> (f32, f32) {
    let p = pan.clamp(-1.0, 1.0);
    ((1.0 - p).min(1.0), (1.0 + p).min(1.0))
}

/// Default cutoff frequency (`Hz`) for per-stem Rumble Cut high-pass filtering.
pub const RUMBLE_CUT_HZ: f32 = 100.0;

/// Returns the effective per-stem HPF cutoff frequency (`Hz`) after applying Rumble Cut.
#[inline]
#[must_use]
pub fn effective_hpf_hz(subsonic_hpf_hz: f32, rumble_cut: bool) -> f64 {
    let base = f64::from(subsonic_hpf_hz.clamp(10.0, 120.0));
    if rumble_cut {
        base.max(f64::from(RUMBLE_CUT_HZ))
    } else {
        base
    }
}

/// Zero-allocation per-stem Pass 1 conditioner (`TRIM` -> HPF/Rumble Cut -> `Ø` -> `TAME`).
#[derive(Debug, Clone)]
pub struct ChannelPreconditioner {
    trim_gain: f32,
    polarity_gain: f32,
    hpf: [CytomicSvf64; 2],
    tamer: AutoPeakTamer,
    tame_enabled: bool,
    pan: f32,
}

impl ChannelPreconditioner {
    #[must_use]
    pub fn new(
        sample_rate: u32,
        subsonic_hpf_hz: f32,
        total_trim_db: f32,
        tame_enabled: bool,
        pan: f32,
        polarity_invert: bool,
        rumble_cut: bool,
    ) -> Self {
        let fc = effective_hpf_hz(subsonic_hpf_hz, rumble_cut);
        Self {
            trim_gain: db_to_lin_f32(total_trim_db),
            polarity_gain: if polarity_invert { -1.0 } else { 1.0 },
            hpf: [
                CytomicSvf64::new(SvfMode::HighPass, sample_rate, fc, FRAC_1_SQRT_2, 0.0),
                CytomicSvf64::new(SvfMode::HighPass, sample_rate, fc, FRAC_1_SQRT_2, 0.0),
            ],
            tamer: AutoPeakTamer::new(sample_rate),
            tame_enabled,
            pan: pan.clamp(-1.0, 1.0),
        }
    }

    #[inline]
    pub fn process_mono_sample(&mut self, x: f32) -> f32 {
        let trimmed = x * self.trim_gain;
        let hp = self.hpf[0].process(f64::from(trimmed)) as f32 * self.polarity_gain;
        if self.tame_enabled {
            self.tamer.process_mono(hp)
        } else {
            hp
        }
    }

    #[inline]
    pub fn process_stereo_sample(&mut self, left: f32, right: f32) -> (f32, f32) {
        let tl = left * self.trim_gain;
        let tr = right * self.trim_gain;
        let hl = self.hpf[0].process(f64::from(tl)) as f32 * self.polarity_gain;
        let hr = self.hpf[1].process(f64::from(tr)) as f32 * self.polarity_gain;
        if self.tame_enabled {
            self.tamer.process_stereo(hl, hr)
        } else {
            (hl, hr)
        }
    }

    #[inline]
    #[must_use]
    pub const fn pan(&self) -> f32 {
        self.pan
    }

    #[inline]
    #[must_use]
    pub const fn tame_enabled(&self) -> bool {
        self.tame_enabled
    }

    pub fn reset(&mut self) {
        self.hpf[0].reset();
        self.hpf[1].reset();
        self.tamer.reset();
    }
}

/// Output of Pass 1 parallel pre-conditioning for one active stem.
#[derive(Debug, Clone)]
pub struct PreconditionedStem {
    pub track_index: usize,
    pub audio: StemChannels,
    pub pan: f32,
    pub applied_trim_db: f32,
    pub tame_active: bool,
    pub max_tame_gr_db: f32,
}

fn has_any_solo(tracks: &[StemTrack], track_configs: &BTreeMap<usize, ResolvedTrackConfig>) -> bool {
    tracks
        .iter()
        .any(|t| track_configs.get(&t.track_index).is_some_and(|c| c.solo))
}

fn build_track_preconditioner(
    track: &StemTrack,
    analysis: &StemAnalysis,
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    sample_rate: u32,
    subsonic_hpf_hz: f32,
    any_solo: bool,
) -> Option<(ChannelPreconditioner, f32, f32, bool)> {
    let cfg = track_configs.get(&track.track_index);
    let muted = cfg.is_some_and(|c| c.mute);
    let soloed = cfg.is_some_and(|c| c.solo);
    if muted || (any_solo && !soloed) {
        return None;
    }

    let user_trim_db = cfg.map_or(0.0, |c| c.trim_db);
    let pan = cfg.map_or(0.0, |c| c.pan);
    let polarity_invert = cfg.is_some_and(|c| c.polarity_invert);
    let rumble_cut = cfg.is_some_and(|c| c.rumble_cut);
    let tame_active = if analysis.is_silent {
        false
    } else {
        cfg.and_then(|c| c.tame)
            .unwrap_or(analysis.auto_tame_recommended)
    };
    let applied_trim_db = if analysis.is_silent {
        user_trim_db
    } else {
        analysis.auto_trim_db + user_trim_db
    };

    let cond = ChannelPreconditioner::new(
        sample_rate,
        subsonic_hpf_hz,
        applied_trim_db,
        tame_active,
        pan,
        polarity_invert,
        rumble_cut,
    );
    Some((cond, pan, applied_trim_db, tame_active))
}

/// Runs Pass 1 `TRIM`, `35 Hz` Subsonic HPF, and adaptive `TAME` concurrently across active stems (`rayon`).
#[must_use]
pub fn precondition_stems_parallel(
    tracks: &[StemTrack],
    analyses: &[StemAnalysis],
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    sample_rate: u32,
    subsonic_hpf_hz: f32,
) -> Vec<PreconditionedStem> {
    let any_solo = has_any_solo(tracks, track_configs);

    tracks
        .par_iter()
        .zip(analyses.par_iter())
        .filter_map(|(track, analysis)| {
            let (mut cond, pan, applied_trim_db, tame_active) = build_track_preconditioner(
                track,
                analysis,
                track_configs,
                sample_rate,
                subsonic_hpf_hz,
                any_solo,
            )?;

            let mut max_gr = 0.0_f32;
            let audio = match &track.audio {
                StemChannels::Mono(ch) => {
                    let mut out = Vec::with_capacity(ch.len());
                    for &s in ch {
                        out.push(cond.process_mono_sample(s));
                        if tame_active {
                            max_gr = max_gr.max(cond.tamer.current_gr_db());
                        }
                    }
                    StemChannels::Mono(out)
                }
                StemChannels::Stereo([l, r]) => {
                    let n = l.len().min(r.len());
                    let mut out_l = Vec::with_capacity(n);
                    let mut out_r = Vec::with_capacity(n);
                    for i in 0..n {
                        let (yl, yr) = cond.process_stereo_sample(l[i], r[i]);
                        out_l.push(yl);
                        out_r.push(yr);
                        if tame_active {
                            max_gr = max_gr.max(cond.tamer.current_gr_db());
                        }
                    }
                    StemChannels::Stereo([out_l, out_r])
                }
            };

            Some(PreconditionedStem {
                track_index: track.track_index,
                audio,
                pan,
                applied_trim_db,
                tame_active,
                max_tame_gr_db: max_gr,
            })
        })
        .collect()
}

/// Runs Pass 1 `TRIM`, `35 Hz` Subsonic HPF, and adaptive `TAME` in-place across owned stems (`rayon`).
#[must_use]
pub fn precondition_stems_in_place(
    tracks: Vec<StemTrack>,
    analyses: &[StemAnalysis],
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    sample_rate: u32,
    subsonic_hpf_hz: f32,
) -> Vec<PreconditionedStem> {
    let any_solo = has_any_solo(&tracks, track_configs);

    tracks
        .into_par_iter()
        .zip(analyses.par_iter())
        .filter_map(|(mut track, analysis)| {
            let (mut cond, pan, applied_trim_db, tame_active) = build_track_preconditioner(
                &track,
                analysis,
                track_configs,
                sample_rate,
                subsonic_hpf_hz,
                any_solo,
            )?;

            let mut max_gr = 0.0_f32;
            match &mut track.audio {
                StemChannels::Mono(ch) => {
                    for s in ch.iter_mut() {
                        *s = cond.process_mono_sample(*s);
                        if tame_active {
                            max_gr = max_gr.max(cond.tamer.current_gr_db());
                        }
                    }
                }
                StemChannels::Stereo([l, r]) => {
                    let n = l.len().min(r.len());
                    l.truncate(n);
                    r.truncate(n);
                    for (sl, sr_s) in l.iter_mut().zip(r.iter_mut()) {
                        let (yl, yr) = cond.process_stereo_sample(*sl, *sr_s);
                        *sl = yl;
                        *sr_s = yr;
                        if tame_active {
                            max_gr = max_gr.max(cond.tamer.current_gr_db());
                        }
                    }
                }
            }

            Some(PreconditionedStem {
                track_index: track.track_index,
                audio: track.audio,
                pan,
                applied_trim_db,
                tame_active,
                max_tame_gr_db: max_gr,
            })
        })
        .collect()
}
