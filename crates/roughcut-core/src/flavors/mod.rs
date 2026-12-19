//! Built-in mastering flavor archetypes (`docs/SPECS.md` §3, `docs/DSP_MATH.md` §3).

pub mod brit70;
pub mod swiss71;
pub mod tube60;
pub mod us2520;
pub mod vcabus;

pub use brit70::Brit70Flavor;
pub use swiss71::Swiss71Flavor;
pub use tube60::Tube60Flavor;
pub use us2520::Us2520Flavor;
pub use vcabus::VcaBusFlavor;

use crate::config::FlavorEngine;
use crate::dsp::MasteringFlavor;

/// Instantiates the concrete [`MasteringFlavor`] processor for a built-in [`FlavorEngine`].
#[must_use]
pub fn create_flavor(engine: FlavorEngine) -> Box<dyn MasteringFlavor> {
    match engine {
        FlavorEngine::Swiss71 => Box::new(Swiss71Flavor::new()),
        FlavorEngine::Tube60 => Box::new(Tube60Flavor::new()),
        FlavorEngine::Brit70 => Box::new(Brit70Flavor::new()),
        FlavorEngine::Us2520 => Box::new(Us2520Flavor::new()),
        FlavorEngine::VcaBus => Box::new(VcaBusFlavor::new()),
    }
}

#[inline]
#[must_use]
pub(super) fn sanitize_unit(val: f32, fallback: f64) -> f64 {
    let v = f64::from(val);
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

#[inline]
#[must_use]
pub(super) fn sign_nonzero(v: f64) -> f64 {
    if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        0.0
    }
}

#[cfg(test)]
pub(super) mod test_utils {
    use std::f64::consts::PI;

    pub(crate) fn sine_wave(freq_hz: f64, amp: f32, sample_rate: u32, frames: usize) -> Vec<f32> {
        let a = f64::from(amp);
        let fs = f64::from(sample_rate);
        (0..frames)
            .map(|i| (a * (2.0 * PI * freq_hz * i as f64 / fs).sin()) as f32)
            .collect()
    }

    pub(crate) fn rms_dbfs(buf: &[f32]) -> f64 {
        let mean_sq = buf
            .iter()
            .map(|&s| f64::from(s) * f64::from(s))
            .sum::<f64>()
            / buf.len().max(1) as f64;
        10.0 * mean_sq.max(1e-20).log10()
    }

    pub(crate) fn dft_mag(buf: &[f32], freq_hz: f64, sample_rate: u32) -> f64 {
        let n = buf.len().max(1) as f64;
        let omega = 2.0 * PI * freq_hz / f64::from(sample_rate);
        let mut re = 0.0_f64;
        let mut im = 0.0_f64;
        for (i, &s) in buf.iter().enumerate() {
            let phase = omega * i as f64;
            let x = f64::from(s);
            re += x * phase.cos();
            im -= x * phase.sin();
        }
        2.0 * (re * re + im * im).sqrt() / n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MacroSettings;
    use crate::dsp::{
        flavor_calibration_constants, process_session, FlavorParams, MasterBusProcessor,
        PipelineOptions, LOSSLESS_CEILING_DBTP, PREVIEW_LOOKAHEAD_MS,
    };
    use crate::ingest::{MultitrackSession, SessionMetadata, SourceKind, StemChannels, StemTrack};
    use ebur128::{EbuR128, Mode};
    use std::f64;
    use std::path::PathBuf;

    fn splitmix64(state: &mut u64) -> f64 {
        *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        // Uniform [-1.0, 1.0]
        ((z >> 11) as f64) * (2.0 / ((1_u64 << 53) as f64)) - 1.0
    }

    struct PinkGen {
        rng: u64,
        b0: f64,
        b1: f64,
        b2: f64,
        b3: f64,
        b4: f64,
        b5: f64,
        b6: f64,
    }

    impl PinkGen {
        fn new(seed: u64) -> Self {
            Self {
                rng: seed,
                b0: 0.0,
                b1: 0.0,
                b2: 0.0,
                b3: 0.0,
                b4: 0.0,
                b5: 0.0,
                b6: 0.0,
            }
        }

        fn next(&mut self) -> f64 {
            let w = splitmix64(&mut self.rng);
            self.b0 = 0.998_86 * self.b0 + w * 0.055_517_9;
            self.b1 = 0.993_32 * self.b1 + w * 0.075_075_9;
            self.b2 = 0.969_00 * self.b2 + w * 0.153_852_0;
            self.b3 = 0.866_50 * self.b3 + w * 0.310_485_6;
            self.b4 = 0.550_00 * self.b4 + w * 0.532_952_2;
            self.b5 = -0.761_6 * self.b5 - w * 0.016_898_0;
            let pink =
                (self.b0 + self.b1 + self.b2 + self.b3 + self.b4 + self.b5 + self.b6 + w * 0.536_2)
                    * 0.08;
            self.b6 = w * 0.115_926;
            pink
        }
    }

    fn make_synthetic_jam(sample_rate: u32, seconds: usize) -> MultitrackSession {
        let frames = sample_rate as usize * seconds;
        let fs = f64::from(sample_rate);
        let beat_frames = (sample_rate as usize) / 2; // 120 BPM quarter-note period
        let half_beat_frames = (beat_frames / 2).max(1);

        let mut pink_mid_gen = PinkGen::new(0x1111_2222_3333_4444);
        let mut pink_l_gen = PinkGen::new(0x524F_5547_4843_5554);
        let mut pink_r_gen = PinkGen::new(0x4D49_4C45_5354_4F4E);

        // Track 1 (Mono Bass): 85 Hz + 170 Hz bass groove on the upbeat.
        let bass: Vec<f32> = (0..frames)
            .map(|i| {
                let t = i as f64 / fs;
                let upbeat_t = ((i + half_beat_frames) % beat_frames) as f64 / fs;
                let env = 0.30 + 0.70 * (-upbeat_t / 0.10).exp();
                (env
                    * (0.22 * (2.0 * f64::consts::PI * 85.0 * t).sin()
                        + 0.10 * (2.0 * f64::consts::PI * 170.0 * t).sin())) as f32
            })
            .collect();

        // Track 2 (Stereo Drums): 120 BPM centered snare/kick + stereo overheads/hats.
        let mut drums_l = Vec::with_capacity(frames);
        let mut drums_r = Vec::with_capacity(frames);
        // Track 3 (Stereo Synth): warm chord stab with subtle pink texture & stereo shimmer.
        let mut synth_l = Vec::with_capacity(frames);
        let mut synth_r = Vec::with_capacity(frames);

        for i in 0..frames {
            let t = i as f64 / fs;
            let beat_t = (i % beat_frames) as f64 / fs;
            let half_beat_t = (i % half_beat_frames) as f64 / fs;
            let upbeat_t = ((i + half_beat_frames) % beat_frames) as f64 / fs;

            let p_mid = pink_mid_gen.next();
            let pl = pink_l_gen.next();
            let pr = pink_r_gen.next();

            let beat_attack = 1.0 - (-beat_t / 0.001_5).exp();
            let half_attack = 1.0 - (-half_beat_t / 0.001_0).exp();
            let kick = 0.18
                * beat_attack
                * (-beat_t / 0.045).exp()
                * (2.0 * f64::consts::PI * 95.0 * t).sin();
            let snare = 0.65 * beat_attack * (-beat_t / 0.055).exp() * p_mid;
            let hat_env = 0.18 * half_attack * (-half_beat_t / 0.025).exp();
            drums_l.push((kick + snare + hat_env * (0.7 * p_mid + 0.3 * pl) + 0.08 * pl) as f32);
            drums_r.push((kick + snare + hat_env * (0.7 * p_mid + 0.3 * pr) + 0.08 * pr) as f32);

            let stab_env = 0.30 + 0.70 * (-upbeat_t / 0.12).exp();
            let core = 0.16 * (2.0 * f64::consts::PI * 260.0 * t).sin()
                + 0.12 * (2.0 * f64::consts::PI * 520.0 * t).sin()
                + 0.10 * (2.0 * f64::consts::PI * 1_400.0 * t).sin();
            let side = 0.05 * (2.0 * f64::consts::PI * 780.0 * t).sin();
            synth_l.push((stab_env * (core + side + 0.06 * p_mid + 0.03 * pl)) as f32);
            synth_r.push((stab_env * (core - side + 0.06 * p_mid + 0.03 * pr)) as f32);
        }

        MultitrackSession {
            source_path: PathBuf::from("synthetic_jam"),
            source_kind: SourceKind::StemDirectory,
            name: "synthetic_jam".to_owned(),
            metadata: SessionMetadata {
                sample_rate,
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
                    audio: StemChannels::Mono(bass),
                    is_silent: false,
                },
                StemTrack {
                    track_index: 2,
                    source_channels: (2, 3),
                    name: "Drums".to_owned(),
                    audio: StemChannels::Stereo([drums_l, drums_r]),
                    is_silent: false,
                },
                StemTrack {
                    track_index: 3,
                    source_channels: (4, 5),
                    name: "Synth".to_owned(),
                    audio: StemChannels::Stereo([synth_l, synth_r]),
                    is_silent: false,
                },
            ],
        }
    }

    fn measure_lufs_and_true_peak_db(left: &[f32], right: &[f32], sample_rate: u32) -> (f32, f32) {
        let mut meter = EbuR128::new(2, sample_rate, Mode::I | Mode::TRUE_PEAK).unwrap();
        let planes: [&[f32]; 2] = [left, right];
        meter.add_frames_planar_f32(&planes).unwrap();
        let lufs = meter.loudness_global().unwrap() as f32;
        let tp = meter.true_peak(0).unwrap().max(meter.true_peak(1).unwrap());
        let tp_db = if tp <= 0.0 {
            f32::NEG_INFINITY
        } else {
            (20.0 * tp.log10()) as f32
        };
        (lufs, tp_db)
    }

    #[test]
    fn all_flavors_metadata_matches_engine_and_calibration_constants() {
        for engine in FlavorEngine::all() {
            let flavor = create_flavor(engine);
            let (exp_lufs, exp_cf) = flavor_calibration_constants(engine);

            assert_eq!(flavor.id(), engine.id());
            assert_eq!(flavor.display_name(), engine.display_name());
            assert!(
                (flavor.calibration_ref_lufs() - exp_lufs).abs() < 1e-6,
                "{}: ref_lufs mismatch",
                engine.id()
            );
            assert!(
                (flavor.calibration_crest_slope() - exp_cf).abs() < 1e-6,
                "{}: crest_slope mismatch",
                engine.id()
            );
            assert_eq!(
                flavor.has_per_channel_stage(),
                engine != FlavorEngine::Swiss71,
                "{}: unexpected per-channel flag",
                engine.id()
            );
        }
    }

    #[test]
    fn all_flavors_end_to_end_process_session_sweet_spot_and_zero_glue() {
        let sr = 48_000u32;
        let session = make_synthetic_jam(sr, 4);

        for engine in FlavorEngine::all() {
            // Nominal GLUE = 0.5 sweet spot check
            let mut flavor = create_flavor(engine);
            let opts = PipelineOptions::default();
            let out = process_session(&session, flavor.as_mut(), &opts)
                .unwrap_or_else(|e| panic!("{}: process_session failed: {e}", engine.id()));

            assert_eq!(out.left.len(), session.metadata.num_frames);
            assert_eq!(out.right.len(), session.metadata.num_frames);
            assert!(
                out.left.iter().all(|s| s.is_finite()) && out.right.iter().all(|s| s.is_finite()),
                "{}: non-finite sample in process_session output",
                engine.id()
            );

            let (lufs, tp_db) = measure_lufs_and_true_peak_db(&out.left, &out.right, sr);
            assert!(
                (lufs - (-14.0)).abs() <= 0.15,
                "{}: expected -14.0 ± 0.15 LUFS, got {lufs:.3} LUFS",
                engine.id()
            );
            assert!(
                tp_db <= -1.0,
                "{}: expected <= -1.0 dBTP, got {tp_db:.3} dBTP",
                engine.id()
            );

            assert!(
                out.max_flavor_gr_db > 1.0 && out.max_flavor_gr_db <= 6.0,
                "{}: expected natural ~2-4 dB max GR at GLUE=0.5, got {:.3} dB",
                engine.id(),
                out.max_flavor_gr_db
            );
            assert!(
                out.avg_flavor_gr_db > 0.2,
                "{}: expected avg_flavor_gr_db > 0.2 at GLUE=0.5, got {:.3} dB",
                engine.id(),
                out.avg_flavor_gr_db
            );

            // GLUE = 0.0 must yield exact 0.0 dB GR
            let zero_glue_opts = PipelineOptions {
                macros: MacroSettings {
                    glue: 0.0,
                    ..MacroSettings::default()
                },
                ..PipelineOptions::default()
            };
            let out_zero = process_session(&session, flavor.as_mut(), &zero_glue_opts)
                .unwrap_or_else(|e| panic!("{}: GLUE=0 process_session failed: {e}", engine.id()));
            assert!(
                out_zero.left.iter().all(|s| s.is_finite())
                    && out_zero.right.iter().all(|s| s.is_finite()),
                "{}: non-finite sample at GLUE=0.0",
                engine.id()
            );
            assert_eq!(
                out_zero.max_flavor_gr_db.to_bits(),
                0.0_f32.to_bits(),
                "{}: expected 0.0 dB max GR at GLUE=0.0, got {}",
                engine.id(),
                out_zero.max_flavor_gr_db
            );
            assert_eq!(
                out_zero.avg_flavor_gr_db.to_bits(),
                0.0_f32.to_bits(),
                "{}: expected 0.0 dB avg GR at GLUE=0.0, got {}",
                engine.id(),
                out_zero.avg_flavor_gr_db
            );
        }
    }

    #[test]
    fn all_flavors_master_bus_processor_streaming_sweeps_across_sample_rates() {
        for engine in FlavorEngine::all() {
            for sr in [44_100_u32, 48_000, 96_000] {
                let mut bus = MasterBusProcessor::new(
                    create_flavor(engine),
                    sr,
                    4,
                    MacroSettings::default(),
                    LOSSLESS_CEILING_DBTP,
                    PREVIEW_LOOKAHEAD_MS,
                );
                bus.set_auto_calibrate_gain_db(1.5);

                let frames = 4_096_usize;
                let fs = f64::from(sr);
                for i in 0..frames {
                    let phase = i as f32 / (frames - 1) as f32;
                    let sweep = if phase <= 0.5 {
                        2.0 * phase
                    } else {
                        2.0 * (1.0 - phase)
                    };
                    let macros = MacroSettings {
                        drive: sweep,
                        glue: 1.0 - sweep,
                        tone: 0.4 * (2.0 * sweep - 1.0),
                        width: 0.5 + 1.0 * sweep,
                    };
                    let t = i as f64 / fs;
                    let in_l = (0.32 * (2.0 * f64::consts::PI * 220.0 * t).sin()
                        + 0.14 * (2.0 * f64::consts::PI * 1_650.0 * t).sin())
                        as f32;
                    let in_r = (0.28 * (2.0 * f64::consts::PI * 330.0 * t).sin()
                        - 0.12 * (2.0 * f64::consts::PI * 2_200.0 * t).sin())
                        as f32;
                    let (ol, or) = bus.process_stereo_frame(in_l, in_r, in_l, in_r, macros, crate::dsp::BypassMode::Off);
                    assert!(
                        ol.is_finite() && or.is_finite(),
                        "{} @ {sr} Hz frame {i}: non-finite output ({ol}, {or})",
                        engine.id()
                    );
                    let vu = bus.vu_gr_db();
                    let lim = bus.limiter_gr_db();
                    assert!(
                        vu.is_finite() && vu >= 0.0 && lim.is_finite() && lim >= 0.0,
                        "{} @ {sr} Hz frame {i}: invalid meters vu={vu}, lim={lim}",
                        engine.id()
                    );
                }
            }
        }
    }

    #[test]
    fn all_flavors_reset_determinism() {
        let sr = 48_000u32;
        let frames = 2_048usize;
        let params = FlavorParams {
            drive: 0.78,
            glue: 0.68,
        };
        let dirty_params = FlavorParams {
            drive: 0.12,
            glue: 1.0,
        };

        for engine in FlavorEngine::all() {
            let mut flavor = create_flavor(engine);
            flavor.prepare(sr, 3);

            let run_pass =
                |fl: &mut dyn MasteringFlavor, p: FlavorParams, scale: f64| -> (Vec<(f32, f32, f32)>, f32) {
                    let mut out = Vec::with_capacity(frames);
                    for i in 0..frames {
                        let t = i as f64 / f64::from(sr);
                        let s0 = (scale * 0.35 * (2.0 * f64::consts::PI * 110.0 * t).sin()) as f32;
                        let s1 = (scale * 0.30 * (2.0 * f64::consts::PI * 440.0 * t).sin()) as f32;
                        let s2 =
                            (scale * -0.25 * (2.0 * f64::consts::PI * 1_320.0 * t).sin()) as f32;

                        let (bus_in_l, bus_in_r) = if fl.has_per_channel_stage() {
                            let c0 = fl.process_channel_sample(0, 1, 0, s0, p);
                            let c1 = fl.process_channel_sample(1, 2, 0, s1, p);
                            let c2 = fl.process_channel_sample(2, 2, 1, s2, p);
                            (0.5 * (c0 + c1), 0.5 * (c0 + c2))
                        } else {
                            (0.5 * (s0 + s1), 0.5 * (s0 + s2))
                        };
                        let (bl, br) = fl.process_bus_sample(bus_in_l, bus_in_r, p);
                        out.push((bl, br, fl.gain_reduction_db()));
                    }
                    (out, fl.gain_reduction_db())
                };

            let (run1, gr1) = run_pass(flavor.as_mut(), params, 1.0);
            // Perturb every internal state register with hot signal + different macros.
            let _ = run_pass(flavor.as_mut(), dirty_params, 2.5);
            flavor.reset();
            let (run2, gr2) = run_pass(flavor.as_mut(), params, 1.0);

            assert_eq!(gr1.to_bits(), gr2.to_bits(), "{}: GR mismatch after reset", engine.id());
            for (i, (&(l1, r1, g1), &(l2, r2, g2))) in run1.iter().zip(run2.iter()).enumerate() {
                assert_eq!(
                    l1.to_bits(),
                    l2.to_bits(),
                    "{}: L output mismatch after reset at frame {i}",
                    engine.id()
                );
                assert_eq!(
                    r1.to_bits(),
                    r2.to_bits(),
                    "{}: R output mismatch after reset at frame {i}",
                    engine.id()
                );
                assert_eq!(
                    g1.to_bits(),
                    g2.to_bits(),
                    "{}: frame GR mismatch after reset at frame {i}",
                    engine.id()
                );
            }
        }
    }
}
