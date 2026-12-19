//! Pure-`std` invariant tests for all five mastering flavor engines.

use roughcut_core::config::{FlavorEngine, MacroSettings};
use roughcut_core::dsp::{
    FlavorParams, MasterBusProcessor, MasteringFlavor, WidthBassMono, LOSSLESS_CEILING_DBTP,
    PREVIEW_LOOKAHEAD_MS,
};
use roughcut_core::flavors::{
    create_flavor, Brit70Flavor, Swiss71Flavor, Tube60Flavor, Us2520Flavor, VcaBusFlavor,
};
use std::f64::consts::PI;

#[inline]
fn db_to_lin(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

#[inline]
fn splitmix64_unit(state: &mut u64) -> f64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    ((z >> 11) as f64) * (2.0 / ((1_u64 << 53) as f64)) - 1.0
}

fn sine_wave(freq_hz: f64, amp: f32, sample_rate: u32, frames: usize) -> Vec<f32> {
    let a = f64::from(amp);
    let fs = f64::from(sample_rate);
    (0..frames)
        .map(|i| (a * (2.0 * PI * freq_hz * i as f64 / fs).sin()) as f32)
        .collect()
}

fn rms(buf: &[f32]) -> f64 {
    let sum_sq: f64 = buf
        .iter()
        .map(|&s| {
            let x = f64::from(s);
            x * x
        })
        .sum();
    (sum_sq / buf.len().max(1) as f64).sqrt()
}

fn dft_mag(buf: &[f32], freq_hz: f64, sample_rate: u32) -> f64 {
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

#[test]
fn stability_and_sample_rate_invariance() {
    let sample_rates = [44_100_u32, 48_000, 88_200, 96_000];
    let silence_params = [
        FlavorParams::default(),
        FlavorParams {
            drive: 1.0,
            glue: 1.0,
        },
    ];
    let burst_amp = db_to_lin(12.0);
    let hot_params = FlavorParams {
        drive: 1.0,
        glue: 1.0,
    };

    for engine in FlavorEngine::all() {
        for sr in sample_rates {
            // 1a. Silence produces silence (< 1e-12).
            for params in silence_params {
                let mut flavor = create_flavor(engine);
                flavor.prepare(sr, 2);

                for i in 0..2_048_usize {
                    let (in_l, in_r) = if flavor.has_per_channel_stage() {
                        let cl = flavor.process_channel_sample(0, 1, 0, 0.0, params);
                        let cr = flavor.process_channel_sample(1, 1, 1, 0.0, params);
                        assert!(
                            cl.is_finite() && cr.is_finite(),
                            "{} @ {sr} Hz silence frame {i}: non-finite channel output ({cl}, {cr})",
                            engine.id()
                        );
                        assert!(
                            cl.abs() < 1e-12 && cr.abs() < 1e-12,
                            "{} @ {sr} Hz silence frame {i}: channel residual ({cl}, {cr})",
                            engine.id()
                        );
                        (cl, cr)
                    } else {
                        (0.0_f32, 0.0_f32)
                    };

                    let (out_l, out_r) = flavor.process_bus_sample(in_l, in_r, params);
                    assert!(
                        out_l.is_finite() && out_r.is_finite(),
                        "{} @ {sr} Hz silence frame {i}: non-finite bus output ({out_l}, {out_r})",
                        engine.id()
                    );
                    assert!(
                        out_l.abs() < 1e-12 && out_r.abs() < 1e-12,
                        "{} @ {sr} Hz silence frame {i}: bus residual ({out_l}, {out_r})",
                        engine.id()
                    );
                }
            }

            // 1b. +12 dBFS white-noise burst followed by 2s silence stays finite and decays below 1e-5 RMS.
            let mut flavor = create_flavor(engine);
            flavor.prepare(sr, 2);

            let burst_frames = sr as usize / 4;
            let silence_frames = sr as usize * 2;
            let total_frames = burst_frames + silence_frames;
            let tail_window = sr as usize / 4;
            let tail_start = total_frames - tail_window;

            let mut rng = 0x524F_5547_4843_5554_u64 ^ u64::from(sr);
            let mut tail_l = Vec::with_capacity(tail_window);
            let mut tail_r = Vec::with_capacity(tail_window);

            for i in 0..total_frames {
                let (raw_l, raw_r) = if i < burst_frames {
                    (
                        (burst_amp * splitmix64_unit(&mut rng)) as f32,
                        (burst_amp * splitmix64_unit(&mut rng)) as f32,
                    )
                } else {
                    (0.0_f32, 0.0_f32)
                };

                let (in_l, in_r) = if flavor.has_per_channel_stage() {
                    let cl = flavor.process_channel_sample(0, 1, 0, raw_l, hot_params);
                    let cr = flavor.process_channel_sample(1, 1, 1, raw_r, hot_params);
                    assert!(
                        cl.is_finite() && cr.is_finite(),
                        "{} @ {sr} Hz burst frame {i}: non-finite channel output ({cl}, {cr})",
                        engine.id()
                    );
                    (cl, cr)
                } else {
                    (raw_l, raw_r)
                };

                let (out_l, out_r) = flavor.process_bus_sample(in_l, in_r, hot_params);
                assert!(
                    out_l.is_finite() && out_r.is_finite(),
                    "{} @ {sr} Hz burst frame {i}: non-finite bus output ({out_l}, {out_r})",
                    engine.id()
                );
                let gr = flavor.gain_reduction_db();
                assert!(
                    gr.is_finite() && gr >= 0.0,
                    "{} @ {sr} Hz burst frame {i}: invalid gain reduction {gr}",
                    engine.id()
                );

                if i >= tail_start {
                    tail_l.push(out_l);
                    tail_r.push(out_r);
                }
            }

            let rms_l = rms(&tail_l);
            let rms_r = rms(&tail_r);
            assert!(
                rms_l < 1e-5 && rms_r < 1e-5,
                "{} @ {sr} Hz tail failed to decay below 1e-5 RMS after 2s silence: L={rms_l:.3e}, R={rms_r:.3e}",
                engine.id()
            );
        }
    }
}

#[test]
fn reset_determinism_all_flavors() {
    let sr = 48_000_u32;
    let frames = 4_096_usize;
    let fs = f64::from(sr);
    let params = FlavorParams {
        drive: 0.78,
        glue: 0.72,
    };

    let mut in_l = Vec::with_capacity(frames);
    let mut in_r = Vec::with_capacity(frames);
    for i in 0..frames {
        let t = i as f64 / fs;
        let env = 0.25 + 0.75 * (2.0 * PI * 3.5 * t).sin().abs();
        let l = env
            * (0.45 * (2.0 * PI * 110.0 * t).sin()
                + 0.30 * (2.0 * PI * 440.0 * t).sin()
                + 0.20 * (2.0 * PI * 2_100.0 * t).sin());
        let r = env
            * (0.40 * (2.0 * PI * 110.0 * t + 0.35).sin()
                - 0.28 * (2.0 * PI * 440.0 * t).cos()
                + 0.22 * (2.0 * PI * 2_100.0 * t - 0.5).sin());
        in_l.push(l as f32);
        in_r.push(r as f32);
    }

    let run_pass = |flavor: &mut dyn MasteringFlavor,
                    l_buf: &[f32],
                    r_buf: &[f32],
                    p: FlavorParams|
     -> Vec<(f32, f32, f32, f32, f32)> {
        let has_ch = flavor.has_per_channel_stage();
        let mut out = Vec::with_capacity(l_buf.len());
        for (&sl, &sr_in) in l_buf.iter().zip(r_buf.iter()) {
            let (ch_l, ch_r) = if has_ch {
                (
                    flavor.process_channel_sample(0, 1, 0, sl, p),
                    flavor.process_channel_sample(1, 1, 1, sr_in, p),
                )
            } else {
                (sl, sr_in)
            };
            let (bus_l, bus_r) = flavor.process_bus_sample(ch_l, ch_r, p);
            let gr = flavor.gain_reduction_db();
            out.push((ch_l, ch_r, bus_l, bus_r, gr));
        }
        out
    };

    for engine in FlavorEngine::all() {
        let mut flavor = create_flavor(engine);
        flavor.prepare(sr, 2);

        let first = run_pass(flavor.as_mut(), &in_l, &in_r, params);
        flavor.reset();
        let second = run_pass(flavor.as_mut(), &in_l, &in_r, params);

        for (i, (&a, &b)) in first.iter().zip(second.iter()).enumerate() {
            assert_eq!(
                a.0.to_bits(),
                b.0.to_bits(),
                "{}: ch_l mismatch after reset at frame {i}",
                engine.id()
            );
            assert_eq!(
                a.1.to_bits(),
                b.1.to_bits(),
                "{}: ch_r mismatch after reset at frame {i}",
                engine.id()
            );
            assert_eq!(
                a.2.to_bits(),
                b.2.to_bits(),
                "{}: bus_l mismatch after reset at frame {i}",
                engine.id()
            );
            assert_eq!(
                a.3.to_bits(),
                b.3.to_bits(),
                "{}: bus_r mismatch after reset at frame {i}",
                engine.id()
            );
            assert_eq!(
                a.4.to_bits(),
                b.4.to_bits(),
                "{}: gr mismatch after reset at frame {i}",
                engine.id()
            );
        }
    }
}

#[test]
fn swiss71_passthrough_channel_and_hf_bus_attenuation() {
    let sr = 48_000_u32;
    let mut flavor = Swiss71Flavor::new();
    flavor.prepare(sr, 4);
    assert!(!flavor.has_per_channel_stage());

    let ch_params = FlavorParams {
        drive: 1.0,
        glue: 1.0,
    };
    let test_samples = [0.0_f32, -0.0, 0.123_456, -0.987_654, 1.75, -1e-6];
    for slot in 0..4_usize {
        for &sample in &test_samples {
            let out = flavor.process_channel_sample(slot, slot + 1, slot % 2, sample, ch_params);
            assert_eq!(
                out.to_bits(),
                sample.to_bits(),
                "SWISS 71 per-channel stage was not pure passthrough for slot={slot}, sample={sample}"
            );
        }
    }

    let frames = sr as usize;
    let settle = frames / 2;
    let amp = 0.1_f32;
    let bus_params = FlavorParams::default();

    let sig_1k = sine_wave(1_000.0, amp, sr, frames);
    let out_1k: Vec<f32> = sig_1k
        .iter()
        .map(|&s| flavor.process_bus_sample(s, s, bus_params).0)
        .collect();
    let rms_1k = rms(&out_1k[settle..]);

    flavor.reset();
    let sig_18k = sine_wave(18_000.0, amp, sr, frames);
    let out_18k: Vec<f32> = sig_18k
        .iter()
        .map(|&s| flavor.process_bus_sample(s, s, bus_params).0)
        .collect();
    let rms_18k = rms(&out_18k[settle..]);

    let rel_db = 20.0 * (rms_18k / rms_1k).log10();
    assert!(
        rms_18k < rms_1k && rel_db < -3.0,
        "SWISS 71 expected 18 kHz attenuation relative to 1 kHz: rms_1k={rms_1k:.6}, rms_18k={rms_18k:.6}, rel_db={rel_db:.3} dB"
    );
}

#[test]
fn tube60_per_channel_dc_blocker_on_hot_100hz_sine() {
    let sr = 48_000_u32;
    let frames = sr as usize * 2;
    let settle = sr as usize;
    let mut flavor = Tube60Flavor::new();
    flavor.prepare(sr, 2);
    assert!(flavor.has_per_channel_stage());

    let sig = sine_wave(100.0, 0.8, sr, frames);
    let params = FlavorParams {
        drive: 1.0,
        glue: 0.5,
    };
    let out: Vec<f32> = sig
        .iter()
        .map(|&s| flavor.process_channel_sample(0, 1, 0, s, params))
        .collect();

    let steady = &out[settle..];
    let dc_mean = steady.iter().map(|&x| f64::from(x)).sum::<f64>() / steady.len() as f64;
    let out_rms = rms(steady);

    assert!(
        out_rms > 0.2,
        "TUBE 60 output RMS unexpectedly low: {out_rms:.6}"
    );
    assert!(
        dc_mean.abs() < 1e-4,
        "TUBE 60 per-channel DC mean too large after 10 Hz DC blocker: {dc_mean:.6e}"
    );
}

#[test]
fn brit70_low_frequency_preemphasis_harmonics() {
    let sr = 48_000_u32;
    let frames = sr as usize;
    let settle = frames / 2;
    let mut flavor = Brit70Flavor::new();
    flavor.prepare(sr, 2);
    assert!(flavor.has_per_channel_stage());

    let amp = 0.5_f32;
    let params = FlavorParams {
        drive: 0.5,
        glue: 0.5,
    };

    let sig_100 = sine_wave(100.0, amp, sr, frames);
    let out_100: Vec<f32> = sig_100
        .iter()
        .map(|&s| flavor.process_channel_sample(0, 1, 0, s, params))
        .collect();
    let steady_100 = &out_100[settle..];
    let h1_100 = dft_mag(steady_100, 100.0, sr);
    let h2_100 = dft_mag(steady_100, 200.0, sr);
    let h3_100 = dft_mag(steady_100, 300.0, sr);
    let h23_100 = (h2_100 * h2_100 + h3_100 * h3_100).sqrt();
    let thd23_100 = h23_100 / h1_100;

    flavor.reset();
    let sig_2k = sine_wave(2_000.0, amp, sr, frames);
    let out_2k: Vec<f32> = sig_2k
        .iter()
        .map(|&s| flavor.process_channel_sample(0, 1, 0, s, params))
        .collect();
    let steady_2k = &out_2k[settle..];
    let h1_2k = dft_mag(steady_2k, 2_000.0, sr);
    let h2_2k = dft_mag(steady_2k, 4_000.0, sr);
    let h3_2k = dft_mag(steady_2k, 6_000.0, sr);
    let h23_2k = (h2_2k * h2_2k + h3_2k * h3_2k).sqrt();
    let thd23_2k = h23_2k / h1_2k;

    assert!(
        h23_100 > h23_2k && thd23_100 > thd23_2k,
        "BRIT 70 expected stronger 2nd+3rd harmonics at 100 Hz vs 2 kHz: \
         100Hz(h1={h1_100:.6}, h2={h2_100:.6}, h3={h3_100:.6}, h23={h23_100:.6}, thd23={thd23_100:.6}) vs \
         2kHz(h1={h1_2k:.6}, h2={h2_2k:.6}, h3={h3_2k:.6}, h23={h23_2k:.6}, thd23={thd23_2k:.6})"
    );
}

#[test]
fn us2520_thrust_sidechain_preserves_60hz_over_2khz() {
    let sr = 48_000_u32;
    let frames = sr as usize;
    let settle = frames / 2;
    let mut flavor = Us2520Flavor::new();
    flavor.prepare(sr, 2);

    let amp = 0.5_f32;
    let params = FlavorParams::default();

    let sig_60 = sine_wave(60.0, amp, sr, frames);
    let out_60: Vec<f32> = sig_60
        .iter()
        .map(|&s| flavor.process_bus_sample(s, s, params).0)
        .collect();
    let rms_60 = rms(&out_60[settle..]);
    let gr_60 = flavor.gain_reduction_db();

    flavor.reset();
    let sig_2k = sine_wave(2_000.0, amp, sr, frames);
    let out_2k: Vec<f32> = sig_2k
        .iter()
        .map(|&s| flavor.process_bus_sample(s, s, params).0)
        .collect();
    let rms_2k = rms(&out_2k[settle..]);
    let gr_2k = flavor.gain_reduction_db();

    let diff_db = 20.0 * (rms_60 / rms_2k).log10();
    assert!(
        rms_60 > rms_2k && gr_2k > gr_60,
        "US 2520 Thrust expected higher 60 Hz output RMS than 2 kHz: \
         rms_60={rms_60:.6}, rms_2k={rms_2k:.6}, diff={diff_db:.3} dB, gr_60={gr_60:.3} dB, gr_2k={gr_2k:.3} dB"
    );
}

#[test]
fn width_bass_mono_and_vcabus_pipeline_80hz_collapses_to_mono() {
    let sr = 48_000_u32;
    let frames = sr as usize;
    let settle = frames / 2;
    let sig_80 = sine_wave(80.0, 0.1, sr, frames);

    // Check A: Standalone WidthBassMono 130 Hz LR4 attenuation on 80 Hz left-only input.
    let mut width = WidthBassMono::new(sr, 1.0);
    width.set_width_immediate(1.0);
    let mut width_mid = Vec::with_capacity(frames - settle);
    let mut width_side = Vec::with_capacity(frames - settle);
    for (i, &s) in sig_80.iter().enumerate() {
        let (out_l, out_r) = width.process_stereo(s, 0.0, 1.0);
        if i >= settle {
            width_mid.push(0.5 * (out_l + out_r));
            width_side.push(0.5 * (out_l - out_r));
        }
    }
    let width_mid_rms = rms(&width_mid);
    let width_side_rms = rms(&width_side);
    let width_ratio = width_side_rms / width_mid_rms;
    let width_ratio_db = 20.0 * width_ratio.log10();
    assert!(
        width_mid_rms > 1e-3,
        "WidthBassMono expected non-trivial mid signal at 80 Hz: mid_rms={width_mid_rms:.6}"
    );
    assert!(
        (width_ratio - 0.1254).abs() < 0.01,
        "WidthBassMono expected 80 Hz side/mid RMS ratio to match theoretical 130 Hz LR4 magnitude (0.1254 +/- 0.01): \
         ratio={width_ratio:.6} ({width_ratio_db:.2} dB), side_rms={width_side_rms:.6}, mid_rms={width_mid_rms:.6}"
    );

    // Check B: Full MasterBusProcessor pipeline with VcaBusFlavor applies LR4 exactly once (not LR8).
    let macros = MacroSettings::default();
    let mut bus = MasterBusProcessor::new(
        Box::new(VcaBusFlavor::new()),
        sr,
        2,
        macros,
        LOSSLESS_CEILING_DBTP,
        PREVIEW_LOOKAHEAD_MS,
    );
    let mut bus_mid = Vec::with_capacity(frames - settle);
    let mut bus_side = Vec::with_capacity(frames - settle);
    for (i, &s) in sig_80.iter().enumerate() {
        let (out_l, out_r) = bus.process_stereo_frame(s, 0.0, s, 0.0, macros, roughcut_core::dsp::BypassMode::Off);
        if i >= settle {
            bus_mid.push(0.5 * (out_l + out_r));
            bus_side.push(0.5 * (out_l - out_r));
        }
    }
    let bus_mid_rms = rms(&bus_mid);
    let bus_side_rms = rms(&bus_side);
    let bus_ratio = bus_side_rms / bus_mid_rms;
    let bus_ratio_db = 20.0 * bus_ratio.log10();
    assert!(
        bus_mid_rms > 1e-3,
        "MasterBusProcessor + VcaBusFlavor expected non-trivial mid signal at 80 Hz: mid_rms={bus_mid_rms:.6}"
    );
    assert!(
        (bus_ratio - 0.1254).abs() < 0.01,
        "MasterBusProcessor + VcaBusFlavor expected 80 Hz side/mid RMS ratio to match single 130 Hz LR4 stage (0.1254 +/- 0.01): \
         ratio={bus_ratio:.6} ({bus_ratio_db:.2} dB), side_rms={bus_side_rms:.6}, mid_rms={bus_mid_rms:.6}"
    );
}
