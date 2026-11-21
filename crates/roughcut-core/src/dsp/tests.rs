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
    let analysis = analyze_session(&session, -18.0, 16.0);

    assert!((analysis.stems[0].auto_trim_db - 12.0).abs() < 0.05);
    assert!((analysis.stems[1].auto_trim_db - (-12.0)).abs() < 0.05);
    assert_eq!(analysis.stems[2].auto_trim_db, 0.0);
    assert!(!analysis.stems[2].auto_tame_recommended);

    let pre = precondition_stems_parallel(
        &session.tracks,
        &analysis.stems,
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

    // Clamping bounds [-15.0, +15.0] dB.
    assert_eq!(calc_auto_calibrate_gain_db(-45.0, 8.0, FlavorEngine::Brit70), 15.0);
    assert_eq!(calc_auto_calibrate_gain_db(5.0, 18.0, FlavorEngine::Us2520), -15.0);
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

    let mut ab = LoudnessMatchedBypass::new(sr, false);
    let mut max_step = 0.0_f32;
    let mut prev_l = 0.0_f32;

    for i in 0..frames {
        // Engage bypass at 2.0 s to verify smooth 15 ms equal-power crossfade.
        let bypass = i >= sr as usize * 2;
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
            bypass: true,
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
        let (ol, or) = bus.process_stereo_frame(s, s, s, s, MacroSettings::default(), false);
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

    let mut ab = LoudnessMatchedBypass::new(sr, false);
    for i in 0..active_frames {
        let _ = ab.process_stereo(dry[i], dry[i], wet[i], wet[i], false);
    }
    let settled_gain = ab.current_match_gain();
    assert!(
        (settled_gain - 2.0).abs() < 0.08,
        "expected ~2.0x active match gain, got {settled_gain}"
    );

    // Silence gap: dry is 0.0 while wet still has a very faint decaying tail (-100 dBFS, below -55 dBFS gate).
    for _ in 0..(sr as usize * 2) {
        let _ = ab.process_stereo(0.0, 0.0, 1e-5, 1e-5, false);
    }
    let held_gain = ab.current_match_gain();
    assert!(
        (held_gain - settled_gain).abs() < 0.1,
        "A/B bypass match gain drifted during silence gap: active={settled_gain}, held={held_gain}"
    );
}
