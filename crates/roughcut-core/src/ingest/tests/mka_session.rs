use super::mka::*;
use super::*;

// ---------------------------------------------------------------------------
// StlipSeven Session Archive (.mka with session.json, v1..v3) Tests
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TestSessionMkaTrack<'a> {
    track_number: u64,
    track_uid: Option<u64>,
    name: &'a str,
    codec_id: &'a str,
    sample_rate: f64,
    channels: u64,
    bit_depth: Option<u64>,
}

fn build_session_mka_tracks(tracks: &[TestSessionMkaTrack<'_>]) -> Vec<u8> {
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
        if let Some(uid) = t.track_uid {
            entry.extend_from_slice(&ebml_uint(0x73C5, uid));
        }
        entry.extend_from_slice(&ebml_uint(0x83, 2)); // TrackType = audio
        entry.extend_from_slice(&ebml_elem(0x536E, t.name.as_bytes()));
        entry.extend_from_slice(&ebml_elem(0x86, t.codec_id.as_bytes()));
        entry.extend_from_slice(&ebml_elem(0xE1, &audio));
        body.extend_from_slice(&ebml_elem(0xAE, &entry));
    }
    ebml_elem(0x1654_AE6B, &body)
}

fn build_mka_multi_attachments(attachments: &[(&str, &str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for &(name, mime, data) in attachments {
        let mut af = Vec::new();
        af.extend_from_slice(&ebml_elem(0x466E, name.as_bytes()));
        if !mime.is_empty() {
            af.extend_from_slice(&ebml_elem(0x4660, mime.as_bytes()));
        }
        af.extend_from_slice(&ebml_elem(0x465C, data));
        body.extend_from_slice(&ebml_elem(0x61A7, &af));
    }
    ebml_elem(0x1941_A469, &body)
}

fn build_session_mka_file(
    tracks: Option<&[TestSessionMkaTrack<'_>]>,
    attachments: &[(&str, &str, &[u8])],
    cluster_children: &[Vec<u8>],
) -> Vec<u8> {
    let mut out = build_ebml_header("matroska");
    let mut seg = Vec::new();
    if let Some(ts) = tracks {
        seg.extend_from_slice(&build_session_mka_tracks(ts));
    }
    if !attachments.is_empty() {
        seg.extend_from_slice(&build_mka_multi_attachments(attachments));
    }
    if !cluster_children.is_empty() {
        let mut cluster = Vec::new();
        cluster.extend_from_slice(&ebml_uint(0xE7, 0));
        for child in cluster_children {
            cluster.extend_from_slice(child);
        }
        seg.extend_from_slice(&ebml_elem(0x1F43_B675, &cluster));
    }
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    crate::ingest::mka_session::encode_lower_hex(&digest)
}

fn encode_pcm24_interleaved(channels: &[&[i32]]) -> Vec<u8> {
    let frames = channels[0].len();
    let mut out = Vec::with_capacity(frames * channels.len() * 3);
    for f in 0..frames {
        for ch in channels {
            let b = ch[f].to_le_bytes();
            out.extend_from_slice(&b[..3]);
        }
    }
    out
}

fn encode_pcm16_interleaved(channels: &[&[i16]]) -> Vec<u8> {
    let frames = channels[0].len();
    let mut out = Vec::with_capacity(frames * channels.len() * 2);
    for f in 0..frames {
        for ch in channels {
            out.extend_from_slice(&ch[f].to_le_bytes());
        }
    }
    out
}

fn wrap_riff_chunk(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn mka_session_v3_probe_is_header_only_maps_by_uid_and_extracts_metadata() {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

    let dir = TempDirGuard::new("mka_session_probe");
    let mka_path = dir.path().join("x8_live_session.mka");

    // Build raw RIFF chunks (`bext` with UMID + coding history, `acid`, `cue ` + `LIST/adtl`).
    let mut bext_payload = build_bext_chunk("Field session", "Tascam X8", 96_000);
    // Upgrade to bext v1 with non-zero UMID (bytes 348..412) and coding history (602..).
    bext_payload[346..348].copy_from_slice(&1u16.to_le_bytes());
    bext_payload[348] = 0xAA;
    bext_payload[411] = 0x55;
    bext_payload.extend_from_slice(b"A=PCM,F=48000,W=24,M=mono\r\n");

    let (cue_payload, list_payload) = build_cue_and_adtl(&[(1, 12_000, "Intro")]);
    let raw_bext = wrap_riff_chunk(b"bext", &bext_payload);
    let raw_acid = wrap_riff_chunk(b"acid", &build_acid_chunk(126.0));
    let raw_cue = wrap_riff_chunk(b"cue ", &cue_payload);
    let raw_list = wrap_riff_chunk(b"LIST", &list_payload);

    let dummy_hash = sha256_hex(&[0u8; 12]);
    let session_json = serde_json::json!({
        "schema": "stlipseven.session-archive",
        "schema_version": 3,
        "project_id": "20261228_FieldJam",
        "sample_rate": 48_000,
        "bit_depth": 24,
        "frame_count": 4,
        "sample_format": "pcm",
        "metadata_limit_bytes": 262_144,
        "alignment": {
            "strategy": "common-timeline-zero",
            "bwf_time_reference_samples": 96_000
        },
        "analysis": {
            "threshold_db": -60.0,
            "tempo_track": "trk-01",
            "tempo_track_selection": "auto",
            "bpm": 125.5,
            "bpm_confidence": 0.91,
            "key_root": "D",
            "key_scale": "minor",
            "key_confidence": 0.77
        },
        "tracks": [
            {
                "track_id": "trk-01",
                "logical_name": "Track 1 (Kick)",
                "role": "track",
                "track_numbers": [1],
                "layout": "mono",
                "channels": 1,
                "sample_rate": 48_000,
                "bit_depth": 24,
                "sample_format": "pcm",
                "frame_count": 4,
                "payload_sha256": dummy_hash,
                "source_filename": "JAM_1.WAV",
                "container_track_uid": 9001,
                "container_track_number": 2,
                "bwf_time_reference": 96_000,
                "bwf_originator": "Tascam X8",
                "metadata": {
                    "raw": {
                        "bext": [B64.encode(&raw_bext)],
                        "acid": [B64.encode(&raw_acid)],
                        "cue": [B64.encode(&raw_cue)],
                        "list": [B64.encode(&raw_list)]
                    },
                    "bext": null,
                    "cue_markers": [],
                    "acid": null
                },
                "analysis": {
                    "peak_db": -6.5,
                    "rms_db": -18.2,
                    "is_digital_zero": false
                }
            },
            {
                "track_id": "trk-02",
                "logical_name": "Track 3-4 (Keys)",
                "role": "track",
                "track_numbers": [3, 4],
                "layout": "stereo",
                "channels": 2,
                "sample_rate": 48_000,
                "bit_depth": 24,
                "sample_format": "pcm",
                "frame_count": 4,
                "payload_sha256": dummy_hash,
                "source_filename": "JAM_3-4.WAV",
                "container_track_uid": 9002,
                "container_track_number": 1,
                "bwf_time_reference": 96_000,
                "bwf_originator": "Tascam X8",
                "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null },
                "analysis": {
                    "peak_db": null,
                    "rms_db": null,
                    "is_digital_zero": true
                }
            }
        ]
    });
    let session_bytes = serde_json::to_vec(&session_json).unwrap();

    // Put container tracks in REVERSED order with deliberately misleading Names to prove
    // matching uses TrackUID exclusively.
    let container_tracks = [
        TestSessionMkaTrack {
            track_number: 1,
            track_uid: Some(9002),
            name: "WRONG_NAME_KICK",
            codec_id: "A_PCM/INT/LIT",
            sample_rate: 48_000.0,
            channels: 2,
            bit_depth: Some(24),
        },
        TestSessionMkaTrack {
            track_number: 2,
            track_uid: Some(9001),
            name: "WRONG_NAME_KEYS",
            codec_id: "A_PCM/INT/LIT",
            sample_rate: 48_000.0,
            channels: 1,
            bit_depth: Some(24),
        },
    ];

    // Append a malformed/corrupt Cluster after Attachments to prove probe_session() is header-only.
    let mut mka = build_session_mka_file(
        Some(&container_tracks),
        &[("session.json", "application/json", &session_bytes)],
        &[vec![0xFF, 0xFF, 0xFF]],
    );
    mka.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    fs::write(&mka_path, &mka).unwrap();

    let probed = crate::ingest::probe_session(&mka_path, &IngestOptions::default())
        .expect("header-only session probe");
    assert_eq!(probed.source_kind, SourceKind::MkaArchive);
    assert_eq!(probed.name, "20261228_FieldJam");
    assert_eq!(probed.metadata.sample_rate, 48_000);
    assert_eq!(probed.metadata.bit_depth, 24);
    assert_eq!(probed.metadata.num_frames, 4);
    assert_eq!(probed.metadata.bpm_acid, Some(126.0));
    assert_eq!(probed.metadata.bpm_detected, Some(125.5));
    let bwf = probed.metadata.bwf.as_ref().expect("bwf parsed from raw");
    assert_eq!(bwf.originator, "Tascam X8");
    assert_eq!(bwf.time_reference_samples, 96_000);
    assert_eq!(bwf.version, 1);
    assert!(bwf.umid.is_some());
    assert!(bwf.coding_history.contains("A=PCM"));
    assert_eq!(probed.metadata.cue_markers.len(), 1);
    assert_eq!(probed.metadata.cue_markers[0].label, "Intro");
    assert_eq!(probed.metadata.raw_riff_chunks.len(), 4);

    // Default include_silent = false filters out digital-zero track 2.
    assert_eq!(probed.tracks.len(), 1);
    assert_eq!(probed.tracks[0].track_index, 1);
    assert_eq!(probed.tracks[0].source_channels, (1, 1));
    assert_eq!(probed.tracks[0].name, "Track 1 (Kick)");
    assert!(!probed.tracks[0].is_stereo);
    assert_eq!(probed.tracks[0].is_silent, Some(false));
    assert_eq!(probed.tracks[0].peak_dbfs, Some(-6.5));

    let probed_all = crate::ingest::probe_session(
        &mka_path,
        &IngestOptions {
            include_silent: true,
            ..IngestOptions::default()
        },
    )
    .expect("probe include_silent");
    assert_eq!(probed_all.tracks.len(), 2);
    assert!(probed_all.tracks[1].is_stereo);
    assert_eq!(probed_all.tracks[1].source_channels, (3, 4));
    assert_eq!(probed_all.tracks[1].is_silent, Some(true));
}

#[test]
fn mka_session_v3_load_mixed_mono_stereo_16bit_and_24bit_verifies_sha256() {
    let dir = TempDirGuard::new("mka_session_load");

    // 1. 24-bit mixed mono + stereo + digital-zero mono, with reversed container order & TrackUID join.
    let mono_samples: [i32; 4] = [2_097_152, -2_097_152, 4_194_304, -4_194_304]; // +/-0.25, +/-0.5
    let stereo_l: [i32; 4] = [1_048_576, 2_097_152, 3_145_728, 4_194_304];
    let stereo_r: [i32; 4] = [-1_048_576, -2_097_152, -3_145_728, -4_194_304];
    let zero_mono: [i32; 4] = [0, 0, 0, 0];

    let mono_pcm = encode_pcm24_interleaved(&[&mono_samples]);
    let stereo_pcm = encode_pcm24_interleaved(&[&stereo_l, &stereo_r]);
    let zero_pcm = encode_pcm24_interleaved(&[&zero_mono]);

    let manifest = serde_json::json!({
        "schema": "stlipseven.session-archive",
        "schema_version": 3,
        "project_id": "StudioTake24",
        "sample_rate": 48_000,
        "bit_depth": 24,
        "frame_count": 4,
        "sample_format": "pcm",
        "metadata_limit_bytes": 262_144,
        "alignment": {
            "strategy": "common-timeline-zero",
            "bwf_time_reference_samples": 48_000
        },
        "analysis": {
            "threshold_db": -60.0,
            "tempo_track": "mono-1",
            "tempo_track_selection": "auto",
            "bpm": 120.0,
            "bpm_confidence": 0.85,
            "key_root": null,
            "key_scale": null,
            "key_confidence": 0.0
        },
        "tracks": [
            {
                "track_id": "mono-1",
                "logical_name": "Track 1 (Vocal)",
                "role": "track",
                "track_numbers": [1],
                "layout": "mono",
                "channels": 1,
                "sample_rate": 48_000,
                "bit_depth": 24,
                "sample_format": "pcm",
                "frame_count": 4,
                "payload_sha256": sha256_hex(&mono_pcm),
                "source_filename": "TAKE_1.WAV",
                "container_track_uid": 1001,
                "container_track_number": 3,
                "bwf_time_reference": 48_000,
                "bwf_originator": "X8",
                "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null },
                "analysis": { "peak_db": -6.0, "rms_db": -12.0, "is_digital_zero": false }
            },
            {
                "track_id": "stereo-23",
                "logical_name": "Track 2-3 (OH)",
                "role": "track",
                "track_numbers": [2, 3],
                "layout": "stereo",
                "channels": 2,
                "sample_rate": 48_000,
                "bit_depth": 24,
                "sample_format": "pcm",
                "frame_count": 4,
                "payload_sha256": sha256_hex(&stereo_pcm),
                "source_filename": "TAKE_2-3.WAV",
                "container_track_uid": 1002,
                "container_track_number": 1,
                "bwf_time_reference": 48_000,
                "bwf_originator": "X8",
                "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null },
                "analysis": { "peak_db": -6.0, "rms_db": -11.0, "is_digital_zero": false }
            },
            {
                "track_id": "silent-4",
                "logical_name": "Track 4 (Unused)",
                "role": "track",
                "track_numbers": [4],
                "layout": "mono",
                "channels": 1,
                "sample_rate": 48_000,
                "bit_depth": 24,
                "sample_format": "pcm",
                "frame_count": 4,
                "payload_sha256": sha256_hex(&zero_pcm),
                "source_filename": "TAKE_4.WAV",
                "container_track_uid": 1003,
                "container_track_number": 2,
                "bwf_time_reference": 48_000,
                "bwf_originator": "X8",
                "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null },
                "analysis": { "peak_db": null, "rms_db": null, "is_digital_zero": true }
            }
        ]
    });

    let container_tracks = [
        TestSessionMkaTrack {
            track_number: 1,
            track_uid: Some(1002),
            name: "ignored-a",
            codec_id: "A_PCM/INT/LIT",
            sample_rate: 48_000.0,
            channels: 2,
            bit_depth: Some(24),
        },
        TestSessionMkaTrack {
            track_number: 2,
            track_uid: Some(1003),
            name: "ignored-b",
            codec_id: "A_PCM/INT/LIT",
            sample_rate: 48_000.0,
            channels: 1,
            bit_depth: Some(24),
        },
        TestSessionMkaTrack {
            track_number: 3,
            track_uid: Some(1001),
            name: "ignored-c",
            codec_id: "A_PCM/INT/LIT",
            sample_rate: 48_000.0,
            channels: 1,
            bit_depth: Some(24),
        },
    ];

    // Split mono track across two SimpleBlocks to verify streaming SHA-256 across multiple blocks.
    let mka_path = dir.path().join("take24.mka");
    let mka_bytes = build_session_mka_file(
        Some(&container_tracks),
        &[(
            "session.json",
            "application/json",
            &serde_json::to_vec(&manifest).unwrap(),
        )],
        &[
            ebml_elem(0xA3, &build_block_payload(3, 0, &[&mono_pcm[..6]])),
            ebml_elem(0xA3, &build_block_payload(1, 0, &[&stereo_pcm])),
            ebml_elem(0xA3, &build_block_payload(2, 0, &[&zero_pcm])),
            ebml_elem(0xA3, &build_block_payload(3, 0, &[&mono_pcm[6..]])),
        ],
    );
    fs::write(&mka_path, &mka_bytes).unwrap();

    let sess = load_session(&mka_path, &IngestOptions::default()).expect("load 24-bit session");
    assert_eq!(sess.name, "StudioTake24");
    assert_eq!(sess.tracks.len(), 2);
    // Track 1 MUST stay Mono (never duplicated to Stereo).
    match &sess.tracks[0].audio {
        StemChannels::Mono(ch) => {
            assert_eq!(ch.len(), 4);
            assert!((ch[0] - 0.25).abs() < 1e-6);
            assert!((ch[2] - 0.5).abs() < 1e-6);
        }
        StemChannels::Stereo(_) => panic!("mono session track must not be duplicated to stereo"),
    }
    // Track 2 MUST stay Stereo with exact L/R samples.
    match &sess.tracks[1].audio {
        StemChannels::Stereo([l, r]) => {
            assert_eq!(l.len(), 4);
            assert!((l[3] - 0.5).abs() < 1e-6);
            assert!((r[3] + 0.5).abs() < 1e-6);
        }
        StemChannels::Mono(_) => panic!("stereo session track expected"),
    }

    // With include_silent = true, all 3 tracks load.
    let sess_all = load_session(
        &mka_path,
        &IngestOptions {
            include_silent: true,
            ..IngestOptions::default()
        },
    )
    .expect("load include_silent");
    assert_eq!(sess_all.tracks.len(), 3);
    assert!(sess_all.tracks[2].is_silent);

    // Verify open_stream() works identically.
    let mut reader = open_stream(&mka_path, &IngestOptions::default()).expect("open_stream");
    let streamed = collect_stream_tracks(&mut *reader, 2);
    assert_tracks_bit_exact(&sess.tracks, &streamed, "mka_session_24");

    // 2. 16-bit mono round-trip.
    let s16: [i16; 4] = [16_384, -16_384, 8_192, -8_192];
    let pcm16 = encode_pcm16_interleaved(&[&s16]);
    let manifest16 = serde_json::json!({
        "schema": "stlipseven.session-archive",
        "schema_version": 3,
        "project_id": "Take16",
        "sample_rate": 44_100,
        "bit_depth": 16,
        "frame_count": 4,
        "sample_format": "pcm",
        "alignment": { "strategy": "common-timeline-zero", "bwf_time_reference_samples": 0 },
        "analysis": {
            "threshold_db": -60.0,
            "tempo_track": null,
            "tempo_track_selection": null,
            "bpm": null,
            "bpm_confidence": 0.0,
            "key_root": null,
            "key_scale": null,
            "key_confidence": 0.0
        },
        "tracks": [{
            "track_id": "m1",
            "logical_name": "Mono 16",
            "role": "track",
            "track_numbers": [1],
            "layout": "mono",
            "channels": 1,
            "sample_rate": 44_100,
            "bit_depth": 16,
            "sample_format": "pcm",
            "frame_count": 4,
            "payload_sha256": sha256_hex(&pcm16),
            "source_filename": "M1.WAV",
            "container_track_uid": 55,
            "container_track_number": 1,
            "bwf_time_reference": 0,
            "bwf_originator": null,
            "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null },
            "analysis": { "peak_db": -6.0, "rms_db": -9.0, "is_digital_zero": false }
        }]
    });
    let mka16_path = dir.path().join("take16.mka");
    let mka16 = build_session_mka_file(
        Some(&[TestSessionMkaTrack {
            track_number: 1,
            track_uid: Some(55),
            name: "m1",
            codec_id: "A_PCM/INT/LIT",
            sample_rate: 44_100.0,
            channels: 1,
            bit_depth: Some(16),
        }]),
        &[(
            "session.json",
            "application/json",
            &serde_json::to_vec(&manifest16).unwrap(),
        )],
        &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&pcm16]))],
    );
    fs::write(&mka16_path, &mka16).unwrap();
    let sess16 = load_session(&mka16_path, &IngestOptions::default()).expect("load 16-bit");
    match &sess16.tracks[0].audio {
        StemChannels::Mono(ch) => {
            assert!((ch[0] - 0.5).abs() < 1e-4);
            assert!((ch[2] - 0.25).abs() < 1e-4);
        }
        StemChannels::Stereo(_) => panic!("expected mono 16-bit"),
    }
}

#[test]
fn mka_session_v1_and_v2_common_start_override_and_all_silent_v3() {
    let dir = TempDirGuard::new("mka_session_v1_v2");
    let active_pcm = encode_pcm16_interleaved(&[&[16_384i16, -16_384, 16_384, -16_384]]);
    let silent_pcm = encode_pcm16_interleaved(&[&[0i16, 0, 0, 0]]);

    // 1. Schema v1 (no analysis block, integer bwf_time_reference_samples).
    let v1_manifest = serde_json::json!({
        "schema": "stlipseven.session-archive",
        "schema_version": 1,
        "project_id": "LegacyV1",
        "sample_rate": 48_000,
        "bit_depth": 16,
        "frame_count": 4,
        "sample_format": "pcm",
        "alignment": {
            "strategy": "common-timeline-zero",
            "bwf_time_reference_samples": 12_345
        },
        "tracks": [
            {
                "track_id": "t1",
                "logical_name": "Active",
                "track_numbers": [1],
                "layout": "mono",
                "channels": 1,
                "sample_rate": 48_000,
                "bit_depth": 16,
                "sample_format": "pcm",
                "frame_count": 4,
                "payload_sha256": sha256_hex(&active_pcm),
                "source_filename": "A.WAV",
                "container_track_uid": 11,
                "container_track_number": 1,
                "bwf_time_reference": 12_345,
                "bwf_originator": "FieldRec",
                "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null }
            },
            {
                "track_id": "t2",
                "logical_name": "Silent",
                "track_numbers": [2],
                "layout": "mono",
                "channels": 1,
                "sample_rate": 48_000,
                "bit_depth": 16,
                "sample_format": "pcm",
                "frame_count": 4,
                "payload_sha256": sha256_hex(&silent_pcm),
                "source_filename": "S.WAV",
                "container_track_uid": 12,
                "container_track_number": 2,
                "bwf_time_reference": 12_345,
                "bwf_originator": "FieldRec",
                "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null }
            }
        ]
    });
    let v1_path = dir.path().join("v1.mka");
    let v1_bytes = build_session_mka_file(
        Some(&[
            TestSessionMkaTrack {
                track_number: 1,
                track_uid: Some(11),
                name: "t1",
                codec_id: "A_PCM/INT/LIT",
                sample_rate: 48_000.0,
                channels: 1,
                bit_depth: Some(16),
            },
            TestSessionMkaTrack {
                track_number: 2,
                track_uid: Some(12),
                name: "t2",
                codec_id: "A_PCM/INT/LIT",
                sample_rate: 48_000.0,
                channels: 1,
                bit_depth: Some(16),
            },
        ]),
        &[(
            "session.json",
            "application/json",
            &serde_json::to_vec(&v1_manifest).unwrap(),
        )],
        &[
            ebml_elem(0xA3, &build_block_payload(1, 0, &[&active_pcm])),
            ebml_elem(0xA3, &build_block_payload(2, 0, &[&silent_pcm])),
        ],
    );
    fs::write(&v1_path, &v1_bytes).unwrap();
    let v1_probe =
        crate::ingest::probe_session(&v1_path, &IngestOptions::default()).expect("probe v1");
    assert_eq!(v1_probe.tracks.len(), 2);
    assert_eq!(v1_probe.tracks[0].is_silent, None);
    let v1_sess = load_session(&v1_path, &IngestOptions::default()).expect("load v1");
    assert_eq!(v1_sess.tracks.len(), 1);
    assert_eq!(v1_sess.tracks[0].name, "Active");
    assert_eq!(
        v1_sess.metadata.bwf.as_ref().map(|b| b.time_reference_samples),
        Some(12_345)
    );

    // 2. Schema v2 with `common-start-override` and null BWF time references.
    let v2_manifest = serde_json::json!({
        "schema": "stlipseven.session-archive",
        "schema_version": 2,
        "project_id": "OverrideV2",
        "sample_rate": 48_000,
        "bit_depth": 16,
        "frame_count": 4,
        "sample_format": "pcm",
        "alignment": {
            "strategy": "common-start-override",
            "bwf_time_reference_samples": null
        },
        "tracks": [{
            "track_id": "t1",
            "logical_name": "Track 1 (Synth)",
            "track_numbers": [1],
            "layout": "mono",
            "channels": 1,
            "sample_rate": 48_000,
            "bit_depth": 16,
            "sample_format": "pcm",
            "frame_count": 4,
            "payload_sha256": sha256_hex(&active_pcm),
            "source_filename": "01_Synth.wav",
            "container_track_uid": 21,
            "container_track_number": 1,
            "bwf_time_reference": null,
            "bwf_originator": null,
            "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null }
        }]
    });
    let v2_path = dir.path().join("v2_override.mka");
    let v2_bytes = build_session_mka_file(
        Some(&[TestSessionMkaTrack {
            track_number: 1,
            track_uid: Some(21),
            name: "t1",
            codec_id: "A_PCM/INT/LIT",
            sample_rate: 48_000.0,
            channels: 1,
            bit_depth: Some(16),
        }]),
        &[(
            "session.json",
            "application/json",
            &serde_json::to_vec(&v2_manifest).unwrap(),
        )],
        &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&active_pcm]))],
    );
    fs::write(&v2_path, &v2_bytes).unwrap();
    let v2_sess = load_session(&v2_path, &IngestOptions::default()).expect("load v2 override");
    assert_eq!(v2_sess.metadata.bwf, None);
    assert_eq!(v2_sess.tracks.len(), 1);

    // 3. All-silent v3 session archive remains valid and loads without EmptySession.
    let v3_silent = serde_json::json!({
        "schema": "stlipseven.session-archive",
        "schema_version": 3,
        "project_id": "AllSilentV3",
        "sample_rate": 48_000,
        "bit_depth": 16,
        "frame_count": 4,
        "sample_format": "pcm",
        "alignment": {
            "strategy": "common-start-override",
            "bwf_time_reference_samples": null
        },
        "analysis": {
            "threshold_db": -60.0,
            "tempo_track": null,
            "tempo_track_selection": null,
            "bpm": null,
            "bpm_confidence": 0.0,
            "key_root": null,
            "key_scale": null,
            "key_confidence": 0.0
        },
        "tracks": [{
            "track_id": "s1",
            "logical_name": "Silent 1",
            "role": "track",
            "track_numbers": [1],
            "layout": "mono",
            "channels": 1,
            "sample_rate": 48_000,
            "bit_depth": 16,
            "sample_format": "pcm",
            "frame_count": 4,
            "payload_sha256": sha256_hex(&silent_pcm),
            "source_filename": "S1.WAV",
            "container_track_uid": 31,
            "container_track_number": 1,
            "bwf_time_reference": null,
            "bwf_originator": null,
            "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null },
            "analysis": { "peak_db": null, "rms_db": null, "is_digital_zero": true }
        }]
    });
    let v3_path = dir.path().join("v3_silent.mka");
    let v3_bytes = build_session_mka_file(
        Some(&[TestSessionMkaTrack {
            track_number: 1,
            track_uid: Some(31),
            name: "s1",
            codec_id: "A_PCM/INT/LIT",
            sample_rate: 48_000.0,
            channels: 1,
            bit_depth: Some(16),
        }]),
        &[(
            "session.json",
            "application/json",
            &serde_json::to_vec(&v3_silent).unwrap(),
        )],
        &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&silent_pcm]))],
    );
    fs::write(&v3_path, &v3_bytes).unwrap();
    let v3_sess = load_session(&v3_path, &IngestOptions::default()).expect("load all-silent v3");
    assert_eq!(v3_sess.tracks.len(), 1);
    assert!(v3_sess.tracks[0].is_silent);
}

#[test]
fn mka_session_rejects_invalid_schema_uids_codecs_hashes_and_conflicts() {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

    let dir = TempDirGuard::new("mka_session_rejects");
    let pcm = encode_pcm16_interleaved(&[&[1_000i16, -1_000, 2_000, -2_000]]);
    let valid_hash = sha256_hex(&pcm);
    let base_track = TestSessionMkaTrack {
        track_number: 1,
        track_uid: Some(777),
        name: "t1",
        codec_id: "A_PCM/INT/LIT",
        sample_rate: 48_000.0,
        channels: 1,
        bit_depth: Some(16),
    };
    let make_valid_json = || {
        serde_json::json!({
            "schema": "stlipseven.session-archive",
            "schema_version": 3,
            "project_id": "NegTest",
            "sample_rate": 48_000,
            "bit_depth": 16,
            "frame_count": 4,
            "sample_format": "pcm",
            "alignment": {
                "strategy": "common-timeline-zero",
                "bwf_time_reference_samples": 0
            },
            "analysis": {
                "threshold_db": -60.0,
                "tempo_track": null,
                "tempo_track_selection": null,
                "bpm": null,
                "bpm_confidence": 0.0,
                "key_root": null,
                "key_scale": null,
                "key_confidence": 0.0
            },
            "tracks": [{
                "track_id": "t1",
                "logical_name": "T1",
                "role": "track",
                "track_numbers": [1],
                "layout": "mono",
                "channels": 1,
                "sample_rate": 48_000,
                "bit_depth": 16,
                "sample_format": "pcm",
                "frame_count": 4,
                "payload_sha256": valid_hash,
                "source_filename": "T1.WAV",
                "container_track_uid": 777,
                "container_track_number": 1,
                "bwf_time_reference": 0,
                "bwf_originator": null,
                "metadata": { "raw": {}, "bext": null, "cue_markers": [], "acid": null },
                "analysis": { "peak_db": -12.0, "rms_db": -18.0, "is_digital_zero": false }
            }]
        })
    };

    // 1. Unsupported / non-integer schema_version values (0, 4, true, 1.0, "3").
    for (idx, bad_ver) in [
        serde_json::json!(0),
        serde_json::json!(4),
        serde_json::json!(true),
        serde_json::json!(1.0),
        serde_json::json!("3"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut m = make_valid_json();
        m["schema_version"] = bad_ver;
        let p = dir.path().join(format!("bad_ver_{idx}.mka"));
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[("session.json", "application/json", &serde_json::to_vec(&m).unwrap())],
            &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&pcm]))],
        );
        fs::write(&p, bytes).unwrap();
        assert!(
            matches!(
                load_session(&p, &IngestOptions::default()),
                Err(IngestError::InvalidManifest(_))
            ),
            "expected InvalidManifest for bad_ver_{idx}"
        );
    }

    // 2. Both manifest.json and session.json present -> fail closed.
    {
        let valid_bytes = serde_json::to_vec(&make_valid_json()).unwrap();
        let p = dir.path().join("both_attachments.mka");
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[
                ("manifest.json", "application/json", b"{}"),
                ("session.json", "application/json", &valid_bytes),
            ],
            &[],
        );
        fs::write(&p, bytes).unwrap();
        assert!(matches!(
            load_session(&p, &IngestOptions::default()),
            Err(IngestError::InvalidManifest(_))
        ));
    }

    // 3. Duplicate session.json attachment -> fail closed.
    {
        let valid_bytes = serde_json::to_vec(&make_valid_json()).unwrap();
        let p = dir.path().join("dup_session.mka");
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[
                ("session.json", "application/json", &valid_bytes),
                ("session.json", "application/json", &valid_bytes),
            ],
            &[],
        );
        fs::write(&p, bytes).unwrap();
        assert!(matches!(
            load_session(&p, &IngestOptions::default()),
            Err(IngestError::InvalidManifest(_))
        ));
    }

    // 4. Container track missing TrackUID or mismatched TrackUID.
    for (name, uid) in [("missing_uid.mka", None), ("wrong_uid.mka", Some(888))] {
        let p = dir.path().join(name);
        let t = TestSessionMkaTrack {
            track_uid: uid,
            ..base_track
        };
        let bytes = build_session_mka_file(
            Some(&[t]),
            &[(
                "session.json",
                "application/json",
                &serde_json::to_vec(&make_valid_json()).unwrap(),
            )],
            &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&pcm]))],
        );
        fs::write(&p, bytes).unwrap();
        assert!(
            matches!(
                load_session(&p, &IngestOptions::default()),
                Err(IngestError::InvalidMatroska(_))
            ),
            "expected InvalidMatroska for {name}"
        );
    }

    // 5. Unsupported codec (A_PCM/FLOAT/IEEE) or channel count mismatch.
    {
        let p = dir.path().join("bad_codec.mka");
        let t = TestSessionMkaTrack {
            codec_id: "A_PCM/FLOAT/IEEE",
            ..base_track
        };
        let bytes = build_session_mka_file(
            Some(&[t]),
            &[(
                "session.json",
                "application/json",
                &serde_json::to_vec(&make_valid_json()).unwrap(),
            )],
            &[],
        );
        fs::write(&p, bytes).unwrap();
        assert!(matches!(
            load_session(&p, &IngestOptions::default()),
            Err(IngestError::InvalidMatroska(_))
        ));
    }

    // 6. Corrupted audio byte -> payload_sha256 mismatch.
    {
        let mut corrupt_pcm = pcm.clone();
        corrupt_pcm[0] ^= 0x01;
        let p = dir.path().join("bad_sha256.mka");
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[(
                "session.json",
                "application/json",
                &serde_json::to_vec(&make_valid_json()).unwrap(),
            )],
            &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&corrupt_pcm]))],
        );
        fs::write(&p, bytes).unwrap();
        assert!(matches!(
            load_session(&p, &IngestOptions::default()),
            Err(IngestError::InvalidMatroska(_))
        ));
    }

    // 7. Truncated PCM payload -> frame count mismatch.
    {
        let p = dir.path().join("short_frames.mka");
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[(
                "session.json",
                "application/json",
                &serde_json::to_vec(&make_valid_json()).unwrap(),
            )],
            &[ebml_elem(0xA3, &build_block_payload(1, 0, &[&pcm[..4]]))],
        );
        fs::write(&p, bytes).unwrap();
        assert!(matches!(
            load_session(&p, &IngestOptions::default()),
            Err(IngestError::InvalidMatroska(_))
        ));
    }

    // 8. v2+ common-timeline-zero with null track bwf_time_reference -> InvalidManifest.
    {
        let mut m = make_valid_json();
        m["tracks"][0]["bwf_time_reference"] = serde_json::Value::Null;
        let p = dir.path().join("null_tr_strict.mka");
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[("session.json", "application/json", &serde_json::to_vec(&m).unwrap())],
            &[],
        );
        fs::write(&p, bytes).unwrap();
        assert!(matches!(
            load_session(&p, &IngestOptions::default()),
            Err(IngestError::InvalidManifest(_))
        ));
    }

    // 9. Per-track raw metadata exceeding 256 KiB cap -> InvalidManifest.
    {
        let mut m = make_valid_json();
        let oversized = vec![0u8; 256 * 1024 + 1];
        m["tracks"][0]["metadata"]["raw"] = serde_json::json!({
            "bext": [B64.encode(&oversized)]
        });
        let p = dir.path().join("oversized_meta.mka");
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[("session.json", "application/json", &serde_json::to_vec(&m).unwrap())],
            &[],
        );
        fs::write(&p, bytes).unwrap();
        assert!(matches!(
            load_session(&p, &IngestOptions::default()),
            Err(IngestError::InvalidManifest(_))
        ));
    }

    // 10. Corrupt / unparseable session.json payload -> InvalidManifest.
    {
        let p = dir.path().join("corrupt_json.mka");
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[("session.json", "application/json", b"{not valid json")],
            &[],
        );
        fs::write(&p, bytes).unwrap();
        assert!(matches!(
            load_session(&p, &IngestOptions::default()),
            Err(IngestError::InvalidManifest(_))
        ));
    }

    // 11. Invalid v1 alignment.strategy -> InvalidManifest.
    {
        let mut m = make_valid_json();
        m["schema_version"] = serde_json::json!(1);
        m["alignment"]["strategy"] = serde_json::json!("bogus");
        let p = dir.path().join("bad_v1_strategy.mka");
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[("session.json", "application/json", &serde_json::to_vec(&m).unwrap())],
            &[],
        );
        fs::write(&p, bytes).unwrap();
        assert!(matches!(
            load_session(&p, &IngestOptions::default()),
            Err(IngestError::InvalidManifest(_))
        ));
    }

    // 12. Missing or wrong FileMimeType on session.json -> InvalidManifest.
    for (name, mime) in [("missing_mime.mka", ""), ("wrong_mime.mka", "text/plain")] {
        let p = dir.path().join(name);
        let bytes = build_session_mka_file(
            Some(&[base_track]),
            &[(
                "session.json",
                mime,
                &serde_json::to_vec(&make_valid_json()).unwrap(),
            )],
            &[],
        );
        fs::write(&p, bytes).unwrap();
        assert!(
            matches!(
                load_session(&p, &IngestOptions::default()),
                Err(IngestError::InvalidManifest(_))
            ),
            "expected InvalidManifest for {name}"
        );
    }

    // 13. Optional per-track sample_format omission, null v3 confidences, and multi-track
    //     parsed cue_markers fallback merge.
    {
        let mut m = make_valid_json();
        m["analysis"]["bpm_confidence"] = serde_json::Value::Null;
        m["analysis"]["key_confidence"] = serde_json::Value::Null;
        m["tracks"][0].as_object_mut().unwrap().remove("sample_format");
        m["tracks"][0]["metadata"]["cue_markers"] = serde_json::json!([
            { "cue_id": 1, "sample_offset": 100, "time_seconds": 0.0, "label": "Verse" }
        ]);
        let mut t2 = m["tracks"][0].clone();
        t2["track_id"] = serde_json::json!("t2");
        t2["container_track_uid"] = serde_json::json!(778);
        t2["container_track_number"] = serde_json::json!(2);
        t2["metadata"]["cue_markers"] = serde_json::json!([
            { "cue_id": 2, "sample_offset": 200, "time_seconds": 0.0, "label": "Chorus" }
        ]);
        m["tracks"].as_array_mut().unwrap().push(t2);

        let p = dir.path().join("cue_merge_and_opt_fields.mka");
        let bytes = build_session_mka_file(
            Some(&[
                base_track,
                TestSessionMkaTrack {
                    track_number: 2,
                    track_uid: Some(778),
                    name: "t2",
                    ..base_track
                },
            ]),
            &[("session.json", "application/json", &serde_json::to_vec(&m).unwrap())],
            &[
                ebml_elem(0xA3, &build_block_payload(1, 0, &[&pcm])),
                ebml_elem(0xA3, &build_block_payload(2, 0, &[&pcm])),
            ],
        );
        fs::write(&p, bytes).unwrap();
        let sess = load_session(&p, &IngestOptions::default())
            .expect("optional per-track sample_format, null confidences, and cue merge");
        assert_eq!(sess.metadata.cue_markers.len(), 2);
        assert_eq!(sess.metadata.cue_markers[0].label, "Verse");
        assert_eq!(sess.metadata.cue_markers[1].label, "Chorus");
    }
}
