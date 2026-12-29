//! StlipSeven session archive (`session.json`, schema v1..v3) parsing, validation, and metadata mapping.
//!
//! Session archives package independent field-recorder WAVs (mono or stereo, `A_PCM/INT/LIT`)
//! inside a plain Matroska Audio (`.mka`) container with a `session.json` attachment instead of
//! the legacy `manifest.json`. Tracks are joined strictly by `container_track_uid` ↔ Matroska
//! `TrackUID` (never by track position or `Name`).

use crate::ingest::riff::{self, RiffMetadata};
use crate::ingest::{
    derive_session_name, BwfMetadata, CueMarker, IngestError, IngestOptions, SessionMetadata,
    TrackProbe,
};
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub(crate) const SESSION_ARCHIVE_SCHEMA: &str = "stlipseven.session-archive";
pub(crate) const SESSION_ARCHIVE_MAX_VERSION: u64 = 3;
pub(crate) const MAX_SESSION_MANIFEST_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const SESSION_METADATA_LIMIT_BYTES: usize = 256 * 1024;
const HEX_SHA256_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AlignmentStrategy {
    CommonTimelineZero,
    CommonStartOverride,
}

#[derive(Debug, Clone)]
pub(crate) struct SessionArchiveManifest {
    pub project_id: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub frame_count: usize,
    pub bwf_time_reference_samples: Option<i64>,
    pub detected_bpm: Option<f32>,
    pub tracks: Vec<SessionTrack>,
}

#[derive(Debug, Clone)]
pub(crate) struct SessionTrackAnalysis {
    pub peak_db: Option<f32>,
    pub rms_db: Option<f32>,
    pub is_digital_zero: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SessionTrackMetadata {
    /// Decoded raw RIFF chunks (`bext`, `cue `, `LIST`, `acid`) including 8-byte chunk headers.
    pub raw_chunks: Vec<Vec<u8>>,
    pub bext: Option<BwfMetadata>,
    pub cue_markers: Vec<CueMarker>,
    pub acid_bpm: Option<f32>,
}

#[derive(Debug, Clone)]
pub(crate) struct SessionTrack {
    pub track_id: String,
    pub logical_name: String,
    pub track_numbers: Vec<usize>,
    pub channels: u16,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub frame_count: usize,
    pub payload_sha256: String,
    pub container_track_uid: u64,
    pub bwf_time_reference: Option<i64>,
    pub bwf_originator: Option<String>,
    pub metadata: SessionTrackMetadata,
    pub analysis: Option<SessionTrackAnalysis>,
}

/// Parses and strictly validates a `session.json` attachment (schema v1..v3).
pub(crate) fn parse_session_manifest_json(
    raw: &[u8],
) -> Result<SessionArchiveManifest, IngestError> {
    if raw.len() > MAX_SESSION_MANIFEST_BYTES {
        return Err(IngestError::InvalidManifest(format!(
            "session.json ({} bytes) exceeds maximum allowed size ({MAX_SESSION_MANIFEST_BYTES} bytes)",
            raw.len()
        )));
    }
    let root_val: Value = serde_json::from_slice(raw)
        .map_err(|e| IngestError::InvalidManifest(format!("invalid session.json: {e}")))?;
    let obj = root_val.as_object().ok_or_else(|| {
        IngestError::InvalidManifest("session.json top level must be a JSON object".to_owned())
    })?;

    // 1. Schema identity and strict integer version check (`as_u64` rejects bool/float/string).
    let schema = obj.get("schema").and_then(Value::as_str).unwrap_or("");
    if schema != SESSION_ARCHIVE_SCHEMA {
        return Err(IngestError::InvalidManifest(format!(
            "unsupported session.json schema '{schema}', expected '{SESSION_ARCHIVE_SCHEMA}'"
        )));
    }
    let version = req_u64(obj, "schema_version", "session.json")?;
    if !(1..=SESSION_ARCHIVE_MAX_VERSION).contains(&version) {
        return Err(IngestError::InvalidManifest(format!(
            "unsupported session.json schema_version {version}; supported versions are 1..={SESSION_ARCHIVE_MAX_VERSION}"
        )));
    }
    let schema_version = version as u8;

    let project_id = req_non_empty_str(obj, "project_id", "session.json")?.to_owned();
    if let Some(cls) = obj.get("originator_classification") {
        if !cls.is_null() {
            let s = cls.as_str().unwrap_or("");
            if s.is_empty() {
                return Err(IngestError::InvalidManifest(
                    "session.json originator_classification must be a non-empty string when present"
                        .to_owned(),
                ));
            }
        }
    }

    let sample_rate_u64 = req_u64(obj, "sample_rate", "session.json")?;
    let sample_rate = u32::try_from(sample_rate_u64)
        .ok()
        .filter(|&sr| sr > 0)
        .ok_or_else(|| {
            IngestError::InvalidManifest(format!(
                "session.json sample_rate ({sample_rate_u64}) must be a positive 32-bit integer"
            ))
        })?;

    let bit_depth_u64 = req_u64(obj, "bit_depth", "session.json")?;
    let bit_depth = u16::try_from(bit_depth_u64)
        .ok()
        .filter(|&bd| matches!(bd, 16 | 24))
        .ok_or_else(|| {
            IngestError::InvalidManifest(format!(
                "session.json bit_depth ({bit_depth_u64}) must be 16 or 24"
            ))
        })?;

    let frame_count_u64 = req_u64(obj, "frame_count", "session.json")?;
    let frame_count = usize::try_from(frame_count_u64).map_err(|_| {
        IngestError::InvalidManifest(format!(
            "session.json frame_count ({frame_count_u64}) exceeds platform usize"
        ))
    })?;

    if let Some(limit_val) = obj.get("metadata_limit_bytes") {
        let limit = limit_val.as_u64().ok_or_else(|| {
            IngestError::InvalidManifest(
                "session.json metadata_limit_bytes must be a non-negative integer".to_owned(),
            )
        })?;
        if limit == 0 {
            return Err(IngestError::InvalidManifest(
                "session.json metadata_limit_bytes must be positive".to_owned(),
            ));
        }
    }

    let sample_format = req_non_empty_str(obj, "sample_format", "session.json")?;
    if sample_format != "pcm" {
        return Err(IngestError::InvalidManifest(format!(
            "session.json sample_format '{sample_format}' is unsupported (expected 'pcm')"
        )));
    }

    // 2. Alignment block (v1 vs v2/v3 common-start-override).
    let alignment_obj = obj
        .get("alignment")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            IngestError::InvalidManifest("session.json alignment must be an object".to_owned())
        })?;
    let align_tr = opt_i64(alignment_obj, "bwf_time_reference_samples", "alignment")?;
    let alignment_strategy = parse_alignment_strategy(alignment_obj, schema_version, align_tr)?;

    // 3. Session-level analysis block (required on schema v3).
    let (detected_bpm, tempo_track_ref) = if schema_version >= 3 {
        let a_obj = obj
            .get("analysis")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                IngestError::InvalidManifest(
                    "session.json analysis must be an object (schema v3)".to_owned(),
                )
            })?;
        validate_session_analysis(a_obj)?
    } else {
        (None, None)
    };

    // 4. Tracks array.
    let tracks_arr = obj
        .get("tracks")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            IngestError::InvalidManifest("session.json tracks must be a non-empty array".to_owned())
        })?;

    let mut tracks = Vec::with_capacity(tracks_arr.len());
    let mut seen_ids = HashSet::with_capacity(tracks_arr.len());
    let mut seen_uids = HashSet::with_capacity(tracks_arr.len());

    for (idx, item) in tracks_arr.iter().enumerate() {
        let ctx = format!("tracks[{idx}]");
        let t_obj = item
            .as_object()
            .ok_or_else(|| IngestError::InvalidManifest(format!("{ctx} must be an object")))?;

        let track_id = req_non_empty_str(t_obj, "track_id", &ctx)?.to_owned();
        if !seen_ids.insert(track_id.clone()) {
            return Err(IngestError::InvalidManifest(format!(
                "duplicate track_id '{track_id}' in session.json"
            )));
        }

        let logical_name = t_obj
            .get("logical_name")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                IngestError::InvalidManifest(format!("{ctx}.logical_name must be a string"))
            })?
            .to_owned();

        let track_numbers_arr = t_obj
            .get("track_numbers")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                IngestError::InvalidManifest(format!(
                    "{ctx}.track_numbers must be an array of integers"
                ))
            })?;
        let mut track_numbers = Vec::with_capacity(track_numbers_arr.len());
        for num_val in track_numbers_arr {
            let n = num_val
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| {
                    IngestError::InvalidManifest(format!(
                        "{ctx}.track_numbers must contain non-negative integers"
                    ))
                })?;
            track_numbers.push(n);
        }

        let layout = t_obj.get("layout").and_then(Value::as_str).ok_or_else(|| {
            IngestError::InvalidManifest(format!("{ctx}.layout must be 'mono' or 'stereo'"))
        })?;
        let expected_channels: u16 = match layout {
            "mono" => 1,
            "stereo" => 2,
            other => {
                return Err(IngestError::InvalidManifest(format!(
                    "{ctx}.layout '{other}' must be 'mono' or 'stereo'"
                )));
            }
        };

        let channels_u64 = req_u64(t_obj, "channels", &ctx)?;
        let channels = u16::try_from(channels_u64)
            .ok()
            .filter(|&ch| ch == expected_channels)
            .ok_or_else(|| {
                IngestError::InvalidManifest(format!(
                    "{ctx}.channels ({channels_u64}) contradicts layout '{layout}'"
                ))
            })?;

        let t_sr = req_u64(t_obj, "sample_rate", &ctx)?;
        if t_sr != u64::from(sample_rate) {
            return Err(IngestError::InvalidManifest(format!(
                "{ctx}.sample_rate ({t_sr}) does not match project sample_rate ({sample_rate})"
            )));
        }

        let t_bd = req_u64(t_obj, "bit_depth", &ctx)?;
        if t_bd != u64::from(bit_depth) {
            return Err(IngestError::InvalidManifest(format!(
                "{ctx}.bit_depth ({t_bd}) does not match project bit_depth ({bit_depth})"
            )));
        }

        let t_frames = req_u64(t_obj, "frame_count", &ctx)?;
        if t_frames != frame_count_u64 {
            return Err(IngestError::InvalidManifest(format!(
                "{ctx}.frame_count ({t_frames}) does not match project frame_count ({frame_count_u64})"
            )));
        }

        // Per-track `sample_format` is optional when project-level `sample_format` is `"pcm"`,
        // but if present must equal `"pcm"`.
        if let Some(fmt_val) = t_obj.get("sample_format") {
            if !fmt_val.is_null() {
                let t_fmt = fmt_val.as_str().unwrap_or("");
                if t_fmt != "pcm" {
                    return Err(IngestError::InvalidManifest(format!(
                        "{ctx}.sample_format must be 'pcm' (got '{t_fmt}')"
                    )));
                }
            }
        }

        let payload_sha256 = req_non_empty_str(t_obj, "payload_sha256", &ctx)?.to_owned();
        if payload_sha256.len() != HEX_SHA256_LEN
            || !payload_sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(IngestError::InvalidManifest(format!(
                "{ctx}.payload_sha256 must be 64 lowercase hex characters"
            )));
        }

        let _source_filename = req_non_empty_str(t_obj, "source_filename", &ctx)?;

        let container_track_uid = req_u64(t_obj, "container_track_uid", &ctx)?;
        if container_track_uid == 0 {
            return Err(IngestError::InvalidManifest(format!(
                "{ctx}.container_track_uid must be a positive integer"
            )));
        }
        if !seen_uids.insert(container_track_uid) {
            return Err(IngestError::InvalidManifest(format!(
                "duplicate container_track_uid {container_track_uid} in session.json"
            )));
        }

        let container_track_number = req_u64(t_obj, "container_track_number", &ctx)?;
        if container_track_number == 0 {
            return Err(IngestError::InvalidManifest(format!(
                "{ctx}.container_track_number must be a positive integer"
            )));
        }

        let bwf_time_reference = opt_i64(t_obj, "bwf_time_reference", &ctx)?;
        if schema_version >= 2
            && alignment_strategy == AlignmentStrategy::CommonTimelineZero
            && bwf_time_reference.is_none()
        {
            return Err(IngestError::InvalidManifest(format!(
                "{ctx}.bwf_time_reference must be an integer for strategy 'common-timeline-zero'"
            )));
        }

        let bwf_originator = match t_obj.get("bwf_originator") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => {
                return Err(IngestError::InvalidManifest(format!(
                    "{ctx}.bwf_originator must be a string or null"
                )));
            }
        };

        let meta_obj = t_obj
            .get("metadata")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                IngestError::InvalidManifest(format!("{ctx}.metadata must be an object"))
            })?;
        let metadata = parse_track_metadata(meta_obj, sample_rate, &ctx)?;

        let track_analysis = if schema_version >= 3 {
            let role_str = t_obj.get("role").and_then(Value::as_str).ok_or_else(|| {
                IngestError::InvalidManifest(format!(
                    "{ctx}.role must be 'track' or 'mix' (schema v3)"
                ))
            })?;
            if !matches!(role_str, "track" | "mix") {
                return Err(IngestError::InvalidManifest(format!(
                    "{ctx}.role '{role_str}' must be 'track' or 'mix' (schema v3)"
                )));
            }
            let ta_obj = t_obj
                .get("analysis")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    IngestError::InvalidManifest(format!(
                        "{ctx}.analysis must be an object (schema v3)"
                    ))
                })?;
            Some(parse_track_analysis(ta_obj, &ctx)?)
        } else {
            None
        };

        tracks.push(SessionTrack {
            track_id,
            logical_name,
            track_numbers,
            channels,
            sample_rate,
            bit_depth,
            frame_count,
            payload_sha256,
            container_track_uid,
            bwf_time_reference,
            bwf_originator,
            metadata,
            analysis: track_analysis,
        });
    }

    if let Some(ref tempo_tid) = tempo_track_ref {
        if !seen_ids.contains(tempo_tid) {
            return Err(IngestError::InvalidManifest(format!(
                "session.json analysis.tempo_track '{tempo_tid}' does not match any archived track_id"
            )));
        }
    }

    Ok(SessionArchiveManifest {
        project_id,
        sample_rate,
        bit_depth,
        frame_count,
        bwf_time_reference_samples: align_tr,
        detected_bpm,
        tracks,
    })
}

/// Builds session-wide metadata by merging per-track raw RIFF chunks (`bext`, `cue `, `LIST`,
/// `acid`), falling back to parsed JSON metadata fields and v3 cached BPM analysis.
pub(crate) fn build_session_metadata(
    manifest: &SessionArchiveManifest,
) -> Result<SessionMetadata, IngestError> {
    let mut merged = RiffMetadata::default();

    for track in &manifest.tracks {
        if !track.metadata.raw_chunks.is_empty() {
            let mut concat = Vec::new();
            for chunk in &track.metadata.raw_chunks {
                concat.extend_from_slice(chunk);
                if chunk.len() & 1 == 1 {
                    concat.push(0);
                }
            }
            let parsed = riff::parse_riff_trailer_slice(&concat, manifest.sample_rate);
            riff::merge_riff_metadata(&mut merged, parsed);
        }

        if merged.bwf.is_none() {
            if let Some(bwf) = &track.metadata.bext {
                merged.bwf = Some(bwf.clone());
            }
        }
        if merged.bpm_acid.is_none() {
            merged.bpm_acid = track.metadata.acid_bpm;
        }
        if !track.metadata.cue_markers.is_empty() {
            merge_parsed_cue_markers(&mut merged.cue_markers, &track.metadata.cue_markers);
        }
    }

    // Minimal BWF fallback when only alignment / top-level per-track BWF fields exist.
    if merged.bwf.is_none() {
        let time_ref = manifest
            .bwf_time_reference_samples
            .or_else(|| manifest.tracks.iter().find_map(|t| t.bwf_time_reference));
        let originator = manifest
            .tracks
            .iter()
            .find_map(|t| t.bwf_originator.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if time_ref.is_some() || originator.is_some() {
            merged.bwf = Some(BwfMetadata {
                originator: originator.unwrap_or("").to_owned(),
                time_reference_samples: time_ref.and_then(|v| u64::try_from(v).ok()).unwrap_or(0),
                version: 1,
                ..BwfMetadata::default()
            });
        }
    }

    let bpm_detected = manifest
        .detected_bpm
        .filter(|b| b.is_finite() && (20.0..=300.0).contains(b));

    Ok(SessionMetadata {
        sample_rate: manifest.sample_rate,
        bit_depth: manifest.bit_depth,
        num_frames: manifest.frame_count,
        bpm_acid: merged.bpm_acid,
        bpm_detected,
        bwf: merged.bwf,
        cue_markers: merged.cue_markers,
        raw_riff_chunks: merged.raw_riff_chunks,
    })
}

/// Returns whether a v3 track is considered silent under `options.silence_threshold_dbfs`.
/// Returns `None` for v1/v2 manifests that lack cached per-track analysis.
pub(crate) fn cached_track_is_silent(track: &SessionTrack, options: &IngestOptions) -> Option<bool> {
    track.analysis.as_ref().map(|a| {
        a.is_digital_zero || a.peak_db.is_none_or(|p| p <= options.silence_threshold_dbfs)
    })
}

/// Computes `(track_index, source_channels)` for every track in `manifest` in manifest order.
pub(crate) fn track_layout_slots(manifest: &SessionArchiveManifest) -> Vec<(usize, (usize, usize))> {
    let mut ch_cursor = 1usize;
    manifest
        .tracks
        .iter()
        .enumerate()
        .map(|(idx, track)| {
            let source_channels = match track.track_numbers.as_slice() {
                [single] if *single > 0 => (*single, *single),
                [first, second, ..] if *first > 0 && *second > 0 => (*first, *second),
                _ => {
                    if track.channels >= 2 {
                        let pair = (ch_cursor, ch_cursor + 1);
                        ch_cursor += 2;
                        pair
                    } else {
                        let mono = (ch_cursor, ch_cursor);
                        ch_cursor += 1;
                        mono
                    }
                }
            };
            if !track.track_numbers.is_empty() {
                let max_num = track.track_numbers.iter().copied().max().unwrap_or(0);
                ch_cursor = ch_cursor.max(max_num.saturating_add(1));
            }
            (idx + 1, source_channels)
        })
        .collect()
}

/// Returns the display name for a session archive track.
pub(crate) fn session_track_name(track: &SessionTrack, track_index: usize) -> String {
    let logical = track.logical_name.trim();
    if !logical.is_empty() {
        return logical.to_owned();
    }
    let id = track.track_id.trim();
    if !id.is_empty() {
        return id.to_owned();
    }
    format!("TRK {track_index:02}")
}

/// Builds header-only [`TrackProbe`] entries for a session archive.
pub(crate) fn probe_session_tracks(
    manifest: &SessionArchiveManifest,
    options: &IngestOptions,
) -> Vec<TrackProbe> {
    let slots = track_layout_slots(manifest);
    let mut tracks: Vec<TrackProbe> = manifest
        .tracks
        .iter()
        .zip(slots)
        .map(|(track, (track_index, source_channels))| TrackProbe {
            track_index,
            source_channels,
            name: session_track_name(track, track_index),
            is_stereo: track.channels == 2,
            is_silent: cached_track_is_silent(track, options),
            peak_dbfs: track.analysis.as_ref().and_then(|a| a.peak_db),
            rms_dbfs: track.analysis.as_ref().and_then(|a| a.rms_db),
        })
        .collect();

    if !options.include_silent && tracks.iter().any(|t| t.is_silent == Some(false)) {
        tracks.retain(|t| t.is_silent != Some(true));
    }

    tracks
}

/// Derives a safe session name from `manifest.project_id`, falling back to `path`'s stem.
pub(crate) fn session_archive_name(manifest: &SessionArchiveManifest, path: &Path) -> String {
    manifest
        .project_id
        .trim()
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !matches!(*s, "." | ".."))
        .map(str::to_owned)
        .unwrap_or_else(|| derive_session_name(path))
}

/// Formats a byte slice as lowercase hexadecimal (used for SHA-256 digests).
pub(crate) fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn parse_alignment_strategy(
    alignment_obj: &Map<String, Value>,
    schema_version: u8,
    align_tr: Option<i64>,
) -> Result<AlignmentStrategy, IngestError> {
    if schema_version == 1 {
        if align_tr.is_none() {
            return Err(IngestError::InvalidManifest(
                "session.json v1 alignment.bwf_time_reference_samples must be an integer"
                    .to_owned(),
            ));
        }
        if let Some(strat_val) = alignment_obj.get("strategy") {
            let s = strat_val.as_str().ok_or_else(|| {
                IngestError::InvalidManifest(
                    "session.json v1 alignment.strategy must be 'common-timeline-zero'".to_owned(),
                )
            })?;
            if s != "common-timeline-zero" {
                return Err(IngestError::InvalidManifest(format!(
                    "session.json v1 alignment.strategy '{s}' must be 'common-timeline-zero'"
                )));
            }
        }
        return Ok(AlignmentStrategy::CommonTimelineZero);
    }

    let strat_str = alignment_obj
        .get("strategy")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            IngestError::InvalidManifest(
                "session.json alignment.strategy must be 'common-timeline-zero' or 'common-start-override'"
                    .to_owned(),
            )
        })?;
    match strat_str {
        "common-timeline-zero" => {
            if align_tr.is_none() {
                return Err(IngestError::InvalidManifest(
                    "session.json alignment.bwf_time_reference_samples must be an integer for strategy 'common-timeline-zero'"
                        .to_owned(),
                ));
            }
            Ok(AlignmentStrategy::CommonTimelineZero)
        }
        "common-start-override" => Ok(AlignmentStrategy::CommonStartOverride),
        other => Err(IngestError::InvalidManifest(format!(
            "session.json alignment.strategy '{other}' must be 'common-timeline-zero' or 'common-start-override'"
        ))),
    }
}

/// Validates schema v3 session-level `analysis` and returns `(detected_bpm, tempo_track_id)`.
fn validate_session_analysis(
    obj: &Map<String, Value>,
) -> Result<(Option<f32>, Option<String>), IngestError> {
    let _threshold_db = req_finite_f64(obj, "threshold_db", "analysis")?;

    let tempo_track = match obj.get("tempo_track") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => {
            return Err(IngestError::InvalidManifest(
                "analysis.tempo_track must be a non-empty string or null".to_owned(),
            ));
        }
    };

    let tempo_track_selection = match obj.get("tempo_track_selection") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        _ => {
            return Err(IngestError::InvalidManifest(
                "analysis.tempo_track_selection must be 'auto', 'explicit', or null".to_owned(),
            ));
        }
    };

    if tempo_track.is_none() {
        if tempo_track_selection.is_some() {
            return Err(IngestError::InvalidManifest(
                "analysis.tempo_track_selection must be null when tempo_track is null".to_owned(),
            ));
        }
    } else if !matches!(tempo_track_selection, Some("auto") | Some("explicit")) {
        return Err(IngestError::InvalidManifest(
            "analysis.tempo_track_selection must be 'auto' or 'explicit' when tempo_track is set"
                .to_owned(),
        ));
    }

    let bpm = match obj.get("bpm") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let b = finite_f64(v).filter(|&x| x > 0.0).ok_or_else(|| {
                IngestError::InvalidManifest(
                    "analysis.bpm must be a positive finite number or null".to_owned(),
                )
            })?;
            Some(b as f32)
        }
    };

    validate_opt_confidence(obj, "bpm_confidence")?;
    validate_opt_confidence(obj, "key_confidence")?;

    let key_root = opt_non_empty_str(obj, "key_root", "analysis")?;
    let key_scale = opt_non_empty_str(obj, "key_scale", "analysis")?;
    if key_root.is_some() != key_scale.is_some() {
        return Err(IngestError::InvalidManifest(
            "analysis.key_root and analysis.key_scale must both be null or both be set".to_owned(),
        ));
    }

    Ok((bpm, tempo_track))
}

fn parse_track_analysis(
    obj: &Map<String, Value>,
    ctx: &str,
) -> Result<SessionTrackAnalysis, IngestError> {
    let is_digital_zero = obj
        .get("is_digital_zero")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            IngestError::InvalidManifest(format!("{ctx}.analysis.is_digital_zero must be a boolean"))
        })?;
    let peak_db = opt_finite_f64(obj, "peak_db", &format!("{ctx}.analysis"))?.map(|v| v as f32);
    let rms_db = opt_finite_f64(obj, "rms_db", &format!("{ctx}.analysis"))?.map(|v| v as f32);
    if peak_db.is_none() != is_digital_zero {
        return Err(IngestError::InvalidManifest(format!(
            "{ctx}.analysis.peak_db must be null exactly when is_digital_zero is true"
        )));
    }
    Ok(SessionTrackAnalysis {
        peak_db,
        rms_db,
        is_digital_zero,
    })
}

fn parse_track_metadata(
    obj: &Map<String, Value>,
    sample_rate: u32,
    ctx: &str,
) -> Result<SessionTrackMetadata, IngestError> {
    let mut out = SessionTrackMetadata::default();

    if let Some(raw_val) = obj.get("raw") {
        if !raw_val.is_null() {
            let raw_obj = raw_val.as_object().ok_or_else(|| {
                IngestError::InvalidManifest(format!("{ctx}.metadata.raw must be an object"))
            })?;
            let mut total_bytes = 0usize;
            for (chunk_key, chunk_list_val) in raw_obj {
                let list = chunk_list_val.as_array().ok_or_else(|| {
                    IngestError::InvalidManifest(format!(
                        "{ctx}.metadata.raw.{chunk_key} must be an array of base64 strings"
                    ))
                })?;
                for b64_val in list {
                    let b64 = b64_val.as_str().ok_or_else(|| {
                        IngestError::InvalidManifest(format!(
                            "{ctx}.metadata.raw.{chunk_key} entries must be base64 strings"
                        ))
                    })?;
                    let decoded = BASE64_STANDARD.decode(b64.trim()).map_err(|e| {
                        IngestError::InvalidManifest(format!(
                            "invalid base64 in {ctx}.metadata.raw.{chunk_key}: {e}"
                        ))
                    })?;
                    total_bytes = total_bytes.saturating_add(decoded.len());
                    if total_bytes > SESSION_METADATA_LIMIT_BYTES {
                        return Err(IngestError::InvalidManifest(format!(
                            "{ctx}.metadata.raw exceeds per-track {SESSION_METADATA_LIMIT_BYTES}-byte cap"
                        )));
                    }
                    out.raw_chunks.push(decoded);
                }
            }
        }
    }

    if let Some(bext_obj) = obj.get("bext").and_then(Value::as_object) {
        let umid = bext_obj
            .get("umid_hex")
            .and_then(Value::as_str)
            .and_then(parse_umid_hex);
        let version = bext_obj
            .get("version")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(1);
        let time_ref = bext_obj
            .get("time_reference_samples")
            .or_else(|| bext_obj.get("time_reference"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.bext = Some(BwfMetadata {
            description: json_str_or_empty(bext_obj, "description"),
            originator: json_str_or_empty(bext_obj, "originator"),
            originator_reference: json_str_or_empty(bext_obj, "originator_reference"),
            origination_date: json_str_or_empty(bext_obj, "origination_date"),
            origination_time: json_str_or_empty(bext_obj, "origination_time"),
            time_reference_samples: time_ref,
            version,
            umid,
            coding_history: json_str_or_empty(bext_obj, "coding_history"),
        });
    }

    if let Some(acid_obj) = obj.get("acid").and_then(Value::as_object) {
        out.acid_bpm = acid_obj
            .get("bpm")
            .and_then(finite_f64)
            .map(|b| b as f32)
            .filter(|b| b.is_finite() && (20.0..=300.0).contains(b));
    }

    if let Some(cues_arr) = obj.get("cue_markers").and_then(Value::as_array) {
        let sr = f64::from(sample_rate.max(1));
        for cue_val in cues_arr {
            if let Some(c) = cue_val.as_object() {
                let cue_id = c
                    .get("cue_id")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
                let sample_offset = c.get("sample_offset").and_then(Value::as_u64).unwrap_or(0);
                let time_seconds = c
                    .get("time_seconds")
                    .and_then(finite_f64)
                    .filter(|&t| t > 0.0)
                    .unwrap_or(sample_offset as f64 / sr);
                let label = json_str_or_empty(c, "label");
                out.cue_markers.push(CueMarker {
                    cue_id,
                    sample_offset,
                    time_seconds,
                    label,
                });
            }
        }
    }

    Ok(out)
}

fn merge_parsed_cue_markers(base: &mut Vec<CueMarker>, extra: &[CueMarker]) {
    let mut by_key: HashMap<(u32, u64), usize> = base
        .iter()
        .enumerate()
        .map(|(i, c)| ((c.cue_id, c.sample_offset), i))
        .collect();
    for cue in extra {
        let key = (cue.cue_id, cue.sample_offset);
        if let Some(&idx) = by_key.get(&key) {
            if base[idx].label.is_empty() && !cue.label.is_empty() {
                base[idx].label = cue.label.clone();
            }
        } else {
            by_key.insert(key, base.len());
            base.push(cue.clone());
        }
    }
}

fn parse_umid_hex(hex: &str) -> Option<[u8; 64]> {
    let trimmed = hex.trim();
    if trimmed.len() != 128 {
        return None;
    }
    let mut buf = [0u8; 64];
    for (i, slot) in buf.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16).ok()?;
    }
    if buf.iter().all(|&b| b == 0) {
        None
    } else {
        Some(buf)
    }
}

fn json_str_or_empty(obj: &Map<String, Value>, key: &str) -> String {
    obj.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn finite_f64(val: &Value) -> Option<f64> {
    val.as_f64().filter(|x| x.is_finite())
}

fn req_u64(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<u64, IngestError> {
    obj.get(key).and_then(Value::as_u64).ok_or_else(|| {
        IngestError::InvalidManifest(format!("{ctx}.{key} must be a non-negative integer"))
    })
}

fn opt_i64(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<Option<i64>, IngestError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().map(Some).ok_or_else(|| {
            IngestError::InvalidManifest(format!("{ctx}.{key} must be an integer or null"))
        }),
    }
}

fn req_non_empty_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<&'a str, IngestError> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            IngestError::InvalidManifest(format!("{ctx}.{key} must be a non-empty string"))
        })
}

fn opt_non_empty_str(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<Option<String>, IngestError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
        _ => Err(IngestError::InvalidManifest(format!(
            "{ctx}.{key} must be a non-empty string or null"
        ))),
    }
}

fn req_finite_f64(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<f64, IngestError> {
    obj.get(key).and_then(finite_f64).ok_or_else(|| {
        IngestError::InvalidManifest(format!("{ctx}.{key} must be a finite number"))
    })
}

fn opt_finite_f64(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<Option<f64>, IngestError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => finite_f64(v).map(Some).ok_or_else(|| {
            IngestError::InvalidManifest(format!("{ctx}.{key} must be a finite number or null"))
        }),
    }
}

fn validate_opt_confidence(obj: &Map<String, Value>, key: &str) -> Result<(), IngestError> {
    if let Some(val) = opt_finite_f64(obj, key, "analysis")? {
        if !(0.0..=1.0).contains(&val) {
            return Err(IngestError::InvalidManifest(format!(
                "analysis.{key} must be in [0, 1] (got {val})"
            )));
        }
    }
    Ok(())
}
