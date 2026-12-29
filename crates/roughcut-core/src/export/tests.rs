use super::*;
use crate::config::{FlavorEngine, MacroOverrides, RuntimeOverrides, WavBitDepth};
use crate::flavors::create_flavor;
use crate::ingest::riff::parse_wav_stream;
use crate::ingest::{
    load_session, BwfMetadata, IngestOptions, MultitrackSession, PreservedRiffChunk,
    SessionMetadata, SourceKind, StemChannels, StemTrack,
};
use std::f32::consts::PI;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static EXPORT_TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = EXPORT_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "roughcut_export_{prefix}_{}_{}",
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

fn synth_stereo_session(sr: u32, duration_sec: f32, source_path: PathBuf) -> MultitrackSession {
    let frames = (sr as f32 * duration_sec) as usize;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for i in 0..frames {
        let t = i as f32 / sr as f32;
        // Mildly dynamic two-tone signal with realistic crest factor.
        let env = 0.35 + 0.15 * (2.0 * PI * 1.5 * t).sin();
        left.push(env * (2.0 * PI * 220.0 * t).sin() + 0.08 * (2.0 * PI * 880.0 * t).sin());
        right.push(env * (2.0 * PI * 330.0 * t).sin() + 0.08 * (2.0 * PI * 660.0 * t).sin());
    }

    MultitrackSession {
        source_path,
        source_kind: SourceKind::WavFile,
        name: "jam_03".to_owned(),
        metadata: SessionMetadata {
            sample_rate: sr,
            bit_depth: 24,
            num_frames: frames,
            bpm_acid: Some(124.0),
            bpm_detected: None,
            bwf: Some(BwfMetadata {
                description: "Test jam".to_owned(),
                originator: "TP7".to_owned(),
                originator_reference: "REF01".to_owned(),
                origination_date: "2026:11:18".to_owned(),
                origination_time: "21:15:00".to_owned(),
                time_reference_samples: 48_000,
                version: 1,
                umid: None,
                coding_history: String::new(),
            }),
            cue_markers: Vec::new(),
            raw_riff_chunks: Vec::new(),
        },
        tracks: vec![StemTrack {
            track_index: 1,
            source_channels: (1, 2),
            name: "Main Mix".to_owned(),
            audio: StemChannels::Stereo([left, right]),
            is_silent: false,
        }],
    }
}

fn make_bext_chunk(time_ref: u64, date: &str) -> PreservedRiffChunk {
    let mut data = vec![0u8; 602];
    data[0..8].copy_from_slice(b"TestDesc");
    data[256..259].copy_from_slice(b"TP7");
    data[320..330].copy_from_slice(&date.as_bytes()[..10]);
    data[338..342].copy_from_slice(&(time_ref as u32).to_le_bytes());
    data[342..346].copy_from_slice(&((time_ref >> 32) as u32).to_le_bytes());
    data[346..348].copy_from_slice(&1_u16.to_le_bytes());
    PreservedRiffChunk { id: *b"bext", data }
}

fn make_acid_chunk(bpm: f32) -> PreservedRiffChunk {
    let mut data = vec![0u8; 24];
    data[0x14..0x18].copy_from_slice(&bpm.to_le_bytes());
    PreservedRiffChunk { id: *b"acid", data }
}

fn make_cue_and_list_chunks(cues: &[(u32, u32, &str)]) -> (PreservedRiffChunk, PreservedRiffChunk) {
    let mut cue_data = Vec::new();
    cue_data.extend_from_slice(&(cues.len() as u32).to_le_bytes());
    for &(id, offset, _) in cues {
        cue_data.extend_from_slice(&id.to_le_bytes());
        cue_data.extend_from_slice(&offset.to_le_bytes());
        cue_data.extend_from_slice(b"data");
        cue_data.extend_from_slice(&0_u32.to_le_bytes());
        cue_data.extend_from_slice(&0_u32.to_le_bytes());
        cue_data.extend_from_slice(&offset.to_le_bytes());
    }

    let mut list_data = Vec::new();
    list_data.extend_from_slice(b"adtl");
    for &(id, _, label) in cues {
        let mut lbl = label.as_bytes().to_vec();
        lbl.push(0);
        let sub_sz = 4 + lbl.len();
        list_data.extend_from_slice(b"labl");
        list_data.extend_from_slice(&(sub_sz as u32).to_le_bytes());
        list_data.extend_from_slice(&id.to_le_bytes());
        list_data.extend_from_slice(&lbl);
        if sub_sz & 1 == 1 {
            list_data.push(0);
        }
    }

    (
        PreservedRiffChunk {
            id: *b"cue ",
            data: cue_data,
        },
        PreservedRiffChunk {
            id: *b"LIST",
            data: list_data,
        },
    )
}

#[test]
fn write_preview_wav_24bit_roundtrip_and_sanitization() {
    let dir = TempDirGuard::new("roundtrip");
    let out_path = dir.path().join("nested").join("preview.wav");
    let sr = 48_000u32;
    let frames = 1024usize;

    let mut left: Vec<f32> = (0..frames)
        .map(|i| 0.5 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin())
        .collect();
    let mut right: Vec<f32> = (0..frames)
        .map(|i| 0.25 * (2.0 * PI * 880.0 * i as f32 / sr as f32).sin())
        .collect();

    left[10] = 1.75;
    right[10] = -1.75;
    left[11] = f32::NAN;
    right[11] = f32::INFINITY;

    write_preview_wav_24bit(&out_path, &left, &right, sr).expect("write 24-bit wav");

    let session = load_session(&out_path, &IngestOptions::default()).expect("reload preview wav");
    assert_eq!(session.metadata.sample_rate, sr);
    assert_eq!(session.metadata.bit_depth, 24);
    assert_eq!(session.metadata.num_frames, frames);

    let StemChannels::Stereo([dec_l, dec_r]) = &session.tracks[0].audio else {
        panic!("expected stereo track");
    };
    for i in 20..frames {
        assert!((dec_l[i] - left[i]).abs() < 1e-5, "L mismatch at {i}");
        assert!((dec_r[i] - right[i]).abs() < 1e-5, "R mismatch at {i}");
    }
    assert!((dec_l[10] - 1.0).abs() < 1e-5);
    assert!((dec_r[10] - (-1.0)).abs() < 1e-5);
    assert_eq!(dec_l[11], 0.0);
    assert_eq!(dec_r[11], 0.0);
}

#[test]
fn write_preview_wav_24bit_rejects_invalid_inputs() {
    let dir = TempDirGuard::new("invalid");
    let out_path = dir.path().join("bad.wav");

    let mismatch = write_preview_wav_24bit(&out_path, &[0.0, 0.1], &[0.0], 48_000).unwrap_err();
    assert_eq!(mismatch.kind(), io::ErrorKind::InvalidInput);

    let zero_sr = write_preview_wav_24bit(&out_path, &[0.0], &[0.0], 0).unwrap_err();
    assert_eq!(zero_sr.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn silence_trim_applies_preroll_and_raised_cosine_fades() {
    let sr = 1000_u32;
    let total = 6000_usize;
    let mut left = vec![0.0_f32; total];
    let mut right = vec![0.0_f32; total];
    // Active region in [2500, 3500)
    for i in 2500..3500 {
        left[i] = 0.5;
        right[i] = -0.5;
    }

    let trimmed = trim_silence_stereo(&left, &right, sr, -55.0, 1.0, 100.0);
    assert_eq!(trimmed.trimmed_leading_frames, 1500);
    assert_eq!(trimmed.trimmed_trailing_frames, 1500);
    assert_eq!(trimmed.left.len(), 3000);
    assert_eq!(trimmed.left[0], 0.0);
    assert_eq!(trimmed.left[2999], 0.0);

    // Verify all-silent input returns unmodified buffer without panic.
    let silent = vec![0.0_f32; 1000];
    let kept = trim_silence_stereo(&silent, &silent, sr, -55.0, 1.0, 100.0);
    assert_eq!(kept.left.len(), 1000);
    assert_eq!(kept.trimmed_leading_frames, 0);
    assert_eq!(kept.trimmed_trailing_frames, 0);
}

#[test]
fn tpdf_quantizer_is_deterministic_and_sanitizes_inputs() {
    let left = [0.0_f32, 0.5, -0.5, 2.0, f32::NAN];
    let right = [0.0_f32, -0.25, 0.25, -2.0, f32::INFINITY];

    let q1 = quantize_stereo_24bit_tpdf(&left, &right);
    let q2 = quantize_stereo_24bit_tpdf(&left, &right);
    assert_eq!(q1, q2);
    assert_eq!(q1.len(), 10);
    assert!(q1.iter().all(|&s| (-8_388_608..=8_388_607).contains(&s)));
    assert!(q1[6] >= 8_388_606);
    assert!(q1[7] <= -8_388_607);
    assert!(q1[8].abs() <= 1);
    assert!(q1[9].abs() <= 1);
}

#[test]
fn cover_art_generates_valid_500x500_rgba_png_for_all_flavors() {
    let left: Vec<f32> = (0..4096)
        .map(|i| 0.4 * (2.0 * PI * 220.0 * i as f32 / 48_000.0).sin())
        .collect();
    let right: Vec<f32> = (0..4096)
        .map(|i| 0.3 * (2.0 * PI * 330.0 * i as f32 / 48_000.0).sin())
        .collect();

    let mut first_pixels = Vec::new();
    for (idx, engine) in FlavorEngine::all().into_iter().enumerate() {
        let png_bytes = render_cover_png(&left, &right, engine, -14.0)
            .expect("render procedural cover png");
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let decoder = png::Decoder::new(std::io::Cursor::new(&png_bytes));
        let mut reader = decoder.read_info().expect("decode png header");
        let info = reader.info();
        assert_eq!(info.width, 500);
        assert_eq!(info.height, 500);
        assert_eq!(info.color_type, png::ColorType::Rgba);

        let mut buf = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut buf).expect("decode png pixels");
        if idx == 0 {
            first_pixels = buf;
        } else {
            assert_ne!(buf, first_pixels, "flavor {engine} should differ visually");
        }
    }
}

#[test]
fn wav_export_preserves_and_shifts_riff_chunks_under_trim_silence() {
    let dir = TempDirGuard::new("wav_riff");
    let out_wav = dir.path().join("preserved.wav");
    let sr = 48_000_u32;
    let frames = 48_000_usize;
    let left: Vec<f32> = (0..frames)
        .map(|i| 0.25 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin())
        .collect();
    let right = left.clone();

    let bext = make_bext_chunk(10_000, "2026-11-18");
    let acid = make_acid_chunk(122.5);
    // Cue #1 at 2000 (dropped after 5000-frame trim), Cue #2 at 12_000 (shifted to 7_000)
    let (cue, list) = make_cue_and_list_chunks(&[(1, 2000, "Intro"), (2, 12_000, "Drop")]);
    let raw_chunks = vec![bext, acid, cue, list];

    wav::write_wav(
        &out_wav,
        &left,
        &right,
        sr,
        WavBitDepth::Pcm24,
        true,
        &raw_chunks,
        5_000,
    )
    .expect("write wav with riff chunks");

    let mut file = File::open(&out_wav).expect("open exported wav");
    let (hdr, riff) = parse_wav_stream(&mut file).expect("parse exported wav riff");
    assert_eq!(hdr.sample_rate, sr);
    assert_eq!(hdr.bit_depth, 24);
    assert_eq!(hdr.num_frames, frames);
    assert_eq!(riff.bpm_acid, Some(122.5));
    let bwf = riff.bwf.expect("bext chunk preserved");
    assert_eq!(bwf.time_reference_samples, 15_000);
    assert_eq!(riff.cue_markers.len(), 1);
    assert_eq!(riff.cue_markers[0].cue_id, 2);
    assert_eq!(riff.cue_markers[0].sample_offset, 7_000);
    assert_eq!(riff.cue_markers[0].label, "Drop");

    // Also test 32-bit float WAV roundtrip.
    let out_f32 = dir.path().join("float32.wav");
    wav::write_wav(
        &out_f32,
        &left,
        &right,
        sr,
        WavBitDepth::Float32,
        false,
        &[],
        0,
    )
    .expect("write 32-bit float wav");
    let reloaded = load_session(&out_f32, &IngestOptions::default()).expect("reload float32 wav");
    assert_eq!(reloaded.metadata.bit_depth, 32);
    assert_eq!(reloaded.metadata.num_frames, frames);
}

#[test]
fn flac_export_writes_24bit_audio_vorbis_comments_and_picture() {
    let dir = TempDirGuard::new("flac_export");
    let out_flac = dir.path().join("master.flac");
    let sr = 48_000_u32;
    let frames = 24_000_usize;
    let left: Vec<f32> = (0..frames)
        .map(|i| 0.35 * (2.0 * PI * 330.0 * i as f32 / sr as f32).sin())
        .collect();
    let right: Vec<f32> = (0..frames)
        .map(|i| 0.30 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin())
        .collect();

    let session = synth_stereo_session(sr, 0.5, dir.path().join("src.wav"));
    let cfg = ResolvedConfig {
        flavor_name: "swiss-71".to_owned(),
        flavor_engine: FlavorEngine::Swiss71,
        setup_name: None,
        macros: Default::default(),
        auto_gain_target_dbfs: -18.0,
        auto_trim_mode: crate::config::AutoTrimMode::Linked,
        subsonic_hpf_hz: 35.0,
        tame_crest_threshold_db: 16.0,
        include_silent_tracks: false,
        tracks: Default::default(),
        export: Default::default(),
        metadata: crate::config::ResolvedMetadataConfig {
            title: Some("FLAC Test".to_owned()),
            artist: Some("Rough/Cut".to_owned()),
            album: Some("Sessions".to_owned()),
            bpm: Some(124.0),
            comment_prefix: None,
            preserve_riff_chunks: true,
        },
        ui: Default::default(),
    };
    let meta = build_export_metadata("jam_03", &session.metadata, &cfg, Some("2026-11-18"));
    let cover =
        render_cover_png(&left, &right, FlavorEngine::Swiss71, -14.0).expect("render cover");

    flac::write_flac(&out_flac, &left, &right, sr, &meta, Some(&cover)).expect("write flac");

    let bytes = fs::read(&out_flac).expect("read flac bytes");
    assert!(bytes.starts_with(b"fLaC"));
    assert_eq!(bytes[4] & 0x80, 0, "STREAMINFO must not have is_last set");
    // Block 1 is VORBIS_COMMENT (type 4), Block 2 is PICTURE (type 6, is_last=1)
    assert_eq!(bytes[42] & 0x7F, 4);
    assert!(bytes.windows(b"TITLE=FLAC Test".len()).any(|w| w == b"TITLE=FLAC Test"));
    assert!(bytes.windows(b"image/png".len()).any(|w| w == b"image/png"));

    let (info, channels) =
        crate::ingest::flac::decode_flac_file(&out_flac).expect("decode exported flac");
    assert_eq!(info.sample_rate, sr);
    assert_eq!(info.bits_per_sample, 24);
    assert!(channels[0].len() >= frames);
}

#[cfg(feature = "mp3")]
#[test]
fn mp3_export_tags_and_max_size_enforcement() {
    let dir = TempDirGuard::new("mp3_export");
    let sr = 48_000_u32;
    let duration_sec = 10.0_f32;
    let frames = (sr as f32 * duration_sec) as usize;
    let left: Vec<f32> = (0..frames)
        .map(|i| 0.35 * (2.0 * PI * 220.0 * i as f32 / sr as f32).sin())
        .collect();
    let right: Vec<f32> = (0..frames)
        .map(|i| 0.30 * (2.0 * PI * 330.0 * i as f32 / sr as f32).sin())
        .collect();

    let session = synth_stereo_session(sr, duration_sec, dir.path().join("src.wav"));
    let mut cfg = ResolvedConfig {
        flavor_name: "tube-60".to_owned(),
        flavor_engine: FlavorEngine::Tube60,
        setup_name: None,
        macros: Default::default(),
        auto_gain_target_dbfs: -18.0,
        auto_trim_mode: crate::config::AutoTrimMode::Linked,
        subsonic_hpf_hz: 35.0,
        tame_crest_threshold_db: 16.0,
        include_silent_tracks: false,
        tracks: Default::default(),
        export: Default::default(),
        metadata: crate::config::ResolvedMetadataConfig {
            title: Some("MP3 Test".to_owned()),
            artist: Some("Tester".to_owned()),
            album: Some("Tape".to_owned()),
            bpm: Some(128.0),
            comment_prefix: Some("Session 01".to_owned()),
            preserve_riff_chunks: true,
        },
        ui: Default::default(),
    };
    cfg.export.target_lufs = -14.0;
    let meta = build_export_metadata("jam_03", &session.metadata, &cfg, Some("2026-11-18"));
    let cover =
        render_cover_png(&left, &right, FlavorEngine::Tube60, -14.0).expect("render cover");

    let out_mp3 = dir.path().join("chat.mp3");
    let (bytes_len, abr) = mp3::write_mp3(
        &out_mp3,
        &left,
        &right,
        sr,
        ExportFormat::Mp3Chat,
        &meta,
        Some(&cover),
        Some(0.20), // 200 KB cap -> forces ABR below nominal 200 kbps
    )
    .expect("write size-capped mp3");

    assert!(abr.is_some());
    assert!(bytes_len <= 200_000, "mp3 exceeded 0.20 MB cap: {bytes_len}");

    let tag = id3::Tag::read_from_path(&out_mp3).expect("read ID3v2.4 tag");
    use id3::TagLike;
    assert_eq!(tag.title(), Some("MP3 Test"));
    assert_eq!(tag.artist(), Some("Tester"));
    assert_eq!(tag.album(), Some("Tape"));
    assert!(tag.pictures().next().is_some());

    // Infeasible max-size returns MaxSizeTooSmall.
    let too_small = mp3::write_mp3(
        &dir.path().join("tiny.mp3"),
        &left,
        &right,
        sr,
        ExportFormat::Mp3Light,
        &meta,
        Some(&cover),
        Some(0.01),
    )
    .unwrap_err();
    assert!(matches!(too_small, ExportError::MaxSizeTooSmall { .. }));
}

#[test]
fn aac_export_writes_m4a_and_mp4_tags_when_ffmpeg_available() {
    if aac::find_ffmpeg_executable().is_none() {
        return;
    }

    let dir = TempDirGuard::new("aac_export");
    let sr = 48_000_u32;
    let frames = sr as usize * 2;
    let left: Vec<f32> = (0..frames)
        .map(|i| 0.3 * (2.0 * PI * 220.0 * i as f32 / sr as f32).sin())
        .collect();
    let right: Vec<f32> = (0..frames)
        .map(|i| 0.25 * (2.0 * PI * 330.0 * i as f32 / sr as f32).sin())
        .collect();

    let session = synth_stereo_session(sr, 2.0, dir.path().join("src.wav"));
    let cfg = ResolvedConfig {
        flavor_name: "brit-70".to_owned(),
        flavor_engine: FlavorEngine::Brit70,
        setup_name: None,
        macros: Default::default(),
        auto_gain_target_dbfs: -18.0,
        auto_trim_mode: crate::config::AutoTrimMode::Linked,
        subsonic_hpf_hz: 35.0,
        tame_crest_threshold_db: 16.0,
        include_silent_tracks: false,
        tracks: Default::default(),
        export: Default::default(),
        metadata: crate::config::ResolvedMetadataConfig {
            title: Some("AAC Test".to_owned()),
            artist: Some("Rough/Cut".to_owned()),
            album: Some("Vault".to_owned()),
            bpm: Some(120.0),
            comment_prefix: None,
            preserve_riff_chunks: true,
        },
        ui: Default::default(),
    };
    let meta = build_export_metadata("jam_03", &session.metadata, &cfg, Some("2026-11-18"));
    let cover =
        render_cover_png(&left, &right, FlavorEngine::Brit70, -14.0).expect("render cover");

    let out_m4a = dir.path().join("master.m4a");
    let (bytes, kbps) = aac::write_aac(&out_m4a, &left, &right, sr, &meta, Some(&cover), None)
        .expect("write m4a");
    assert!(bytes > 0);
    assert_eq!(kbps, 256);

    let tag = mp4ameta::Tag::read_from_path(&out_m4a).expect("read m4a tag");
    assert_eq!(tag.title(), Some("AAC Test"));
    assert_eq!(tag.artist(), Some("Rough/Cut"));
    assert_eq!(tag.bpm(), Some(120));
    assert!(tag.artwork().is_some());
}

#[test]
fn multi_target_parallel_export_honors_lufs_ceilings_and_naming() {
    let dir = TempDirGuard::new("multi_export");
    let out_dir = dir.path().join("out");
    let session = synth_stereo_session(48_000, 3.0, dir.path().join("jam_03.wav"));

    let mut formats = vec![ExportFormat::Wav, ExportFormat::Flac];
    if cfg!(feature = "mp3") {
        formats.push(ExportFormat::Mp3Hq);
        formats.push(ExportFormat::Mp3Chat);
    }
    if aac::find_ffmpeg_executable().is_some() {
        formats.push(ExportFormat::Aac);
    }

    let store = crate::config::ConfigStore::from_dir(dir.path().join("cfg"));
    let runtime = RuntimeOverrides {
        flavor: Some("swiss-71".to_owned()),
        macros: MacroOverrides {
            drive: Some(0.5),
            glue: Some(0.5),
            tone: Some(0.0),
            width: Some(1.0),
        },
        export: crate::config::ExportOverrides {
            formats: Some(formats.clone()),
            output_mode: Some(crate::config::OutputDirectoryMode::Custom),
            output_dir: Some(out_dir.clone()),
            ..Default::default()
        },
        ..Default::default()
    };
    let resolved = store
        .resolve_effective(None, &runtime)
        .expect("resolve config");

    let mut flavor = create_flavor(resolved.flavor_engine);
    let recorded_events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let events_sink = std::sync::Arc::clone(&recorded_events);
    let report = export_session(
        &session,
        flavor.as_mut(),
        &resolved,
        &ExportOptions {
            bypass: BypassMode::Off,
            date_override: Some("2026-11-18".to_owned()),
            progress: Some(std::sync::Arc::new(move |ev| {
                events_sink.lock().unwrap().push(ev);
            })),
        },
    )
    .expect("multi-target export");

    let events = recorded_events.lock().unwrap();
    assert!(events
        .iter()
        .any(|e| e.stage == crate::progress::ProgressStage::Analysis));
    assert!(events
        .iter()
        .any(|e| e.stage == crate::progress::ProgressStage::MasterBus && e.fraction == Some(1.0)));
    assert!(events
        .iter()
        .any(|e| e.stage == crate::progress::ProgressStage::Encode && e.fraction == Some(1.0)));

    assert_eq!(report.output_dir, out_dir);
    assert_eq!(report.artifacts.len(), formats.len());

    for art in &report.artifacts {
        assert!(art.path.is_file(), "missing artifact {}", art.path.display());
        assert!(art.bytes_written > 0);
        assert!(
            (art.finalizer.final_lufs - (-14.0)).abs() <= 0.6,
            "{} LUFS out of range: {}",
            art.format,
            art.finalizer.final_lufs
        );
        let ceiling = art.format.true_peak_ceiling_dbtp();
        assert!(
            art.finalizer.final_true_peak_dbtp <= ceiling + 0.02,
            "{} TP {} exceeded ceiling {}",
            art.format,
            art.finalizer.final_true_peak_dbtp,
            ceiling
        );
        let fname = art.path.file_name().unwrap().to_str().unwrap();
        assert!(fname.starts_with("2026-11-18_jam_03_[SWISS-71]_-14LUFS"));
    }

    if cfg!(feature = "mp3") {
        assert!(out_dir
            .join("2026-11-18_jam_03_[SWISS-71]_-14LUFS_hq.mp3")
            .is_file());
        assert!(out_dir
            .join("2026-11-18_jam_03_[SWISS-71]_-14LUFS_chat.mp3")
            .is_file());
    }
}

fn extract_flac_picture_png(flac_bytes: &[u8]) -> Vec<u8> {
    assert!(flac_bytes.starts_with(b"fLaC"));
    let mut cursor = 4_usize;
    while cursor + 4 <= flac_bytes.len() {
        let header = flac_bytes[cursor];
        let is_last = (header & 0x80) != 0;
        let block_type = header & 0x7F;
        let block_len = u32::from_be_bytes([
            0,
            flac_bytes[cursor + 1],
            flac_bytes[cursor + 2],
            flac_bytes[cursor + 3],
        ]) as usize;
        cursor += 4;
        let payload = &flac_bytes[cursor..cursor + block_len];
        if block_type == 6 {
            let mut p = 4_usize; // picture type
            let mime_len = u32::from_be_bytes(payload[p..p + 4].try_into().unwrap()) as usize;
            p += 4 + mime_len;
            let desc_len = u32::from_be_bytes(payload[p..p + 4].try_into().unwrap()) as usize;
            p += 4 + desc_len + 16; // width, height, depth, colors
            let data_len = u32::from_be_bytes(payload[p..p + 4].try_into().unwrap()) as usize;
            p += 4;
            return payload[p..p + data_len].to_vec();
        }
        cursor += block_len;
        if is_last {
            break;
        }
    }
    panic!("FLAC file missing METADATA_BLOCK_PICTURE");
}

#[test]
fn bypass_exports_preserve_all_three_masters_and_label_flac_tags() {
    let dir = TempDirGuard::new("bypass_exports");
    let session = synth_stereo_session(48_000, 1.0, dir.path().join("jam_03.wav"));
    let store = crate::config::ConfigStore::from_dir(dir.path().join("cfg"));
    let mut config = store
        .resolve_effective(None, &RuntimeOverrides::default())
        .expect("resolve export config");
    config.flavor_engine = FlavorEngine::Swiss71;
    config.export.formats = vec![ExportFormat::Flac];
    config.export.embed_cover_art = true;
    config.export.target_lufs = -14.0;
    config.metadata.comment_prefix = Some("Live take".to_owned());

    let mut originals = Vec::new();
    for (bypass, suffix, badge) in [
        (BypassMode::Off, "[SWISS-71]_-14LUFS", config.flavor_engine.display_name()),
        (BypassMode::Matched, "[MATCH]_-14LUFS", "MATCH"),
        (BypassMode::Raw, "[RAW]", "RAW"),
    ] {
        let mut flavor = create_flavor(config.flavor_engine);
        let report = export_session(
            &session,
            flavor.as_mut(),
            &config,
            &ExportOptions {
                bypass,
                date_override: Some("2026-11-18".to_owned()),
                progress: None,
            },
        )
        .expect("export FLAC");
        let artifact = &report.artifacts[0];
        assert_eq!(
            artifact.path,
            report.output_dir.join(format!("2026-11-18_jam_03_{suffix}.flac"))
        );
        let bytes = fs::read(&artifact.path).unwrap();
        let comment = format!("COMMENT=Live take | Rough/Cut [{badge}]");
        assert!(bytes.windows(comment.len()).any(|w| w == comment.as_bytes()));
        if bypass.is_bypassed() {
            assert!(!bytes.windows(6).any(|w| w == b"DRIVE="));
        }
        if bypass == BypassMode::Raw {
            assert_eq!(report.auto_calibrate_gain_db, 0.0);
            assert_eq!(artifact.finalizer.norm_gain_db, 0.0);
            assert!(artifact.finalizer.final_true_peak_dbtp <= -0.98);
        }
        let png = extract_flac_picture_png(&bytes);
        let mut reader = png::Decoder::new(io::Cursor::new(png)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut pixels).unwrap();
        // Only a drawn LUFS chip has bright text above the waveform on the right.
        let has_target = pixels
            .chunks(500 * 4)
            .take(100)
            .any(|row| row[250 * 4..].iter().step_by(4).any(|&red| red > 128));
        assert_eq!(has_target, bypass != BypassMode::Raw);
        originals.push((artifact.path.clone(), bytes));
    }
    for (path, bytes) in originals {
        assert!(fs::read(path).unwrap() == bytes, "earlier master overwritten");
    }
}

#[test]
fn bypass_labels_preserve_mp3_suffixes_and_only_show_applied_targets() {
    use metadata::{filename_for_label, ExportLabel};
    for (label, tag, chip) in [
        (ExportLabel::Match(-13.5), "[MATCH]_-13.5LUFS", Some("-13.5 LUFS")),
        (ExportLabel::Raw, "[RAW]", None),
    ] {
        assert_eq!(label.lufs_label(" ").as_deref(), chip);
        for (format, suffix) in [
            (ExportFormat::Mp3Hq, "hq"),
            (ExportFormat::Mp3Chat, "chat"),
            (ExportFormat::Mp3Light, "light"),
        ] {
            assert_eq!(
                filename_for_label("2026-11-18", "jam", label, format, true),
                format!("2026-11-18_jam_{tag}_{suffix}.mp3")
            );
        }
    }
}

#[test]
fn export_session_owned_matches_borrowed_and_cover_reflects_finalized_audio() {
    let dir = TempDirGuard::new("owned_and_cover");
    let borrowed_dir = dir.path().join("borrowed");
    let owned_dir = dir.path().join("owned");

    let sr = 48_000_u32;
    let lead_sil = sr as usize * 2; // 2.0s leading silence
    let active = sr as usize * 2; // 2.0s active quiet (-30 dBFS) signal
    let trail_sil = sr as usize * 2; // 2.0s trailing silence
    let total = lead_sil + active + trail_sil;
    let amp = 10.0_f32.powf(-30.0 / 20.0); // ~0.0316 (-30 dBFS)

    let mut left = vec![0.0_f32; total];
    let mut right = vec![0.0_f32; total];
    for i in 0..active {
        let t = i as f32 / sr as f32;
        left[lead_sil + i] = amp * (2.0 * PI * 220.0 * t).sin();
        right[lead_sil + i] = amp * (2.0 * PI * 330.0 * t).sin();
    }

    let session = MultitrackSession {
        source_path: dir.path().join("quiet_session.wav"),
        source_kind: SourceKind::WavFile,
        name: "quiet_01".to_owned(),
        metadata: SessionMetadata {
            sample_rate: sr,
            bit_depth: 24,
            num_frames: total,
            bpm_acid: None,
            bpm_detected: None,
            bwf: None,
            cue_markers: Vec::new(),
            raw_riff_chunks: Vec::new(),
        },
        tracks: vec![StemTrack {
            track_index: 1,
            source_channels: (1, 2),
            name: "Quiet Mix".to_owned(),
            audio: StemChannels::Stereo([left.clone(), right.clone()]),
            is_silent: false,
        }],
    };

    let store = crate::config::ConfigStore::from_dir(dir.path().join("cfg"));
    let make_cfg = |out_dir: PathBuf| {
        store
            .resolve_effective(
                None,
                &RuntimeOverrides {
                    flavor: Some("swiss-71".to_owned()),
                    export: crate::config::ExportOverrides {
                        formats: Some(vec![ExportFormat::Wav, ExportFormat::Flac]),
                        output_mode: Some(crate::config::OutputDirectoryMode::Custom),
                        output_dir: Some(out_dir),
                        trim_silence: Some(true),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .expect("resolve config")
    };
    let cfg_borrowed = make_cfg(borrowed_dir);
    let cfg_owned = make_cfg(owned_dir);

    let opts = ExportOptions {
        bypass: BypassMode::Off,
        date_override: Some("2026-11-18".to_owned()),
        progress: None,
    };

    let mut flavor_borrowed = create_flavor(cfg_borrowed.flavor_engine);
    let report_borrowed =
        export_session(&session, flavor_borrowed.as_mut(), &cfg_borrowed, &opts)
            .expect("borrowed export_session");

    let mut flavor_owned = create_flavor(cfg_owned.flavor_engine);
    let report_owned = export_session_owned(session.clone(), flavor_owned.as_mut(), &cfg_owned, &opts)
        .expect("owned export_session_owned");

    assert_eq!(report_owned.analysis, report_borrowed.analysis);
    assert_eq!(report_owned.sum_metrics, report_borrowed.sum_metrics);
    assert_eq!(
        report_owned.auto_calibrate_gain_db,
        report_borrowed.auto_calibrate_gain_db
    );
    assert_eq!(report_owned.max_flavor_gr_db, report_borrowed.max_flavor_gr_db);
    assert_eq!(report_owned.avg_flavor_gr_db, report_borrowed.avg_flavor_gr_db);
    assert_eq!(report_owned.artifacts.len(), report_borrowed.artifacts.len());

    for (owned_art, borrowed_art) in report_owned
        .artifacts
        .iter()
        .zip(report_borrowed.artifacts.iter())
    {
        assert_eq!(owned_art.format, borrowed_art.format);
        assert_eq!(owned_art.bytes_written, borrowed_art.bytes_written);
        assert_eq!(
            owned_art.trimmed_leading_frames,
            borrowed_art.trimmed_leading_frames
        );
        assert_eq!(owned_art.final_frames, borrowed_art.final_frames);
        assert_eq!(owned_art.finalizer, borrowed_art.finalizer);
        assert_eq!(owned_art.bitrate_kbps, borrowed_art.bitrate_kbps);
        assert_eq!(
            fs::read(&owned_art.path).expect("read owned artifact"),
            fs::read(&borrowed_art.path).expect("read borrowed artifact"),
            "artifact bytes mismatch for {}",
            owned_art.format
        );
    }

    // Verify cover art was generated from trimmed + normalized audio rather than raw/untrimmed audio.
    let flac_art = report_owned
        .artifacts
        .iter()
        .find(|a| a.format == ExportFormat::Flac)
        .expect("flac artifact present");
    assert!(
        flac_art.trimmed_leading_frames > 0,
        "expected leading silence to be trimmed"
    );
    assert!(flac_art.final_frames < total);

    let embedded_cover =
        extract_flac_picture_png(&fs::read(&flac_art.path).expect("read exported flac"));
    let raw_untrimmed_cover = render_cover_png(
        &left,
        &right,
        cfg_owned.flavor_engine,
        cfg_owned.export.target_lufs,
    )
    .expect("render raw untrimmed cover");
    assert_ne!(
        embedded_cover, raw_untrimmed_cover,
        "exported cover should reflect finalized audio rather than raw quiet untrimmed input"
    );

    let pipeline_opts = PipelineOptions::from_resolved_config(
        &cfg_owned,
        cfg_owned.export.lossless_true_peak_dbtp,
    );
    let prepared = crate::dsp::prepare_session(&session, &pipeline_opts).expect("prepare");
    let mut flavor_bus = create_flavor(cfg_owned.flavor_engine);
    let bus = crate::dsp::render_master_bus(&prepared, flavor_bus.as_mut(), &pipeline_opts)
        .expect("render bus");
    let bus_unfinalized_cover = render_cover_png(
        &bus.left,
        &bus.right,
        cfg_owned.flavor_engine,
        cfg_owned.export.target_lufs,
    )
    .expect("render unfinalized bus cover");
    assert_ne!(
        embedded_cover, bus_unfinalized_cover,
        "exported cover should differ from un-normalized/untrimmed master bus cover"
    );
}

#[test]
fn export_session_with_analysis_matches_owned_bit_for_bit() {
    let dir = TempDirGuard::new("with_analysis_parity");
    let sr = 48_000u32;
    let frames = (sr as f32 * 0.8) as usize;

    let mono_stem: Vec<f32> = (0..frames)
        .map(|i| {
            let t = i as f32 / sr as f32;
            0.30 * (2.0 * PI * 110.0 * t).sin() + 0.15 * (2.0 * PI * 440.0 * t).sin()
        })
        .collect();
    let stereo_l: Vec<f32> = (0..frames)
        .map(|i| 0.25 * (2.0 * PI * 330.0 * i as f32 / sr as f32).sin())
        .collect();
    let stereo_r: Vec<f32> = (0..frames)
        .map(|i| 0.25 * (2.0 * PI * 550.0 * i as f32 / sr as f32).sin())
        .collect();

    let session = MultitrackSession {
        source_path: dir.path().join("multi.tp7"),
        source_kind: SourceKind::Tp7Bundle,
        name: "multi_parity".to_owned(),
        metadata: SessionMetadata {
            sample_rate: sr,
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
                audio: StemChannels::Mono(mono_stem),
                is_silent: false,
            },
            StemTrack {
                track_index: 2,
                source_channels: (2, 3),
                name: "Keys".to_owned(),
                audio: StemChannels::Stereo([stereo_l, stereo_r]),
                is_silent: false,
            },
        ],
    };

    let store = crate::config::ConfigStore::from_dir(dir.path().join("cfg"));
    let make_cfg = |out_dir: PathBuf| {
        store
            .resolve_effective(
                None,
                &RuntimeOverrides {
                    flavor: Some("brit-70".to_owned()),
                    export: crate::config::ExportOverrides {
                        formats: Some(vec![ExportFormat::Wav, ExportFormat::Flac]),
                        output_mode: Some(crate::config::OutputDirectoryMode::Custom),
                        output_dir: Some(out_dir),
                        trim_silence: Some(false),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .expect("resolve config")
    };
    let cfg_reused = make_cfg(dir.path().join("reused"));
    let cfg_owned = make_cfg(dir.path().join("owned"));

    let analysis = crate::dsp::analyze_session(
        &session,
        cfg_reused.auto_gain_target_dbfs,
        cfg_reused.tame_crest_threshold_db,
    );

    let opts = ExportOptions {
        bypass: BypassMode::Off,
        date_override: Some("2026-11-18".to_owned()),
        progress: None,
    };

    let mut flavor_reused = create_flavor(cfg_reused.flavor_engine);
    let report_reused = export_session_with_analysis(
        &session,
        Some(&analysis),
        flavor_reused.as_mut(),
        &cfg_reused,
        &opts,
    )
    .expect("export_session_with_analysis");

    let mut flavor_owned = create_flavor(cfg_owned.flavor_engine);
    let report_owned = export_session_owned(session, flavor_owned.as_mut(), &cfg_owned, &opts)
        .expect("export_session_owned");

    assert_eq!(report_reused.analysis, report_owned.analysis);
    assert_eq!(report_reused.sum_metrics, report_owned.sum_metrics);
    assert_eq!(
        report_reused.auto_calibrate_gain_db,
        report_owned.auto_calibrate_gain_db
    );
    assert_eq!(report_reused.max_flavor_gr_db, report_owned.max_flavor_gr_db);
    assert_eq!(report_reused.avg_flavor_gr_db, report_owned.avg_flavor_gr_db);
    assert_eq!(report_reused.artifacts.len(), report_owned.artifacts.len());

    for (reused_art, owned_art) in report_reused
        .artifacts
        .iter()
        .zip(report_owned.artifacts.iter())
    {
        assert_eq!(reused_art.format, owned_art.format);
        assert_eq!(reused_art.bytes_written, owned_art.bytes_written);
        assert_eq!(reused_art.final_frames, owned_art.final_frames);
        assert_eq!(reused_art.finalizer, owned_art.finalizer);
        assert_eq!(
            fs::read(&reused_art.path).expect("read reused artifact"),
            fs::read(&owned_art.path).expect("read owned artifact"),
            "artifact bytes mismatch for {}",
            reused_art.format
        );
    }
}

#[test]
fn export_stream_with_analysis_matches_export_session_with_analysis() {
    use crate::config::RuntimeOverrides;
    use crate::ingest::{load_session, open_stream, IngestOptions};

    let tmp = TempDirGuard::new("stream_export_parity");
    let store = crate::config::ConfigStore::from_dir(tmp.path().join("cfg"));
    let out_mem = tmp.path().join("mem");
    let out_stream = tmp.path().join("stream");
    fs::create_dir_all(&out_mem).unwrap();
    fs::create_dir_all(&out_stream).unwrap();

    // Write a 2-channel stereo 24-bit WAV fixture (1.0 s at 48 kHz).
    let sr = 48_000_u32;
    let frames = 48_000_usize;
    let wav_path = tmp.path().join("jam.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: sr,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    {
        let mut writer = hound::WavWriter::create(&wav_path, spec).unwrap();
        for i in 0..frames {
            let t = i as f32 / sr as f32;
            let l = (0.3 * (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 8_388_607.0) as i32;
            let r = (0.25 * (2.0 * std::f32::consts::PI * 330.0 * t).sin() * 8_388_607.0) as i32;
            writer.write_sample(l).unwrap();
            writer.write_sample(r).unwrap();
        }
        writer.finalize().unwrap();
    }

    let ingest_opts = IngestOptions::default();
    let session = load_session(&wav_path, &ingest_opts).expect("load wav");
    let analysis = crate::dsp::analyze_session(&session, -18.0, 16.0);

    let make_cfg = |out_dir: PathBuf| {
        store
            .resolve_effective(
                None,
                &RuntimeOverrides {
                    flavor: Some("swiss-71".to_owned()),
                    export: crate::config::ExportOverrides {
                        formats: Some(vec![ExportFormat::Wav, ExportFormat::Flac]),
                        output_mode: Some(crate::config::OutputDirectoryMode::Custom),
                        output_dir: Some(out_dir),
                        trim_silence: Some(false),
                        embed_cover_art: Some(false),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .expect("resolve config")
    };
    let cfg_mem = make_cfg(out_mem);
    let cfg_stream = make_cfg(out_stream);

    let opts = ExportOptions {
        bypass: BypassMode::Off,
        date_override: Some("2026-12-19".to_owned()),
        progress: None,
    };

    let mut flavor_mem = create_flavor(cfg_mem.flavor_engine);
    let report_mem = export_session_with_analysis(
        &session,
        Some(&analysis),
        flavor_mem.as_mut(),
        &cfg_mem,
        &opts,
    )
    .expect("export_session_with_analysis");

    let mut reader = open_stream(&wav_path, &ingest_opts).expect("open_stream");
    let mut flavor_stream = create_flavor(cfg_stream.flavor_engine);
    let report_stream = export_stream_with_analysis(
        &mut *reader,
        &analysis,
        flavor_stream.as_mut(),
        &cfg_stream,
        &opts,
    )
    .expect("export_stream_with_analysis");

    assert_eq!(report_mem.sum_metrics, report_stream.sum_metrics);
    assert_eq!(
        report_mem.auto_calibrate_gain_db,
        report_stream.auto_calibrate_gain_db
    );
    assert_eq!(report_mem.artifacts.len(), report_stream.artifacts.len());
    for (m, s) in report_mem.artifacts.iter().zip(report_stream.artifacts.iter()) {
        assert_eq!(m.format, s.format);
        assert_eq!(m.final_frames, s.final_frames);
        assert_eq!(m.bytes_written, s.bytes_written);
        assert!((m.finalizer.final_lufs - s.finalizer.final_lufs).abs() < 0.01);
        assert!((m.finalizer.final_true_peak_dbtp - s.finalizer.final_true_peak_dbtp).abs() < 0.01);
    }
}
