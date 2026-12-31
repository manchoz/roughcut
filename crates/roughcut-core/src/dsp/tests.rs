use super::*;
use crate::config::{FlavorEngine, MacroSettings};
use crate::ingest::{MultitrackSession, SessionMetadata, SourceKind, StemChannels, StemTrack};
use ebur128::{EbuR128, Mode};
use std::f32::consts::PI;
use std::path::PathBuf;

fn sine_buffer(freq_hz: f32, amp: f32, sample_rate: u32, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|i| amp * (2.0 * PI * freq_hz * i as f32 / sample_rate as f32).sin())
        .collect()
}

fn rms_dbfs(buf: &[f32]) -> f32 {
    let mean_sq = buf.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>() / buf.len().max(1) as f64;
    (10.0 * mean_sq.max(1e-20).log10()) as f32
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

fn make_session(sample_rate: u32, tracks: Vec<StemTrack>) -> MultitrackSession {
    let num_frames = tracks.iter().map(|t| t.audio.len()).max().unwrap_or(0);
    MultitrackSession {
        source_path: PathBuf::from("synthetic_session"),
        source_kind: SourceKind::StemDirectory,
        name: "synthetic".to_owned(),
        metadata: SessionMetadata {
            sample_rate,
            bit_depth: 24,
            num_frames,
            bpm_acid: None,
            bpm_detected: None,
            bwf: None,
            cue_markers: Vec::new(),
            raw_riff_chunks: Vec::new(),
        },
        tracks,
    }
}

#[test]
fn primitives_svf_dc_blocker_and_oversampler_unity() {
    let sr = 48_000;

    // 35 Hz Butterworth HPF attenuates 15 Hz heavily and passes 1 kHz at unity.
    let mut hpf_15 = CytomicSvf64::new(SvfMode::HighPass, sr, 35.0, std::f64::consts::FRAC_1_SQRT_2, 0.0);
    let mut hpf_1k = hpf_15.clone();
    let sig_15 = sine_buffer(15.0, 0.5, sr, sr as usize);
    let sig_1k = sine_buffer(1000.0, 0.5, sr, sr as usize);
    let out_15: Vec<f32> = sig_15.iter().map(|&s| hpf_15.process(f64::from(s)) as f32).collect();
    let out_1k: Vec<f32> = sig_1k.iter().map(|&s| hpf_1k.process(f64::from(s)) as f32).collect();

    let atten_15 = rms_dbfs(&out_15[sr as usize / 2..]) - rms_dbfs(&sig_15[sr as usize / 2..]);
    let atten_1k = rms_dbfs(&out_1k[sr as usize / 2..]) - rms_dbfs(&sig_1k[sr as usize / 2..]);
    assert!(atten_15 < -12.0, "expected >12 dB subsonic cut at 15 Hz, got {atten_15} dB");
    assert!(atten_1k.abs() < 0.05, "expected unity at 1 kHz, got {atten_1k} dB");

    // AllPass preserves unity magnitude.
    let mut ap = CytomicSvf64::new(SvfMode::AllPass, sr, 130.0, std::f64::consts::FRAC_1_SQRT_2, 0.0);
    let out_ap: Vec<f32> = sig_1k.iter().map(|&s| ap.process(f64::from(s)) as f32).collect();
    let gain_ap = rms_dbfs(&out_ap[sr as usize / 2..]) - rms_dbfs(&sig_1k[sr as usize / 2..]);
    assert!(gain_ap.abs() < 0.05, "AllPass unity error: {gain_ap} dB");

    // DC Blocker removes +0.5 DC offset while passing 1 kHz.
    let mut dc = DcBlocker1::new(sr);
    let mut settled = 0.0_f64;
    for _ in 0..sr * 2 {
        settled = dc.process(0.5);
    }
    assert!(settled.abs() < 1e-4, "DC offset residual too large: {settled}");

    // Oversampler2x (both 9th and 13th order) has unity small-signal gain at 1 kHz & bypasses >= 88.2 kHz.
    for profile in [OversampleProfile::Channel9th, OversampleProfile::Master13th] {
        let mut os = Oversampler2x::new(profile, 48_000);
        assert!(!os.is_bypassed());
        let out_os: Vec<f32> = sig_1k.iter().map(|&s| os.process(f64::from(s), |u| u) as f32).collect();
        let gain_os = rms_dbfs(&out_os[4096..]) - rms_dbfs(&sig_1k[4096..]);
        assert!(gain_os.abs() < 0.02, "Oversampler2x {profile:?} unity error: {gain_os} dB");
    }
    let os_96k = Oversampler2x::new(OversampleProfile::Master13th, 96_000);
    assert!(os_96k.is_bypassed());
}

#[test]
fn pass1_auto_gain_silent_guard_and_peak_tamer() {
    let sr = 48_000u32;
    let frames = sr as usize * 2;
    // -30 dBFS RMS sine -> peak = sqrt(2) * 10^(-30/20) = 0.04472
    let quiet_amp = db_to_lin_f32(-30.0) * std::f32::consts::SQRT_2;
    // -6 dBFS RMS sine -> peak = sqrt(2) * 10^(-6/20) = 0.7088
    let hot_amp = db_to_lin_f32(-6.0) * std::f32::consts::SQRT_2;
    // -80 dBFS silent floor
    let silent_amp = db_to_lin_f32(-80.0);

    let tracks = vec![
        StemTrack {
            track_index: 1,
            source_channels: (1, 2),
            name: "Quiet".to_owned(),
            audio: StemChannels::Stereo([
                sine_buffer(440.0, quiet_amp, sr, frames),
                sine_buffer(440.0, quiet_amp, sr, frames),
            ]),
            is_silent: false,
        },
        StemTrack {
            track_index: 2,
            source_channels: (3, 4),
            name: "Hot".to_owned(),
            audio: StemChannels::Stereo([
                sine_buffer(660.0, hot_amp, sr, frames),
                sine_buffer(660.0, hot_amp, sr, frames),
            ]),
            is_silent: false,
        },
        StemTrack {
            track_index: 3,
            source_channels: (5, 5),
            name: "Floor".to_owned(),
            audio: StemChannels::Mono(sine_buffer(1000.0, silent_amp, sr, frames)),
            is_silent: true,
        },
    ];

    let session = make_session(sr, tracks);
    // Independent mode normalizes each non-silent stem independently to -18 dBFS.
    let analysis_indep =
        analyze_session_with_mode(&session, -18.0, 16.0, crate::config::AutoTrimMode::Independent);
    assert!((analysis_indep.stems[0].auto_trim_db - 12.0).abs() < 0.05);
    assert!((analysis_indep.stems[1].auto_trim_db - (-12.0)).abs() < 0.05);
    assert_eq!(analysis_indep.stems[2].auto_trim_db, 0.0);
    assert!(!analysis_indep.stems[2].auto_tame_recommended);

    // Default Linked mode anchors all non-silent stems to the loudest stem (-6 dBFS -> -12 dB),
    // preserving the 24 dB balance between the quiet and hot stems.
    let analysis = analyze_session(&session, -18.0, 16.0);
    assert!((analysis.stems[0].auto_trim_db - (-12.0)).abs() < 0.05);
    assert!((analysis.stems[1].auto_trim_db - (-12.0)).abs() < 0.05);
    assert_eq!(analysis.stems[2].auto_trim_db, 0.0);
    assert!(!analysis.stems[2].auto_tame_recommended);

    let pre = precondition_stems_parallel(
        &session.tracks,
        &analysis_indep.stems,
        &std::collections::BTreeMap::new(),
        sr,
        35.0,
    );
    let StemChannels::Stereo([ql, _]) = &pre[0].audio else {
        panic!("expected stereo");
    };
    let StemChannels::Stereo([hl, _]) = &pre[1].audio else {
        panic!("expected stereo");
    };
    assert!((rms_dbfs(&ql[sr as usize / 2..]) - (-18.0)).abs() < 0.05);
    assert!((rms_dbfs(&hl[sr as usize / 2..]) - (-18.0)).abs() < 0.05);

    // AutoPeakTamer leaves steady -18 dBFS body completely untouched and tames isolated -1 dBFS spikes.
    let mut tamer = AutoPeakTamer::new(sr);
    let body_amp = db_to_lin_f32(-18.0) * std::f32::consts::SQRT_2;
    let body = sine_buffer(440.0, body_amp, sr, sr as usize);
    for &s in &body {
        let _ = tamer.process_mono(s);
        assert_eq!(tamer.current_gr_db(), 0.0);
    }

    let spike_amp = db_to_lin_f32(-1.0);
    let mut peak_out = 0.0_f32;
    for i in 0..2400 {
        let s = if i < 240 {
            spike_amp * (2.0 * PI * 2000.0 * i as f32 / sr as f32).sin()
        } else {
            0.0
        };
        let y = tamer.process_mono(s);
        peak_out = peak_out.max(y.abs());
    }
    assert!(peak_out < spike_amp, "expected spike attenuation by AutoPeakTamer");
}

#[test]
fn crest_aware_auto_calibrate_all_flavors() {
    // Silent input always returns 0.0 dB (1.0 linear).
    for flavor in FlavorEngine::all() {
        assert_eq!(calc_auto_calibrate_gain_db(f32::NEG_INFINITY, 12.0, flavor), 0.0);
        assert_eq!(calc_auto_calibrate_gain(f32::NEG_INFINITY, 12.0, flavor), 1.0);
    }

    // Nominal crest (12 dB) brings integrated LUFS directly to L_ref.
    assert!((calc_auto_calibrate_gain_db(-18.0, 12.0, FlavorEngine::Swiss71) - 1.5).abs() < 1e-5);
    assert!((calc_auto_calibrate_gain_db(-18.0, 12.0, FlavorEngine::Tube60) - 1.0).abs() < 1e-5);
    assert!((calc_auto_calibrate_gain_db(-18.0, 12.0, FlavorEngine::Brit70) - 2.0).abs() < 1e-5);
    assert!((calc_auto_calibrate_gain_db(-18.0, 12.0, FlavorEngine::Us2520) - 1.5).abs() < 1e-5);
    assert!((calc_auto_calibrate_gain_db(-18.0, 12.0, FlavorEngine::VcaBus) - 2.0).abs() < 1e-5);

    // Dense program (CF = 8 dB, offset = -4 dB) boosts input; transient program (CF = 18 dB, offset = +6 dB) attenuates.
    assert!((calc_auto_calibrate_gain_db(-16.5, 8.0, FlavorEngine::Us2520) - 1.4).abs() < 1e-5);
    assert!((calc_auto_calibrate_gain_db(-16.5, 18.0, FlavorEngine::Us2520) - (-2.1)).abs() < 1e-5);

    // Clamping bounds [-24.0, +15.0] dB.
    assert_eq!(calc_auto_calibrate_gain_db(-45.0, 8.0, FlavorEngine::Brit70), 15.0);
    assert_eq!(calc_auto_calibrate_gain_db(15.0, 18.0, FlavorEngine::Us2520), -24.0);
    assert!((calc_auto_calibrate_gain_db(5.0, 18.0, FlavorEngine::Us2520) - (-23.6)).abs() < 1e-4);
}

#[test]
fn master_macros_tone_and_width_bass_mono() {
    let sr = 48_000u32;
    let frames = sr as usize;

    // ToneTiltEq at 0.0 is identity; -1.0 tilts warm; +1.0 tilts bright.
    let mut eq_flat = ToneTiltEq::new(sr, 0.0);
    let low = sine_buffer(120.0, 0.25, sr, frames);
    let high = sine_buffer(6000.0, 0.25, sr, frames);
    for i in 0..frames {
        let (yl, yr) = eq_flat.process_stereo(low[i], high[i], 0.0);
        assert_eq!(yl, low[i]);
        assert_eq!(yr, high[i]);
    }

    let mut eq_warm = ToneTiltEq::new(sr, -1.0);
    let mut eq_air = ToneTiltEq::new(sr, 1.0);
    let warm_low: Vec<f32> = low.iter().map(|&s| eq_warm.process_stereo(s, s, -1.0).0).collect();
    eq_warm.reset();
    let warm_high: Vec<f32> = high.iter().map(|&s| eq_warm.process_stereo(s, s, -1.0).0).collect();
    let air_low: Vec<f32> = low.iter().map(|&s| eq_air.process_stereo(s, s, 1.0).0).collect();
    eq_air.reset();
    let air_high: Vec<f32> = high.iter().map(|&s| eq_air.process_stereo(s, s, 1.0).0).collect();

    assert!(rms_dbfs(&warm_low[frames / 2..]) > rms_dbfs(&warm_high[frames / 2..]) + 6.0);
    assert!(rms_dbfs(&air_high[frames / 2..]) > rms_dbfs(&air_low[frames / 2..]) + 6.0);

    // WidthBassMono collapses 60 Hz Side energy (>25 dB) while preserving 1 kHz Side energy.
    let mut width = WidthBassMono::new(sr, 1.0);
    let sub_60 = sine_buffer(60.0, 0.5, sr, frames);
    let mid_1k = sine_buffer(1000.0, 0.5, sr, frames);
    let mut side_60_out = Vec::with_capacity(frames);
    for &s in sub_60.iter().take(frames) {
        let (l, r) = width.process_stereo(s, -s, 1.0);
        side_60_out.push(0.5 * (l - r));
    }
    width.reset();
    let mut side_1k_out = Vec::with_capacity(frames);
    for &s in mid_1k.iter().take(frames) {
        let (l, r) = width.process_stereo(s, -s, 1.0);
        side_1k_out.push(0.5 * (l - r));
    }

    let side_60_atten = rms_dbfs(&side_60_out[frames / 2..]) - rms_dbfs(&sub_60[frames / 2..]);
    let side_1k_atten = rms_dbfs(&side_1k_out[frames / 2..]) - rms_dbfs(&mid_1k[frames / 2..]);
    assert!(side_60_atten < -25.0, "expected >25 dB Side cut at 60 Hz, got {side_60_atten} dB");
    assert!(side_1k_atten.abs() < 0.5, "expected preserved 1 kHz Side, got {side_1k_atten} dB");
}

#[test]
fn pipeline_lufs_accuracy_and_top3_energy_markers() {
    let sr = 48_000u32;
    let frames = sr as usize * 3;
    let opts = PipelineOptions::default();

    for (label, amp) in [("quiet", db_to_lin_f32(-28.0)), ("hot", db_to_lin_f32(-8.0))] {
        let tracks = vec![
            StemTrack {
                track_index: 1,
                source_channels: (1, 2),
                name: "Synth".to_owned(),
                audio: StemChannels::Stereo([
                    sine_buffer(220.0, amp, sr, frames),
                    sine_buffer(330.0, amp, sr, frames),
                ]),
                is_silent: false,
            },
            StemTrack {
                track_index: 2,
                source_channels: (3, 3),
                name: "Bass".to_owned(),
                audio: StemChannels::Mono(sine_buffer(110.0, amp, sr, frames)),
                is_silent: false,
            },
        ];
        let session = make_session(sr, tracks);
        let mut flavor = PassthroughFlavor::for_engine(FlavorEngine::Swiss71);
        let out = process_session(&session, &mut flavor, &opts).expect("process session");

        let (measured_lufs, measured_tp) = measure_lufs_and_true_peak_db(&out.left, &out.right, sr);
        assert!(
            (measured_lufs - (-14.0)).abs() < 0.15,
            "{label}: expected -14.0 LUFS ± 0.15, got {measured_lufs} LUFS"
        );
        assert!(
            measured_tp <= -1.0,
            "{label}: expected <= -1.0 dBTP, got {measured_tp} dBTP"
        );
    }

    // Top-3 energy markers over a 12-second session with bursts at 2s, 6s, 10s.
    let dur_frames = sr as usize * 12;
    let mut burst_sig = sine_buffer(440.0, 0.02, sr, dur_frames);
    let mut add_burst = |center_sec: usize, amp: f32| {
        let start = center_sec * sr as usize - (sr as usize / 4);
        let end = start + (sr as usize / 2);
        for (i, s) in burst_sig[start..end].iter_mut().enumerate() {
            *s += amp * (2.0 * PI * 1000.0 * i as f32 / sr as f32).sin();
        }
    };
    add_burst(6, 0.8);
    add_burst(10, 0.5);
    add_burst(2, 0.3);

    let burst_sess = make_session(
        sr,
        vec![StemTrack {
            track_index: 1,
            source_channels: (1, 1),
            name: "Bursts".to_owned(),
            audio: StemChannels::Mono(burst_sig),
            is_silent: false,
        }],
    );
    let analysis = analyze_session(&burst_sess, -18.0, 16.0);
    assert_eq!(analysis.top_energy_timestamps_sec.len(), 3);
    // Highest energy burst is near 6.0 s, and all 3 are separated by >= 1.8 s.
    assert!((analysis.top_energy_timestamps_sec[0] - 6.0).abs() < 0.6);
    assert!((analysis.top_energy_timestamps_sec[1] - 10.0).abs() < 0.6);
    assert!((analysis.top_energy_timestamps_sec[2] - 2.0).abs() < 0.6);
}

#[test]
fn loudness_matched_ab_bypass_realtime_and_offline() {
    let sr = 48_000u32;
    let frames = sr as usize * 3;
    let dry = sine_buffer(440.0, 0.2, sr, frames);
    let wet: Vec<f32> = dry.iter().map(|&s| s * 2.0).collect(); // +6.02 dB hotter

    let mut ab = LoudnessMatchedBypass::new(sr, BypassMode::Off);
    let mut max_step = 0.0_f32;
    let mut prev_l = 0.0_f32;

    for i in 0..frames {
        // Engage bypass at 2.0 s to verify smooth 15 ms equal-power crossfade.
        let bypass = if i >= sr as usize * 2 {
            BypassMode::Matched
        } else {
            BypassMode::Off
        };
        let (yl, _) = ab.process_stereo(dry[i], dry[i], wet[i], wet[i], bypass);
        if i > 0 {
            max_step = max_step.max((yl - prev_l).abs());
        }
        prev_l = yl;
    }

    let match_db = 20.0 * ab.current_match_gain().log10();
    assert!(
        (match_db - 6.02).abs() < 0.25,
        "expected ~+6.02 dB A/B match gain, got {match_db} dB"
    );
    assert!(max_step < 0.05, "detected click during A/B crossfade: delta {max_step}");

    // Offline pipeline bypass matches wet integrated LUFS.
    let session = make_session(
        sr,
        vec![StemTrack {
            track_index: 1,
            source_channels: (1, 2),
            name: "Main".to_owned(),
            audio: StemChannels::Stereo([dry.clone(), dry]),
            is_silent: false,
        }],
    );
    let mut flavor = PassthroughFlavor::transparent();
    let out_wet = process_session(&session, &mut flavor, &PipelineOptions::default()).unwrap();
    let out_dry = process_session(
        &session,
        &mut flavor,
        &PipelineOptions {
            bypass: BypassMode::Matched,
            ..Default::default()
        },
    )
    .unwrap();
    assert!((out_wet.finalizer.final_lufs - out_dry.finalizer.final_lufs).abs() < 0.15);
}

#[test]
fn true_peak_limiter_zero_clipping_and_isp_protection() {
    let sr = 48_000u32;
    let frames = sr as usize;

    // Worst-case fs/4 (12 kHz @ 48 kHz) pi/4-phase inter-sample peak signal:
    // sample values are +/- 1.0 (0 dBFS), while continuous analog / 4x true peak is sqrt(2) (+3.01 dBTP)!
    let isp_sig: Vec<f32> = (0..frames)
        .map(|i| {
            let phase = 2.0 * PI * 0.25 * i as f32 + std::f32::consts::FRAC_PI_4;
            phase.cos() * std::f32::consts::SQRT_2
        })
        .collect();

    // Hot +6 dBFS bursts + sharp impulse.
    let mut burst_sig = vec![0.0_f32; frames];
    for (i, s) in burst_sig.iter_mut().enumerate() {
        if (10_000..12_000).contains(&i) {
            *s = 2.0 * (2.0 * PI * 3000.0 * i as f32 / sr as f32).sin();
        }
    }
    burst_sig[25_000] = 2.0;

    for (lookahead_ms, ceiling_dbtp) in [
        (OFFLINE_LOOKAHEAD_MS, LOSSLESS_CEILING_DBTP),
        (OFFLINE_LOOKAHEAD_MS, LOSSY_CEILING_DBTP),
        (PREVIEW_LOOKAHEAD_MS, LOSSLESS_CEILING_DBTP),
        (PREVIEW_LOOKAHEAD_MS, LOSSY_CEILING_DBTP),
    ] {
        for (name, sig) in [("isp_fs_div_4", &isp_sig), ("hot_burst_impulse", &burst_sig)] {
            let mut l = sig.clone();
            let mut r = sig.clone();
            let mut limiter = TruePeakLimiter::new(sr, ceiling_dbtp, lookahead_ms);
            limiter.process_stereo_in_place(&mut l, &mut r);

            assert!(l.iter().all(|s| s.is_finite() && s.abs() < 1.0), "{name}: clipped or non-finite");
            assert!(r.iter().all(|s| s.is_finite() && s.abs() < 1.0), "{name}: clipped or non-finite");

            let (_, tp_db) = measure_lufs_and_true_peak_db(&l, &r, sr);
            assert!(
                tp_db <= ceiling_dbtp,
                "{name} (LA={lookahead_ms}ms, target={ceiling_dbtp} dBTP): true peak {tp_db} dBTP exceeded ceiling"
            );
        }
    }

    // Sub-ceiling (-12 dBFS) signal passes untouched with 0.000 dB GR.
    let quiet = sine_buffer(1000.0, db_to_lin_f32(-12.0), sr, 4096);
    let mut ql = quiet.clone();
    let mut qr = quiet.clone();
    let mut limiter = TruePeakLimiter::new(sr, LOSSLESS_CEILING_DBTP, OFFLINE_LOOKAHEAD_MS);
    limiter.process_stereo_in_place(&mut ql, &mut qr);
    assert_eq!(limiter.max_gr_db(), 0.0);
    for i in 0..quiet.len() {
        assert!((ql[i] - quiet[i]).abs() < 1e-6);
    }
}

#[test]
fn master_bus_processor_and_per_channel_flavor_hook() {
    struct MockChannelFlavor {
        ch_gain: f32,
        bus_gr: f32,
        prepared_slots: usize,
    }

    impl MasteringFlavor for MockChannelFlavor {
        fn id(&self) -> &'static str {
            "mock-ch"
        }
        fn display_name(&self) -> &'static str {
            "MOCK CH"
        }
        fn calibration_ref_lufs(&self) -> f32 {
            -16.0
        }
        fn calibration_crest_slope(&self) -> f32 {
            0.30
        }
        fn has_per_channel_stage(&self) -> bool {
            true
        }
        fn prepare(&mut self, _sample_rate: u32, num_channel_slots: usize) {
            self.prepared_slots = num_channel_slots;
        }
        fn reset(&mut self) {}
        fn process_channel_sample(
            &mut self,
            _channel_slot: usize,
            _track_index: usize,
            _channel_in_track: usize,
            sample: f32,
            _params: FlavorParams,
        ) -> f32 {
            sample * self.ch_gain
        }
        fn process_bus_sample(&mut self, left: f32, right: f32, _params: FlavorParams) -> (f32, f32) {
            self.bus_gr = 2.5;
            (left * 0.9, right * 0.9)
        }
        fn gain_reduction_db(&self) -> f32 {
            self.bus_gr
        }
    }

    let sr = 48_000u32;
    let frames = sr as usize;
    let session = make_session(
        sr,
        vec![
            StemTrack {
                track_index: 1,
                source_channels: (1, 2),
                name: "S1".to_owned(),
                audio: StemChannels::Stereo([
                    sine_buffer(440.0, 0.25, sr, frames),
                    sine_buffer(440.0, 0.25, sr, frames),
                ]),
                is_silent: false,
            },
            StemTrack {
                track_index: 2,
                source_channels: (3, 3),
                name: "S2".to_owned(),
                audio: StemChannels::Mono(sine_buffer(220.0, 0.25, sr, frames)),
                is_silent: false,
            },
        ],
    );

    let mut mock = MockChannelFlavor {
        ch_gain: 1.5,
        bus_gr: 0.0,
        prepared_slots: 0,
    };
    let out = process_session(&session, &mut mock, &PipelineOptions::default()).unwrap();
    assert_eq!(mock.prepared_slots, 3);
    assert!((out.max_flavor_gr_db - 2.5).abs() < 1e-6);
    assert!((out.finalizer.final_lufs - (-14.0)).abs() < 0.15);

    // MasterBusProcessor zero-allocation streaming check + VU ballistics integration.
    let mut bus = MasterBusProcessor::new(
        Box::new(MockChannelFlavor {
            ch_gain: 1.0,
            bus_gr: 0.0,
            prepared_slots: 0,
        }),
        sr,
        3,
        MacroSettings::default(),
        LOSSLESS_CEILING_DBTP,
        PREVIEW_LOOKAHEAD_MS,
    );
    bus.set_auto_calibrate_gain_db(1.0);
    for i in 0..sr as usize {
        let s = 0.2 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin();
        let (ol, or) = bus.process_stereo_frame(s, s, s, s, MacroSettings::default(), BypassMode::Off);
        assert!(ol.is_finite() && or.is_finite());
    }
    assert!(bus.vu_gr_db() > 2.3 && bus.vu_gr_db() <= 2.51);
}

#[test]
fn solo_and_mute_on_same_track_yields_silence() {
    use crate::config::ResolvedTrackConfig;
    use std::collections::BTreeMap;

    let sr = 48_000u32;
    let frames = sr as usize;
    let session = make_session(
        sr,
        vec![
            StemTrack {
                track_index: 1,
                source_channels: (1, 1),
                name: "Track 1".to_owned(),
                audio: StemChannels::Mono(sine_buffer(440.0, 0.3, sr, frames)),
                is_silent: false,
            },
            StemTrack {
                track_index: 2,
                source_channels: (2, 2),
                name: "Track 2".to_owned(),
                audio: StemChannels::Mono(sine_buffer(880.0, 0.3, sr, frames)),
                is_silent: false,
            },
        ],
    );

    let analysis = analyze_session(&session, -18.0, 16.0);
    let mut track_configs = BTreeMap::new();
    let mut t1 = ResolvedTrackConfig::new(1);
    t1.solo = true;
    t1.mute = true;
    track_configs.insert(1, t1);
    track_configs.insert(2, ResolvedTrackConfig::new(2));

    let pre = precondition_stems_parallel(&session.tracks, &analysis.stems, &track_configs, sr, 35.0);
    assert!(
        pre.is_empty(),
        "muting the only soloed track must silence all stems rather than unmuting other tracks"
    );

    let mut flavor = PassthroughFlavor::transparent();
    let opts = PipelineOptions {
        tracks: track_configs,
        ..Default::default()
    };
    let out = process_session(&session, &mut flavor, &opts).expect("process silent solo+mute");
    assert!(out.left.iter().all(|&s| s == 0.0));
    assert!(out.right.iter().all(|&s| s == 0.0));
}

#[test]
fn tone_and_width_neutral_crossings_are_click_free() {
    let sr = 48_000u32;
    let mut eq = ToneTiltEq::new(sr, 0.8);
    let mut width = WidthBassMono::new(sr, 1.6);

    // 1. Energize filters with a loud 10 kHz tone/Side signal, then settle at neutral -> transition cleanly.
    let loud_n = 4800usize;
    let mut max_transition_step_eq = 0.0_f32;
    let mut prev_eq = 0.0_f32;
    for i in 0..loud_n {
        let s = 0.4 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin();
        let target_tone = if i < 1200 { 0.8 } else { 0.0 };
        let (yl, _) = eq.process_stereo(s, s, target_tone);
        if i > 1200 {
            max_transition_step_eq = max_transition_step_eq.max((yl - prev_eq).abs());
        }
        prev_eq = yl;
    }
    assert!(
        max_transition_step_eq < 0.05,
        "unexpected ToneTiltEq click during neutral ramp: {max_transition_step_eq}"
    );

    // Excite both filters strongly on high-frequency input, return control to neutral, flush with silence,
    // then nudge off neutral while input remains silent (catches frozen-state ring bursts).
    let mut eq_ring = ToneTiltEq::new(sr, 0.8);
    let mut w_ring = WidthBassMono::new(sr, 1.6);
    for i in 0..2400 {
        let s = 0.5 * (2.0 * PI * 10_000.0 * i as f32 / sr as f32).sin();
        let _ = eq_ring.process_stereo(s, s, 0.8);
        let _ = w_ring.process_stereo(s, -s, 1.6);
    }
    for i in 0..4800 {
        let s = 0.5 * (2.0 * PI * 10_000.0 * i as f32 / sr as f32).sin();
        let _ = eq_ring.process_stereo(s, s, 0.0);
        let _ = w_ring.process_stereo(s, -s, 1.0);
    }
    for _ in 0..4800 {
        let _ = eq_ring.process_stereo(0.0, 0.0, 0.0);
        let _ = w_ring.process_stereo(0.0, 0.0, 1.0);
    }
    let mut max_ring_eq = 0.0_f32;
    let mut max_ring_width = 0.0_f32;
    for _ in 0..512 {
        let (el, er) = eq_ring.process_stereo(0.0, 0.0, 0.15);
        let (wl, wr) = w_ring.process_stereo(0.0, 0.0, 1.15);
        max_ring_eq = max_ring_eq.max(el.abs()).max(er.abs());
        max_ring_width = max_ring_width.max(wl.abs()).max(wr.abs());
    }
    assert!(
        max_ring_eq < 1e-5,
        "stale ToneTiltEq SVF state burst on un-bypass: {max_ring_eq}"
    );
    assert!(
        max_ring_width < 1e-5,
        "stale WidthBassMono SVF state burst on un-bypass: {max_ring_width}"
    );

    // Suppress unused helper warning if width transition var isn't queried; also verify smooth width crossing.
    let mut prev_w = 0.0_f32;
    let mut max_step_w = 0.0_f32;
    for i in 0..loud_n {
        let s = 0.3 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin();
        let target_w = if i < 1200 { 1.6 } else { 1.0 };
        let (wl, _) = width.process_stereo(s, -s, target_w);
        if i > 1200 {
            max_step_w = max_step_w.max((wl - prev_w).abs());
        }
        prev_w = wl;
    }
    assert!(
        max_step_w < 0.05,
        "unexpected WidthBassMono click during neutral ramp: {max_step_w}"
    );
}

#[test]
fn ab_bypass_holds_match_gain_through_silence_gap() {
    let sr = 48_000u32;
    let active_frames = sr as usize * 2;
    let dry = sine_buffer(440.0, 0.1, sr, active_frames);
    let wet: Vec<f32> = dry.iter().map(|&s| s * 2.0).collect();

    let mut ab = LoudnessMatchedBypass::new(sr, BypassMode::Off);
    for i in 0..active_frames {
        let _ = ab.process_stereo(dry[i], dry[i], wet[i], wet[i], BypassMode::Off);
    }
    let settled_gain = ab.current_match_gain();
    assert!(
        (settled_gain - 2.0).abs() < 0.08,
        "expected ~2.0x active match gain, got {settled_gain}"
    );

    // Silence gap: dry is 0.0 while wet still has a very faint decaying tail (-100 dBFS, below -55 dBFS gate).
    for _ in 0..(sr as usize * 2) {
        let _ = ab.process_stereo(0.0, 0.0, 1e-5, 1e-5, BypassMode::Off);
    }
    let held_gain = ab.current_match_gain();
    assert!(
        (held_gain - settled_gain).abs() < 0.1,
        "A/B bypass match gain drifted during silence gap: active={settled_gain}, held={held_gain}"
    );
}

fn windowed_cosine_buffer(
    freq_hz: f64,
    level_dbtp: f32,
    phase_offset: f64,
    sample_rate: u32,
    frames: usize,
    fade_samples: usize,
) -> Vec<f32> {
    let amp = f64::from(db_to_lin_f32(level_dbtp));
    (0..frames)
        .map(|i| {
            let win = if i < fade_samples {
                0.5 * (1.0 - (std::f64::consts::PI * i as f64 / fade_samples as f64).cos())
            } else if i >= frames - fade_samples {
                let tail = frames - 1 - i;
                0.5 * (1.0 - (std::f64::consts::PI * tail as f64 / fade_samples as f64).cos())
            } else {
                1.0
            };
            let phase =
                2.0 * std::f64::consts::PI * freq_hz * i as f64 / f64::from(sample_rate)
                    + phase_offset;
            (win * amp * phase.cos()) as f32
        })
        .collect()
}

#[test]
fn true_peak_limiter_no_phantom_gr_on_sub_ceiling_hf_tones() {
    let sr = 48_000_u32;
    let frames = 4_800_usize;

    for (freq_hz, level_dbtp) in [(5_000.0_f64, -1.40_f32), (10_000.0, -1.20), (12_000.0, -1.40)] {
        let sig = windowed_cosine_buffer(
            freq_hz,
            level_dbtp,
            std::f64::consts::FRAC_PI_4,
            sr,
            frames,
            128,
        );
        let mut l = sig.clone();
        let mut r = sig;
        let mut limiter = TruePeakLimiter::new(sr, LOSSLESS_CEILING_DBTP, OFFLINE_LOOKAHEAD_MS);
        limiter.process_stereo_in_place(&mut l, &mut r);
        assert_eq!(
            limiter.max_gr_db(),
            0.0,
            "{freq_hz} Hz @ {level_dbtp} dBTP triggered phantom limiting: {} dB",
            limiter.max_gr_db()
        );
    }
}

#[test]
fn normalize_and_limit_stereo_safety_trim_fallback_updates_metrics() {
    let sr = 48_000_u32;
    let frames = sr as usize;

    let sig = windowed_cosine_buffer(8_000.0, -0.85, std::f64::consts::PI / 6.0, sr, frames, 256);

    // Verify pass-1 limiter leaves ebur128 above -1.0 dBTP (0 dB GR) so the fallback branch runs.
    let mut lim_l = sig.clone();
    let mut lim_r = sig.clone();
    let mut limiter = TruePeakLimiter::new(sr, LOSSLESS_CEILING_DBTP, OFFLINE_LOOKAHEAD_MS);
    limiter.process_stereo_in_place(&mut lim_l, &mut lim_r);
    assert_eq!(limiter.max_gr_db(), 0.0);
    let (_, pre_trim_tp) = measure_lufs_and_true_peak_db(&lim_l, &lim_r, sr);
    assert!(
        pre_trim_tp > LOSSLESS_CEILING_DBTP,
        "expected 8 kHz cosine post-limiter TP > {LOSSLESS_CEILING_DBTP}, got {pre_trim_tp}"
    );

    let mut l = sig.clone();
    let mut r = sig;
    let pre_lufs = crate::dsp::analysis::measure_stereo_lufs(&l, &r, sr).unwrap();
    let report = normalize_and_limit_stereo(
        &mut l,
        &mut r,
        sr,
        pre_lufs,
        LOSSLESS_CEILING_DBTP,
        OFFLINE_LOOKAHEAD_MS,
    )
    .unwrap();

    assert!(
        report.final_true_peak_dbtp <= LOSSLESS_CEILING_DBTP,
        "safety trim failed to enforce ceiling: {}",
        report.final_true_peak_dbtp
    );
    assert!(
        report.max_limiter_gr_db > 0.1,
        "expected safety trim attenuation to be included in max_limiter_gr_db, got {}",
        report.max_limiter_gr_db
    );

    let (indep_lufs, indep_tp) = measure_lufs_and_true_peak_db(&l, &r, sr);
    assert!(
        indep_tp <= LOSSLESS_CEILING_DBTP,
        "independent ebur128 TP exceeded ceiling: {indep_tp}"
    );
    assert!(
        (indep_lufs - report.final_lufs).abs() < 0.01,
        "reported final_lufs ({}) diverged from independent ebur128 ({indep_lufs})",
        report.final_lufs
    );
    assert!(
        (indep_tp - report.final_true_peak_dbtp).abs() < 0.01,
        "reported final_true_peak_dbtp ({}) diverged from independent ebur128 ({indep_tp})",
        report.final_true_peak_dbtp
    );
}

#[test]
fn prepared_session_owned_matches_process_session_and_short_streaming_analysis() {
    let sr = 48_000_u32;
    let frames = sr as usize * 3;
    let session = make_session(
        sr,
        vec![
            StemTrack {
                track_index: 1,
                source_channels: (1, 1),
                name: "Bass".to_owned(),
                audio: StemChannels::Mono(sine_buffer(95.0, 0.25, sr, frames)),
                is_silent: false,
            },
            StemTrack {
                track_index: 2,
                source_channels: (2, 3),
                name: "Synth".to_owned(),
                audio: StemChannels::Stereo([
                    sine_buffer(330.0, 0.30, sr, frames),
                    sine_buffer(520.0, 0.25, sr, frames),
                ]),
                is_silent: false,
            },
        ],
    );

    let default_opts = PipelineOptions::default();
    let bypass_opts = PipelineOptions {
        bypass: BypassMode::Matched,
        ..PipelineOptions::default()
    };
    let prepared = prepare_session_owned(session.clone(), &default_opts).expect("prepare owned");

    let mut swiss_ref = crate::flavors::Swiss71Flavor::new();
    let mut swiss_prep = crate::flavors::Swiss71Flavor::new();
    let mut brit_ref = crate::flavors::Brit70Flavor::new();
    let mut brit_prep = crate::flavors::Brit70Flavor::new();
    let mut bypass_ref = crate::flavors::Brit70Flavor::new();
    let mut bypass_prep = crate::flavors::Brit70Flavor::new();

    let cases: [(&str, &mut dyn MasteringFlavor, &mut dyn MasteringFlavor, &PipelineOptions); 3] = [
        ("swiss-71", &mut swiss_ref, &mut swiss_prep, &default_opts),
        ("brit-70", &mut brit_ref, &mut brit_prep, &default_opts),
        ("brit-70-bypass", &mut bypass_ref, &mut bypass_prep, &bypass_opts),
    ];

    for (label, fl_ref, fl_prep, opts) in cases {
        let ref_out = process_session(&session, fl_ref, opts).expect("process_session");
        let prep_out = process_prepared_session(&prepared, fl_prep, opts)
            .expect("process_prepared_session");

        assert_eq!(ref_out.analysis, prep_out.analysis, "{label}: analysis mismatch");
        assert_eq!(
            ref_out.sum_metrics, prep_out.sum_metrics,
            "{label}: sum_metrics mismatch"
        );
        assert_eq!(
            ref_out.auto_calibrate_gain_db.to_bits(),
            prep_out.auto_calibrate_gain_db.to_bits(),
            "{label}: auto_calibrate_gain_db mismatch"
        );
        assert_eq!(ref_out.finalizer, prep_out.finalizer, "{label}: finalizer mismatch");
        assert_eq!(
            ref_out.max_flavor_gr_db.to_bits(),
            prep_out.max_flavor_gr_db.to_bits(),
            "{label}: max_flavor_gr_db mismatch"
        );
        assert_eq!(
            ref_out.avg_flavor_gr_db.to_bits(),
            prep_out.avg_flavor_gr_db.to_bits(),
            "{label}: avg_flavor_gr_db mismatch"
        );
        assert_eq!(ref_out.left.len(), prep_out.left.len());
        assert_eq!(ref_out.right.len(), prep_out.right.len());
        for (i, (&a, &b)) in ref_out.left.iter().zip(prep_out.left.iter()).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "{label}: left mismatch at {i}");
        }
        for (i, (&a, &b)) in ref_out.right.iter().zip(prep_out.right.iter()).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "{label}: right mismatch at {i}");
        }
    }

    // Streaming `analyze_session` handles < 50 ms and < 400 ms sessions with valid peak markers.
    for short_frames in [512_usize, 4_800_usize] {
        let short_sess = make_session(
            sr,
            vec![
                StemTrack {
                    track_index: 1,
                    source_channels: (1, 1),
                    name: "ShortMono".to_owned(),
                    audio: StemChannels::Mono(sine_buffer(220.0, 0.2, sr, short_frames)),
                    is_silent: false,
                },
                StemTrack {
                    track_index: 2,
                    source_channels: (2, 3),
                    name: "ShortStereo".to_owned(),
                    audio: StemChannels::Stereo([
                        sine_buffer(440.0, 0.3, sr, short_frames),
                        sine_buffer(660.0, 0.25, sr, short_frames),
                    ]),
                    is_silent: false,
                },
            ],
        );
        let short_analysis = analyze_session(&short_sess, -18.0, 16.0);
        assert!(
            short_analysis.raw_sum_rms_dbfs.is_finite(),
            "short_frames={short_frames}: non-finite raw_sum_rms_dbfs"
        );
        assert!(
            short_analysis.raw_sum_peak_dbfs.is_finite(),
            "short_frames={short_frames}: non-finite raw_sum_peak_dbfs"
        );
        assert_eq!(
            short_analysis.top_energy_timestamps_sec.len(),
            1,
            "short_frames={short_frames}: expected 1 fallback peak marker"
        );
    }
}

#[test]
fn streaming_session_analyzer_matches_analyze_session() {
    use crate::ingest::{AudioChunk, SessionProbe, TrackProbe};

    let sr = 48_000_u32;
    let frames = 48_000_usize;
    let sess = make_session(
        sr,
        vec![
            StemTrack {
                track_index: 1,
                source_channels: (1, 1),
                name: "Kick".to_owned(),
                audio: StemChannels::Mono(sine_buffer(110.0, 0.35, sr, frames)),
                is_silent: false,
            },
            StemTrack {
                track_index: 2,
                source_channels: (2, 3),
                name: "Keys".to_owned(),
                audio: StemChannels::Stereo([
                    sine_buffer(440.0, 0.25, sr, frames),
                    sine_buffer(660.0, 0.2, sr, frames),
                ]),
                is_silent: false,
            },
        ],
    );

    let batch = analyze_session(&sess, -18.0, 16.0);
    let probe = SessionProbe {
        source_path: sess.source_path.clone(),
        source_kind: sess.source_kind,
        name: sess.name.clone(),
        metadata: sess.metadata.clone(),
        tracks: sess
            .tracks
            .iter()
            .map(|t| TrackProbe {
                track_index: t.track_index,
                source_channels: t.source_channels,
                name: t.name.clone(),
                is_stereo: matches!(t.audio, StemChannels::Stereo(_)),
                is_silent: Some(t.is_silent),
                peak_dbfs: None,
                rms_dbfs: None,
            })
            .collect(),
    };

    let mut analyzer = StreamingSessionAnalyzer::new(&probe, -18.0, 16.0);
    let chunk_size = 7_777_usize;
    let mut pos = 0usize;
    while pos < frames {
        let end = (pos + chunk_size).min(frames);
        let tracks = sess
            .tracks
            .iter()
            .map(|t| match &t.audio {
                StemChannels::Mono(ch) => StemChannels::Mono(ch[pos..end].to_vec()),
                StemChannels::Stereo([l, r]) => {
                    StemChannels::Stereo([l[pos..end].to_vec(), r[pos..end].to_vec()])
                }
            })
            .collect();
        analyzer.push_chunk(&AudioChunk {
            start_frame: pos,
            num_frames: end - pos,
            tracks,
        });
        pos = end;
    }
    let streamed = analyzer.finish();

    assert_eq!(batch.stems.len(), streamed.stems.len());
    for (b, s) in batch.stems.iter().zip(streamed.stems.iter()) {
        assert_eq!(b.track_index, s.track_index);
        assert_eq!(b.is_silent, s.is_silent);
        assert!((b.peak_dbfs - s.peak_dbfs).abs() < 1e-4);
        assert!((b.gated_rms_dbfs - s.gated_rms_dbfs).abs() < 1e-4);
        assert!((b.auto_trim_db - s.auto_trim_db).abs() < 1e-4);
        assert_eq!(b.auto_tame_recommended, s.auto_tame_recommended);
    }
    assert!((batch.raw_sum_lufs - streamed.raw_sum_lufs).abs() < 0.05);
    assert!((batch.raw_sum_rms_dbfs - streamed.raw_sum_rms_dbfs).abs() < 1e-4);
    assert!((batch.raw_sum_peak_dbfs - streamed.raw_sum_peak_dbfs).abs() < 1e-4);
}

#[test]
fn live_channel_strip_auto_trim_ramp_does_not_slow_manual_trim_and_snaps_at_zero() {
    let sr = 48_000_u32;
    let params = LiveTrackParams::default();
    let mut strip = LiveChannelStrip::new(1, false, 0.0, false, sr, 35.0, params, false);

    // Apply a slow 300 ms auto_trim reconciliation ramp (+6 dB).
    strip.set_auto_trim_db(6.0, 300.0);
    // Immediate snap at ramp_ms = 0.0 resets auto_trim_smoother directly.
    strip.set_auto_trim_db(0.0, 0.0);
    let (pre_snap, _, _) = strip.process_mono_pre_pan(0.5, &params, false);
    assert!(pre_snap.is_finite());

    // Now start a 300 ms auto_trim ramp while changing manual trim_db by +6 dB:
    // manual trim_db must still track at 10 ms (~1000 frames is well past 2 time constants).
    strip.set_auto_trim_db(0.0, 300.0);
    let loud = LiveTrackParams {
        trim_db: 6.0,
        ..params
    };
    let mut peak = 0.0_f32;
    for i in 0..4_800 {
        let s = 0.25 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr as f32).sin();
        let y = strip.process_mono_pre_pan(s, &loud, false).0;
        if i >= 2_400 {
            peak = peak.max(y.abs());
        }
    }
    assert!(peak > 0.45, "manual +6 dB trim should reach ~0.5 quickly, got {peak}");
}

#[test]
fn streaming_calibration_matches_ram_and_reader_error_returns_none_for_waveform() {
    use crate::ingest::{AudioChunk, IngestError, MultitrackChunkReader, SessionProbe, TrackProbe};
    use std::sync::atomic::AtomicBool;

    let sr = 48_000_u32;
    let frames = 24_000_usize;
    let sess = make_session(
        sr,
        vec![StemTrack {
            track_index: 1,
            source_channels: (1, 1),
            name: "Tone".to_owned(),
            audio: StemChannels::Mono(sine_buffer(220.0, 0.3, sr, frames)),
            is_silent: false,
        }],
    );
    let analysis = analyze_session(&sess, -18.0, 16.0);
    let probe = SessionProbe {
        source_path: sess.source_path.clone(),
        source_kind: sess.source_kind,
        name: sess.name.clone(),
        metadata: sess.metadata.clone(),
        tracks: vec![TrackProbe {
            track_index: 1,
            source_channels: (1, 1),
            name: "Tone".to_owned(),
            is_stereo: false,
            is_silent: Some(false),
            peak_dbfs: None,
            rms_dbfs: None,
        }],
    };

    struct ErrReader {
        probe: SessionProbe,
        pos: usize,
        fail_after: usize,
        samples: Vec<f32>,
    }
    impl MultitrackChunkReader for ErrReader {
        fn probe(&self) -> &SessionProbe {
            &self.probe
        }
        fn supports_direct_seek(&self) -> bool {
            true
        }
        fn current_frame(&self) -> usize {
            self.pos
        }
        fn read_chunk(&mut self, max_frames: usize) -> Result<Option<AudioChunk>, IngestError> {
            if self.pos >= self.fail_after {
                return Err(IngestError::InvalidRiff("injected read error".to_owned()));
            }
            let end = (self.pos + max_frames).min(self.samples.len());
            if self.pos >= end {
                return Ok(None);
            }
            let chunk = AudioChunk {
                start_frame: self.pos,
                num_frames: end - self.pos,
                tracks: vec![StemChannels::Mono(self.samples[self.pos..end].to_vec())],
            };
            self.pos = end;
            Ok(Some(chunk))
        }
        fn seek_frame(&mut self, target_frame: usize) -> Result<(), IngestError> {
            self.pos = target_frame;
            Ok(())
        }
    }

    let track_map = std::collections::BTreeMap::new();
    let ram_cal = compute_live_calibration(&sess, &analysis, &track_map, 35.0, -14.0, true);
    let mut ok_reader = ErrReader {
        probe: probe.clone(),
        pos: 0,
        fail_after: usize::MAX,
        samples: match &sess.tracks[0].audio {
            StemChannels::Mono(v) => v.clone(),
            _ => unreachable!(),
        },
    };
    let cancel = AtomicBool::new(false);
    let stream_cal = compute_live_calibration_from_reader(
        &mut ok_reader,
        &analysis,
        &track_map,
        35.0,
        -14.0,
        true,
        &cancel,
    )
    .expect("streaming calibration");
    for i in 0..5 {
        assert!((ram_cal.auto_cal_db[i] - stream_cal.auto_cal_db[i]).abs() < 1e-4);
    }

    let mut bad_reader = ErrReader {
        probe,
        pos: 0,
        fail_after: 4_096,
        samples: match &sess.tracks[0].audio {
            StemChannels::Mono(v) => v.clone(),
            _ => unreachable!(),
        },
    };
    let cfg = crate::config::ConfigStore::from_dir(std::env::temp_dir().join("rc_dsp_wf_err"))
        .resolve_effective(None, &crate::config::RuntimeOverrides::default())
        .expect("resolved config");
    let wf = compute_processed_waveform_overview_from_reader_streaming(
        &mut bad_reader,
        &analysis,
        &ram_cal,
        &cfg,
        -1.0,
        64,
        None,
        &cancel,
        |_, _, _, _| {},
    );
    assert!(wf.is_none(), "expected None when streaming reader returns Err");
}

#[test]
fn preview_dsp_graph_mode_crossfade_reversal_is_finite_and_smooth() {
    let sr = 48_000_u32;
    let frames = 4_800_usize;
    let sess = make_session(
        sr,
        vec![StemTrack {
            track_index: 1,
            source_channels: (1, 1),
            name: "Sine".to_owned(),
            audio: StemChannels::Mono(sine_buffer(440.0, 0.3, sr, frames)),
            is_silent: false,
        }],
    );
    let analysis = analyze_session(&sess, -18.0, 16.0);
    let tracks = vec![LiveTrackParams::default()];
    let mut graph = PreviewDspGraph::new(
        &sess,
        &analysis,
        LiveCalibrationTable::default(),
        35.0,
        FlavorEngine::Swiss71,
        MacroSettings::default(),
        &tracks,
        -1.0,
        0,
    );
    graph.set_playing(true);

    let mut params = LivePreviewFrameParams {
        mode: crate::config::UiMode::Player,
        tracks: &tracks,
        ..LivePreviewFrameParams::default()
    };
    let mut prev_l = 0.0_f32;
    for i in 0..2_000 {
        if i == 500 {
            params.mode = crate::config::UiMode::Master;
        } else if i == 650 {
            // Reverse mid-crossfade (15 ms = 720 frames @ 48 kHz)
            params.mode = crate::config::UiMode::Player;
        }
        let (l, r) = graph.process_session_frame(&sess, &params);
        assert!(l.is_finite() && r.is_finite(), "non-finite sample at {i}");
        if i > 0 {
            assert!(
                (l - prev_l).abs() < 0.25,
                "discontinuity at frame {i}: {prev_l} -> {l}"
            );
        }
        prev_l = l;
    }
}

#[test]
fn ab_bypass_three_way_transitions_click_free() {
    let sr = 48_000u32;
    let seg = sr as usize; // 1.0 s per segment
    let dry = sine_buffer(440.0, 0.15, sr, seg * 6);
    let wet: Vec<f32> = dry.iter().map(|&s| s * 3.0).collect(); // +9.54 dB

    // Sequence: Off -> Matched -> Raw -> Off -> Raw -> Off
    let mut ab = LoudnessMatchedBypass::new(sr, BypassMode::Off);
    let mut max_step = 0.0_f32;
    let mut prev_l = 0.0_f32;
    let mut off_to_raw_mid_peak = 0.0_f32;
    let mut raw_settled_peak = 0.0_f32;

    for i in 0..dry.len() {
        let mode = match i / seg {
            0 => BypassMode::Off,
            1 => BypassMode::Matched,
            2 => BypassMode::Raw,
            3 => BypassMode::Off,
            4 => BypassMode::Raw,
            _ => BypassMode::Off,
        };
        let (yl, _) = ab.process_stereo(dry[i], dry[i], wet[i], wet[i], mode);
        if i > 0 {
            max_step = max_step.max((yl - prev_l).abs());
        }
        prev_l = yl;

        // Track Off -> Raw direct transition (must never overshoot toward g_ab * dry).
        if i >= seg * 4 && i < seg * 4 + (sr as usize * 20 / 1000) {
            off_to_raw_mid_peak = off_to_raw_mid_peak.max(yl.abs());
        }
        if i >= seg * 4 + (sr as usize * 200 / 1000) && i < seg * 5 {
            raw_settled_peak = raw_settled_peak.max(yl.abs());
        }
    }

    assert!(
        max_step < 0.08,
        "detected click during 3-way A/B crossfade: max delta {max_step}"
    );
    assert!(
        (raw_settled_peak - 0.15).abs() < 0.01,
        "expected unity dry peak ~0.15 in Raw mode, got {raw_settled_peak}"
    );
    // Wet peak is 0.45, dry peak is 0.15; equal-power blend stays bounded by ~sqrt(0.45^2 + 0.15^2)
    // and never jumps above wet peak.
    assert!(
        off_to_raw_mid_peak <= 0.48,
        "Off -> Raw transition spiked unexpectedly: {off_to_raw_mid_peak}"
    );

    // Direct check: starting from converged Off, Off -> Raw yields unity dry (0.15) after 15 ms.
    let mut ab2 = LoudnessMatchedBypass::new(sr, BypassMode::Off);
    for i in 0..seg {
        let _ = ab2.process_stereo(dry[i], dry[i], wet[i], wet[i], BypassMode::Off);
    }
    let mut raw_peak_after_15ms = 0.0_f32;
    let xfade_frames = (sr as f64 * 0.015) as usize + 2;
    for i in seg..(seg + xfade_frames + 1000) {
        let (yl, _) = ab2.process_stereo(dry[i], dry[i], wet[i], wet[i], BypassMode::Raw);
        if i >= seg + xfade_frames {
            raw_peak_after_15ms = raw_peak_after_15ms.max(yl.abs());
        }
    }
    assert!(
        (raw_peak_after_15ms - 0.15).abs() < 0.005,
        "Off -> Raw did not land directly at unity dry gain: {raw_peak_after_15ms}"
    );
}

#[test]
fn ab_bypass_keeps_match_gain_warm_during_raw() {
    let sr = 48_000u32;
    let frames = sr as usize * 2;
    let dry = sine_buffer(440.0, 0.1, sr, frames);
    let wet: Vec<f32> = dry.iter().map(|&s| s * 2.5).collect();

    let mut ab = LoudnessMatchedBypass::new(sr, BypassMode::Raw);
    for i in 0..frames {
        let _ = ab.process_stereo(dry[i], dry[i], wet[i], wet[i], BypassMode::Raw);
    }
    let warm_gain = ab.current_match_gain();
    assert!(
        (warm_gain - 2.5).abs() < 0.1,
        "expected match gain to converge while in Raw mode (~2.5), got {warm_gain}"
    );

    // Switching Raw -> Matched should immediately carry ~2.5x dry amplitude once crossfade finishes.
    let mut peak_after = 0.0_f32;
    let xfade_frames = (sr as f64 * 0.015) as usize + 2;
    for i in 0..(xfade_frames + 2_000) {
        let (yl, _) = ab.process_stereo(
            dry[i % frames],
            dry[i % frames],
            wet[i % frames],
            wet[i % frames],
            BypassMode::Matched,
        );
        if i >= xfade_frames {
            peak_after = peak_after.max(yl.abs());
        }
    }
    assert!(
        (peak_after - 0.25).abs() < 0.02,
        "Raw -> Matched did not land at converged matched level (~0.25), got {peak_after}"
    );
}

#[test]
fn offline_pipeline_raw_bypass_skips_lufs_norm_and_limits_true_peak() {
    let sr = 48_000u32;
    let frames = sr as usize;

    // Quiet signal: Raw must NOT boost to -14 LUFS.
    let quiet = sine_buffer(440.0, 0.05, sr, frames);
    let quiet_session = make_session(
        sr,
        vec![StemTrack {
            track_index: 1,
            source_channels: (1, 2),
            name: "Quiet".to_owned(),
            audio: StemChannels::Stereo([quiet.clone(), quiet]),
            is_silent: false,
        }],
    );
    let mut flavor = PassthroughFlavor::transparent();
    let opts_raw = PipelineOptions {
        bypass: BypassMode::Raw,
        target_lufs: -10.0,
        true_peak_ceiling_dbtp: -1.0,
        ..PipelineOptions::default()
    };
    let out_raw = process_session(&quiet_session, &mut flavor, &opts_raw).expect("raw quiet");
    assert!(
        out_raw.finalizer.norm_gain_db.abs() < 1e-5,
        "Raw bypass must skip LUFS normalization, got {} dB",
        out_raw.finalizer.norm_gain_db
    );
    assert!(
        (out_raw.finalizer.final_lufs - out_raw.sum_metrics.integrated_lufs).abs() < 0.1,
        "expected uncompensated loudness in Raw bypass (sum={} LUFS, final={} LUFS)",
        out_raw.sum_metrics.integrated_lufs,
        out_raw.finalizer.final_lufs
    );
    assert!(
        out_raw.finalizer.final_lufs < -14.0,
        "expected Raw bypass not to chase -10.0 LUFS target, got {} LUFS",
        out_raw.finalizer.final_lufs
    );
    assert_eq!(out_raw.max_flavor_gr_db, 0.0);
    assert_eq!(out_raw.avg_flavor_gr_db, 0.0);

    // Hot signal: Raw must STILL enforce the safety True-Peak ceiling.
    let hot = sine_buffer(1000.0, 1.5, sr, frames);
    let hot_session = make_session(
        sr,
        vec![StemTrack {
            track_index: 1,
            source_channels: (1, 2),
            name: "Hot".to_owned(),
            audio: StemChannels::Stereo([hot.clone(), hot]),
            is_silent: false,
        }],
    );
    let out_hot = process_session(&hot_session, &mut flavor, &opts_raw).expect("raw hot");
    assert!(
        out_hot.finalizer.final_true_peak_dbtp <= -0.95,
        "Raw bypass must still limit true peak to <= -1.0 dBTP, got {} dBTP",
        out_hot.finalizer.final_true_peak_dbtp
    );
}

#[test]
fn auto_trim_mode_off_and_tame_knee_entry_gate() {
    let sr = 48_000u32;
    let frames = sr as usize;

    // Loud steady stem (-6 dBFS RMS).
    let loud_amp = db_to_lin_f32(-6.0) * std::f32::consts::SQRT_2;
    let loud = sine_buffer(220.0, loud_amp, sr, frames);

    // Quiet spiky stem (~-36 dBFS RMS with isolated -16 dBFS peak -> high crest > 16 dB,
    // but under linked mode (-12 dB trim) peak lands at -28 dBFS, well below -9 dBFS knee!).
    let mut quiet_spiky = sine_buffer(440.0, db_to_lin_f32(-36.0) * std::f32::consts::SQRT_2, sr, frames);
    quiet_spiky[sr as usize / 2] = db_to_lin_f32(-16.0);

    let session = make_session(
        sr,
        vec![
            StemTrack {
                track_index: 1,
                source_channels: (1, 1),
                name: "Loud".to_owned(),
                audio: StemChannels::Mono(loud),
                is_silent: false,
            },
            StemTrack {
                track_index: 2,
                source_channels: (2, 2),
                name: "QuietSpiky".to_owned(),
                audio: StemChannels::Mono(quiet_spiky),
                is_silent: false,
            },
        ],
    );

    let linked = analyze_session(&session, -18.0, 16.0);
    assert!((linked.stems[0].auto_trim_db - (-12.0)).abs() < 0.05);
    assert!((linked.stems[1].auto_trim_db - (-12.0)).abs() < 0.05);
    assert!(
        !linked.stems[1].auto_tame_recommended,
        "quiet spiky stem peaking below -9 dBFS post-auto-trim must not auto-recommend TAME"
    );

    let indep = analyze_session_with_mode(
        &session,
        -18.0,
        16.0,
        crate::config::AutoTrimMode::Independent,
    );
    assert!(
        indep.stems[1].auto_tame_recommended,
        "independent mode lifts quiet spiky stem so its peak clears -9 dBFS knee"
    );

    let off =
        analyze_session_with_mode(&session, -18.0, 16.0, crate::config::AutoTrimMode::Off);
    assert_eq!(off.stems[0].auto_trim_db, 0.0);
    assert_eq!(off.stems[1].auto_trim_db, 0.0);
    assert!(!off.stems[1].auto_tame_recommended);
}

#[test]
fn live_channel_strip_reconciles_provisional_is_silent_lock() {
    let sr = 48_000_u32;
    let params = LiveTrackParams::default();
    // Provisionally marked silent during fast probe load.
    let mut strip = LiveChannelStrip::new(1, false, 0.0, true, sr, 35.0, params, false);
    assert!(strip.is_silent());

    // Authoritative Pass 1 discovers real audio with +6 dB auto-trim.
    strip.set_auto_trim_state(6.0, false, 0.0);
    assert!(!strip.is_silent());
    let (y, _, _) = strip.process_mono_pre_pan(0.25, &params, false);
    let expected_lin = 0.25 * db_to_lin_f32(6.0);
    assert!(
        y.abs() > expected_lin * 0.5,
        "expected non-zero gained signal after clearing is_silent, got {y}"
    );
}

#[test]
fn offline_pipeline_measures_auto_calibrate_before_per_channel_flavor() {
    use crate::flavors::create_flavor;
    let sr = 48_000u32;
    let frames = sr as usize;
    let amp = db_to_lin_f32(-18.0) * std::f32::consts::SQRT_2;
    let sig = sine_buffer(1800.0, amp, sr, frames);
    let session = make_session(
        sr,
        vec![StemTrack {
            track_index: 1,
            source_channels: (1, 2),
            name: "MidTone".to_owned(),
            audio: StemChannels::Stereo([sig.clone(), sig]),
            is_silent: false,
        }],
    );

    let opts = PipelineOptions::default();
    let analysis = analyze_session(&session, opts.auto_gain_target_dbfs, opts.tame_crest_threshold_db);
    let live_table = compute_live_calibration(
        &session,
        &analysis,
        &opts.tracks,
        opts.subsonic_hpf_hz,
        opts.target_lufs,
        true,
    );

    // `us-2520` has a per-channel +1.2 dB @ 1.8 kHz bell; offline and live must still agree on
    // Auto-Calibrate gain because both measure BEFORE per-channel flavor processing.
    let mut flavor = create_flavor(FlavorEngine::Us2520);
    let out = process_session(&session, flavor.as_mut(), &opts).expect("us-2520 process");
    let live_cal_db = live_table.auto_cal_db[flavor_engine_index(FlavorEngine::Us2520)];
    assert!(
        (out.auto_calibrate_gain_db - live_cal_db).abs() < 0.05,
        "offline auto_cal ({:.3} dB) must match live pre-channel auto_cal ({:.3} dB)",
        out.auto_calibrate_gain_db,
        live_cal_db
    );
}

#[test]
fn pass1_rms_envelope_matches_between_ram_and_streaming() {
    use crate::ingest::{AudioChunk, SessionProbe, TrackProbe};

    let sr = 48_000u32;
    // Include a partial trailing bin (4.35 s = 43 full 100 ms bins + 1 partial 50 ms bin).
    let total_frames = (sr as usize * 435) / 100;
    let mut left = vec![0.0_f32; total_frames];
    let mut right = vec![0.0_f32; total_frames];
    let mono: Vec<f32> = (0..total_frames)
        .map(|i| {
            let t = i as f32 / sr as f32;
            if (0.5..1.8).contains(&t) || (3.2..4.35).contains(&t) {
                0.25 * (2.0 * PI * 330.0 * t).sin()
            } else {
                0.0
            }
        })
        .collect();
    for i in 0..total_frames {
        let t = i as f32 / sr as f32;
        if (0.2..2.0).contains(&t) {
            let s = 0.4 * (2.0 * PI * 440.0 * t).sin();
            left[i] = s;
            right[i] = s * 0.8;
        }
    }

    let session = make_session(
        sr,
        vec![
            StemTrack {
                track_index: 1,
                source_channels: (0, 1),
                name: "Stereo".to_owned(),
                audio: StemChannels::Stereo([left.clone(), right.clone()]),
                is_silent: false,
            },
            StemTrack {
                track_index: 2,
                source_channels: (0, 0),
                name: "Mono".to_owned(),
                audio: StemChannels::Mono(mono.clone()),
                is_silent: false,
            },
        ],
    );

    let ram = analyze_session(&session, -18.0, 12.0);
    assert_eq!(ram.sum_rms_envelope_dbfs.len(), 44);

    let probe = SessionProbe {
        source_path: session.source_path.clone(),
        source_kind: session.source_kind,
        name: session.name.clone(),
        metadata: session.metadata.clone(),
        tracks: session
            .tracks
            .iter()
            .map(|t| TrackProbe {
                track_index: t.track_index,
                source_channels: t.source_channels,
                name: t.name.clone(),
                is_stereo: matches!(t.audio, StemChannels::Stereo(_)),
                is_silent: None,
                peak_dbfs: None,
                rms_dbfs: None,
            })
            .collect(),
    };

    // Feed non-aligned chunk size (1337 frames) to verify bin boundary handling.
    let mut streaming = StreamingSessionAnalyzer::new(&probe, -18.0, 12.0);
    let chunk_size = 1337usize;
    let mut pos = 0usize;
    while pos < total_frames {
        let end = (pos + chunk_size).min(total_frames);
        let chunk = AudioChunk {
            start_frame: pos,
            num_frames: end - pos,
            tracks: vec![
                StemChannels::Stereo([left[pos..end].to_vec(), right[pos..end].to_vec()]),
                StemChannels::Mono(mono[pos..end].to_vec()),
            ],
        };
        streaming.push_chunk(&chunk);
        pos = end;
    }
    let streamed = streaming.finish();

    assert_eq!(
        ram.sum_rms_envelope_dbfs.len(),
        streamed.sum_rms_envelope_dbfs.len()
    );
    for (i, (&a, &b)) in ram
        .sum_rms_envelope_dbfs
        .iter()
        .zip(&streamed.sum_rms_envelope_dbfs)
        .enumerate()
    {
        if a.is_finite() || b.is_finite() {
            assert!(
                (a - b).abs() < 1e-4,
                "bin {i} mismatch: ram={a:.6} dBFS vs stream={b:.6} dBFS"
            );
        } else {
            assert_eq!(a, b, "bin {i} non-finite mismatch");
        }
    }
}

#[test]
fn quiet_gap_cut_detection_handles_splits_padding_and_edge_cases() {
    let bin = RMS_ENVELOPE_BIN_SEC; // 0.1 s
    let opts = CutDetectionOptions::default(); // -45 dBFS, min_gap=3.0s, min_cut=15.0s, pad=0.5s

    // 1) All silence -> empty.
    let silent = vec![f32::NEG_INFINITY; 600];
    assert!(detect_cuts_from_envelope(&silent, bin, 60.0, &opts).is_empty());

    // 2) Continuous audio with no gaps -> single Cut clamped to [0, duration].
    let continuous = vec![-18.0_f32; 300];
    let cuts = detect_cuts_from_envelope(&continuous, bin, 30.0, &opts);
    assert_eq!(cuts.len(), 1);
    assert_eq!(cuts[0].title, "Cut 01");
    assert!((cuts[0].start_sec - 0.0).abs() < 1e-6);
    assert!((cuts[0].end_sec - 30.0).abs() < 1e-6);

    // 3) Clap (0.5s) + Song 1 (20s with a 1.5s internal pause) + 4.0s gap + Song 2 (18s) + tuning pluck (2s).
    let mut env = vec![-60.0_f32; 600]; // 60 s total
    // Clap at 1.0..1.5 s
    for v in &mut env[10..15] {
        *v = -10.0;
    }
    // Song 1 at 5.0..25.0 s with 1.5 s dip below threshold at 12.0..13.5 s (must NOT split)
    for v in &mut env[50..250] {
        *v = -20.0;
    }
    for v in &mut env[120..135] {
        *v = -55.0;
    }
    // 4.0 s quiet gap at 25.0..29.0 s (must split)
    // Song 2 at 29.0..47.0 s
    for v in &mut env[290..470] {
        *v = -22.0;
    }
    // Tuning pluck at 52.0..54.0 s (filtered out by min_cut = 15.0 s)
    for v in &mut env[520..540] {
        *v = -30.0;
    }

    let detected = detect_cuts_from_envelope(&env, bin, 60.0, &opts);
    assert_eq!(detected.len(), 2, "got {detected:?}");
    assert_eq!(detected[0].title, "Cut 01");
    assert!((detected[0].start_sec - 4.5).abs() < 1e-6);
    assert!((detected[0].end_sec - 25.5).abs() < 1e-6);
    assert_eq!(detected[1].title, "Cut 02");
    assert!((detected[1].start_sec - 28.5).abs() < 1e-6);
    assert!((detected[1].end_sec - 47.5).abs() < 1e-6);

    // 4) When min_gap < 2 * padding_sec, padded edges clamp at the midpoint (no overlap).
    let tight_opts = CutDetectionOptions {
        silence_threshold_dbfs: -45.0,
        min_gap_sec: 0.4,
        min_cut_sec: 1.0,
        padding_sec: 0.5,
    };
    let mut tight_env = vec![-60.0_f32; 50]; // 5.0 s
    for v in &mut tight_env[0..20] {
        *v = -20.0;
    }
    for v in &mut tight_env[24..44] {
        *v = -20.0;
    }
    let tight = detect_cuts_from_envelope(&tight_env, bin, 5.0, &tight_opts);
    assert_eq!(tight.len(), 2);
    assert!((tight[0].end_sec - 2.2).abs() < 1e-6);
    assert!((tight[1].start_sec - 2.2).abs() < 1e-6);
}

#[test]
fn cue_markers_convert_to_sorted_titled_cuts() {
    use crate::ingest::CueMarker;

    let markers = vec![
        CueMarker {
            cue_id: 2,
            sample_offset: 0,
            time_seconds: 60.0,
            label: "  ".to_owned(),
        },
        CueMarker {
            cue_id: 1,
            sample_offset: 0,
            time_seconds: 12.5,
            label: "Intro Jam".to_owned(),
        },
        CueMarker {
            cue_id: 3,
            sample_offset: 0,
            time_seconds: 95.0,
            label: "Finale".to_owned(),
        },
        // Duplicate timestamp & beyond-EOF marker should be ignored cleanly.
        CueMarker {
            cue_id: 4,
            sample_offset: 0,
            time_seconds: 60.0,
            label: "Dup".to_owned(),
        },
        CueMarker {
            cue_id: 5,
            sample_offset: 0,
            time_seconds: 150.0,
            label: "OutOfBounds".to_owned(),
        },
    ];

    let cuts = cuts_from_cue_markers(&markers, 120.0);
    assert_eq!(cuts.len(), 3, "got {cuts:?}");
    assert_eq!(cuts[0].title, "Intro Jam");
    assert!((cuts[0].start_sec - 12.5).abs() < 1e-6);
    assert!((cuts[0].end_sec - 60.0).abs() < 1e-6);
    assert_eq!(cuts[1].title, "Cut 02");
    assert!((cuts[1].start_sec - 60.0).abs() < 1e-6);
    assert!((cuts[1].end_sec - 95.0).abs() < 1e-6);
    assert_eq!(cuts[2].title, "Finale");
    assert!((cuts[2].start_sec - 95.0).abs() < 1e-6);
    assert!((cuts[2].end_sec - 120.0).abs() < 1e-6);
}
