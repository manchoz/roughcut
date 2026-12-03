use super::*;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::error::Verify;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "roughcut_m2_ingest_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    dst.extend_from_slice(id);
    dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    dst.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        dst.push(0);
    }
}

fn build_bext_chunk(desc: &str, originator: &str, time_ref: u64) -> Vec<u8> {
    let mut buf = vec![0u8; 602];
    let db = desc.as_bytes();
    buf[..db.len().min(256)].copy_from_slice(&db[..db.len().min(256)]);
    let ob = originator.as_bytes();
    buf[256..256 + ob.len().min(32)].copy_from_slice(&ob[..ob.len().min(32)]);
    let date = b"2026-11-21";
    buf[320..330].copy_from_slice(date);
    let time = b"12:30:00";
    buf[330..338].copy_from_slice(time);
    buf[338..342].copy_from_slice(&(time_ref as u32).to_le_bytes());
    buf[342..346].copy_from_slice(&((time_ref >> 32) as u32).to_le_bytes());
    buf[346..348].copy_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(b"A=PCM,F=48000,W=24,M=stereo\0");
    buf
}

fn build_acid_chunk(bpm: f32) -> Vec<u8> {
    let mut buf = vec![0u8; 24];
    buf[0..4].copy_from_slice(&0x0000_001Cu32.to_le_bytes());
    buf[4..6].copy_from_slice(&60u16.to_le_bytes());
    buf[6..8].copy_from_slice(&0x8000u16.to_le_bytes());
    buf[0x10..0x12].copy_from_slice(&4u16.to_le_bytes());
    buf[0x12..0x14].copy_from_slice(&4u16.to_le_bytes());
    buf[0x14..0x18].copy_from_slice(&bpm.to_le_bytes());
    buf
}

fn build_cue_and_adtl(cues: &[(u32, u32, &str)]) -> (Vec<u8>, Vec<u8>) {
    let mut cue_buf = Vec::new();
    cue_buf.extend_from_slice(&(cues.len() as u32).to_le_bytes());
    let mut adtl_buf = Vec::new();
    adtl_buf.extend_from_slice(b"adtl");

    for &(id, offset, label) in cues {
        cue_buf.extend_from_slice(&id.to_le_bytes());
        cue_buf.extend_from_slice(&offset.to_le_bytes());
        cue_buf.extend_from_slice(b"data");
        cue_buf.extend_from_slice(&0u32.to_le_bytes());
        cue_buf.extend_from_slice(&0u32.to_le_bytes());
        cue_buf.extend_from_slice(&offset.to_le_bytes());

        let mut labl_payload = Vec::new();
        labl_payload.extend_from_slice(&id.to_le_bytes());
        labl_payload.extend_from_slice(label.as_bytes());
        labl_payload.push(0);
        push_chunk(&mut adtl_buf, b"labl", &labl_payload);
    }

    (cue_buf, adtl_buf)
}

fn encode_interleaved_samples(channels: &[Vec<f32>], bit_depth: u16, is_float: bool) -> Vec<u8> {
    let num_ch = channels.len();
    let num_frames = channels[0].len();
    let mut data = Vec::with_capacity(num_frames * num_ch * usize::from(bit_depth / 8));
    for f in 0..num_frames {
        for ch in channels {
            let s = ch[f].clamp(-1.0, 1.0);
            match (is_float, bit_depth) {
                (false, 16) => {
                    let q = (f64::from(s) * 32767.0).round() as i16;
                    data.extend_from_slice(&q.to_le_bytes());
                }
                (false, 24) => {
                    let q = (f64::from(s) * 8_388_607.0).round() as i32;
                    let b = q.to_le_bytes();
                    data.extend_from_slice(&b[0..3]);
                }
                (false, 32) => {
                    let q = (f64::from(s) * 2_147_483_647.0).round() as i32;
                    data.extend_from_slice(&q.to_le_bytes());
                }
                (true, 32) => {
                    data.extend_from_slice(&ch[f].to_le_bytes());
                }
                _ => panic!("unsupported test format"),
            }
        }
    }
    data
}

#[allow(clippy::too_many_arguments)]
fn build_wav_bytes(
    sample_rate: u32,
    bit_depth: u16,
    is_float: bool,
    channels: &[Vec<f32>],
    bext: Option<&[u8]>,
    acid: Option<&[u8]>,
    cue: Option<&[u8]>,
    list_adtl: Option<&[u8]>,
) -> Vec<u8> {
    let num_ch = channels.len() as u16;
    let block_align = num_ch * (bit_depth / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let format_tag: u16 = if is_float { 3 } else { 1 };

    let mut fmt_payload = Vec::with_capacity(16);
    fmt_payload.extend_from_slice(&format_tag.to_le_bytes());
    fmt_payload.extend_from_slice(&num_ch.to_le_bytes());
    fmt_payload.extend_from_slice(&sample_rate.to_le_bytes());
    fmt_payload.extend_from_slice(&byte_rate.to_le_bytes());
    fmt_payload.extend_from_slice(&block_align.to_le_bytes());
    fmt_payload.extend_from_slice(&bit_depth.to_le_bytes());

    let audio_bytes = encode_interleaved_samples(channels, bit_depth, is_float);

    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    if let Some(b) = bext {
        push_chunk(&mut body, b"bext", b);
    }
    if let Some(a) = acid {
        push_chunk(&mut body, b"acid", a);
    }
    push_chunk(&mut body, b"fmt ", &fmt_payload);
    push_chunk(&mut body, b"data", &audio_bytes);
    if let Some(c) = cue {
        push_chunk(&mut body, b"cue ", c);
    }
    if let Some(l) = list_adtl {
        push_chunk(&mut body, b"LIST", l);
    }

    let mut wav = Vec::with_capacity(8 + body.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(body.len() as u32).to_le_bytes());
    wav.extend_from_slice(&body);
    wav
}

fn encode_flac_via_flacenc(channels: &[Vec<f32>], sample_rate: u32, bits_per_sample: usize) -> Vec<u8> {
    let num_ch = channels.len();
    let num_frames = channels[0].len();
    let max_val = ((1i64 << (bits_per_sample - 1)) - 1) as f64;
    let mut interleaved = Vec::with_capacity(num_frames * num_ch);
    for f in 0..num_frames {
        for ch in channels {
            let s = ch[f].clamp(-1.0, 1.0);
            interleaved.push((f64::from(s) * max_val).round() as i32);
        }
    }
    let mut config = flacenc::config::Encoder::default();
    config.block_size = 1024;
    let config = config.into_verified().expect("verified flacenc config");
    let source = flacenc::source::MemSource::from_samples(
        &interleaved,
        num_ch,
        bits_per_sample,
        sample_rate as usize,
    );
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .expect("flacenc encode");
    let mut sink = ByteSink::new();
    stream.write(&mut sink).expect("write flac stream");
    sink.as_slice().to_vec()
}

fn sine_wave(freq_hz: f32, amp: f32, sample_rate: u32, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|i| {
            let t = i as f32 / sample_rate as f32;
            amp * (2.0 * std::f32::consts::PI * freq_hz * t).sin()
        })
        .collect()
}

#[test]
fn wav_pcm_and_float_formats_with_riff_metadata() {
    let dir = TempDirGuard::new("wav_formats");
    let sr = 48_000;
    let frames = 2048;
    let ch_l = sine_wave(440.0, 0.5, sr, frames);
    let ch_r = sine_wave(880.0, 0.25, sr, frames);

    let bext = build_bext_chunk("Studio jam 01", "TP-7 Field", (1u64 << 33) + 1234);
    let acid = build_acid_chunk(124.5);
    let (cue, list) = build_cue_and_adtl(&[(1, 480, "Drop"), (2, 1440, "Bridge")]);

    for (name, bit_depth, is_float, tol) in [
        ("pcm16.wav", 16, false, 1e-4_f32),
        ("pcm24.wav", 24, false, 1e-5_f32),
        ("pcm32.wav", 32, false, 1e-6_f32),
        ("f32.wav", 32, true, 1e-7_f32),
    ] {
        let wav_path = dir.path().join(name);
        let bytes = build_wav_bytes(
            sr,
            bit_depth,
            is_float,
            &[ch_l.clone(), ch_r.clone()],
            Some(&bext),
            Some(&acid),
            Some(&cue),
            Some(&list),
        );
        fs::write(&wav_path, &bytes).expect("write wav");

        let session = load_session(&wav_path, &IngestOptions::default()).expect("load wav");
        assert_eq!(session.source_kind, SourceKind::WavFile);
        assert_eq!(session.metadata.sample_rate, sr);
        assert_eq!(session.metadata.bit_depth, bit_depth);
        assert_eq!(session.metadata.num_frames, frames);
        assert_eq!(session.metadata.bpm_acid, Some(124.5));

        let parsed_bwf = session.metadata.bwf.as_ref().expect("bwf present");
        assert_eq!(parsed_bwf.description, "Studio jam 01");
        assert_eq!(parsed_bwf.originator, "TP-7 Field");
        assert_eq!(parsed_bwf.time_reference_samples, (1u64 << 33) + 1234);

        assert_eq!(session.metadata.cue_markers.len(), 2);
        assert_eq!(session.metadata.cue_markers[0].label, "Drop");
        assert_eq!(session.metadata.cue_markers[1].label, "Bridge");
        assert!(session.metadata.raw_riff_chunks.len() >= 4);

        let StemChannels::Stereo([dec_l, dec_r]) = &session.tracks[0].audio else {
            panic!("expected stereo track");
        };
        for i in 0..frames {
            assert!((dec_l[i] - ch_l[i]).abs() < tol, "L mismatch at {i} in {name}");
            assert!((dec_r[i] - ch_r[i]).abs() < tol, "R mismatch at {i} in {name}");
        }
    }
}

#[test]
fn wav_multitrack_grouping_and_rf64() {
    let dir = TempDirGuard::new("wav_mt_rf64");
    let sr = 48_000;
    let frames = 1024;
    let active_1 = sine_wave(220.0, 0.4, sr, frames);
    let active_2 = sine_wave(330.0, 0.4, sr, frames);
    let silent = vec![0.0_f32; frames];
    let active_3 = sine_wave(550.0, 0.3, sr, frames);
    let active_4 = sine_wave(660.0, 0.3, sr, frames);

    let mt_path = dir.path().join("multitrack_6ch.wav");
    let bytes = build_wav_bytes(
        sr,
        24,
        false,
        &[
            active_1.clone(),
            active_2.clone(),
            silent.clone(),
            silent.clone(),
            active_3.clone(),
            active_4.clone(),
        ],
        None,
        None,
        None,
        None,
    );
    fs::write(&mt_path, bytes).expect("write 6ch wav");

    // Default StereoPairs omits silent pair 2 (Ch 3-4) while preserving TRK 01 and TRK 03.
    let s_pairs = load_session(&mt_path, &IngestOptions::default()).expect("load stereo pairs");
    assert_eq!(s_pairs.tracks.len(), 2);
    assert_eq!(s_pairs.tracks[0].track_index, 1);
    assert_eq!(s_pairs.tracks[0].source_channels, (1, 2));
    assert_eq!(s_pairs.tracks[1].track_index, 3);
    assert_eq!(s_pairs.tracks[1].source_channels, (5, 6));

    // Include silent keeps all 3 pairs.
    let s_all = load_session(
        &mt_path,
        &IngestOptions {
            include_silent: true,
            ..Default::default()
        },
    )
    .expect("load all pairs");
    assert_eq!(s_all.tracks.len(), 3);
    assert!(s_all.tracks[1].is_silent);

    // IndividualMono exposes active individual mono channels.
    let s_mono = load_session(
        &mt_path,
        &IngestOptions {
            channel_grouping: ChannelGrouping::IndividualMono,
            ..Default::default()
        },
    )
    .expect("load individual mono");
    assert_eq!(s_mono.tracks.len(), 4);

    // Synthetic RF64 file with ds64 chunk.
    let rf64_path = dir.path().join("session.rf64");
    let pcm = encode_interleaved_samples(&[active_1.clone(), active_2.clone()], 24, false);
    let mut ds64 = Vec::new();
    ds64.extend_from_slice(&(100u64 + pcm.len() as u64).to_le_bytes());
    ds64.extend_from_slice(&(pcm.len() as u64).to_le_bytes());
    ds64.extend_from_slice(&(frames as u64).to_le_bytes());
    ds64.extend_from_slice(&0u32.to_le_bytes());

    let mut fmt_payload = Vec::new();
    fmt_payload.extend_from_slice(&1u16.to_le_bytes());
    fmt_payload.extend_from_slice(&2u16.to_le_bytes());
    fmt_payload.extend_from_slice(&sr.to_le_bytes());
    fmt_payload.extend_from_slice(&(sr * 6).to_le_bytes());
    fmt_payload.extend_from_slice(&6u16.to_le_bytes());
    fmt_payload.extend_from_slice(&24u16.to_le_bytes());

    let mut rf64_body = Vec::new();
    rf64_body.extend_from_slice(b"WAVE");
    push_chunk(&mut rf64_body, b"ds64", &ds64);
    push_chunk(&mut rf64_body, b"fmt ", &fmt_payload);
    rf64_body.extend_from_slice(b"data");
    rf64_body.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rf64_body.extend_from_slice(&pcm);

    let mut rf64_bytes = Vec::new();
    rf64_bytes.extend_from_slice(b"RF64");
    rf64_bytes.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rf64_bytes.extend_from_slice(&rf64_body);
    fs::write(&rf64_path, rf64_bytes).expect("write rf64");

    let rf64_sess = load_session(&rf64_path, &IngestOptions::default()).expect("load rf64");
    assert_eq!(rf64_sess.metadata.num_frames, frames);
    let StemChannels::Stereo([rl, _]) = &rf64_sess.tracks[0].audio else {
        panic!("expected stereo rf64");
    };
    assert!((rl[100] - active_1[100]).abs() < 1e-5);
}

#[test]
fn stem_directory_parallel_load_padding_and_mismatch() {
    let dir = TempDirGuard::new("stem_dir");
    let sr = 48_000;
    let short = sine_wave(220.0, 0.3, sr, 1024);
    let long = sine_wave(440.0, 0.3, sr, 2048);

    let wav_2 = build_wav_bytes(
        sr,
        24,
        false,
        std::slice::from_ref(&short),
        None,
        None,
        None,
        None,
    );
    let flac_10 = encode_flac_via_flacenc(&[long.clone(), long.clone()], sr, 24);

    fs::write(dir.path().join("stem_2.wav"), wav_2).expect("write stem_2");
    fs::write(dir.path().join("stem_10.flac"), flac_10).expect("write stem_10");
    // Hidden file should be ignored.
    fs::write(dir.path().join(".DS_Store"), b"ignored").expect("write hidden");

    let session = load_session(dir.path(), &IngestOptions::default()).expect("load stem dir");
    assert_eq!(session.source_kind, SourceKind::StemDirectory);
    assert_eq!(session.tracks.len(), 2);
    // Natural sort puts stem_2 before stem_10.
    assert_eq!(session.tracks[0].name, "stem_2");
    assert_eq!(session.tracks[1].name, "stem_10");
    // Shorter stem padded to longest stem.
    assert_eq!(session.tracks[0].audio.len(), 2048);
    assert_eq!(session.metadata.num_frames, 2048);

    // Adding mismatched sample rate stem must return SampleRateMismatch.
    let wav_44k = build_wav_bytes(44_100, 16, false, &[sine_wave(440.0, 0.2, 44_100, 512)], None, None, None, None);
    fs::write(dir.path().join("stem_99.wav"), wav_44k).expect("write 44k");
    let err = load_session(dir.path(), &IngestOptions::default()).unwrap_err();
    assert!(matches!(err, IngestError::SampleRateMismatch { expected: 48_000, found: 44_100, .. }));
}

#[test]
fn tp7_bundle_flac_lzma_metadata_odd_mono_and_security() {
    let dir = TempDirGuard::new("tp7_bundle");
    let bundle_dir = dir.path().join("jam01.tp7");
    fs::create_dir_all(&bundle_dir).expect("create .tp7 dir");

    let sr = 48_000;
    let frames = 2048;
    let s1_l = sine_wave(110.0, 0.4, sr, frames);
    let s1_r = sine_wave(220.0, 0.4, sr, frames);
    let s3_l = sine_wave(330.0, 0.5, sr, frames);
    let s3_r = sine_wave(440.0, 0.5, sr, frames);
    let s5_mono = sine_wave(660.0, 0.35, sr, frames);

    // Pair 1: 24-bit .flac
    let flac_bytes = encode_flac_via_flacenc(&[s1_l.clone(), s1_r.clone()], sr, 24);
    fs::write(bundle_dir.join("pair1_ch1-2.flac"), flac_bytes).expect("write flac stem");

    // Pair 3: 32-bit float .wav.xz
    let wav_f32 = build_wav_bytes(sr, 32, true, &[s3_l.clone(), s3_r.clone()], None, None, None, None);
    let mut xz_bytes = Vec::new();
    lzma_rs::xz_compress(&mut std::io::Cursor::new(&wav_f32), &mut xz_bytes).expect("xz compress");
    fs::write(bundle_dir.join("pair3_ch5-6.wav.xz"), xz_bytes).expect("write xz stem");

    // Pair 4: Odd trailing mono channel stored duplicated L/R in FLAC
    let odd_flac = encode_flac_via_flacenc(&[s5_mono.clone(), s5_mono.clone()], sr, 16);
    fs::write(bundle_dir.join("pair4_ch7-7.flac"), odd_flac).expect("write odd mono stem");

    // Build pre-data RIFF header slice + raw post-data RIFF trailer slice matching `backup.py`.
    let bext = build_bext_chunk("TP7 Backup", "HardwareUnit", 9600);
    let acid = build_acid_chunk(120.0);
    let (cue, list) = build_cue_and_adtl(&[(1, 1000, "Chorus")]);

    let mut hdr_body = Vec::new();
    hdr_body.extend_from_slice(b"WAVE");
    push_chunk(&mut hdr_body, b"bext", &bext);
    push_chunk(&mut hdr_body, b"acid", &acid);
    let mut fmt_p = Vec::new();
    fmt_p.extend_from_slice(&3u16.to_le_bytes());
    fmt_p.extend_from_slice(&7u16.to_le_bytes());
    fmt_p.extend_from_slice(&sr.to_le_bytes());
    fmt_p.extend_from_slice(&(sr * 28).to_le_bytes());
    fmt_p.extend_from_slice(&28u16.to_le_bytes());
    fmt_p.extend_from_slice(&32u16.to_le_bytes());
    push_chunk(&mut hdr_body, b"fmt ", &fmt_p);
    hdr_body.extend_from_slice(b"data");
    hdr_body.extend_from_slice(&((frames * 28) as u32).to_le_bytes());

    let mut riff_header_slice = Vec::new();
    riff_header_slice.extend_from_slice(b"RIFF");
    riff_header_slice.extend_from_slice(&(hdr_body.len() as u32 + frames as u32 * 28).to_le_bytes());
    riff_header_slice.extend_from_slice(&hdr_body);

    let mut riff_trailer_slice = Vec::new();
    push_chunk(&mut riff_trailer_slice, b"cue ", &cue);
    push_chunk(&mut riff_trailer_slice, b"LIST", &list);

    let manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "flac",
        "source_filename": "jam01.wav",
        "sample_rate": sr,
        "bit_depth": 32,
        "sample_format": "float",
        "num_channels": 7,
        "num_frames": frames,
        "detected_bpm": 120.2,
        "riff_header_b64": BASE64_STANDARD.encode(&riff_header_slice),
        "riff_trailer_b64": BASE64_STANDARD.encode(&riff_trailer_slice),
        "stereo_pairs": [
            {
                "pair_index": 1,
                "left_channel": 1,
                "right_channel": 2,
                "name": "Synths",
                "has_audio": true,
                "is_digital_zero": false,
                "flac_filename": "pair1_ch1-2.flac"
            },
            {
                "pair_index": 2,
                "left_channel": 3,
                "right_channel": 4,
                "name": "Unused",
                "has_audio": false,
                "is_digital_zero": true,
                "flac_filename": null
            },
            {
                "pair_index": 3,
                "left_channel": 5,
                "right_channel": 6,
                "name": "Drums",
                "has_audio": true,
                "is_digital_zero": false,
                "flac_filename": "pair3_ch5-6.wav.xz"
            },
            {
                "pair_index": 4,
                "left_channel": 7,
                "right_channel": 7,
                "name": "Bass DI",
                "has_audio": true,
                "is_digital_zero": false,
                "flac_filename": "pair4_ch7-7.flac"
            }
        ]
    });
    fs::write(
        bundle_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .expect("write manifest");

    // Default load omits silent pair 2 and recovers odd pair 4 as Mono.
    let sess = load_session(&bundle_dir, &IngestOptions::default()).expect("load .tp7/");
    assert_eq!(sess.source_kind, SourceKind::Tp7Bundle);
    assert_eq!(sess.name, "jam01");
    assert_eq!(sess.metadata.bpm_acid, Some(120.0));
    assert_eq!(sess.metadata.bpm_detected, Some(120.2));
    assert_eq!(sess.metadata.cue_markers[0].label, "Chorus");
    assert_eq!(sess.tracks.len(), 3);
    assert_eq!(sess.tracks[0].track_index, 1);
    assert_eq!(sess.tracks[1].track_index, 3);
    assert_eq!(sess.tracks[2].track_index, 4);
    assert!(matches!(sess.tracks[2].audio, StemChannels::Mono(_)));

    // Verify float32 .wav.xz accuracy.
    let StemChannels::Stereo([dl, dr]) = &sess.tracks[1].audio else {
        panic!("expected stereo xz stem");
    };
    assert!((dl[500] - s3_l[500]).abs() < 1e-6);
    assert!((dr[500] - s3_r[500]).abs() < 1e-6);

    // Loading directly via manifest.json with include_silent = true zero-fills pair 2.
    let sess_all = load_session(
        bundle_dir.join("manifest.json"),
        &IngestOptions {
            include_silent: true,
            ..Default::default()
        },
    )
    .expect("load manifest with include_silent");
    assert_eq!(sess_all.tracks.len(), 4);
    assert!(sess_all.tracks[1].is_silent);
    assert_eq!(sess_all.tracks[1].audio.len(), frames);

    // Path traversal attack must be rejected cleanly.
    let mut bad_manifest = manifest;
    bad_manifest["stereo_pairs"][0]["flac_filename"] = serde_json::json!("../escape.flac");
    fs::write(
        bundle_dir.join("manifest.json"),
        serde_json::to_string_pretty(&bad_manifest).unwrap(),
    )
    .unwrap();
    let err = load_session(&bundle_dir, &IngestOptions::default()).unwrap_err();
    assert!(matches!(err, IngestError::UnsafeManifestPath(_)));
}

#[test]
fn flac_32bit_wide_accumulator_decode() {
    // 1. Unconditional synthetic 32-bit Mid/Side Verbatim FLAC test verifying `i64` / 33-bit side arithmetic.
    let block_size = 256usize;
    let sr = 48_000u32;
    let mut src_l = Vec::with_capacity(block_size);
    let mut src_r = Vec::with_capacity(block_size);
    let scale = (1u64 << 31) as f64;
    let mut flac = Vec::new();
    flac.extend_from_slice(b"fLaC");
    flac.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&(block_size as u16).to_be_bytes());
    si[2..4].copy_from_slice(&(block_size as u16).to_be_bytes());
    let packed: u64 = (u64::from(sr) << 44)
        | (1u64 << 41) // 2 channels - 1
        | (31u64 << 36) // 32 bps - 1
        | (block_size as u64);
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    flac.extend_from_slice(&si);

    // Frame header: sync 0xFFF8, bs=8 (256), sr=10 (48k), ch_assign=10 (MidSide), bps=7 (32), res=0
    flac.extend_from_slice(&[0xFF, 0xF8, 0x8A, 0xAE, 0x00, 0x00]);

    struct BitWriter {
        bytes: Vec<u8>,
        acc: u64,
        bits: u32,
    }
    impl BitWriter {
        fn new() -> Self {
            Self { bytes: Vec::new(), acc: 0, bits: 0 }
        }
        fn write_bits(&mut self, val: u64, n: u32) {
            let masked = if n == 64 { val } else { val & ((1u64 << n) - 1) };
            for i in (0..n).rev() {
                self.acc = (self.acc << 1) | ((masked >> i) & 1);
                self.bits += 1;
                if self.bits == 8 {
                    self.bytes.push(self.acc as u8);
                    self.acc = 0;
                    self.bits = 0;
                }
            }
        }
        fn align_and_finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                self.acc <<= 8 - self.bits;
                self.bytes.push(self.acc as u8);
            }
            self.bytes
        }
    }

    let mut bw = BitWriter::new();
    let mut mid_vals = Vec::with_capacity(block_size);
    let mut side_vals = Vec::with_capacity(block_size);
    for i in 0..block_size {
        let l = (0.75 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / f64::from(sr)).sin() * scale) as i64;
        let r = (-0.65 * (2.0 * std::f64::consts::PI * 500.0 * i as f64 / f64::from(sr)).sin() * scale) as i64;
        src_l.push((l as f64 / scale) as f32);
        src_r.push((r as f64 / scale) as f32);
        mid_vals.push((l + r) >> 1);
        side_vals.push(l - r);
    }

    // Subframe 0: Mid (32-bit verbatim)
    bw.write_bits(0, 1);
    bw.write_bits(1, 6); // Verbatim
    bw.write_bits(0, 1); // no wasted
    for &v in &mid_vals {
        bw.write_bits(v as u64, 32);
    }

    // Subframe 1: Side (33-bit verbatim)
    bw.write_bits(0, 1);
    bw.write_bits(1, 6);
    bw.write_bits(0, 1);
    for &v in &side_vals {
        bw.write_bits(v as u64, 33);
    }
    let mut frame_body = bw.align_and_finish();
    frame_body.extend_from_slice(&[0x00, 0x00]); // frame CRC-16 placeholder
    flac.extend_from_slice(&frame_body);

    let (info, decoded) = flac::decode_flac_bytes(&flac).expect("decode synthetic 32-bit FLAC");
    assert_eq!(info.bits_per_sample, 32);
    assert_eq!(decoded[0].len(), block_size);
    for i in 0..block_size {
        assert!((decoded[0][i] - src_l[i]).abs() < 1e-6);
        assert!((decoded[1][i] - src_r[i]).abs() < 1e-6);
    }

    // 2. Host `flac --best` end-to-end 32-bit LPC/Rice test if `flac` CLI is available.
    if let Some(flac_bin) = find_audio_binary("flac") {
        let dir = TempDirGuard::new("flac32_cli");
        let wav_path = dir.path().join("in32.wav");
        let flac_path = dir.path().join("out32.flac");
        let l = sine_wave(440.0, 0.7, sr, 4096);
        let r = sine_wave(880.0, 0.6, sr, 4096);
        fs::write(&wav_path, build_wav_bytes(sr, 32, false, &[l.clone(), r.clone()], None, None, None, None)).unwrap();

        let status = Command::new(flac_bin)
            .args(["--best", "-f", "--silent"])
            .arg(&wav_path)
            .arg("-o")
            .arg(&flac_path)
            .status()
            .expect("run flac");
        if status.success() && flac_path.is_file() {
            let flac_bytes = fs::read(&flac_path).expect("read real 32-bit flac");
            let (cli_info, cli_dec) =
                flac::decode_flac_wide_i64(&flac_bytes).expect("decode real 32-bit flac via pure-Rust i64 decoder");
            if cli_info.bits_per_sample == 32 {
                assert_eq!(cli_dec[0].len(), 4096);
                for i in 0..4096 {
                    assert!((cli_dec[0][i] - l[i]).abs() < 1e-5);
                    assert!((cli_dec[1][i] - r[i]).abs() < 1e-5);
                }
            }
        }
    }
}

#[test]
fn wavpack_wvpk_header_probe_and_end_to_end() {
    let dir = TempDirGuard::new("wv_probe");
    let sr = 48_000u32;
    let frames = 1024usize;

    // 1. Pure-Rust `wvpk` header + RIFF sub-block metadata test (runs everywhere).
    let bext = build_bext_chunk("WV Probe", "TP-7", 4800);
    let acid = build_acid_chunk(128.0);
    let (cue, list) = build_cue_and_adtl(&[(1, 512, "Hook")]);

    let mut hdr_body = Vec::new();
    hdr_body.extend_from_slice(b"WAVE");
    push_chunk(&mut hdr_body, b"bext", &bext);
    push_chunk(&mut hdr_body, b"acid", &acid);
    let mut fmt_p = Vec::new();
    fmt_p.extend_from_slice(&1u16.to_le_bytes());
    fmt_p.extend_from_slice(&4u16.to_le_bytes());
    fmt_p.extend_from_slice(&sr.to_le_bytes());
    fmt_p.extend_from_slice(&(sr * 12).to_le_bytes());
    fmt_p.extend_from_slice(&12u16.to_le_bytes());
    fmt_p.extend_from_slice(&24u16.to_le_bytes());
    push_chunk(&mut hdr_body, b"fmt ", &fmt_p);
    hdr_body.extend_from_slice(b"data");
    hdr_body.extend_from_slice(&((frames * 12) as u32).to_le_bytes());

    let mut riff_hdr = Vec::new();
    riff_hdr.extend_from_slice(b"RIFF");
    riff_hdr.extend_from_slice(&(hdr_body.len() as u32 + (frames * 12) as u32).to_le_bytes());
    riff_hdr.extend_from_slice(&hdr_body);

    let mut riff_trl = Vec::new();
    push_chunk(&mut riff_trl, b"cue ", &cue);
    push_chunk(&mut riff_trl, b"LIST", &list);

    fn encode_wv_subblock(id: u8, data: &[u8]) -> Vec<u8> {
        let is_odd = data.len() % 2 == 1;
        let padded_len = data.len() + usize::from(is_odd);
        let words = padded_len / 2;
        let is_large = words > 255;
        let mut raw_id = id;
        if is_odd {
            raw_id |= 0x40;
        }
        if is_large {
            raw_id |= 0x80;
        }
        let mut out = vec![raw_id];
        if is_large {
            out.push((words & 0xFF) as u8);
            out.push(((words >> 8) & 0xFF) as u8);
            out.push(((words >> 16) & 0xFF) as u8);
        } else {
            out.push(words as u8);
        }
        out.extend_from_slice(data);
        if is_odd {
            out.push(0);
        }
        out
    }

    fn build_wvpk_block(
        total_samples: u32,
        block_index: u32,
        block_samples: u32,
        flags: u32,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut wvpk = Vec::with_capacity(32 + payload.len());
        wvpk.extend_from_slice(b"wvpk");
        wvpk.extend_from_slice(&((24 + payload.len()) as u32).to_le_bytes());
        wvpk.extend_from_slice(&0x0410u16.to_le_bytes()); // version
        wvpk.push(0); // block_index_u8
        wvpk.push(0); // total_samples_u8
        wvpk.extend_from_slice(&total_samples.to_le_bytes());
        wvpk.extend_from_slice(&block_index.to_le_bytes());
        wvpk.extend_from_slice(&block_samples.to_le_bytes());
        wvpk.extend_from_slice(&flags.to_le_bytes());
        wvpk.extend_from_slice(&0u32.to_le_bytes()); // crc
        wvpk.extend_from_slice(payload);
        wvpk
    }

    let mut payload = Vec::new();
    payload.extend_from_slice(&encode_wv_subblock(0x0D, &[4u8, 0x0F]));
    payload.extend_from_slice(&encode_wv_subblock(0x21, &riff_hdr));
    payload.extend_from_slice(&encode_wv_subblock(0x22, &riff_trl));

    let flags: u32 = (2) | (10 << 23) | 0x0800 | 0x1000; // 24-bit, 48k, initial+final
    let wvpk = build_wvpk_block(frames as u32, 0, frames as u32, flags, &payload);

    let synth_wv_path = dir.path().join("synthetic.wv");
    fs::write(&synth_wv_path, wvpk).unwrap();

    let probe = open_source(&synth_wv_path).unwrap().probe().unwrap();
    assert_eq!(probe.sample_rate, 48_000);
    assert_eq!(probe.bit_depth, 24);
    assert_eq!(probe.num_frames, frames);
    assert_eq!(probe.bpm_acid, Some(128.0));
    assert_eq!(probe.bwf.as_ref().unwrap().description, "WV Probe");
    assert_eq!(probe.cue_markers[0].label, "Hook");

    // 1b. Real `.wv` without embedded RIFF header (`0x0D` lacks bit `0x20`) + trailer after >256 KB audio sub-block.
    let mut blk0_payload = Vec::new();
    blk0_payload.extend_from_slice(&encode_wv_subblock(0x0D, &[6u8, 0x3F])); // 6 channels, no 0x20 bit
    blk0_payload.extend_from_slice(&encode_wv_subblock(0x0A, &vec![0x55u8; 280_000]));

    let (late_cue, late_list) = build_cue_and_adtl(&[(7, 1500, "LateCue")]);
    let mut late_trl = Vec::new();
    push_chunk(&mut late_trl, b"cue ", &late_cue);
    push_chunk(&mut late_trl, b"LIST", &late_list);

    let mut blk1_payload = Vec::new();
    blk1_payload.extend_from_slice(&encode_wv_subblock(0x0A, &vec![0xAAu8; 280_000]));
    blk1_payload.extend_from_slice(&encode_wv_subblock(0x22, &late_trl));

    let mut multi_wv = build_wvpk_block(2048, 0, 1024, flags, &blk0_payload);
    multi_wv.extend_from_slice(&build_wvpk_block(2048, 1024, 1024, flags, &blk1_payload));
    let multi_wv_path = dir.path().join("no_riff_hdr.wv");
    fs::write(&multi_wv_path, multi_wv).unwrap();

    let wv_info = wavpack::parse_wavpack_metadata(&multi_wv_path).expect("parse multi-block wv");
    assert_eq!(wv_info.num_channels, 6);
    assert_eq!(wv_info.sample_rate, 48_000);
    assert_eq!(wv_info.num_frames, 2048);
    assert_eq!(wv_info.riff.cue_markers.len(), 1);
    assert_eq!(wv_info.riff.cue_markers[0].label, "LateCue");

    // 2. End-to-end 6-channel `.wv` encode + decode when host tools are available.
    if let (Some(wv_enc), Some(_wv_dec)) =
        (find_audio_binary("wavpack"), find_audio_binary("wvunpack"))
    {
        let src_wav = dir.path().join("mt6.wav");
        let dst_wv = dir.path().join("mt6.wv");
        let s1 = sine_wave(220.0, 0.5, sr, 2048);
        let s2 = sine_wave(330.0, 0.4, sr, 2048);
        let s3 = sine_wave(440.0, 0.3, sr, 2048);
        let wav_bytes = build_wav_bytes(
            sr,
            24,
            false,
            &[s1.clone(), s2.clone(), vec![0.0; 2048], vec![0.0; 2048], s3.clone(), s1.clone()],
            Some(&bext),
            Some(&acid),
            Some(&cue),
            Some(&list),
        );
        let mut f = fs::File::create(&src_wav).unwrap();
        f.write_all(&wav_bytes).unwrap();
        drop(f);

        let status = Command::new(wv_enc)
            .args(["-y", "-q", "-h", "-x1"])
            .arg(&src_wav)
            .arg("-o")
            .arg(&dst_wv)
            .status()
            .expect("run wavpack");
        assert!(status.success(), "wavpack encode failed");

        let sess = load_session(&dst_wv, &IngestOptions::default()).expect("load .wv session");
        assert_eq!(sess.source_kind, SourceKind::WavPackArchive);
        assert_eq!(sess.metadata.bpm_acid, Some(128.0));
        assert_eq!(sess.metadata.cue_markers[0].label, "Hook");
        assert_eq!(sess.tracks.len(), 2);
        let StemChannels::Stereo([dl, dr]) = &sess.tracks[0].audio else {
            panic!("expected stereo track 1");
        };
        assert!((dl[400] - s1[400]).abs() < 1e-5);
        assert!((dr[400] - s2[400]).abs() < 1e-5);
    }
}

#[test]
fn header_bomb_oom_guards_rf64_and_tp7() {
    let dir = TempDirGuard::new("oom_guards");
    let sr = 48_000u32;
    let frames = 64usize;
    let sig_l = sine_wave(440.0, 0.25, sr, frames);
    let sig_r = sine_wave(660.0, 0.25, sr, frames);

    // 1. Corrupt RF64 claiming `ds64.sample_count = u64::MAX` must clamp to actual data frames.
    let rf64_path = dir.path().join("bomb.rf64");
    let pcm = encode_interleaved_samples(&[sig_l, sig_r], 24, false);
    let mut ds64 = Vec::new();
    ds64.extend_from_slice(&(100u64 + pcm.len() as u64).to_le_bytes());
    ds64.extend_from_slice(&(pcm.len() as u64).to_le_bytes());
    ds64.extend_from_slice(&u64::MAX.to_le_bytes());
    ds64.extend_from_slice(&0u32.to_le_bytes());

    let mut fmt_payload = Vec::new();
    fmt_payload.extend_from_slice(&1u16.to_le_bytes());
    fmt_payload.extend_from_slice(&2u16.to_le_bytes());
    fmt_payload.extend_from_slice(&sr.to_le_bytes());
    fmt_payload.extend_from_slice(&(sr * 6).to_le_bytes());
    fmt_payload.extend_from_slice(&6u16.to_le_bytes());
    fmt_payload.extend_from_slice(&24u16.to_le_bytes());

    let mut rf64_body = Vec::new();
    rf64_body.extend_from_slice(b"WAVE");
    push_chunk(&mut rf64_body, b"ds64", &ds64);
    push_chunk(&mut rf64_body, b"fmt ", &fmt_payload);
    rf64_body.extend_from_slice(b"data");
    rf64_body.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rf64_body.extend_from_slice(&pcm);

    let mut rf64_bytes = Vec::new();
    rf64_bytes.extend_from_slice(b"RF64");
    rf64_bytes.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rf64_bytes.extend_from_slice(&rf64_body);
    fs::write(&rf64_path, rf64_bytes).expect("write bomb rf64");

    let sess = load_session(&rf64_path, &IngestOptions::default()).expect("load clamped rf64");
    assert_eq!(sess.metadata.num_frames, frames);
    assert_eq!(sess.tracks[0].audio.len(), frames);

    // 2. `.tp7/` manifest claiming huge `num_frames` with silent zero-fill pair must error cleanly.
    let bundle_dir = dir.path().join("bomb.tp7");
    fs::create_dir_all(&bundle_dir).expect("create bomb tp7");
    let manifest = serde_json::json!({
        "format_version": 1,
        "sample_rate": sr,
        "bit_depth": 24,
        "num_channels": 2,
        "num_frames": 1_000_000_000usize,
        "stereo_pairs": [
            {
                "pair_index": 1,
                "left_channel": 1,
                "right_channel": 2,
                "name": "HugeSilent",
                "has_audio": false,
                "is_digital_zero": true,
                "flac_filename": null
            }
        ]
    });
    fs::write(
        bundle_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .expect("write bomb manifest");

    let err = load_session(
        &bundle_dir,
        &IngestOptions {
            include_silent: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, IngestError::InvalidManifest(_)));
}

#[test]
fn probe_session_is_header_only_for_tp7_wav_and_stems() {
    let dir = TempDirGuard::new("probe_session");
    let sr = 48_000u32;
    let frames = 1024usize;

    // 1. `.tp7/` bundle with missing audio payload files: header-only probe must succeed without decoding FLACs.
    let bundle_dir = dir.path().join("header_only.tp7");
    fs::create_dir_all(&bundle_dir).expect("create tp7 dir");
    let manifest = serde_json::json!({
        "format_version": 1,
        "source_filename": "studio_take.wav",
        "sample_rate": sr,
        "bit_depth": 24,
        "num_channels": 4,
        "num_frames": frames,
        "metadata_bpm": 120.0,
        "stereo_pairs": [
            {
                "pair_index": 1,
                "left_channel": 1,
                "right_channel": 2,
                "name": "Synths",
                "has_audio": true,
                "is_digital_zero": false,
                "peak_dbfs": -6.5,
                "rms_dbfs": -18.2,
                "flac_filename": "nonexistent_pair1.flac"
            },
            {
                "pair_index": 2,
                "left_channel": 3,
                "right_channel": 4,
                "name": "   \t  ",
                "has_audio": false,
                "is_digital_zero": true,
                "flac_filename": null
            }
        ]
    });
    fs::write(
        bundle_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .expect("write tp7 manifest");

    let probed_active = crate::ingest::probe_session(&bundle_dir, &IngestOptions::default())
        .expect("probe tp7 active only");
    assert_eq!(probed_active.name, "studio_take");
    assert_eq!(probed_active.metadata.bpm_acid, Some(120.0));
    assert_eq!(probed_active.tracks.len(), 1);
    assert_eq!(probed_active.tracks[0].name, "Synths");
    assert_eq!(probed_active.tracks[0].peak_dbfs, Some(-6.5));
    assert_eq!(probed_active.tracks[0].rms_dbfs, Some(-18.2));
    assert_eq!(probed_active.tracks[0].is_silent, Some(false));

    let probed_all = crate::ingest::probe_session(
        &bundle_dir,
        &IngestOptions {
            include_silent: true,
            ..Default::default()
        },
    )
    .expect("probe tp7 include_silent");
    assert_eq!(probed_all.name, "studio_take");
    assert_eq!(probed_all.tracks.len(), 2);
    assert_eq!(probed_all.tracks[1].name, "TRK 02 (Ch 3-4)");
    assert_eq!(probed_all.tracks[1].is_silent, Some(true));

    // 2. Multitrack WAV header-only probe (4ch -> 2 stereo pairs or 4 mono tracks).
    let wav_path = dir.path().join("four_ch.wav");
    {
        let spec = hound::WavSpec {
            channels: 4,
            sample_rate: sr,
            bits_per_sample: 24,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&wav_path, spec).expect("create 4ch wav");
        for _ in 0..frames {
            for ch in 0..4 {
                w.write_sample(1000 * (ch + 1)).unwrap();
            }
        }
        w.finalize().unwrap();
    }
    let wav_pairs = crate::ingest::probe_session(&wav_path, &IngestOptions::default())
        .expect("probe 4ch wav pairs");
    assert_eq!(wav_pairs.tracks.len(), 2);
    assert_eq!(wav_pairs.tracks[1].source_channels, (3, 4));

    let wav_mono = crate::ingest::probe_session(
        &wav_path,
        &IngestOptions {
            channel_grouping: ChannelGrouping::IndividualMono,
            ..Default::default()
        },
    )
    .expect("probe 4ch wav mono");
    assert_eq!(wav_mono.tracks.len(), 4);
    assert!(!wav_mono.tracks[0].is_stereo);

    // 3. 2-file stereo stem directory probe reports sequential source_channels matching load_session.
    let stem_dir = dir.path().join("stereo_stems");
    fs::create_dir_all(&stem_dir).expect("create stereo stems dir");
    let st_l = sine_wave(220.0, 0.3, sr, frames);
    let st_r = sine_wave(330.0, 0.3, sr, frames);
    fs::write(
        stem_dir.join("01_drums.wav"),
        build_wav_bytes(sr, 24, false, &[st_l.clone(), st_r.clone()], None, None, None, None),
    )
    .expect("write stem 1");
    fs::write(
        stem_dir.join("02_synths.flac"),
        encode_flac_via_flacenc(&[st_l, st_r], sr, 24),
    )
    .expect("write stem 2");

    let probed_stems = crate::ingest::probe_session(&stem_dir, &IngestOptions::default())
        .expect("probe stereo stems");
    let loaded_stems = load_session(&stem_dir, &IngestOptions::default())
        .expect("load stereo stems");
    assert_eq!(probed_stems.tracks.len(), 2);
    assert_eq!(probed_stems.tracks[0].source_channels, (1, 2));
    assert_eq!(probed_stems.tracks[1].source_channels, (3, 4));
    assert_eq!(
        probed_stems.tracks[0].source_channels,
        loaded_stems.tracks[0].source_channels
    );
    assert_eq!(
        probed_stems.tracks[1].source_channels,
        loaded_stems.tracks[1].source_channels
    );
}
