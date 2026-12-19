//! Pure-Rust StlipSeven Matroska Audio (`.mka`) v1 ingestion (`docs/mka_format_spec.md`).
//!
//! Zero external dependencies, zero external CLI binaries, and zero temporary files:
//! - Header-only `probe_session()` scans EBML `Tracks` + `Attachments` (`manifest.json`)
//!   and stops before reading audio `Cluster` payloads.
//! - Full `load()` demuxes `A_FLAC` (into `flac::decode_flac_owned_bytes` in parallel)
//!   and `A_PCM/INT/LIT` / `A_PCM/FLOAT/IEEE` (directly into planar `f32` channels).

use crate::ingest::flac;
use crate::ingest::tp7::{self, Tp7Manifest, Tp7StereoPair};
use crate::ingest::wav;
use crate::ingest::{
    IngestError, IngestOptions, MultitrackSession, MultitrackSource, SessionMetadata, SessionProbe,
    SourceKind, StemChannels, StemTrack, MAX_PREALLOC_FRAMES, MAX_ZERO_FILL_FRAMES,
};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

// EBML / Matroska element IDs (spec §3, §6.1).
const EBML_ID_HEADER: u32 = 0x1A45_DFA3;
const EBML_ID_DOCTYPE: u32 = 0x4282;
const EBML_ID_SEGMENT: u32 = 0x1853_8067;

// Segment top-level children.
const EBML_ID_SEEK_HEAD: u32 = 0x114D_9B74;
const EBML_ID_INFO: u32 = 0x1549_A966;
const EBML_ID_TRACKS: u32 = 0x1654_AE6B;
const EBML_ID_CHAPTERS: u32 = 0x1043_A770;
const EBML_ID_CLUSTER: u32 = 0x1F43_B675;
const EBML_ID_CUES: u32 = 0x1C53_BB6B;
const EBML_ID_ATTACHMENTS: u32 = 0x1941_A469;
const EBML_ID_TAGS: u32 = 0x1254_C367;

// Tracks subtree.
const EBML_ID_TRACK_ENTRY: u32 = 0xAE;
const EBML_ID_TRACK_NUMBER: u32 = 0xD7;
const EBML_ID_TRACK_TYPE: u32 = 0x83;
const EBML_ID_CODEC_ID: u32 = 0x86;
const EBML_ID_CODEC_PRIVATE: u32 = 0x63A2;
const EBML_ID_AUDIO: u32 = 0xE1;
const EBML_ID_SAMPLING_FREQ: u32 = 0xB5;
const EBML_ID_CHANNELS: u32 = 0x9F;
const EBML_ID_BIT_DEPTH: u32 = 0x6264;

// Attachments subtree.
const EBML_ID_ATTACHED_FILE: u32 = 0x61A7;
const EBML_ID_FILE_NAME: u32 = 0x466E;
const EBML_ID_FILE_DATA: u32 = 0x465C;

// Cluster subtree.
const EBML_ID_SIMPLE_BLOCK: u32 = 0xA3;
const EBML_ID_BLOCK_GROUP: u32 = 0xA0;
const EBML_ID_BLOCK: u32 = 0xA1;

const TRACK_TYPE_AUDIO: u64 = 2;
const MAX_ATTACHMENTS_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TRACKS_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CODEC_PRIVATE_BYTES: usize = 16 * 1024 * 1024;
const MAX_BLOCK_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MkaCodec {
    Flac,
    PcmIntLit,
    PcmFloatIeee,
}

#[derive(Debug, Clone)]
struct MkaAudioTrack {
    track_number: u64,
    codec_id: String,
    codec: MkaCodec,
    codec_private: Vec<u8>,
    sampling_frequency: f64,
    channels: u64,
    bit_depth: Option<u16>,
}

#[derive(Debug)]
struct ParsedMkaHeader {
    manifest: Tp7Manifest,
    audio_tracks: Vec<MkaAudioTrack>,
    /// Indices into `manifest.stereo_pairs` for present pairs, sorted ascending by `pair_index`.
    present_pair_indices: Vec<usize>,
    first_cluster_offset: Option<u64>,
    segment_end_offset: Option<u64>,
}

/// Pure-Rust StlipSeven Matroska Audio (`.mka`) source.
#[derive(Debug, Clone)]
pub struct MkaSource {
    path: PathBuf,
}

impl MkaSource {
    /// Creates a new `.mka` source pointing to `path`.
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub(crate) fn probe_session(
        &self,
        options: &IngestOptions,
    ) -> Result<SessionProbe, IngestError> {
        let (header, _, _) = parse_mka_header(&self.path)?;
        let metadata = tp7::build_session_metadata(&header.manifest)?;
        let tracks = tp7::probe_manifest_tracks(&header.manifest, options);

        Ok(SessionProbe {
            source_path: self.path.clone(),
            source_kind: SourceKind::MkaArchive,
            name: tp7::manifest_session_name(&header.manifest, &self.path),
            metadata,
            tracks,
        })
    }

    pub(crate) fn open_stream(
        &self,
        options: &IngestOptions,
    ) -> Result<crate::ingest::stream::InMemoryChunkReader, IngestError> {
        let session = std::sync::Arc::new(self.load(options)?);
        Ok(crate::ingest::stream::InMemoryChunkReader::from_arc_session(session))
    }
}

impl MultitrackSource for MkaSource {
    fn kind(&self) -> SourceKind {
        SourceKind::MkaArchive
    }

    fn probe(&self) -> Result<SessionMetadata, IngestError> {
        self.probe_session(&IngestOptions::default())
            .map(|probe| probe.metadata)
    }

    fn load(&self, options: &IngestOptions) -> Result<MultitrackSession, IngestError> {
        let (header, mut reader, file_len) = parse_mka_header(&self.path)?;
        let session_meta = tp7::build_session_metadata(&header.manifest)?;
        let manifest = &header.manifest;

        let mut selected_present_slots: Vec<SelectedPresentSlot> = Vec::new();
        let mut track_to_slot: HashMap<u64, usize> = HashMap::new();
        let mut zero_filled_tracks: Vec<StemTrack> = Vec::new();

        // Map each present pair `P[i]` to its container-order audio track `T[i]`.
        for (track, &pair_idx) in header
            .audio_tracks
            .iter()
            .zip(header.present_pair_indices.iter())
        {
            let pair = &manifest.stereo_pairs[pair_idx];
            let selected = options.include_silent || pair.has_audio;
            if !selected {
                continue;
            }
            let slot_idx = selected_present_slots.len();
            let buffer = match track.codec {
                MkaCodec::Flac => SlotBuffer::Flac(track.codec_private.clone()),
                MkaCodec::PcmIntLit => {
                    let prealloc = manifest.num_frames.min(MAX_PREALLOC_FRAMES);
                    SlotBuffer::Pcm {
                        channels: [Vec::with_capacity(prealloc), Vec::with_capacity(prealloc)],
                        is_float: false,
                    }
                }
                MkaCodec::PcmFloatIeee => {
                    let prealloc = manifest.num_frames.min(MAX_PREALLOC_FRAMES);
                    SlotBuffer::Pcm {
                        channels: [Vec::with_capacity(prealloc), Vec::with_capacity(prealloc)],
                        is_float: true,
                    }
                }
            };
            track_to_slot.insert(track.track_number, slot_idx);
            selected_present_slots.push(SelectedPresentSlot { pair_idx, buffer });
        }

        // Absent pairs (no track in container) are zero-filled only when `include_silent` is set.
        if options.include_silent {
            for pair in &manifest.stereo_pairs {
                if !tp7::is_present_pair(pair) {
                    zero_filled_tracks.push(tp7::zero_filled_track(manifest, pair)?);
                }
            }
        }

        // Demux all Clusters sequentially in a single pass.
        if !selected_present_slots.is_empty() {
            if manifest.num_frames > 0
                && header.segment_end_offset.is_some_and(|end| end > file_len)
            {
                return Err(IngestError::InvalidMatroska(
                    "Matroska Segment extends past end of file".to_owned(),
                ));
            }
            let cluster_off = if manifest.num_frames > 0 {
                Some(header.first_cluster_offset.ok_or_else(|| {
                    IngestError::InvalidMatroska("missing Cluster element in .mka".to_owned())
                })?)
            } else {
                header.first_cluster_offset
            };
            if let Some(cluster_off) = cluster_off {
                reader
                    .seek(SeekFrom::Start(cluster_off))
                    .map_err(|source| IngestError::Io {
                        path: self.path.clone(),
                        source,
                    })?;
                demux_clusters(
                    &mut reader,
                    &self.path,
                    header.segment_end_offset,
                    file_len,
                    manifest.bit_depth,
                    &track_to_slot,
                    &mut selected_present_slots,
                )?;
            }
        }

        // Drop Vec<u8> doubling slack on demuxed A_FLAC buffers before parallel decode.
        for slot in &mut selected_present_slots {
            if let SlotBuffer::Flac(buf) = &mut slot.buffer {
                buf.shrink_to_fit();
            }
        }

        // Decode selected tracks (A_FLAC in parallel via rayon, PCM already de-interleaved).
        let mut tracks: Vec<StemTrack> = selected_present_slots
            .into_par_iter()
            .map(|slot| {
                let pair = &manifest.stereo_pairs[slot.pair_idx];
                finalize_slot(slot.buffer, manifest, pair, options)
            })
            .collect::<Result<Vec<_>, _>>()?;

        tracks.extend(zero_filled_tracks);
        tracks.sort_by_key(|t| t.track_index);

        if tracks.is_empty() {
            return Err(IngestError::EmptySession(self.path.clone()));
        }

        Ok(MultitrackSession {
            source_path: self.path.clone(),
            source_kind: SourceKind::MkaArchive,
            name: tp7::manifest_session_name(manifest, &self.path),
            metadata: session_meta,
            tracks,
        })
    }
}

enum SlotBuffer {
    Flac(Vec<u8>),
    Pcm {
        channels: [Vec<f32>; 2],
        is_float: bool,
    },
}

struct SelectedPresentSlot {
    pair_idx: usize,
    buffer: SlotBuffer,
}

fn finalize_slot(
    buffer: SlotBuffer,
    manifest: &Tp7Manifest,
    pair: &Tp7StereoPair,
    options: &IngestOptions,
) -> Result<StemTrack, IngestError> {
    let is_odd_mono = pair.right_channel == pair.left_channel;
    let name = tp7::pair_track_name(pair, !is_odd_mono);

    let mut channels = match buffer {
        SlotBuffer::Flac(bytes) => {
            let (info, ch) = flac::decode_flac_owned_bytes(bytes)?;
            if info.sample_rate != manifest.sample_rate {
                return Err(IngestError::SampleRateMismatch {
                    expected: manifest.sample_rate,
                    found: info.sample_rate,
                    path: PathBuf::from(pair.flac_filename.as_deref().unwrap_or("track")),
                });
            }
            ch
        }
        SlotBuffer::Pcm { channels: [l, r], .. } => vec![l, r],
    };

    if channels.is_empty() {
        return Err(IngestError::InvalidMatroska(format!(
            "decoded zero channels for pair {}",
            pair.pair_index
        )));
    }

    let mut audio = if is_odd_mono || channels.len() == 1 {
        StemChannels::Mono(channels.remove(0))
    } else {
        let right = channels.remove(1);
        let left = channels.remove(0);
        StemChannels::Stereo([left, right])
    };

    if audio.is_empty() && manifest.num_frames > 0 {
        return Err(IngestError::InvalidMatroska(format!(
            "pair {} decoded zero frames (expected {})",
            pair.pair_index, manifest.num_frames
        )));
    }

    if audio.len() < manifest.num_frames {
        if manifest.num_frames > MAX_ZERO_FILL_FRAMES {
            return Err(IngestError::InvalidManifest(format!(
                "manifest num_frames ({}) exceeds maximum zero-fill limit ({MAX_ZERO_FILL_FRAMES})",
                manifest.num_frames
            )));
        }
        audio.pad_to(manifest.num_frames);
    }

    match &mut audio {
        StemChannels::Mono(ch) => ch.shrink_to_fit(),
        StemChannels::Stereo([l, r]) => {
            l.shrink_to_fit();
            r.shrink_to_fit();
        }
    }

    let is_silent = pair.is_digital_zero || audio.peak_dbfs() <= options.silence_threshold_dbfs;
    Ok(StemTrack {
        track_index: pair.pair_index,
        source_channels: (pair.left_channel, pair.right_channel),
        name,
        audio,
        is_silent,
    })
}

fn parse_mka_header(path: &Path) -> Result<(ParsedMkaHeader, BufReader<File>, u64), IngestError> {
    let file = File::open(path).map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let file_len = file
        .metadata()
        .map_err(|source| IngestError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    let mut reader = BufReader::new(file);

    // 1. EBML header element.
    let hdr_id = read_ebml_id(&mut reader, path)?;
    if hdr_id != Some(EBML_ID_HEADER) {
        return Err(IngestError::InvalidMatroska(
            "missing EBML header element (0x1A45DFA3)".to_owned(),
        ));
    }
    let hdr_size = match read_ebml_size(&mut reader, path)? {
        Some(Some(sz)) => sz,
        _ => {
            return Err(IngestError::InvalidMatroska(
                "invalid or unknown EBML header size".to_owned(),
            ));
        }
    };
    if hdr_size > 1024 * 1024 {
        return Err(IngestError::InvalidMatroska(
            "EBML header exceeds maximum allowed size".to_owned(),
        ));
    }
    let mut hdr_body = vec![0u8; hdr_size as usize];
    reader
        .read_exact(&mut hdr_body)
        .map_err(|source| IngestError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    let mut saw_doctype = false;
    for (cid, data) in iter_ebml_children(&hdr_body)? {
        if cid == EBML_ID_DOCTYPE {
            saw_doctype = true;
            let doctype = trim_nul_ascii(data);
            if doctype != "matroska" {
                return Err(IngestError::InvalidMatroska(format!(
                    "unsupported EBML DocType '{doctype}', expected 'matroska'"
                )));
            }
        }
    }
    if !saw_doctype {
        return Err(IngestError::InvalidMatroska(
            "EBML header missing DocType element (0x4282)".to_owned(),
        ));
    }

    // 2. Segment element (may have unknown size).
    let seg_id = read_ebml_id(&mut reader, path)?;
    if seg_id != Some(EBML_ID_SEGMENT) {
        return Err(IngestError::InvalidMatroska(
            "missing Matroska Segment element (0x18538067)".to_owned(),
        ));
    }
    let seg_size = read_ebml_size(&mut reader, path)?.ok_or_else(|| {
        IngestError::InvalidMatroska("truncated Segment element size".to_owned())
    })?;
    let seg_data_start = current_pos(&mut reader, path)?;
    let segment_end_offset = seg_size.map(|sz| seg_data_start.saturating_add(sz));

    // 3. Walk direct Segment children until both Tracks and Attachments are found
    //    (stopping before reading Cluster audio data on mkvmerge-ordered files).
    let mut audio_tracks: Option<Vec<MkaAudioTrack>> = None;
    let mut manifest_raw: Option<Vec<u8>> = None;
    let mut first_cluster_offset: Option<u64> = None;

    let seg_bound = segment_end_offset.unwrap_or(file_len).min(file_len);
    loop {
        let pos = current_pos(&mut reader, path)?;
        if segment_end_offset.is_some_and(|end| pos >= end) {
            break;
        }
        let Some(eid) = read_ebml_id(&mut reader, path)? else {
            break;
        };
        let Some(size_opt) = read_ebml_size(&mut reader, path)? else {
            return Err(IngestError::InvalidMatroska(
                "truncated Segment child element size".to_owned(),
            ));
        };

        match eid {
            EBML_ID_TRACKS => {
                let sz = size_opt.ok_or_else(|| {
                    IngestError::InvalidMatroska("Tracks element has unknown size".to_owned())
                })?;
                if sz > MAX_TRACKS_BYTES {
                    return Err(IngestError::InvalidMatroska(format!(
                        "Tracks element ({sz} bytes) exceeds limit ({MAX_TRACKS_BYTES} bytes)"
                    )));
                }
                let mut body = vec![0u8; sz as usize];
                reader
                    .read_exact(&mut body)
                    .map_err(|source| IngestError::Io {
                        path: path.to_path_buf(),
                        source,
                    })?;
                audio_tracks = Some(parse_tracks_element(&body)?);
            }
            EBML_ID_ATTACHMENTS => {
                let sz = size_opt.ok_or_else(|| {
                    IngestError::InvalidMatroska("Attachments element has unknown size".to_owned())
                })?;
                if sz > MAX_ATTACHMENTS_BYTES {
                    return Err(IngestError::InvalidMatroska(format!(
                        "Attachments element ({sz} bytes) exceeds 16 MiB limit"
                    )));
                }
                let mut body = vec![0u8; sz as usize];
                reader
                    .read_exact(&mut body)
                    .map_err(|source| IngestError::Io {
                        path: path.to_path_buf(),
                        source,
                    })?;
                manifest_raw = extract_attachment(&body, "manifest.json")?;
            }
            EBML_ID_CLUSTER => {
                if first_cluster_offset.is_none() {
                    first_cluster_offset = Some(pos);
                }
                if audio_tracks.is_some() && manifest_raw.is_some() {
                    // Header-only fast path: do not scan past audio clusters.
                    break;
                }
                let sz = size_opt.ok_or_else(|| {
                    IngestError::InvalidMatroska(
                        "Cluster element with unknown size precedes Tracks/Attachments".to_owned(),
                    )
                })?;
                skip_bytes(&mut reader, path, sz, seg_bound)?;
            }
            _ => {
                let sz = size_opt.ok_or_else(|| {
                    IngestError::InvalidMatroska(
                        "non-Cluster Segment element has unknown size".to_owned(),
                    )
                })?;
                skip_bytes(&mut reader, path, sz, seg_bound)?;
            }
        }
    }

    // 4. Validate manifest attachment.
    let manifest_bytes = manifest_raw.ok_or_else(|| {
        IngestError::InvalidManifest("missing manifest.json attachment in .mka".to_owned())
    })?;
    let manifest = tp7::parse_manifest_json(&manifest_bytes)?;
    if let Some(fmt) = manifest.backup_format.as_deref() {
        if !fmt.eq_ignore_ascii_case("mka") {
            return Err(IngestError::InvalidManifest(format!(
                "unexpected backup_format '{fmt}' in .mka manifest, expected 'mka'"
            )));
        }
    }

    // Spec §8 & §12.4: validate every non-empty `flac_filename` even inside `.mka`.
    for pair in &manifest.stereo_pairs {
        if let Some(raw_name) = pair.flac_filename.as_deref() {
            if !raw_name.trim().is_empty() {
                tp7::validate_manifest_filename(raw_name)?;
            }
        }
    }

    let mut present_pair_indices: Vec<usize> = manifest
        .stereo_pairs
        .iter()
        .enumerate()
        .filter(|(_, p)| tp7::is_present_pair(p))
        .map(|(idx, _)| idx)
        .collect();
    present_pair_indices.sort_by_key(|&idx| manifest.stereo_pairs[idx].pair_index);

    let audio_tracks = audio_tracks.ok_or_else(|| {
        IngestError::InvalidMatroska("missing Tracks element in .mka".to_owned())
    })?;

    // Spec §5: normative track-to-pair mapping by ascending `pair_index`.
    if audio_tracks.is_empty() {
        return Err(IngestError::InvalidMatroska(
            "no audio tracks found in .mka".to_owned(),
        ));
    }
    if audio_tracks.len() != present_pair_indices.len() {
        return Err(IngestError::InvalidMatroska(format!(
            "track count mismatch: .mka has {} audio track(s), manifest lists {} present pair(s)",
            audio_tracks.len(),
            present_pair_indices.len()
        )));
    }

    for (track, &pair_idx) in audio_tracks.iter().zip(present_pair_indices.iter()) {
        validate_audio_track(track, &manifest, &manifest.stereo_pairs[pair_idx])?;
    }

    Ok((
        ParsedMkaHeader {
            manifest,
            audio_tracks,
            present_pair_indices,
            first_cluster_offset,
            segment_end_offset,
        },
        reader,
        file_len,
    ))
}

fn validate_audio_track(
    track: &MkaAudioTrack,
    manifest: &Tp7Manifest,
    pair: &Tp7StereoPair,
) -> Result<(), IngestError> {
    if track.channels != 2 {
        return Err(IngestError::InvalidMatroska(format!(
            "pair {} track {} has {} channel(s), expected 2",
            pair.pair_index, track.track_number, track.channels
        )));
    }
    let track_sr = track.sampling_frequency.round();
    if !track_sr.is_finite() || track_sr <= 0.0 || track_sr as u32 != manifest.sample_rate {
        return Err(IngestError::InvalidMatroska(format!(
            "pair {} track {} sample rate {} Hz does not match manifest {} Hz",
            pair.pair_index, track.track_number, track.sampling_frequency, manifest.sample_rate
        )));
    }

    match track.codec {
        MkaCodec::Flac => {
            if !manifest.sample_format.eq_ignore_ascii_case("pcm") {
                return Err(IngestError::InvalidMatroska(format!(
                    "pair {} uses A_FLAC but manifest sample_format is '{}'",
                    pair.pair_index, manifest.sample_format
                )));
            }
            let info = flac::inspect_flac_streaminfo(&track.codec_private).ok_or_else(|| {
                IngestError::InvalidMatroska(format!(
                    "pair {} track {} missing valid FLAC STREAMINFO in CodecPrivate",
                    pair.pair_index, track.track_number
                ))
            })?;
            if info.channels != 2 {
                return Err(IngestError::InvalidMatroska(format!(
                    "pair {} FLAC STREAMINFO has {} channel(s), expected 2",
                    pair.pair_index, info.channels
                )));
            }
            if info.sample_rate != manifest.sample_rate {
                return Err(IngestError::InvalidMatroska(format!(
                    "pair {} FLAC STREAMINFO sample rate {} Hz != manifest {} Hz",
                    pair.pair_index, info.sample_rate, manifest.sample_rate
                )));
            }
            if info.bits_per_sample != manifest.bit_depth {
                return Err(IngestError::InvalidMatroska(format!(
                    "pair {} FLAC STREAMINFO bit depth {} != manifest {}",
                    pair.pair_index, info.bits_per_sample, manifest.bit_depth
                )));
            }
            if let Some(bd) = track.bit_depth {
                if bd != manifest.bit_depth {
                    return Err(IngestError::InvalidMatroska(format!(
                        "pair {} track {} BitDepth {} != manifest {}",
                        pair.pair_index, track.track_number, bd, manifest.bit_depth
                    )));
                }
            }
        }
        MkaCodec::PcmIntLit => {
            if !manifest.sample_format.eq_ignore_ascii_case("pcm") {
                return Err(IngestError::InvalidMatroska(format!(
                    "pair {} uses '{}' but manifest sample_format is '{}'",
                    pair.pair_index, track.codec_id, manifest.sample_format
                )));
            }
            if track.bit_depth != Some(manifest.bit_depth) {
                return Err(IngestError::InvalidMatroska(format!(
                    "pair {} track {} BitDepth {:?} != manifest {}",
                    pair.pair_index, track.track_number, track.bit_depth, manifest.bit_depth
                )));
            }
        }
        MkaCodec::PcmFloatIeee => {
            if !manifest.sample_format.eq_ignore_ascii_case("float") {
                return Err(IngestError::InvalidMatroska(format!(
                    "pair {} uses '{}' but manifest sample_format is '{}'",
                    pair.pair_index, track.codec_id, manifest.sample_format
                )));
            }
            if manifest.bit_depth != 32 || track.bit_depth != Some(32) {
                return Err(IngestError::InvalidMatroska(format!(
                    "pair {} float PCM track requires 32-bit depth (track={:?}, manifest={})",
                    pair.pair_index, track.bit_depth, manifest.bit_depth
                )));
            }
        }
    }

    Ok(())
}

fn parse_tracks_element(body: &[u8]) -> Result<Vec<MkaAudioTrack>, IngestError> {
    let mut audio_tracks = Vec::new();
    let mut seen_track_numbers = HashSet::new();
    for (cid, data) in iter_ebml_children(body)? {
        if cid != EBML_ID_TRACK_ENTRY {
            continue;
        }
        let mut track_number: Option<u64> = None;
        let mut track_type: u64 = 0;
        let mut codec_id = String::new();
        let mut codec_private = Vec::new();
        let mut sampling_frequency = 8000.0_f64;
        let mut channels: u64 = 1;
        let mut bit_depth: Option<u16> = None;

        for (fid, fdata) in iter_ebml_children(data)? {
            match fid {
                EBML_ID_TRACK_NUMBER => track_number = Some(parse_ebml_uint(fdata)),
                EBML_ID_TRACK_TYPE => track_type = parse_ebml_uint(fdata),
                EBML_ID_CODEC_ID => codec_id = trim_nul_ascii(fdata).to_owned(),
                EBML_ID_CODEC_PRIVATE => {
                    if fdata.len() > MAX_CODEC_PRIVATE_BYTES {
                        return Err(IngestError::InvalidMatroska(
                            "CodecPrivate exceeds 16 MiB limit".to_owned(),
                        ));
                    }
                    codec_private = fdata.to_vec();
                }
                EBML_ID_AUDIO => {
                    for (aid, adata) in iter_ebml_children(fdata)? {
                        match aid {
                            EBML_ID_SAMPLING_FREQ => {
                                sampling_frequency = parse_ebml_float(adata)?;
                            }
                            EBML_ID_CHANNELS => channels = parse_ebml_uint(adata),
                            EBML_ID_BIT_DEPTH => {
                                let raw_bd = parse_ebml_uint(adata);
                                bit_depth = u16::try_from(raw_bd).ok();
                            }
                            _ => {}
                        }
                    }
                }
                _ => {} // Ignore Name, UID, Language, etc. (spec §3, §5).
            }
        }

        if track_type != TRACK_TYPE_AUDIO {
            continue;
        }
        let track_number = track_number.ok_or_else(|| {
            IngestError::InvalidMatroska("audio TrackEntry missing TrackNumber".to_owned())
        })?;
        if track_number == 0 {
            return Err(IngestError::InvalidMatroska(
                "audio TrackEntry has invalid TrackNumber 0".to_owned(),
            ));
        }
        if !seen_track_numbers.insert(track_number) {
            return Err(IngestError::InvalidMatroska(format!(
                "duplicate audio TrackNumber {track_number}"
            )));
        }
        let codec = match codec_id.as_str() {
            "A_FLAC" => MkaCodec::Flac,
            "A_PCM/INT/LIT" => MkaCodec::PcmIntLit,
            "A_PCM/FLOAT/IEEE" => MkaCodec::PcmFloatIeee,
            other => {
                return Err(IngestError::InvalidMatroska(format!(
                    "unsupported audio CodecID '{other}'"
                )));
            }
        };
        audio_tracks.push(MkaAudioTrack {
            track_number,
            codec_id,
            codec,
            codec_private,
            sampling_frequency,
            channels,
            bit_depth,
        });
    }
    Ok(audio_tracks)
}

fn extract_attachment(body: &[u8], target_name: &str) -> Result<Option<Vec<u8>>, IngestError> {
    for (cid, data) in iter_ebml_children(body)? {
        if cid != EBML_ID_ATTACHED_FILE {
            continue;
        }
        let mut name: Option<String> = None;
        let mut file_data: Option<Vec<u8>> = None;
        for (fid, fdata) in iter_ebml_children(data)? {
            match fid {
                EBML_ID_FILE_NAME => {
                    name = Some(String::from_utf8_lossy(fdata).into_owned());
                }
                EBML_ID_FILE_DATA => {
                    file_data = Some(fdata.to_vec());
                }
                _ => {}
            }
        }
        if name.as_deref() == Some(target_name) {
            return Ok(file_data);
        }
    }
    Ok(None)
}

fn demux_clusters<R: Read + Seek>(
    reader: &mut R,
    path: &Path,
    segment_end_offset: Option<u64>,
    file_len: u64,
    bit_depth: u16,
    track_to_slot: &HashMap<u64, usize>,
    slots: &mut [SelectedPresentSlot],
) -> Result<(), IngestError> {
    let mut block_buf = Vec::new();
    let mut pending_top_level: Option<(u32, Option<u64>)> = None;
    let seg_bound = segment_end_offset.unwrap_or(file_len).min(file_len);

    loop {
        let (eid, size_opt) = if let Some(pending) = pending_top_level.take() {
            pending
        } else {
            let pos = current_pos(reader, path)?;
            if segment_end_offset.is_some_and(|end| pos >= end) {
                break;
            }
            let Some(eid) = read_ebml_id(reader, path)? else {
                if segment_end_offset.is_some_and(|end| pos < end) {
                    return Err(IngestError::InvalidMatroska(
                        "unexpected EOF before end of Matroska Segment".to_owned(),
                    ));
                }
                break;
            };
            let Some(size_opt) = read_ebml_size(reader, path)? else {
                return Err(IngestError::InvalidMatroska(
                    "truncated Segment child element size".to_owned(),
                ));
            };
            (eid, size_opt)
        };

        if eid != EBML_ID_CLUSTER {
            let sz = size_opt.ok_or_else(|| {
                IngestError::InvalidMatroska(
                    "non-Cluster Segment element has unknown size".to_owned(),
                )
            })?;
            skip_bytes(reader, path, sz, seg_bound)?;
            continue;
        }

        let cluster_start = current_pos(reader, path)?;
        let cluster_end = size_opt.map(|sz| cluster_start.saturating_add(sz));
        if cluster_end.is_some_and(|end| end > seg_bound) {
            return Err(IngestError::InvalidMatroska(
                "Cluster extends past Segment/file boundary".to_owned(),
            ));
        }
        let child_bound = cluster_end.unwrap_or(seg_bound).min(seg_bound);

        loop {
            let pos = current_pos(reader, path)?;
            if cluster_end.is_some_and(|end| pos >= end)
                || segment_end_offset.is_some_and(|end| pos >= end)
            {
                break;
            }
            let Some(child_id) = read_ebml_id(reader, path)? else {
                if cluster_end.is_some() || segment_end_offset.is_some() {
                    return Err(IngestError::InvalidMatroska(
                        "unexpected EOF inside Cluster".to_owned(),
                    ));
                }
                break;
            };
            let Some(child_size_opt) = read_ebml_size(reader, path)? else {
                return Err(IngestError::InvalidMatroska(
                    "truncated Cluster child element size".to_owned(),
                ));
            };

            if cluster_end.is_none() && is_segment_top_level_id(child_id) {
                pending_top_level = Some((child_id, child_size_opt));
                break;
            }

            let child_size = child_size_opt.ok_or_else(|| {
                IngestError::InvalidMatroska("Cluster child element has unknown size".to_owned())
            })?;
            let child_data_pos = current_pos(reader, path)?;
            if child_size > child_bound.saturating_sub(child_data_pos) {
                return Err(IngestError::InvalidMatroska(
                    "Cluster child element exceeds Cluster/Segment/file boundary".to_owned(),
                ));
            }

            match child_id {
                EBML_ID_SIMPLE_BLOCK => {
                    if child_size > MAX_BLOCK_BYTES {
                        return Err(IngestError::InvalidMatroska(format!(
                            "SimpleBlock ({child_size} bytes) exceeds limit ({MAX_BLOCK_BYTES} bytes)"
                        )));
                    }
                    let block_len = usize::try_from(child_size).map_err(|_| {
                        IngestError::InvalidMatroska("SimpleBlock size overflow".to_owned())
                    })?;
                    read_into_vec(reader, path, block_len, &mut block_buf)?;
                    process_block(&block_buf, bit_depth, track_to_slot, slots)?;
                }
                EBML_ID_BLOCK_GROUP => {
                    if child_size > MAX_BLOCK_BYTES {
                        return Err(IngestError::InvalidMatroska(format!(
                            "BlockGroup ({child_size} bytes) exceeds limit ({MAX_BLOCK_BYTES} bytes)"
                        )));
                    }
                    let block_len = usize::try_from(child_size).map_err(|_| {
                        IngestError::InvalidMatroska("BlockGroup size overflow".to_owned())
                    })?;
                    read_into_vec(reader, path, block_len, &mut block_buf)?;
                    for (bid, bdata) in iter_ebml_children(&block_buf)? {
                        if bid == EBML_ID_BLOCK {
                            process_block(bdata, bit_depth, track_to_slot, slots)?;
                        }
                    }
                }
                _ => skip_bytes(reader, path, child_size, child_bound)?,
            }
        }
    }

    Ok(())
}

fn is_segment_top_level_id(id: u32) -> bool {
    matches!(
        id,
        EBML_ID_SEEK_HEAD
            | EBML_ID_INFO
            | EBML_ID_TRACKS
            | EBML_ID_CHAPTERS
            | EBML_ID_CLUSTER
            | EBML_ID_CUES
            | EBML_ID_ATTACHMENTS
            | EBML_ID_TAGS
    )
}

fn process_block(
    block: &[u8],
    bit_depth: u16,
    track_to_slot: &HashMap<u64, usize>,
    slots: &mut [SelectedPresentSlot],
) -> Result<(), IngestError> {
    let Some((track_num, hdr_len)) = read_vint_uint_slice(block) else {
        return Err(IngestError::InvalidMatroska(
            "truncated Block TrackNumber".to_owned(),
        ));
    };
    let Some(&slot_idx) = track_to_slot.get(&track_num) else {
        return Ok(());
    };
    if block.len() < hdr_len + 3 {
        return Err(IngestError::InvalidMatroska(
            "truncated Block header".to_owned(),
        ));
    }
    let flags = block[hdr_len + 2];
    let lacing = (flags >> 1) & 0x03;
    let payload = &block[hdr_len + 3..];

    let slot = &mut slots[slot_idx];
    for frame in extract_laced_frames(payload, lacing)? {
        match &mut slot.buffer {
            SlotBuffer::Flac(buf) => buf.extend_from_slice(frame),
            SlotBuffer::Pcm { channels, is_float } => {
                let frame_bytes = 2usize.checked_mul(usize::from(bit_depth / 8)).unwrap_or(0);
                if frame_bytes == 0 || frame.len() % frame_bytes != 0 {
                    return Err(IngestError::InvalidMatroska(format!(
                        "misaligned PCM block payload ({} bytes for {bit_depth}-bit stereo)",
                        frame.len()
                    )));
                }
                wav::deinterleave_pcm_bytes(frame, 2, bit_depth, *is_float, channels)?;
            }
        }
    }
    Ok(())
}

fn split_laced_payload<'a>(
    mut data: &'a [u8],
    sizes: &[usize],
    kind: &str,
) -> Result<Vec<&'a [u8]>, IngestError> {
    let mut frames = Vec::with_capacity(sizes.len() + 1);
    for &sz in sizes {
        if sz > data.len() {
            return Err(IngestError::InvalidMatroska(format!(
                "{kind} laced frame exceeds block payload"
            )));
        }
        let (frame, tail) = data.split_at(sz);
        frames.push(frame);
        data = tail;
    }
    frames.push(data);
    Ok(frames)
}

fn extract_laced_frames(payload: &[u8], lacing: u8) -> Result<Vec<&[u8]>, IngestError> {
    match lacing {
        0 => Ok(vec![payload]),
        1 => {
            // Xiph lacing.
            let Some((&count_minus_one, rest)) = payload.split_first() else {
                return Err(IngestError::InvalidMatroska(
                    "truncated Xiph lacing header".to_owned(),
                ));
            };
            let count = usize::from(count_minus_one) + 1;
            let mut pos = 0usize;
            let mut sizes = Vec::with_capacity(count - 1);
            for _ in 0..(count - 1) {
                let mut sz = 0usize;
                loop {
                    let Some(&b) = rest.get(pos) else {
                        return Err(IngestError::InvalidMatroska(
                            "truncated Xiph lace size".to_owned(),
                        ));
                    };
                    pos += 1;
                    sz = sz.checked_add(usize::from(b)).ok_or_else(|| {
                        IngestError::InvalidMatroska("Xiph lace size overflow".to_owned())
                    })?;
                    if b < 255 {
                        break;
                    }
                }
                sizes.push(sz);
            }
            split_laced_payload(&rest[pos..], &sizes, "Xiph")
        }
        2 => {
            // Fixed-size lacing.
            let Some((&count_minus_one, rest)) = payload.split_first() else {
                return Err(IngestError::InvalidMatroska(
                    "truncated fixed lacing header".to_owned(),
                ));
            };
            let count = usize::from(count_minus_one) + 1;
            if rest.is_empty() || rest.len() % count != 0 {
                return Err(IngestError::InvalidMatroska(
                    "fixed-size laced block payload not divisible by frame count".to_owned(),
                ));
            }
            let frame_len = rest.len() / count;
            Ok(rest.chunks_exact(frame_len).collect())
        }
        3 => {
            // EBML lacing (first frame unsigned VINT, subsequent frames signed delta VINT).
            let Some((&count_minus_one, rest)) = payload.split_first() else {
                return Err(IngestError::InvalidMatroska(
                    "truncated EBML lacing header".to_owned(),
                ));
            };
            let count = usize::from(count_minus_one) + 1;
            let mut pos = 0usize;
            let mut sizes = Vec::with_capacity(count - 1);
            if count > 1 {
                let (first_sz, n) = read_vint_uint_slice(rest).ok_or_else(|| {
                    IngestError::InvalidMatroska("truncated EBML lace initial size".to_owned())
                })?;
                pos += n;
                let mut prev = i64::try_from(first_sz).map_err(|_| {
                    IngestError::InvalidMatroska("EBML lace size overflow".to_owned())
                })?;
                sizes.push(prev as usize);
                for _ in 1..(count - 1) {
                    let (delta, dn) = read_vint_sint_slice(&rest[pos..]).ok_or_else(|| {
                        IngestError::InvalidMatroska("truncated EBML lace delta".to_owned())
                    })?;
                    pos += dn;
                    prev = prev.checked_add(delta).ok_or_else(|| {
                        IngestError::InvalidMatroska("EBML lace delta overflow".to_owned())
                    })?;
                    if prev < 0 {
                        return Err(IngestError::InvalidMatroska(
                            "negative EBML laced frame size".to_owned(),
                        ));
                    }
                    sizes.push(prev as usize);
                }
            }
            split_laced_payload(&rest[pos..], &sizes, "EBML")
        }
        _ => unreachable!(),
    }
}

fn read_ebml_id<R: Read>(reader: &mut R, path: &Path) -> Result<Option<u32>, IngestError> {
    let mut first = [0u8; 1];
    match reader.read(&mut first) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
            return read_ebml_id(reader, path);
        }
        Err(source) => {
            return Err(IngestError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    }
    let len = first[0].leading_zeros() as usize + 1;
    if len > 4 {
        return Err(IngestError::InvalidMatroska(
            "invalid EBML element ID length > 4".to_owned(),
        ));
    }
    let mut id = u32::from(first[0]);
    if len > 1 {
        let mut rest = [0u8; 3];
        reader
            .read_exact(&mut rest[..len - 1])
            .map_err(|source| IngestError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        for &b in &rest[..len - 1] {
            id = (id << 8) | u32::from(b);
        }
    }
    Ok(Some(id))
}

/// Reads an EBML element size. Returns `Ok(None)` at clean EOF, `Ok(Some(None))` for unknown size.
fn read_ebml_size<R: Read>(reader: &mut R, path: &Path) -> Result<Option<Option<u64>>, IngestError> {
    let mut first = [0u8; 1];
    match reader.read(&mut first) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
            return read_ebml_size(reader, path);
        }
        Err(source) => {
            return Err(IngestError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    }
    let len = first[0].leading_zeros() as usize + 1;
    if len > 8 {
        return Err(IngestError::InvalidMatroska(
            "invalid EBML VINT size length > 8".to_owned(),
        ));
    }
    let mask = if len == 8 { 0 } else { (1u8 << (8 - len)) - 1 };
    let mut val = u64::from(first[0] & mask);
    if len > 1 {
        let mut rest = [0u8; 7];
        reader
            .read_exact(&mut rest[..len - 1])
            .map_err(|source| IngestError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        for &b in &rest[..len - 1] {
            val = (val << 8) | u64::from(b);
        }
    }
    let unknown_sentinel = (1u64 << (7 * len)) - 1;
    if val == unknown_sentinel {
        Ok(Some(None))
    } else {
        Ok(Some(Some(val)))
    }
}

fn read_vint_uint_slice(buf: &[u8]) -> Option<(u64, usize)> {
    let &first = buf.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || buf.len() < len {
        return None;
    }
    let mask = if len == 8 { 0 } else { (1u8 << (8 - len)) - 1 };
    let mut val = u64::from(first & mask);
    for &b in &buf[1..len] {
        val = (val << 8) | u64::from(b);
    }
    Some((val, len))
}

fn read_vint_sint_slice(buf: &[u8]) -> Option<(i64, usize)> {
    let (raw, len) = read_vint_uint_slice(buf)?;
    let bias = (1i64 << (7 * len - 1)) - 1;
    let val = i64::try_from(raw).ok()?.checked_sub(bias)?;
    Some((val, len))
}

fn iter_ebml_children(buf: &[u8]) -> Result<Vec<(u32, &[u8])>, IngestError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let first_id = buf[pos];
        let id_len = first_id.leading_zeros() as usize + 1;
        if id_len > 4 || pos + id_len > buf.len() {
            return Err(IngestError::InvalidMatroska(
                "truncated or invalid EBML child element ID".to_owned(),
            ));
        }
        let mut id = u32::from(first_id);
        for &b in &buf[pos + 1..pos + id_len] {
            id = (id << 8) | u32::from(b);
        }
        pos += id_len;

        let Some((sz, sz_len)) = read_vint_uint_slice(&buf[pos..]) else {
            return Err(IngestError::InvalidMatroska(
                "truncated EBML child element size".to_owned(),
            ));
        };
        pos += sz_len;
        let unknown_sentinel = (1u64 << (7 * sz_len)) - 1;
        if sz == unknown_sentinel {
            return Err(IngestError::InvalidMatroska(
                "EBML child element has unknown size".to_owned(),
            ));
        }
        let sz_usize = usize::try_from(sz).map_err(|_| {
            IngestError::InvalidMatroska("EBML child element size overflow".to_owned())
        })?;
        if pos.saturating_add(sz_usize) > buf.len() {
            return Err(IngestError::InvalidMatroska(
                "EBML child element extends past parent boundary".to_owned(),
            ));
        }
        out.push((id, &buf[pos..pos + sz_usize]));
        pos += sz_usize;
    }
    Ok(out)
}

fn parse_ebml_uint(data: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in data.iter().take(8) {
        val = (val << 8) | u64::from(b);
    }
    val
}

fn parse_ebml_float(data: &[u8]) -> Result<f64, IngestError> {
    match data.len() {
        0 => Ok(0.0),
        4 => {
            let bytes = [data[0], data[1], data[2], data[3]];
            Ok(f64::from(f32::from_be_bytes(bytes)))
        }
        8 => {
            let bytes = [
                data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
            ];
            Ok(f64::from_be_bytes(bytes))
        }
        n => Err(IngestError::InvalidMatroska(format!(
            "invalid EBML float byte length {n}"
        ))),
    }
}

fn trim_nul_ascii(data: &[u8]) -> &str {
    let trimmed = match data.iter().position(|&b| b == 0) {
        Some(idx) => &data[..idx],
        None => data,
    };
    std::str::from_utf8(trimmed).unwrap_or("").trim()
}

fn current_pos<R: Seek>(reader: &mut R, path: &Path) -> Result<u64, IngestError> {
    reader.stream_position().map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn skip_bytes<R: Seek>(
    reader: &mut R,
    path: &Path,
    count: u64,
    bound: u64,
) -> Result<(), IngestError> {
    let pos = current_pos(reader, path)?;
    if count > bound.saturating_sub(pos) {
        return Err(IngestError::InvalidMatroska(
            "EBML element extends past container/file boundary".to_owned(),
        ));
    }
    let offset = i64::try_from(count).map_err(|_| {
        IngestError::InvalidMatroska("EBML element seek offset overflow".to_owned())
    })?;
    reader
        .seek(SeekFrom::Current(offset))
        .map(|_| ())
        .map_err(|source| IngestError::Io {
            path: path.to_path_buf(),
            source,
        })
}

fn read_into_vec<R: Read>(
    reader: &mut R,
    path: &Path,
    len: usize,
    out: &mut Vec<u8>,
) -> Result<(), IngestError> {
    out.clear();
    out.resize(len, 0);
    reader.read_exact(out).map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })
}
