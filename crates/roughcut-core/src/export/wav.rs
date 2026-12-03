//! Deterministic RIFF / RF64 WAV writer with `bext`/`acid`/`cue ` preservation (`docs/FEASIBILITY.md` §3.2, §5.5).

use crate::config::WavBitDepth;
use crate::export::quantize::{
    quantize_stereo_24bit_tpdf_bytes, sanitize_unit_sample, SplitMix64,
};
use crate::export::ExportError;
use crate::ingest::riff::{WAVE_FORMAT_IEEE_FLOAT, WAVE_FORMAT_PCM};
use crate::ingest::PreservedRiffChunk;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

/// Writes a 24-bit TPDF-dithered PCM or 32-bit float stereo WAV/RF64 file, preserving
/// `bext`, `acid`, `cue `, and `LIST/adtl` chunks with sample-accurate trim-silence offset updates.
#[allow(clippy::too_many_arguments)]
pub fn write_wav(
    path: &Path,
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
    bit_depth: WavBitDepth,
    preserve_riff: bool,
    raw_riff_chunks: &[PreservedRiffChunk],
    trimmed_leading_frames: usize,
) -> Result<u64, ExportError> {
    if left.len() != right.len() {
        return Err(ExportError::InvalidInput(
            "left and right stereo buffers must have equal length".to_owned(),
        ));
    }
    if sample_rate == 0 {
        return Err(ExportError::InvalidInput(
            "sample rate must be greater than zero".to_owned(),
        ));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let num_frames = left.len();
    let (pre_chunks, post_chunks) = if preserve_riff {
        prepare_preserved_chunks(raw_riff_chunks, trimmed_leading_frames, num_frames)
    } else {
        (Vec::new(), Vec::new())
    };

    let (audio_format, bits_per_sample, bytes_per_sample): (u16, u16, u64) = match bit_depth {
        WavBitDepth::Pcm24 => (WAVE_FORMAT_PCM, 24, 3),
        WavBitDepth::Float32 => (WAVE_FORMAT_IEEE_FLOAT, 32, 4),
    };
    let num_channels: u16 = 2;
    let block_align = num_channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);

    let data_size = (num_frames as u64)
        .saturating_mul(2)
        .saturating_mul(bytes_per_sample);
    let data_padded = data_size.saturating_add(data_size & 1);

    let mut riff_payload_size: u64 = 4; // "WAVE"
    riff_payload_size = riff_payload_size.saturating_add(8 + 16); // `fmt `
    for chunk in &pre_chunks {
        let sz = chunk.data.len() as u64;
        riff_payload_size = riff_payload_size.saturating_add(8 + sz + (sz & 1));
    }
    riff_payload_size = riff_payload_size.saturating_add(8 + data_padded);
    for chunk in &post_chunks {
        let sz = chunk.data.len() as u64;
        riff_payload_size = riff_payload_size.saturating_add(8 + sz + (sz & 1));
    }

    let use_rf64 = riff_payload_size > u64::from(u32::MAX);
    if use_rf64 {
        riff_payload_size = riff_payload_size.saturating_add(8 + 28); // `ds64`
    }

    let file = File::create(path)?;
    let mut writer = BufWriter::with_capacity(128 * 1024, file);
    let mut bytes_written: u64 = 0;

    if use_rf64 {
        writer.write_all(b"RF64")?;
        writer.write_all(&u32::MAX.to_le_bytes())?;
        writer.write_all(b"WAVE")?;
        // `ds64` chunk (28 bytes)
        writer.write_all(b"ds64")?;
        writer.write_all(&28_u32.to_le_bytes())?;
        writer.write_all(&riff_payload_size.to_le_bytes())?;
        writer.write_all(&data_size.to_le_bytes())?;
        writer.write_all(&(num_frames as u64).to_le_bytes())?;
        writer.write_all(&0_u32.to_le_bytes())?;
        bytes_written += 12 + 8 + 28;
    } else {
        writer.write_all(b"RIFF")?;
        writer.write_all(&(riff_payload_size as u32).to_le_bytes())?;
        writer.write_all(b"WAVE")?;
        bytes_written += 12;
    }

    // 16-byte `fmt ` chunk.
    writer.write_all(b"fmt ")?;
    writer.write_all(&16_u32.to_le_bytes())?;
    writer.write_all(&audio_format.to_le_bytes())?;
    writer.write_all(&num_channels.to_le_bytes())?;
    writer.write_all(&sample_rate.to_le_bytes())?;
    writer.write_all(&byte_rate.to_le_bytes())?;
    writer.write_all(&block_align.to_le_bytes())?;
    writer.write_all(&bits_per_sample.to_le_bytes())?;
    bytes_written += 24;

    for chunk in &pre_chunks {
        bytes_written += write_chunk(&mut writer, chunk)?;
    }

    // `data` chunk.
    writer.write_all(b"data")?;
    let data_hdr_size = if use_rf64 { u32::MAX } else { data_size as u32 };
    writer.write_all(&data_hdr_size.to_le_bytes())?;
    bytes_written += 8;

    match bit_depth {
        WavBitDepth::Pcm24 => {
            const CHUNK_FRAMES: usize = 16_384;
            let mut rng = SplitMix64::default();
            let mut buf = Vec::with_capacity(CHUNK_FRAMES * 6);
            for (l_chunk, r_chunk) in left.chunks(CHUNK_FRAMES).zip(right.chunks(CHUNK_FRAMES)) {
                buf.clear();
                quantize_stereo_24bit_tpdf_bytes(l_chunk, r_chunk, &mut rng, &mut buf);
                writer.write_all(&buf)?;
            }
        }
        WavBitDepth::Float32 => {
            let mut buf = Vec::with_capacity(num_frames.min(16_384) * 8);
            for (l_chunk, r_chunk) in left.chunks(16_384).zip(right.chunks(16_384)) {
                buf.clear();
                for (&l, &r) in l_chunk.iter().zip(r_chunk.iter()) {
                    buf.extend_from_slice(&sanitize_unit_sample(l).to_le_bytes());
                    buf.extend_from_slice(&sanitize_unit_sample(r).to_le_bytes());
                }
                writer.write_all(&buf)?;
            }
        }
    }
    bytes_written += data_size;

    if data_size & 1 == 1 {
        writer.write_all(&[0u8])?;
        bytes_written += 1;
    }

    for chunk in &post_chunks {
        bytes_written += write_chunk(&mut writer, chunk)?;
    }

    writer.flush()?;
    Ok(bytes_written)
}

fn write_chunk<W: Write>(writer: &mut W, chunk: &PreservedRiffChunk) -> Result<u64, ExportError> {
    let len = u32::try_from(chunk.data.len()).map_err(|_| {
        ExportError::InvalidInput("preserved RIFF chunk exceeds 4 GiB limit".to_owned())
    })?;
    writer.write_all(&chunk.id)?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&chunk.data)?;
    let mut written = 8 + chunk.data.len() as u64;
    if chunk.data.len() & 1 == 1 {
        writer.write_all(&[0u8])?;
        written += 1;
    }
    Ok(written)
}

fn prepare_preserved_chunks(
    raw_chunks: &[PreservedRiffChunk],
    trimmed_leading_frames: usize,
    final_frames: usize,
) -> (Vec<PreservedRiffChunk>, Vec<PreservedRiffChunk>) {
    let mut pre = Vec::new();
    let mut post = Vec::new();
    let mut surviving_cues: Option<HashSet<u32>> = None;

    for chunk in raw_chunks {
        match &chunk.id {
            b"bext" => {
                let mut data = chunk.data.clone();
                if trimmed_leading_frames > 0 && data.len() >= 346 {
                    let low = u32::from_le_bytes([data[338], data[339], data[340], data[341]]);
                    let high = u32::from_le_bytes([data[342], data[343], data[344], data[345]]);
                    let orig = (u64::from(high) << 32) | u64::from(low);
                    let shifted = orig.saturating_add(trimmed_leading_frames as u64);
                    data[338..342].copy_from_slice(&(shifted as u32).to_le_bytes());
                    data[342..346].copy_from_slice(&((shifted >> 32) as u32).to_le_bytes());
                }
                pre.push(PreservedRiffChunk { id: *b"bext", data });
            }
            b"acid" => {
                pre.push(chunk.clone());
            }
            b"cue " => {
                let (adjusted, ids) =
                    adjust_cue_chunk(&chunk.data, trimmed_leading_frames, final_frames);
                surviving_cues = Some(ids);
                if let Some(data) = adjusted {
                    post.push(PreservedRiffChunk { id: *b"cue ", data });
                }
            }
            _ => {}
        }
    }

    for chunk in raw_chunks {
        if &chunk.id == b"LIST" {
            if let Some(filtered) = filter_list_adtl_chunk(&chunk.data, surviving_cues.as_ref()) {
                post.push(PreservedRiffChunk {
                    id: *b"LIST",
                    data: filtered,
                });
            }
        }
    }

    (pre, post)
}

fn adjust_cue_chunk(
    payload: &[u8],
    trimmed_leading: usize,
    final_frames: usize,
) -> (Option<Vec<u8>>, HashSet<u32>) {
    let mut surviving_ids = HashSet::new();
    if payload.len() < 4 {
        return (None, surviving_ids);
    }
    let count = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    let max_entries = (payload.len() - 4) / 24;
    let n = count.min(max_entries);

    let trim_u64 = trimmed_leading as u64;
    let end_u64 = trim_u64.saturating_add(final_frames as u64);
    let mut entries = Vec::with_capacity(n * 24);
    let mut kept = 0u32;

    for i in 0..n {
        let base = 4 + i * 24;
        let entry = &payload[base..base + 24];
        let cue_id = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
        let position = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
        let sample_offset = u32::from_le_bytes([entry[20], entry[21], entry[22], entry[23]]);
        let effective = if sample_offset != 0 {
            u64::from(sample_offset)
        } else {
            u64::from(position)
        };

        if effective < trim_u64 || effective >= end_u64 {
            continue;
        }

        let mut updated = [0u8; 24];
        updated.copy_from_slice(entry);
        let shifted_offset = (effective - trim_u64) as u32;
        if sample_offset != 0 {
            updated[20..24].copy_from_slice(&shifted_offset.to_le_bytes());
        }
        if position != 0 || sample_offset == 0 {
            let shifted_pos = u64::from(position).saturating_sub(trim_u64) as u32;
            updated[4..8].copy_from_slice(&shifted_pos.to_le_bytes());
        }
        entries.extend_from_slice(&updated);
        surviving_ids.insert(cue_id);
        kept += 1;
    }

    if kept == 0 {
        return (None, surviving_ids);
    }

    let mut out = Vec::with_capacity(4 + entries.len());
    out.extend_from_slice(&kept.to_le_bytes());
    out.extend_from_slice(&entries);
    (Some(out), surviving_ids)
}

fn filter_list_adtl_chunk(
    payload: &[u8],
    surviving_cues: Option<&HashSet<u32>>,
) -> Option<Vec<u8>> {
    let Some(keep) = surviving_cues else {
        return Some(payload.to_vec());
    };
    if keep.is_empty() {
        return None;
    }
    if payload.len() < 4 || &payload[0..4] != b"adtl" {
        return Some(payload.to_vec());
    }

    let mut out = Vec::with_capacity(payload.len());
    out.extend_from_slice(b"adtl");
    let mut pos = 4usize;
    let mut any_kept = false;

    while pos + 8 <= payload.len() {
        let sub_id = &payload[pos..pos + 4];
        let sub_size = u32::from_le_bytes([
            payload[pos + 4],
            payload[pos + 5],
            payload[pos + 6],
            payload[pos + 7],
        ]) as usize;
        pos += 8;
        if pos + sub_size > payload.len() {
            break;
        }
        let sub_payload = &payload[pos..pos + sub_size];
        let include = if matches!(sub_id, b"labl" | b"note" | b"ltxt") && sub_payload.len() >= 4 {
            let cue_id = u32::from_le_bytes([
                sub_payload[0],
                sub_payload[1],
                sub_payload[2],
                sub_payload[3],
            ]);
            keep.contains(&cue_id)
        } else {
            true
        };

        if include {
            out.extend_from_slice(sub_id);
            out.extend_from_slice(&(sub_size as u32).to_le_bytes());
            out.extend_from_slice(sub_payload);
            if sub_size & 1 == 1 {
                out.push(0);
            }
            any_kept = true;
        }
        pos = pos.saturating_add(sub_size).saturating_add(sub_size & 1);
    }

    if any_kept {
        Some(out)
    } else {
        None
    }
}
