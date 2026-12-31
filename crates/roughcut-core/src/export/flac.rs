//! Pure-Rust 24-bit lossless FLAC encoder with `VORBIS_COMMENT` & `PICTURE` blocks (`docs/FEASIBILITY.md` §3.2).

use crate::export::metadata::ExportMetadata;
use crate::export::quantize::quantize_stereo_24bit_tpdf;
use crate::export::ExportError;
use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::error::Verify;
use flacenc::source::MemSource;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

/// Encodes stereo `f32` audio as 24-bit lossless FLAC (level 5) with embedded Vorbis comments
/// and optional 500×500 PNG cover art (`METADATA_BLOCK_PICTURE`).
pub fn write_flac(
    path: &Path,
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
    meta: &ExportMetadata,
    cover_png: Option<&[u8]>,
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

    let samples = quantize_stereo_24bit_tpdf(left, right);

    let mut cfg = flacenc::config::Encoder::default();
    cfg.block_size = 4096;
    cfg.multithread = false;
    cfg.subframe_coding.qlpc.lpc_order = 8;
    cfg.subframe_coding.qlpc.quant_precision = 12;
    let verified = cfg
        .into_verified()
        .map_err(|(_, e)| ExportError::FlacEncode(format!("invalid flacenc config: {e:?}")))?;

    let source = MemSource::from_samples(&samples, 2, 24, sample_rate as usize);
    let flac_stream = flacenc::encode_with_fixed_block_size(&verified, source, verified.block_size)
        .map_err(|e| ExportError::FlacEncode(format!("flacenc encode failed: {e:?}")))?;

    let mut sink = ByteSink::new();
    flac_stream
        .write(&mut sink)
        .map_err(|e| ExportError::FlacEncode(format!("flacenc bit sink failed: {e:?}")))?;
    let raw = sink.as_slice();
    if raw.len() < 42 || &raw[0..4] != b"fLaC" {
        return Err(ExportError::FlacEncode(
            "flacenc produced malformed STREAMINFO header".to_owned(),
        ));
    }

    let vorbis = build_vorbis_comment_payload(meta);
    let picture = cover_png.map(build_picture_payload);

    let file = File::create(path)?;
    let mut writer = BufWriter::with_capacity(128 * 1024, file);
    let mut bytes_written: u64 = 0;

    // Write `fLaC` + `STREAMINFO` with `is_last = 0`.
    writer.write_all(b"fLaC")?;
    writer.write_all(&[raw[4] & 0x7F])?;
    writer.write_all(&raw[5..42])?;
    bytes_written += 42;

    // Write `VORBIS_COMMENT` (block type 4).
    bytes_written += write_metadata_block(&mut writer, 4, picture.is_none(), &vorbis)?;

    // Write optional `PICTURE` (block type 6).
    if let Some(pic) = picture {
        bytes_written += write_metadata_block(&mut writer, 6, true, &pic)?;
    }

    // Write encoded FLAC audio frames.
    let frames = &raw[42..];
    writer.write_all(frames)?;
    bytes_written += frames.len() as u64;

    writer.flush()?;
    Ok(bytes_written)
}

fn write_metadata_block<W: Write>(
    writer: &mut W,
    block_type: u8,
    is_last: bool,
    payload: &[u8],
) -> Result<u64, ExportError> {
    if payload.len() > 0x00FF_FFFF {
        return Err(ExportError::FlacEncode(
            "FLAC metadata block exceeds 16 MiB limit".to_owned(),
        ));
    }
    let len = payload.len() as u32;
    let first_byte = (block_type & 0x7F) | if is_last { 0x80 } else { 0x00 };
    let header = [
        first_byte,
        ((len >> 16) & 0xFF) as u8,
        ((len >> 8) & 0xFF) as u8,
        (len & 0xFF) as u8,
    ];
    writer.write_all(&header)?;
    writer.write_all(payload)?;
    Ok(4 + payload.len() as u64)
}

fn build_vorbis_comment_payload(meta: &ExportMetadata) -> Vec<u8> {
    let vendor = b"Rough/Cut";
    let mut entries = Vec::new();
    entries.push(format!("TITLE={}", meta.title));
    if let Some(artist) = &meta.artist {
        entries.push(format!("ARTIST={artist}"));
    }
    if let Some(album) = &meta.album {
        entries.push(format!("ALBUM={album}"));
    }
    if let Some((num, total)) = meta.track {
        entries.push(format!(
            "TRACKNUMBER={}",
            crate::export::metadata::format_track_tag(num, total)
        ));
    }
    entries.push(format!("DATE={}", meta.date));
    if let Some(bpm) = meta.bpm {
        entries.push(format!("BPM={:.1}", bpm));
    }
    entries.push(format!("COMMENT={}", meta.comment));

    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for entry in entries {
        let b = entry.as_bytes();
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    }
    out
}

fn build_picture_payload(png_bytes: &[u8]) -> Vec<u8> {
    let mime = b"image/png";
    let mut out = Vec::with_capacity(32 + mime.len() + png_bytes.len());
    out.extend_from_slice(&3_u32.to_be_bytes()); // Picture type 3: Cover (front)
    out.extend_from_slice(&(mime.len() as u32).to_be_bytes());
    out.extend_from_slice(mime);
    out.extend_from_slice(&0_u32.to_be_bytes()); // Description length = 0
    out.extend_from_slice(&500_u32.to_be_bytes()); // Width
    out.extend_from_slice(&500_u32.to_be_bytes()); // Height
    out.extend_from_slice(&32_u32.to_be_bytes()); // Color depth (RGBA)
    out.extend_from_slice(&0_u32.to_be_bytes()); // Indexed color count = 0
    out.extend_from_slice(&(png_bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(png_bytes);
    out
}
