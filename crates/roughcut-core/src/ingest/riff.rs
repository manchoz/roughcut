//! Pure-Rust RIFF / RF64 WAV header & metadata scanner (`bext`, `acid`, `cue `, `LIST/adtl`).
//!
//! Shared across `.wav`, `.tp7/` (`riff_header_b64` / `riff_trailer_b64`), and `.wv` (`ID_RIFF_HEADER` / `ID_RIFF_TRAILER`).

use crate::ingest::{BwfMetadata, CueMarker, IngestError, PreservedRiffChunk};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

/// Standard PCM format tag in WAV `fmt ` chunk.
pub const WAVE_FORMAT_PCM: u16 = 0x0001;
/// IEEE Float format tag in WAV `fmt ` chunk.
pub const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
/// Extensible WAV format tag in WAV `fmt ` chunk.
pub const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

const KSDATAFORMAT_GUID_SUFFIX: [u8; 14] = [
    0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Parsed format & data-offset layout from a WAV or RF64 header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavHeaderInfo {
    pub is_rf64: bool,
    pub audio_format: u16,
    pub num_channels: u16,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub block_align: u16,
    pub data_offset: u64,
    pub data_size: u64,
    pub num_frames: usize,
    pub is_float: bool,
    pub file_size: u64,
}

/// Ancillary RIFF metadata extracted from WAV streams or header/trailer slices.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RiffMetadata {
    pub bwf: Option<BwfMetadata>,
    pub bpm_acid: Option<f32>,
    pub cue_markers: Vec<CueMarker>,
    pub raw_riff_chunks: Vec<PreservedRiffChunk>,
}

#[derive(Debug, Clone)]
struct RawCuePoint {
    cue_id: u32,
    position: u32,
    sample_offset: u32,
}

/// Parses a complete WAV/RF64 stream (`reader` starts at byte 0).
pub fn parse_wav_stream<R: Read + Seek>(
    reader: &mut R,
) -> Result<(WavHeaderInfo, RiffMetadata), IngestError> {
    let file_size = reader
        .seek(SeekFrom::End(0))
        .map_err(|e| IngestError::InvalidRiff(format!("failed to determine WAV length: {e}")))?;
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| IngestError::InvalidRiff(format!("failed to rewind WAV stream: {e}")))?;

    if file_size < 12 {
        return Err(IngestError::InvalidRiff(
            "WAV stream shorter than 12-byte RIFF header".to_owned(),
        ));
    }

    let mut head = [0u8; 12];
    reader
        .read_exact(&mut head)
        .map_err(|e| IngestError::InvalidRiff(format!("failed to read RIFF header: {e}")))?;

    let is_rf64 = match &head[0..4] {
        b"RIFF" => false,
        b"RF64" => true,
        other => {
            return Err(IngestError::InvalidRiff(format!(
                "expected RIFF or RF64 header, got {:?}",
                String::from_utf8_lossy(other)
            )));
        }
    };
    if &head[8..12] != b"WAVE" {
        return Err(IngestError::InvalidRiff(format!(
            "expected WAVE form type, got {:?}",
            String::from_utf8_lossy(&head[8..12])
        )));
    }

    parse_chunks_from_stream(reader, file_size, is_rf64, false)
}

/// Parses a standalone pre-`data` RIFF header slice (such as `.tp7/` `riff_header_b64` or `.wv` `ID_RIFF_HEADER`).
///
/// The slice typically terminates immediately after the 8-byte `data<size>` chunk header without audio bytes.
pub fn parse_riff_header_slice(
    bytes: &[u8],
) -> Result<(Option<WavHeaderInfo>, RiffMetadata), IngestError> {
    if bytes.len() < 12 {
        return Ok((None, RiffMetadata::default()));
    }
    let is_rf64 = match &bytes[0..4] {
        b"RIFF" => false,
        b"RF64" => true,
        _ => {
            return Err(IngestError::InvalidRiff(
                "RIFF header slice does not start with RIFF or RF64".to_owned(),
            ));
        }
    };
    if &bytes[8..12] != b"WAVE" {
        return Err(IngestError::InvalidRiff(
            "RIFF header slice is not WAVE".to_owned(),
        ));
    }
    let mut cursor = std::io::Cursor::new(bytes);
    cursor
        .seek(SeekFrom::Start(12))
        .map_err(|e| IngestError::InvalidRiff(e.to_string()))?;
    match parse_chunks_from_stream(&mut cursor, bytes.len() as u64, is_rf64, true) {
        Ok((hdr, meta)) => Ok((Some(hdr), meta)),
        Err(IngestError::InvalidRiff(_)) => {
            // Best-effort metadata scan even if header slice omitted `fmt ` or was truncated at `data`
            let meta = parse_riff_trailer_slice(&bytes[12..], 48_000);
            Ok((None, meta))
        }
        Err(err) => Err(err),
    }
}

/// Parses raw post-`data` RIFF chunks (`cue `, `LIST`, `acid`, `bext`, etc.) concatenated without a `RIFF....WAVE` wrapper.
#[must_use]
pub fn parse_riff_trailer_slice(bytes: &[u8], sample_rate: u32) -> RiffMetadata {
    let mut state = ChunkMetadataAccumulator::default();
    let mut pos = 0usize;
    while pos + 8 <= bytes.len() {
        let id: [u8; 4] = [bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        if pos + size > bytes.len() {
            break;
        }
        let payload = &bytes[pos..pos + size];
        state.consume_chunk(id, payload);
        pos = pos.saturating_add(size).saturating_add(size & 1);
    }
    state.finish(sample_rate)
}

/// Merges `extra` RIFF metadata (e.g., trailer chunks) into `base` without overwriting populated fields.
pub fn merge_riff_metadata(base: &mut RiffMetadata, extra: RiffMetadata) {
    if base.bwf.is_none() {
        base.bwf = extra.bwf;
    }
    if base.bpm_acid.is_none() {
        base.bpm_acid = extra.bpm_acid;
    }
    if base.cue_markers.is_empty() {
        base.cue_markers = extra.cue_markers;
    } else if !extra.cue_markers.is_empty() {
        let mut by_id: HashMap<u32, usize> = HashMap::new();
        for (idx, cue) in base.cue_markers.iter().enumerate() {
            by_id.insert(cue.cue_id, idx);
        }
        for cue in extra.cue_markers {
            if let Some(&idx) = by_id.get(&cue.cue_id) {
                if base.cue_markers[idx].label.is_empty() && !cue.label.is_empty() {
                    base.cue_markers[idx].label = cue.label;
                }
            } else {
                base.cue_markers.push(cue);
            }
        }
    }
    for chunk in extra.raw_riff_chunks {
        if !base
            .raw_riff_chunks
            .iter()
            .any(|existing| existing.id == chunk.id && existing.data == chunk.data)
        {
            base.raw_riff_chunks.push(chunk);
        }
    }
}

fn parse_chunks_from_stream<R: Read + Seek>(
    reader: &mut R,
    stream_len: u64,
    is_rf64: bool,
    header_slice_only: bool,
) -> Result<(WavHeaderInfo, RiffMetadata), IngestError> {
    let mut ds64_data_size: Option<u64> = None;
    let mut ds64_sample_count: Option<u64> = None;

    let mut fmt_audio_format: Option<u16> = None;
    let mut fmt_channels: Option<u16> = None;
    let mut fmt_sample_rate: Option<u32> = None;
    let mut fmt_bit_depth: Option<u16> = None;
    let mut fmt_block_align: Option<u16> = None;
    let mut fmt_is_float = false;

    let mut data_offset: Option<u64> = None;
    let mut data_size: Option<u64> = None;

    let mut meta_acc = ChunkMetadataAccumulator::default();
    let mut pos = reader
        .stream_position()
        .map_err(|e| IngestError::InvalidRiff(e.to_string()))?;

    while pos + 8 <= stream_len {
        reader
            .seek(SeekFrom::Start(pos))
            .map_err(|e| IngestError::InvalidRiff(e.to_string()))?;
        let mut chunk_hdr = [0u8; 8];
        if reader.read_exact(&mut chunk_hdr).is_err() {
            break;
        }
        let id = [chunk_hdr[0], chunk_hdr[1], chunk_hdr[2], chunk_hdr[3]];
        let chunk_size = u32::from_le_bytes([
            chunk_hdr[4],
            chunk_hdr[5],
            chunk_hdr[6],
            chunk_hdr[7],
        ]) as u64;
        let payload_start = pos + 8;

        if &id == b"data" {
            let resolved_size = if is_rf64 && chunk_size == 0xFFFF_FFFF {
                ds64_data_size.unwrap_or_else(|| stream_len.saturating_sub(payload_start))
            } else {
                chunk_size
            };
            data_offset = Some(payload_start);
            data_size = Some(resolved_size);

            if header_slice_only {
                break;
            }
            let padded_skip = resolved_size.saturating_add(resolved_size & 1);
            let next_pos = payload_start.saturating_add(padded_skip);
            if next_pos > stream_len {
                break;
            }
            pos = next_pos;
            continue;
        }

        // Clamp non-audio metadata chunk read to stream boundary and 16 MiB safety limit.
        let avail = stream_len.saturating_sub(payload_start);
        if chunk_size > avail || chunk_size > 16 * 1024 * 1024 {
            break;
        }

        if matches!(
            &id,
            b"ds64" | b"fmt " | b"bext" | b"acid" | b"cue " | b"LIST"
        ) {
            let mut payload = vec![0u8; chunk_size as usize];
            reader
                .read_exact(&mut payload)
                .map_err(|e| IngestError::InvalidRiff(e.to_string()))?;

            match &id {
                b"ds64" if payload.len() >= 24 => {
                    let _riff_sz = u64::from_le_bytes(payload[0..8].try_into().unwrap());
                    ds64_data_size = Some(u64::from_le_bytes(payload[8..16].try_into().unwrap()));
                    ds64_sample_count =
                        Some(u64::from_le_bytes(payload[16..24].try_into().unwrap()));
                }
                b"fmt " => {
                    let parsed = parse_fmt_chunk(&payload)?;
                    fmt_audio_format = Some(parsed.audio_format);
                    fmt_channels = Some(parsed.num_channels);
                    fmt_sample_rate = Some(parsed.sample_rate);
                    fmt_bit_depth = Some(parsed.bit_depth);
                    fmt_block_align = Some(parsed.block_align);
                    fmt_is_float = parsed.is_float;
                }
                _ => meta_acc.consume_chunk(id, &payload),
            }
        }

        pos = payload_start
            .saturating_add(chunk_size)
            .saturating_add(chunk_size & 1);
    }

    let audio_format = fmt_audio_format
        .ok_or_else(|| IngestError::InvalidRiff("missing WAV `fmt ` chunk".to_owned()))?;
    let num_channels = fmt_channels.unwrap_or(0);
    let sample_rate = fmt_sample_rate.unwrap_or(0);
    let bit_depth = fmt_bit_depth.unwrap_or(0);
    let block_align = fmt_block_align.unwrap_or(0);
    if num_channels == 0 || sample_rate == 0 || block_align == 0 {
        return Err(IngestError::InvalidRiff(
            "invalid zero channel count, sample rate, or block_align in `fmt ` chunk".to_owned(),
        ));
    }

    let data_offset = data_offset
        .ok_or_else(|| IngestError::InvalidRiff("missing WAV `data` chunk".to_owned()))?;
    let raw_data_size = data_size.unwrap_or(0);
    let effective_data_size = if header_slice_only {
        raw_data_size
    } else {
        raw_data_size.min(stream_len.saturating_sub(data_offset))
    };

    let max_frames = (effective_data_size / u64::from(block_align)) as usize;
    let num_frames = if is_rf64 {
        match ds64_sample_count {
            Some(c) if header_slice_only => usize::try_from(c).unwrap_or(usize::MAX),
            Some(c) => usize::try_from(c).unwrap_or(max_frames).min(max_frames),
            None => max_frames,
        }
    } else {
        max_frames
    };

    let header = WavHeaderInfo {
        is_rf64,
        audio_format,
        num_channels,
        sample_rate,
        bit_depth,
        block_align,
        data_offset,
        data_size: raw_data_size,
        num_frames,
        is_float: fmt_is_float,
        file_size: stream_len,
    };
    let metadata = meta_acc.finish(sample_rate);
    Ok((header, metadata))
}

struct ParsedFmt {
    audio_format: u16,
    num_channels: u16,
    sample_rate: u32,
    bit_depth: u16,
    block_align: u16,
    is_float: bool,
}

fn parse_fmt_chunk(payload: &[u8]) -> Result<ParsedFmt, IngestError> {
    if payload.len() < 16 {
        return Err(IngestError::InvalidRiff(
            "`fmt ` chunk shorter than 16 bytes".to_owned(),
        ));
    }
    let audio_format = u16::from_le_bytes([payload[0], payload[1]]);
    let num_channels = u16::from_le_bytes([payload[2], payload[3]]);
    let sample_rate = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let block_align = u16::from_le_bytes([payload[12], payload[13]]);
    let bits_per_sample = u16::from_le_bytes([payload[14], payload[15]]);

    let is_float = match audio_format {
        WAVE_FORMAT_PCM => false,
        WAVE_FORMAT_IEEE_FLOAT => true,
        WAVE_FORMAT_EXTENSIBLE => {
            if payload.len() < 40 {
                return Err(IngestError::InvalidRiff(
                    "WAVE_FORMAT_EXTENSIBLE `fmt ` chunk shorter than 40 bytes".to_owned(),
                ));
            }
            let sub_tag = u16::from_le_bytes([payload[24], payload[25]]);
            if payload[26..40] != KSDATAFORMAT_GUID_SUFFIX {
                return Err(IngestError::InvalidRiff(
                    "unsupported WAVE_FORMAT_EXTENSIBLE SubFormat GUID".to_owned(),
                ));
            }
            match sub_tag {
                WAVE_FORMAT_PCM => false,
                WAVE_FORMAT_IEEE_FLOAT => true,
                other => {
                    return Err(IngestError::InvalidRiff(format!(
                        "unsupported extensible WAV subformat tag 0x{other:04x}"
                    )));
                }
            }
        }
        other => {
            return Err(IngestError::InvalidRiff(format!(
                "unsupported WAV format tag 0x{other:04x} (expected PCM, IEEE Float, or Extensible)"
            )));
        }
    };

    let supported_depth = if is_float {
        matches!(bits_per_sample, 32 | 64)
    } else {
        matches!(bits_per_sample, 8 | 16 | 24 | 32)
    };
    if !supported_depth {
        return Err(IngestError::InvalidRiff(format!(
            "unsupported WAV bit depth {bits_per_sample} (float={is_float})"
        )));
    }

    Ok(ParsedFmt {
        audio_format,
        num_channels,
        sample_rate,
        bit_depth: bits_per_sample,
        block_align,
        is_float,
    })
}

#[derive(Default)]
struct ChunkMetadataAccumulator {
    bwf: Option<BwfMetadata>,
    bpm_acid: Option<f32>,
    cues: Vec<RawCuePoint>,
    labels: HashMap<u32, String>,
    notes: HashMap<u32, String>,
    raw_chunks: Vec<PreservedRiffChunk>,
}

impl ChunkMetadataAccumulator {
    fn consume_chunk(&mut self, id: [u8; 4], payload: &[u8]) {
        match &id {
            b"bext" => {
                self.bwf = parse_bext_chunk(payload);
                self.raw_chunks.push(PreservedRiffChunk {
                    id,
                    data: payload.to_vec(),
                });
            }
            b"acid" => {
                self.bpm_acid = parse_acid_chunk(payload);
                self.raw_chunks.push(PreservedRiffChunk {
                    id,
                    data: payload.to_vec(),
                });
            }
            b"cue " => {
                self.cues = parse_cue_chunk(payload);
                self.raw_chunks.push(PreservedRiffChunk {
                    id,
                    data: payload.to_vec(),
                });
            }
            b"LIST" => {
                if payload.len() >= 4 && &payload[0..4] == b"adtl" {
                    parse_adtl_subchunks(&payload[4..], &mut self.labels, &mut self.notes);
                }
                self.raw_chunks.push(PreservedRiffChunk {
                    id,
                    data: payload.to_vec(),
                });
            }
            _ => {}
        }
    }

    fn finish(self, sample_rate: u32) -> RiffMetadata {
        let sr = sample_rate.max(1) as f64;
        let mut cue_markers = Vec::with_capacity(self.cues.len());
        for c in self.cues {
            let offset = if c.sample_offset != 0 {
                u64::from(c.sample_offset)
            } else {
                u64::from(c.position)
            };
            let label = self
                .labels
                .get(&c.cue_id)
                .or_else(|| self.notes.get(&c.cue_id))
                .cloned()
                .unwrap_or_default();
            cue_markers.push(CueMarker {
                cue_id: c.cue_id,
                sample_offset: offset,
                time_seconds: offset as f64 / sr,
                label,
            });
        }
        RiffMetadata {
            bwf: self.bwf,
            bpm_acid: self.bpm_acid,
            cue_markers,
            raw_riff_chunks: self.raw_chunks,
        }
    }
}

fn decode_ascii_trimmed(slice: &[u8]) -> String {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).trim().to_owned()
}

fn parse_bext_chunk(payload: &[u8]) -> Option<BwfMetadata> {
    if payload.len() < 348 {
        return None;
    }
    let description = decode_ascii_trimmed(&payload[0..256]);
    let originator = decode_ascii_trimmed(&payload[256..288]);
    let originator_reference = decode_ascii_trimmed(&payload[288..320]);
    let origination_date = decode_ascii_trimmed(&payload[320..330]);
    let origination_time = decode_ascii_trimmed(&payload[330..338]);
    let time_ref_low = u32::from_le_bytes(payload[338..342].try_into().ok()?);
    let time_ref_high = u32::from_le_bytes(payload[342..346].try_into().ok()?);
    let time_reference_samples = (u64::from(time_ref_high) << 32) | u64::from(time_ref_low);
    let version = u16::from_le_bytes(payload[346..348].try_into().ok()?);

    let umid = if payload.len() >= 412 {
        let slice = &payload[348..412];
        if slice.iter().any(|&b| b != 0) {
            let mut arr = [0u8; 64];
            arr.copy_from_slice(slice);
            Some(arr)
        } else {
            None
        }
    } else {
        None
    };

    let coding_history = if payload.len() > 602 {
        decode_ascii_trimmed(&payload[602..])
    } else {
        String::new()
    };

    Some(BwfMetadata {
        description,
        originator,
        originator_reference,
        origination_date,
        origination_time,
        time_reference_samples,
        version,
        umid,
        coding_history,
    })
}

fn parse_acid_chunk(payload: &[u8]) -> Option<f32> {
    if payload.len() < 24 {
        return None;
    }
    let bpm = f32::from_le_bytes(payload[0x14..0x18].try_into().ok()?);
    if bpm.is_finite() && (20.0..=300.0).contains(&bpm) {
        Some(bpm)
    } else {
        None
    }
}

fn parse_cue_chunk(payload: &[u8]) -> Vec<RawCuePoint> {
    if payload.len() < 4 {
        return Vec::new();
    }
    let count = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    let max_entries = (payload.len() - 4) / 24;
    let n = count.min(max_entries);
    let mut cues = Vec::with_capacity(n);
    for i in 0..n {
        let base = 4 + i * 24;
        let cue_id = u32::from_le_bytes(payload[base..base + 4].try_into().unwrap());
        let position = u32::from_le_bytes(payload[base + 4..base + 8].try_into().unwrap());
        let sample_offset = u32::from_le_bytes(payload[base + 20..base + 24].try_into().unwrap());
        cues.push(RawCuePoint {
            cue_id,
            position,
            sample_offset,
        });
    }
    cues
}

fn parse_adtl_subchunks(
    data: &[u8],
    labels: &mut HashMap<u32, String>,
    notes: &mut HashMap<u32, String>,
) {
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let sub_id = &data[pos..pos + 4];
        let sub_size =
            u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
                as usize;
        pos += 8;
        if pos + sub_size > data.len() {
            break;
        }
        let sub_payload = &data[pos..pos + sub_size];
        if sub_id == b"labl" && sub_payload.len() >= 4 {
            let cue_id = u32::from_le_bytes(sub_payload[0..4].try_into().unwrap());
            labels.insert(cue_id, decode_ascii_trimmed(&sub_payload[4..]));
        } else if sub_id == b"note" && sub_payload.len() >= 4 {
            let cue_id = u32::from_le_bytes(sub_payload[0..4].try_into().unwrap());
            notes.insert(cue_id, decode_ascii_trimmed(&sub_payload[4..]));
        }
        pos = pos.saturating_add(sub_size).saturating_add(sub_size & 1);
    }
}
