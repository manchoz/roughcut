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

fn build_synthetic_32bit_flac(with_vorbis_comment: bool) -> (Vec<u8>, Vec<f32>, Vec<f32>) {
    // Unconditional synthetic 32-bit Mid/Side Verbatim FLAC verifying `i64` / 33-bit side arithmetic.
    let block_size = 256usize;
    let sr = 48_000u32;
    let mut src_l = Vec::with_capacity(block_size);
    let mut src_r = Vec::with_capacity(block_size);
    let scale = (1u64 << 31) as f64;
    let mut flac = Vec::new();
    flac.extend_from_slice(b"fLaC");
    let streaminfo_type = if with_vorbis_comment { 0x00 } else { 0x80 };
    flac.extend_from_slice(&[streaminfo_type, 0x00, 0x00, 34]);
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&(block_size as u16).to_be_bytes());
    si[2..4].copy_from_slice(&(block_size as u16).to_be_bytes());
    let packed: u64 = (u64::from(sr) << 44)
        | (1u64 << 41) // 2 channels - 1
        | (31u64 << 36) // 32 bps - 1
        | (block_size as u64);
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    flac.extend_from_slice(&si);

    if with_vorbis_comment {
        // Minimal VORBIS_COMMENT metadata block (type 4) marked is_last = 1 (0x84).
        let vendor = b"roughcut-test";
        let mut vc = Vec::new();
        vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        vc.extend_from_slice(vendor);
        vc.extend_from_slice(&0u32.to_le_bytes()); // 0 user comments
        let len = vc.len() as u32;
        flac.extend_from_slice(&[
            0x84,
            ((len >> 16) & 0xFF) as u8,
            ((len >> 8) & 0xFF) as u8,
            (len & 0xFF) as u8,
        ]);
        flac.extend_from_slice(&vc);
    }

    // Frame header: sync 0xFFF8, bs=8 (256), sr=10 (48k), ch_assign=10 (MidSide), bps=7 (32), res=0
    flac.extend_from_slice(&[0xFF, 0xF8, 0x8A, 0xAE, 0x00, 0x00]);

    struct BitWriter {
        bytes: Vec<u8>,
        acc: u64,
        bits: u32,
    }
    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                acc: 0,
                bits: 0,
            }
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
        let l = (0.75 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / f64::from(sr)).sin()
            * scale) as i64;
        let r = (-0.65 * (2.0 * std::f64::consts::PI * 500.0 * i as f64 / f64::from(sr)).sin()
            * scale) as i64;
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

    (flac, src_l, src_r)
}

#[test]
fn flac_32bit_wide_accumulator_decode() {
    let (flac, src_l, src_r) = build_synthetic_32bit_flac(false);
    let block_size = src_l.len();
    let sr = 48_000u32;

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

// ---------------------------------------------------------------------------
// Matroska Audio (.mka) Conformance Test Helpers & Suite
// ---------------------------------------------------------------------------

fn ebml_vint_size(val: u64) -> Vec<u8> {
    if val < 0x7F {
        vec![0x80 | (val as u8)]
    } else if val < 0x3FFF {
        vec![0x40 | ((val >> 8) as u8), val as u8]
    } else if val < 0x1F_FFFF {
        vec![
            0x20 | ((val >> 16) as u8),
            (val >> 8) as u8,
            val as u8,
        ]
    } else {
        vec![
            0x10 | ((val >> 24) as u8),
            (val >> 16) as u8,
            (val >> 8) as u8,
            val as u8,
        ]
    }
}

fn ebml_vint_sint(delta: i64) -> Vec<u8> {
    // Always encode in 4 bytes (27-bit signed bias = (1 << 27) - 1) for simplicity.
    let bias = (1i64 << 27) - 1;
    let u = (delta + bias) as u64;
    vec![
        0x10 | ((u >> 24) as u8),
        (u >> 16) as u8,
        (u >> 8) as u8,
        u as u8,
    ]
}

fn ebml_id_bytes(id: u32) -> Vec<u8> {
    if id <= 0xFF {
        vec![id as u8]
    } else if id <= 0xFFFF {
        vec![(id >> 8) as u8, id as u8]
    } else if id <= 0xFF_FFFF {
        vec![(id >> 16) as u8, (id >> 8) as u8, id as u8]
    } else {
        id.to_be_bytes().to_vec()
    }
}

fn ebml_elem(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = ebml_id_bytes(id);
    out.extend_from_slice(&ebml_vint_size(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn ebml_uint(id: u32, val: u64) -> Vec<u8> {
    let bytes = val.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    ebml_elem(id, &bytes[start..])
}

fn ebml_f64(id: u32, val: f64) -> Vec<u8> {
    ebml_elem(id, &val.to_be_bytes())
}

fn build_ebml_header(doctype: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&ebml_elem(0x4282, doctype.as_bytes()));
    ebml_elem(0x1A45_DFA3, &body)
}

#[derive(Clone, Copy)]
struct TestMkaTrack<'a> {
    track_number: u64,
    name: &'a str,
    codec_id: &'a str,
    codec_private: &'a [u8],
    sample_rate: f64,
    channels: u64,
    bit_depth: Option<u64>,
}

fn build_mka_tracks(tracks: &[TestMkaTrack<'_>]) -> Vec<u8> {
    let mut body = Vec::new();
    for t in tracks {
        let mut audio = Vec::new();
        audio.extend_from_slice(&ebml_f64(0xB5, t.sample_rate));
        audio.extend_from_slice(&ebml_uint(0x9F, t.channels));
        if let Some(bd) = t.bit_depth {
            audio.extend_from_slice(&ebml_uint(0x6264, bd));
        }

        let mut entry = Vec::new();
        entry.extend_from_slice(&ebml_uint(0xD7, t.track_number));
        entry.extend_from_slice(&ebml_uint(0x83, 2)); // TrackType = audio
        entry.extend_from_slice(&ebml_elem(0x536E, t.name.as_bytes()));
        entry.extend_from_slice(&ebml_elem(0x86, t.codec_id.as_bytes()));
        if !t.codec_private.is_empty() {
            entry.extend_from_slice(&ebml_elem(0x63A2, t.codec_private));
        }
        entry.extend_from_slice(&ebml_elem(0xE1, &audio));
        body.extend_from_slice(&ebml_elem(0xAE, &entry));
    }
    ebml_elem(0x1654_AE6B, &body)
}

fn build_mka_attachments(name: &str, data: &[u8]) -> Vec<u8> {
    let mut af = Vec::new();
    af.extend_from_slice(&ebml_elem(0x466E, name.as_bytes()));
    af.extend_from_slice(&ebml_elem(0x4660, b"application/json"));
    af.extend_from_slice(&ebml_elem(0x465C, data));
    let attached = ebml_elem(0x61A7, &af);
    ebml_elem(0x1941_A469, &attached)
}

fn build_block_payload(track_number: u64, lacing: u8, frames: &[&[u8]]) -> Vec<u8> {
    let mut out = ebml_vint_size(track_number);
    out.extend_from_slice(&0i16.to_be_bytes()); // relative timestamp
    out.push((lacing & 0x03) << 1);
    match lacing {
        0 => out.extend_from_slice(frames[0]),
        1 => {
            // Xiph lacing
            out.push((frames.len() - 1) as u8);
            for f in &frames[..frames.len() - 1] {
                let mut rem = f.len();
                while rem >= 255 {
                    out.push(255);
                    rem -= 255;
                }
                out.push(rem as u8);
            }
            for f in frames {
                out.extend_from_slice(f);
            }
        }
        2 => {
            // Fixed-size lacing
            out.push((frames.len() - 1) as u8);
            for f in frames {
                out.extend_from_slice(f);
            }
        }
        3 => {
            // EBML lacing
            out.push((frames.len() - 1) as u8);
            if frames.len() > 1 {
                out.extend_from_slice(&ebml_vint_size(frames[0].len() as u64));
                let mut prev = frames[0].len() as i64;
                for f in &frames[1..frames.len() - 1] {
                    let cur = f.len() as i64;
                    out.extend_from_slice(&ebml_vint_sint(cur - prev));
                    prev = cur;
                }
            }
            for f in frames {
                out.extend_from_slice(f);
            }
        }
        _ => unreachable!(),
    }
    out
}

fn build_mka_file(
    doctype: &str,
    tracks: Option<&[TestMkaTrack<'_>]>,
    attachment: Option<(&str, &[u8])>,
    cluster_children: &[Vec<u8>],
) -> Vec<u8> {
    let mut out = build_ebml_header(doctype);
    let mut seg = Vec::new();
    if let Some(ts) = tracks {
        seg.extend_from_slice(&build_mka_tracks(ts));
    }
    if let Some((name, data)) = attachment {
        seg.extend_from_slice(&build_mka_attachments(name, data));
    }
    if !cluster_children.is_empty() {
        let mut cluster = Vec::new();
        cluster.extend_from_slice(&ebml_uint(0xE7, 0)); // Timestamp = 0
        for child in cluster_children {
            cluster.extend_from_slice(child);
        }
        seg.extend_from_slice(&ebml_elem(0x1F43_B675, &cluster));
    }
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
    out
}

/// Splits a raw `fLaC` stream (from `flacenc`) into `(codec_private_with_last_flag, raw_frames)`.
fn split_flac_stream(flac_bytes: &[u8]) -> (&[u8], &[u8]) {
    assert_eq!(&flac_bytes[0..4], b"fLaC");
    let mut pos = 4usize;
    loop {
        let hdr = flac_bytes[pos];
        let is_last = (hdr & 0x80) != 0;
        let len = ((flac_bytes[pos + 1] as usize) << 16)
            | ((flac_bytes[pos + 2] as usize) << 8)
            | (flac_bytes[pos + 3] as usize);
        pos += 4 + len;
        if is_last {
            return (&flac_bytes[..pos], &flac_bytes[pos..]);
        }
    }
}

#[test]
fn mka_probe_is_header_only_and_reads_manifest_metadata() {
    let dir = TempDirGuard::new("mka_probe");
    let mka_path = dir.path().join("live_take.mka");

    let sr = 48_000u32;
    let frames = 2048usize;
    let flac_bytes = encode_flac_via_flacenc(
        &[sine_wave(440.0, 0.25, sr, frames), sine_wave(550.0, 0.25, sr, frames)],
        sr,
        24,
    );
    let (codec_private, _) = split_flac_stream(&flac_bytes);

    let manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "mka",
        "source_filename": "LiveTake_01.wav",
        "sample_rate": sr,
        "bit_depth": 24,
        "sample_format": "pcm",
        "num_channels": 12,
        "num_frames": frames,
        "metadata_bpm": 124.0,
        "detected_bpm": 123.5,
        "bwf": {
            "description": "MKA Field Take",
            "originator": "TP-7",
            "originator_reference": "MKA001",
            "origination_date": "2026-12-18",
            "origination_time": "23:30:00",
            "time_reference_samples": 48000
        },
        "cue_markers": [
            { "cue_id": 1, "sample_offset": 1000, "time_seconds": 0.0, "label": "Verse" }
        ],
        "stereo_pairs": [
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "name": "Drums", "has_audio": true, "is_digital_zero": false, "peak_dbfs": -6.0, "rms_dbfs": -18.0, "flac_filename": "pair1_ch1-2.flac" },
            { "pair_index": 2, "left_channel": 3, "right_channel": 4, "name": "Empty", "has_audio": false, "is_digital_zero": true, "peak_dbfs": null, "rms_dbfs": null, "flac_filename": null }
        ]
    });
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();

    // Put intentionally corrupt/truncated bytes inside a Cluster after Attachments:
    // header-only probe_session() MUST stop before reading the Cluster payload.
    let fake_cluster = ebml_elem(0x1F43_B675, b"\xE7\x81\x00GARBAGE_CLUSTER_DATA");
    let mka = build_mka_file(
        "matroska",
        Some(&[TestMkaTrack {
            track_number: 1,
            name: "Renamed In Player",
            codec_id: "A_FLAC",
            codec_private,
            sample_rate: sr as f64,
            channels: 2,
            bit_depth: None, // mkvmerge may omit BitDepth for A_FLAC
        }]),
        Some(("manifest.json", &manifest_bytes)),
        &[fake_cluster],
    );
    fs::write(&mka_path, &mka).unwrap();

    let probed = crate::ingest::probe_session(&mka_path, &IngestOptions::default())
        .expect("header-only probe should succeed");
    assert_eq!(probed.source_kind, SourceKind::MkaArchive);
    assert_eq!(probed.source_kind.to_string(), "mka");
    assert_eq!(probed.name, "LiveTake_01");
    assert_eq!(probed.metadata.sample_rate, sr);
    assert_eq!(probed.metadata.bit_depth, 24);
    assert_eq!(probed.metadata.bpm_acid, Some(124.0));
    assert_eq!(probed.metadata.bpm_detected, Some(123.5));
    assert_eq!(
        probed.metadata.bwf.as_ref().map(|b| b.description.as_str()),
        Some("MKA Field Take")
    );
    assert_eq!(probed.metadata.cue_markers.len(), 1);
    assert_eq!(probed.tracks.len(), 1);
    assert_eq!(probed.tracks[0].name, "Drums");
    assert_eq!(probed.tracks[0].peak_dbfs, Some(-6.0));

    let probed_all = crate::ingest::probe_session(
        &mka_path,
        &IngestOptions {
            include_silent: true,
            ..Default::default()
        },
    )
    .expect("probe include_silent");
    assert_eq!(probed_all.tracks.len(), 2);
}

#[test]
fn mka_sparse_pair_mapping_flac_lacing_and_silent_zero_fill() {
    let dir = TempDirGuard::new("mka_flac_sparse");
    let mka_path = dir.path().join("sparse.mka");

    let sr = 48_000u32;
    let frames = 2048usize;
    let p1_l = sine_wave(220.0, 0.3, sr, frames);
    let p1_r = sine_wave(330.0, 0.3, sr, frames);
    let p3_l = sine_wave(440.0, 0.2, sr, frames);
    let p3_r = sine_wave(550.0, 0.2, sr, frames);
    let p5_l = sine_wave(660.0, 0.15, sr, frames);
    let p5_r = sine_wave(770.0, 0.15, sr, frames);

    let flac1 = encode_flac_via_flacenc(&[p1_l.clone(), p1_r], sr, 24);
    let flac3 = encode_flac_via_flacenc(&[p3_l.clone(), p3_r], sr, 24);
    let flac5 = encode_flac_via_flacenc(&[p5_l.clone(), p5_r], sr, 24);
    let (cp1, fr1) = split_flac_stream(&flac1);
    let (cp3, fr3) = split_flac_stream(&flac3);
    let (cp5, fr5) = split_flac_stream(&flac5);

    // Deliberately list stereo_pairs unsorted in manifest and rename Matroska tracks arbitrarily.
    let manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "mka",
        "source_filename": "SparseSet.wav",
        "sample_rate": sr,
        "bit_depth": 24,
        "sample_format": "pcm",
        "num_channels": 12,
        "num_frames": frames,
        "stereo_pairs": [
            { "pair_index": 5, "left_channel": 9, "right_channel": 10, "name": "Air", "has_audio": true, "is_digital_zero": false, "flac_filename": "pair5_ch9-10.flac" },
            { "pair_index": 2, "left_channel": 3, "right_channel": 4, "name": "Silent 2", "has_audio": false, "is_digital_zero": true, "flac_filename": null },
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "name": "Kick", "has_audio": true, "is_digital_zero": false, "flac_filename": "pair1_ch1-2.flac" },
            { "pair_index": 3, "left_channel": 5, "right_channel": 6, "name": "Synth", "has_audio": true, "is_digital_zero": false, "flac_filename": "pair3_ch5-6.flac" }
        ]
    });
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();

    // Exercise SimpleBlock (unlaced), BlockGroup->Block, and Xiph/EBML lacing.
    let (fr3_a, fr3_b) = fr3.split_at(fr3.len() / 2);
    let (fr5_a, fr5_b) = fr5.split_at(fr5.len() / 3);
    let cluster_children = vec![
        ebml_elem(0xA3, &build_block_payload(10, 0, &[fr1])),
        ebml_elem(0xA0, &ebml_elem(0xA1, &build_block_payload(20, 1, &[fr3_a, fr3_b]))),
        ebml_elem(0xA3, &build_block_payload(30, 3, &[fr5_a, fr5_b])),
    ];
    let mka = build_mka_file(
        "matroska",
        Some(&[
            TestMkaTrack {
                track_number: 10,
                name: "WrongName C",
                codec_id: "A_FLAC",
                codec_private: cp1,
                sample_rate: sr as f64,
                channels: 2,
                bit_depth: Some(24),
            },
            TestMkaTrack {
                track_number: 20,
                name: "WrongName A",
                codec_id: "A_FLAC",
                codec_private: cp3,
                sample_rate: sr as f64,
                channels: 2,
                bit_depth: None,
            },
            TestMkaTrack {
                track_number: 30,
                name: "WrongName B",
                codec_id: "A_FLAC",
                codec_private: cp5,
                sample_rate: sr as f64,
                channels: 2,
                bit_depth: Some(24),
            },
        ]),
        Some(("manifest.json", &manifest_bytes)),
        &cluster_children,
    );
    fs::write(&mka_path, &mka).unwrap();

    let sess = load_session(&mka_path, &IngestOptions::default()).expect("load sparse mka");
    assert_eq!(sess.source_kind, SourceKind::MkaArchive);
    assert_eq!(sess.tracks.len(), 3);
    assert_eq!(sess.tracks[0].track_index, 1);
    assert_eq!(sess.tracks[0].name, "Kick");
    assert_eq!(sess.tracks[1].track_index, 3);
    assert_eq!(sess.tracks[1].name, "Synth");
    assert_eq!(sess.tracks[2].track_index, 5);
    assert_eq!(sess.tracks[2].name, "Air");

    for (track, expected_l) in sess.tracks.iter().zip([&p1_l, &p3_l, &p5_l]) {
        match &track.audio {
            StemChannels::Stereo([l, _]) => {
                assert_eq!(l.len(), frames);
                let max_err = l
                    .iter()
                    .zip(expected_l.iter())
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0_f32, f32::max);
                assert!(max_err < 1e-4, "max err {max_err} on {}", track.name);
            }
            StemChannels::Mono(_) => panic!("expected stereo track"),
        }
    }

    let sess_all = load_session(
        &mka_path,
        &IngestOptions {
            include_silent: true,
            ..Default::default()
        },
    )
    .expect("load include_silent");
    assert_eq!(sess_all.tracks.len(), 4);
    assert_eq!(sess_all.tracks[1].track_index, 2);
    assert!(sess_all.tracks[1].is_silent);
    assert_eq!(sess_all.tracks[1].audio.len(), frames);
    assert_eq!(sess_all.tracks[1].audio.peak_linear(), 0.0);
}

#[test]
fn mka_pcm_int_and_float_96khz_round_trip() {
    let dir = TempDirGuard::new("mka_pcm");
    let sr = 96_000u32;
    let frames = 512usize;
    let sig_l = sine_wave(1000.0, 0.5, sr, frames);
    let sig_r = sine_wave(2000.0, 0.25, sr, frames);

    // 1. 32-bit IEEE float PCM (A_PCM/FLOAT/IEEE) with fixed-size lacing.
    let float_path = dir.path().join("float96.mka");
    let pcm_bytes = encode_interleaved_samples(&[sig_l.clone(), sig_r.clone()], 32, true);
    let mid = pcm_bytes.len() / 2;
    let float_manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "mka",
        "source_filename": "Float96.wav",
        "sample_rate": sr,
        "bit_depth": 32,
        "sample_format": "float",
        "num_channels": 6,
        "num_frames": frames,
        "stereo_pairs": [
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "name": "Main", "has_audio": true, "is_digital_zero": false, "flac_filename": "pair1_ch1-2.wav" }
        ]
    });
    let float_mka = build_mka_file(
        "matroska",
        Some(&[TestMkaTrack {
            track_number: 1,
            name: "Main",
            codec_id: "A_PCM/FLOAT/IEEE",
            codec_private: &[],
            sample_rate: sr as f64,
            channels: 2,
            bit_depth: Some(32),
        }]),
        Some(("manifest.json", &serde_json::to_vec(&float_manifest).unwrap())),
        &[ebml_elem(
            0xA3,
            &build_block_payload(1, 2, &[&pcm_bytes[..mid], &pcm_bytes[mid..]]),
        )],
    );
    fs::write(&float_path, &float_mka).unwrap();
    let sess = load_session(&float_path, &IngestOptions::default()).expect("load float mka");
    match &sess.tracks[0].audio {
        StemChannels::Stereo([l, r]) => {
            assert_eq!(l.len(), frames);
            assert_eq!(l, &sig_l);
            assert_eq!(r, &sig_r);
        }
        _ => panic!("expected stereo float track"),
    }

    // 2. 24-bit integer PCM (A_PCM/INT/LIT).
    let int_path = dir.path().join("int24.mka");
    let int_bytes = encode_interleaved_samples(&[sig_l.clone(), sig_r.clone()], 24, false);
    let int_manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "mka",
        "source_filename": "Int24.wav",
        "sample_rate": 48_000,
        "bit_depth": 24,
        "sample_format": "pcm",
        "num_channels": 2,
        "num_frames": frames,
        "stereo_pairs": [
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "name": "Pair 1", "has_audio": true, "is_digital_zero": false, "flac_filename": "pair1_ch1-2.wav" }
        ]
    });
    let int_mka = build_mka_file(
        "matroska",
        Some(&[TestMkaTrack {
            track_number: 1,
            name: "Pair 1",
            codec_id: "A_PCM/INT/LIT",
            codec_private: &[],
            sample_rate: 48_000.0,
            channels: 2,
            bit_depth: Some(24),
        }]),
        Some(("manifest.json", &serde_json::to_vec(&int_manifest).unwrap())),
        &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&int_bytes]))],
    );
    fs::write(&int_path, &int_mka).unwrap();
    let sess_int = load_session(&int_path, &IngestOptions::default()).expect("load int24 mka");
    match &sess_int.tracks[0].audio {
        StemChannels::Stereo([l, _]) => {
            let max_err = l
                .iter()
                .zip(sig_l.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(max_err < 1e-4);
        }
        _ => panic!("expected stereo int24 track"),
    }
}

#[test]
fn mka_rejects_invalid_containers_manifests_and_unsafe_paths() {
    let dir = TempDirGuard::new("mka_rejects");
    let sr = 48_000u32;
    let flac_bytes = encode_flac_via_flacenc(
        &[sine_wave(440.0, 0.1, sr, 256), sine_wave(440.0, 0.1, sr, 256)],
        sr,
        24,
    );
    let (cp, _) = split_flac_stream(&flac_bytes);
    let base_track = |ch: u64, bd: Option<u64>, rate: f64| TestMkaTrack {
        track_number: 1,
        name: "T1",
        codec_id: "A_FLAC",
        codec_private: cp,
        sample_rate: rate,
        channels: ch,
        bit_depth: bd,
    };

    let valid_manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "mka",
        "sample_rate": sr,
        "bit_depth": 24,
        "sample_format": "pcm",
        "num_channels": 2,
        "num_frames": 256,
        "stereo_pairs": [
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "has_audio": true, "flac_filename": "pair1_ch1-2.flac" }
        ]
    });

    // 1. Missing manifest.json attachment.
    let p = dir.path().join("no_att.mka");
    fs::write(
        &p,
        build_mka_file("matroska", Some(&[base_track(2, Some(24), sr as f64)]), None, &[]),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidManifest(_))
    ));

    // 2. Corrupt JSON.
    let p = dir.path().join("bad_json.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[base_track(2, Some(24), sr as f64)]),
            Some(("manifest.json", b"{not valid json")),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidManifest(_))
    ));

    // 3. Wrong format_version.
    let mut bad_ver = valid_manifest.clone();
    bad_ver["format_version"] = serde_json::json!(2);
    let p = dir.path().join("bad_ver.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[base_track(2, Some(24), sr as f64)]),
            Some(("manifest.json", &serde_json::to_vec(&bad_ver).unwrap())),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidManifest(_))
    ));

    // 4. Wrong backup_format.
    let mut bad_fmt = valid_manifest.clone();
    bad_fmt["backup_format"] = serde_json::json!("flac");
    let p = dir.path().join("bad_fmt.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[base_track(2, Some(24), sr as f64)]),
            Some(("manifest.json", &serde_json::to_vec(&bad_fmt).unwrap())),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidManifest(_))
    ));

    // 5. Track count mismatch (2 tracks vs 1 present pair).
    let t2 = TestMkaTrack {
        track_number: 2,
        ..base_track(2, Some(24), sr as f64)
    };
    let p = dir.path().join("mismatch.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[base_track(2, Some(24), sr as f64), t2]),
            Some(("manifest.json", &serde_json::to_vec(&valid_manifest).unwrap())),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 6. Unsafe flac_filename path traversal.
    let mut unsafe_m = valid_manifest.clone();
    unsafe_m["stereo_pairs"][0]["flac_filename"] = serde_json::json!("../evil.flac");
    let p = dir.path().join("unsafe.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[base_track(2, Some(24), sr as f64)]),
            Some(("manifest.json", &serde_json::to_vec(&unsafe_m).unwrap())),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::UnsafeManifestPath(_))
    ));

    // 7. Wrong channel count (mono track instead of stereo).
    let p = dir.path().join("mono_ch.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[base_track(1, Some(24), sr as f64)]),
            Some(("manifest.json", &serde_json::to_vec(&valid_manifest).unwrap())),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 8. Wrong sample rate.
    let p = dir.path().join("bad_sr.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[base_track(2, Some(24), 44_100.0)]),
            Some(("manifest.json", &serde_json::to_vec(&valid_manifest).unwrap())),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 9. Wrong DocType (webm instead of matroska).
    let p = dir.path().join("webm.mka");
    fs::write(
        &p,
        build_mka_file(
            "webm",
            Some(&[base_track(2, Some(24), sr as f64)]),
            Some(("manifest.json", &serde_json::to_vec(&valid_manifest).unwrap())),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));
}

#[test]
fn mka_optional_mkvmerge_interop() {
    let Some(mkvmerge) = crate::ingest::find_audio_binary("mkvmerge") else {
        return; // Optional interop test when MKVToolNix is installed.
    };
    let dir = TempDirGuard::new("mka_mkvmerge_interop");
    let sr = 48_000u32;
    let frames = 4096usize;
    let l1 = sine_wave(220.0, 0.25, sr, frames);
    let r1 = sine_wave(330.0, 0.25, sr, frames);
    let l2 = sine_wave(440.0, 0.15, sr, frames);
    let r2 = sine_wave(550.0, 0.15, sr, frames);

    let f1 = dir.path().join("pair1_ch1-2.flac");
    let f2 = dir.path().join("pair3_ch5-6.flac");
    fs::write(&f1, encode_flac_via_flacenc(&[l1.clone(), r1], sr, 24)).unwrap();
    fs::write(&f2, encode_flac_via_flacenc(&[l2.clone(), r2], sr, 24)).unwrap();

    let manifest_path = dir.path().join("manifest.json");
    let manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "mka",
        "source_filename": "Interop.wav",
        "sample_rate": sr,
        "bit_depth": 24,
        "sample_format": "pcm",
        "num_channels": 6,
        "num_frames": frames,
        "stereo_pairs": [
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "name": "Bass", "has_audio": true, "is_digital_zero": false, "flac_filename": "pair1_ch1-2.flac" },
            { "pair_index": 2, "left_channel": 3, "right_channel": 4, "name": "Unused", "has_audio": false, "is_digital_zero": true, "flac_filename": null },
            { "pair_index": 3, "left_channel": 5, "right_channel": 6, "name": "Keys", "has_audio": true, "is_digital_zero": false, "flac_filename": "pair3_ch5-6.flac" }
        ]
    });
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let mka_path = dir.path().join("interop.mka");
    let status = std::process::Command::new(mkvmerge)
        .arg("-q")
        .arg("-o")
        .arg(&mka_path)
        .arg("--attachment-name")
        .arg("manifest.json")
        .arg("--attachment-mime-type")
        .arg("application/json")
        .arg("--attach-file")
        .arg(&manifest_path)
        .arg("--track-name")
        .arg("0:Arbitrary One")
        .arg(&f1)
        .arg("--track-name")
        .arg("0:Arbitrary Two")
        .arg(&f2)
        .status()
        .expect("run mkvmerge");
    assert!(
        matches!(status.code(), Some(0 | 1)),
        "mkvmerge exited with {status}"
    );

    let probed = crate::ingest::probe_session(&mka_path, &IngestOptions::default())
        .expect("probe mkvmerge mka");
    assert_eq!(probed.source_kind, SourceKind::MkaArchive);
    assert_eq!(probed.tracks.len(), 2);

    let loaded = load_session(&mka_path, &IngestOptions::default()).expect("load mkvmerge mka");
    assert_eq!(loaded.tracks.len(), 2);
    assert_eq!(loaded.tracks[0].track_index, 1);
    assert_eq!(loaded.tracks[0].name, "Bass");
    assert_eq!(loaded.tracks[1].track_index, 3);
    assert_eq!(loaded.tracks[1].name, "Keys");
    match &loaded.tracks[0].audio {
        StemChannels::Stereo([l, _]) => {
            assert_eq!(l.len(), frames);
            let max_err = l
                .iter()
                .zip(l1.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(max_err < 1e-4, "max err {max_err}");
        }
        _ => panic!("expected stereo track"),
    }
}

#[test]
fn mka_32bit_flac_round_trip() {
    let dir = TempDirGuard::new("mka_32bit_flac");
    let mka_path = dir.path().join("wide32.mka");
    let (flac_bytes, src_l, src_r) = build_synthetic_32bit_flac(true);
    let (codec_private, flac_frame) = split_flac_stream(&flac_bytes);
    assert!(
        codec_private.len() > 42,
        "expected multi-block CodecPrivate (STREAMINFO + VORBIS_COMMENT)"
    );

    let sr = 48_000u32;
    let frames = src_l.len();
    let manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "mka",
        "source_filename": "Wide32.wav",
        "sample_rate": sr,
        "bit_depth": 32,
        "sample_format": "pcm",
        "num_channels": 2,
        "num_frames": frames,
        "stereo_pairs": [
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "name": "Master", "has_audio": true, "is_digital_zero": false, "flac_filename": "pair1_ch1-2.flac" }
        ]
    });

    let mka = build_mka_file(
        "matroska",
        Some(&[TestMkaTrack {
            track_number: 1,
            name: "Ignored",
            codec_id: "A_FLAC",
            codec_private,
            sample_rate: sr as f64,
            channels: 2,
            bit_depth: Some(32),
        }]),
        Some(("manifest.json", &serde_json::to_vec(&manifest).unwrap())),
        &[ebml_elem(0xA3, &build_block_payload(1, 0, &[flac_frame]))],
    );
    fs::write(&mka_path, &mka).unwrap();

    let session = load_session(&mka_path, &IngestOptions::default()).expect("load 32-bit A_FLAC mka");
    assert_eq!(session.metadata.bit_depth, 32);
    assert_eq!(session.tracks.len(), 1);
    match &session.tracks[0].audio {
        StemChannels::Stereo([l, r]) => {
            assert_eq!(l.len(), frames);
            for i in 0..frames {
                assert!((l[i] - src_l[i]).abs() < 1e-6);
                assert!((r[i] - src_r[i]).abs() < 1e-6);
            }
        }
        _ => panic!("expected stereo track"),
    }
}

#[test]
fn mka_hardening_rejects_truncation_corrupt_blocks_and_bad_headers() {
    let dir = TempDirGuard::new("mka_hardening");
    let sr = 48_000u32;
    let pcm_24 = [0u8; 6]; // 1 stereo frame of 24-bit PCM

    let pcm_manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "mka",
        "source_filename": "Hardening.wav",
        "sample_rate": sr,
        "bit_depth": 24,
        "sample_format": "pcm",
        "num_channels": 2,
        "num_frames": 1,
        "stereo_pairs": [
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "name": "Pair 1", "has_audio": true, "is_digital_zero": false, "flac_filename": "pair1_ch1-2.flac" }
        ]
    });
    let manifest_bytes = serde_json::to_vec(&pcm_manifest).unwrap();
    let track1 = TestMkaTrack {
        track_number: 1,
        name: "Track 1",
        codec_id: "A_PCM/INT/LIT",
        codec_private: &[],
        sample_rate: sr as f64,
        channels: 2,
        bit_depth: Some(24),
    };

    // 1. Empty fixed-size laced block (lacing = 2, payload = &[0x01]) must error, not panic.
    let bad_lace_block = vec![0x81, 0x00, 0x00, 0x04, 0x01]; // track 1, ts=0, flags=fixed(2<<1), count=2, empty
    let p = dir.path().join("empty_fixed_lace.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[track1]),
            Some(("manifest.json", &manifest_bytes)),
            &[ebml_elem(0xA3, &bad_lace_block)],
        ),
    )
    .unwrap();
    assert!(matches!(
        load_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 2. Oversized SimpleBlock header (8 GiB VINT size in a tiny file) must error without allocating.
    let mut giant_block = vec![0xA3];
    giant_block.extend_from_slice(&ebml_vint_size(8 * 1024 * 1024 * 1024));
    let p = dir.path().join("giant_block.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[track1]),
            Some(("manifest.json", &manifest_bytes)),
            &[giant_block],
        ),
    )
    .unwrap();
    assert!(matches!(
        load_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 3. Truncated containers:
    // 3a. Zero clusters after Attachments: probe succeeds, load rejects.
    let p = dir.path().join("no_clusters.mka");
    fs::write(
        &p,
        build_mka_file("matroska", Some(&[track1]), Some(("manifest.json", &manifest_bytes)), &[]),
    )
    .unwrap();
    assert!(crate::ingest::probe_session(&p, &IngestOptions::default()).is_ok());
    assert!(matches!(
        load_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 3b. Valid file truncated mid-Segment / mid-Cluster: probe succeeds, load rejects.
    let valid_bytes = build_mka_file(
        "matroska",
        Some(&[track1]),
        Some(("manifest.json", &manifest_bytes)),
        &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&pcm_24]))],
    );
    let p = dir.path().join("truncated_tail.mka");
    fs::write(&p, &valid_bytes[..valid_bytes.len() - 2]).unwrap();
    assert!(crate::ingest::probe_session(&p, &IngestOptions::default()).is_ok());
    assert!(matches!(
        load_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 3c. EOF immediately after a Segment child element ID.
    let mut eof_after_id = build_ebml_header("matroska");
    let mut seg = Vec::new();
    seg.extend_from_slice(&build_mka_tracks(&[track1]));
    seg.extend_from_slice(&build_mka_attachments("manifest.json", &manifest_bytes));
    seg.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75]); // Cluster ID with missing size
    eof_after_id.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
    let p = dir.path().join("eof_after_id.mka");
    fs::write(&p, &eof_after_id).unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 4a. Missing DocType in EBMLHeader.
    let mut no_doctype = ebml_elem(0x1A45_DFA3, &ebml_uint(0x4286, 1)); // EBMLVersion=1 only
    let mut seg = Vec::new();
    seg.extend_from_slice(&build_mka_tracks(&[track1]));
    seg.extend_from_slice(&build_mka_attachments("manifest.json", &manifest_bytes));
    no_doctype.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
    let p = dir.path().join("missing_doctype.mka");
    fs::write(&p, &no_doctype).unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 4b. Corrupt child inside BlockGroup (truncated size).
    let bad_bg = ebml_elem(0xA0, &[0xA1]);
    let p = dir.path().join("corrupt_block_group.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[track1]),
            Some(("manifest.json", &manifest_bytes)),
            &[bad_bg],
        ),
    )
    .unwrap();
    assert!(matches!(
        load_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 5a. TrackNumber == 0.
    let track_zero = TestMkaTrack { track_number: 0, ..track1 };
    let p = dir.path().join("track_zero.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[track_zero]),
            Some(("manifest.json", &manifest_bytes)),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 5b. Duplicate TrackNumber.
    let dup_manifest = serde_json::json!({
        "format_version": 1,
        "backup_format": "mka",
        "source_filename": "Dup.wav",
        "sample_rate": sr,
        "bit_depth": 24,
        "sample_format": "pcm",
        "num_channels": 4,
        "num_frames": 1,
        "stereo_pairs": [
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "name": "P1", "has_audio": true, "is_digital_zero": false, "flac_filename": "p1.flac" },
            { "pair_index": 2, "left_channel": 3, "right_channel": 4, "name": "P2", "has_audio": true, "is_digital_zero": false, "flac_filename": "p2.flac" }
        ]
    });
    let p = dir.path().join("dup_track.mka");
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[track1, track1]),
            Some(("manifest.json", &serde_json::to_vec(&dup_manifest).unwrap())),
            &[],
        ),
    )
    .unwrap();
    assert!(matches!(
        crate::ingest::probe_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 5c. Misaligned 24-bit PCM block (7 bytes is not divisible by 2 * 3 = 6).
    let p = dir.path().join("misaligned_pcm.mka");
    let bad_pcm = [0u8; 7];
    fs::write(
        &p,
        build_mka_file(
            "matroska",
            Some(&[track1]),
            Some(("manifest.json", &manifest_bytes)),
            &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&bad_pcm]))],
        ),
    )
    .unwrap();
    assert!(matches!(
        load_session(&p, &IngestOptions::default()),
        Err(IngestError::InvalidMatroska(_))
    ));

    // 6. manifest_session_name sanitization + empty flac_filename probe parity.
    let mut m: crate::ingest::tp7::Tp7Manifest = serde_json::from_value(serde_json::json!({
        "format_version": 1,
        "backup_format": "tp7",
        "source_filename": "../..",
        "sample_rate": sr,
        "bit_depth": 24,
        "sample_format": "pcm",
        "num_channels": 2,
        "num_frames": 1,
        "stereo_pairs": [
            { "pair_index": 1, "left_channel": 1, "right_channel": 2, "name": "Empty", "has_audio": true, "is_digital_zero": false, "flac_filename": "" }
        ]
    }))
    .unwrap();
    assert_eq!(
        crate::ingest::tp7::manifest_session_name(&m, Path::new("/tmp/FallbackName.mka")),
        "FallbackName"
    );
    m.source_filename = Some("C:\\Jams\\Take_09.wav".to_owned());
    assert_eq!(
        crate::ingest::tp7::manifest_session_name(&m, Path::new("/tmp/FallbackName.mka")),
        "Take_09"
    );
    assert!(crate::ingest::tp7::probe_manifest_tracks(&m, &IngestOptions::default()).is_empty());
}

fn collect_stream_tracks(
    reader: &mut dyn MultitrackChunkReader,
    chunk_frames: usize,
) -> Vec<StemChannels> {
    let n_tracks = reader.probe().tracks.len();
    let mut acc: Vec<StemChannels> = reader
        .probe()
        .tracks
        .iter()
        .map(|t| {
            if t.is_stereo {
                StemChannels::Stereo([Vec::new(), Vec::new()])
            } else {
                StemChannels::Mono(Vec::new())
            }
        })
        .collect();
    assert_eq!(acc.len(), n_tracks);
    while let Some(chunk) = reader.read_chunk(chunk_frames).expect("read_chunk") {
        assert_eq!(chunk.tracks.len(), n_tracks);
        for (dst, src) in acc.iter_mut().zip(chunk.tracks) {
            match (dst, src) {
                (StemChannels::Mono(d), StemChannels::Mono(s)) => d.extend_from_slice(&s),
                (StemChannels::Stereo([dl, dr]), StemChannels::Stereo([sl, sr])) => {
                    dl.extend_from_slice(&sl);
                    dr.extend_from_slice(&sr);
                }
                _ => panic!("channel layout mismatch between probe and chunk"),
            }
        }
    }
    acc
}

fn assert_tracks_bit_exact(expected: &[StemTrack], actual: &[StemChannels], label: &str) {
    assert_eq!(expected.len(), actual.len(), "{label}: track count mismatch");
    for (exp, act) in expected.iter().zip(actual.iter()) {
        match (&exp.audio, act) {
            (StemChannels::Mono(e), StemChannels::Mono(a)) => {
                assert_eq!(e.len(), a.len(), "{label}: mono len mismatch");
                for (i, (&es, &as_)) in e.iter().zip(a.iter()).enumerate() {
                    assert!(
                        (es - as_).abs() < 1e-6,
                        "{label}: mono sample {i} mismatch: {es} vs {as_}"
                    );
                }
            }
            (StemChannels::Stereo([el, er]), StemChannels::Stereo([al, ar])) => {
                assert_eq!(el.len(), al.len(), "{label}: stereo L len mismatch");
                assert_eq!(er.len(), ar.len(), "{label}: stereo R len mismatch");
                for (i, (&es, &as_)) in el.iter().zip(al.iter()).enumerate() {
                    assert!(
                        (es - as_).abs() < 1e-6,
                        "{label}: stereo L sample {i} mismatch: {es} vs {as_}"
                    );
                }
                for (i, (&es, &as_)) in er.iter().zip(ar.iter()).enumerate() {
                    assert!(
                        (es - as_).abs() < 1e-6,
                        "{label}: stereo R sample {i} mismatch: {es} vs {as_}"
                    );
                }
            }
            _ => panic!("{label}: channel kind mismatch"),
        }
    }
}

#[test]
fn open_stream_matches_load_session_and_seeks_across_formats() {
    let dir = TempDirGuard::new("stream_parity");
    let sr = 48_000_u32;
    let frames = 2_048_usize;
    let make_sig = |freq: f32, amp: f32| -> Vec<f32> {
        (0..frames)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin())
            .collect()
    };
    let ch0 = make_sig(220.0, 0.4);
    let ch1 = make_sig(330.0, 0.35);
    let ch2 = make_sig(440.0, 0.3);
    let ch3 = make_sig(550.0, 0.25);

    // 1. Interleaved 4-ch WAV
    let wav_path = dir.path().join("multi.wav");
    fs::write(
        &wav_path,
        build_wav_bytes(
            sr,
            24,
            false,
            &[ch0.clone(), ch1.clone(), ch2.clone(), ch3.clone()],
            None,
            None,
            None,
            None,
        ),
    )
    .expect("write wav");
    let opts = IngestOptions::default();
    let loaded_wav = load_session(&wav_path, &opts).expect("load wav");
    let mut wav_reader = open_stream(&wav_path, &opts).expect("stream wav");
    assert!(wav_reader.supports_direct_seek());
    let streamed_wav = collect_stream_tracks(&mut *wav_reader, 333);
    assert_tracks_bit_exact(&loaded_wav.tracks, &streamed_wav, "wav");
    // Forward & backward seek check
    wav_reader.seek_frame(777).expect("seek wav forward");
    let c = wav_reader
        .read_chunk(100)
        .expect("read after seek")
        .expect("non-empty chunk");
    assert_eq!(c.start_frame, 777);
    if let (StemChannels::Stereo([el, _]), StemChannels::Stereo([al, _])) =
        (&loaded_wav.tracks[0].audio, &c.tracks[0])
    {
        assert!((el[777] - al[0]).abs() < 1e-6);
    } else {
        panic!("expected stereo track 0");
    }
    wav_reader.seek_frame(120).expect("seek wav backward");
    let c_back = wav_reader
        .read_chunk(50)
        .expect("read after back seek")
        .expect("non-empty chunk");
    assert_eq!(c_back.start_frame, 120);

    // 2. Stem directory (WAV + FLAC)
    let stems_dir = dir.path().join("stems");
    fs::create_dir_all(&stems_dir).expect("mkdir stems");
    fs::write(
        stems_dir.join("01_vox.wav"),
        build_wav_bytes(sr, 24, false, std::slice::from_ref(&ch0), None, None, None, None),
    )
    .expect("write stem wav");
    fs::write(
        stems_dir.join("02_keys.flac"),
        encode_flac_via_flacenc(&[ch1.clone(), ch2.clone()], sr, 24),
    )
    .expect("write stem flac");
    let loaded_dir = load_session(&stems_dir, &opts).expect("load stem dir");
    let mut dir_reader = open_stream(&stems_dir, &opts).expect("stream stem dir");
    assert!(dir_reader.supports_direct_seek());
    let streamed_dir = collect_stream_tracks(&mut *dir_reader, 512);
    assert_tracks_bit_exact(&loaded_dir.tracks, &streamed_dir, "stem_dir");
    dir_reader.seek_frame(900).expect("seek dir");
    let dir_c = dir_reader
        .read_chunk(64)
        .expect("read dir after seek")
        .expect("chunk");
    assert_eq!(dir_c.start_frame, 900);
    if let (StemChannels::Stereo([el, _]), StemChannels::Stereo([al, _])) =
        (&loaded_dir.tracks[1].audio, &dir_c.tracks[1])
    {
        assert!((el[900] - al[0]).abs() < 1e-6);
    } else {
        panic!("expected stereo flac stem");
    }

    // 3. `.tp7/` bundle (FLAC)
    let tp7_dir = dir.path().join("take.tp7");
    fs::create_dir_all(&tp7_dir).expect("mkdir tp7");
    fs::write(
        tp7_dir.join("pair_01.flac"),
        encode_flac_via_flacenc(&[ch0.clone(), ch1.clone()], sr, 24),
    )
    .expect("write tp7 flac");
    let manifest = serde_json::json!({
        "format_version": 1,
        "sample_rate": sr,
        "bit_depth": 24,
        "sample_format": "pcm",
        "num_channels": 2,
        "num_frames": frames,
        "stereo_pairs": [
            {
                "pair_index": 1,
                "left_channel": 1,
                "right_channel": 2,
                "name": "Main",
                "has_audio": true,
                "is_digital_zero": false,
                "flac_filename": "pair_01.flac"
            }
        ]
    });
    fs::write(tp7_dir.join("manifest.json"), manifest.to_string()).expect("write manifest");
    let loaded_tp7 = load_session(&tp7_dir, &opts).expect("load tp7");
    let mut tp7_reader = open_stream(&tp7_dir, &opts).expect("stream tp7");
    assert!(tp7_reader.supports_direct_seek());
    let streamed_tp7 = collect_stream_tracks(&mut *tp7_reader, 400);
    assert_tracks_bit_exact(&loaded_tp7.tracks, &streamed_tp7, "tp7_flac");
    tp7_reader.seek_frame(500).expect("seek tp7");
    tp7_reader.seek_frame(100).expect("seek tp7 backward");
    let tp7_c = tp7_reader
        .read_chunk(32)
        .expect("read tp7")
        .expect("chunk");
    assert_eq!(tp7_c.start_frame, 100);
}
