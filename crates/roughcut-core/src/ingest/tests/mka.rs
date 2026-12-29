use super::*;

// ---------------------------------------------------------------------------
// Matroska Audio (.mka) Conformance Test Helpers & Suite
// ---------------------------------------------------------------------------

pub(super) fn ebml_vint_size(val: u64) -> Vec<u8> {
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

pub(super) fn ebml_vint_sint(delta: i64) -> Vec<u8> {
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

pub(super) fn ebml_id_bytes(id: u32) -> Vec<u8> {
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

pub(super) fn ebml_elem(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = ebml_id_bytes(id);
    out.extend_from_slice(&ebml_vint_size(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

pub(super) fn ebml_uint(id: u32, val: u64) -> Vec<u8> {
    let bytes = val.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    ebml_elem(id, &bytes[start..])
}

pub(super) fn ebml_f64(id: u32, val: f64) -> Vec<u8> {
    ebml_elem(id, &val.to_be_bytes())
}

pub(super) fn build_ebml_header(doctype: &str) -> Vec<u8> {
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

pub(super) fn build_block_payload(track_number: u64, lacing: u8, frames: &[&[u8]]) -> Vec<u8> {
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

