//! LAME MP3 encoder (`mp3-hq`, `mp3-chat`, `mp3-light`), `--max-size` ABR enforcement, and ID3v2.4 tagging (`docs/FEASIBILITY.md` §3.2).

use crate::config::ExportFormat;
use crate::export::metadata::ExportMetadata;
use crate::export::ExportError;
use std::path::Path;

/// Computes the maximum allowed bitrate (kbps) to fit `duration_sec` under `max_size_mb`
/// decimal megabytes (`10^6` bytes) after reserving `metadata_bytes` and a 16 KiB container margin (`FEASIBILITY.md` §3.2).
pub fn compute_max_size_bitrate_kbps(
    duration_sec: f64,
    max_size_mb: f32,
    metadata_bytes: usize,
) -> Result<u32, ExportError> {
    if !max_size_mb.is_finite() || max_size_mb <= 0.0 || duration_sec <= 0.0 {
        return Err(ExportError::InvalidInput(
            "max-size and audio duration must be positive finite values".to_owned(),
        ));
    }

    let max_bytes = f64::from(max_size_mb) * 1_000_000.0;
    let b_avail = max_bytes - metadata_bytes as f64 - 16_384.0;
    if b_avail <= 0.0 {
        return Err(ExportError::MaxSizeTooSmall {
            max_size_mb,
            duration_sec,
            required_min_kbps: 32,
        });
    }

    let r_max = ((b_avail * 8.0 / (duration_sec * 1000.0)) * 0.96).floor() as i64;
    if r_max < 32 {
        return Err(ExportError::MaxSizeTooSmall {
            max_size_mb,
            duration_sec,
            required_min_kbps: 32,
        });
    }

    Ok((r_max as u32).min(320))
}

#[cfg(feature = "mp3")]
#[allow(clippy::too_many_arguments)]
pub fn write_mp3(
    path: &Path,
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
    format: ExportFormat,
    meta: &ExportMetadata,
    cover_png: Option<&[u8]>,
    max_size_mb: Option<f32>,
) -> Result<(u64, Option<u32>), ExportError> {
    use crate::export::quantize::sanitize_unit_sample;
    use id3::{frame, Content, Frame, Tag, TagLike, Timestamp, Version};
    use mp3lame_encoder::{ffi, Builder, DualPcm, FlushNoGap, Quality, VbrMode};
    use std::ffi::c_int;
    use std::fs::{self, File};
    use std::io::{BufWriter, Write};
    use std::mem::MaybeUninit;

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

    let (vbr_quality, nominal_kbps) = match format {
        ExportFormat::Mp3Hq => (Quality::Best, 260_u32),
        ExportFormat::Mp3Chat => (Quality::NearBest, 200_u32),
        ExportFormat::Mp3Light => (Quality::Good, 135_u32),
        other => {
            return Err(ExportError::InvalidInput(format!(
                "write_mp3 called with non-MP3 format '{other}'"
            )));
        }
    };

    let duration_sec = left.len() as f64 / f64::from(sample_rate);
    let estimated_meta_bytes = cover_png.map_or(0, <[u8]>::len) + 2048;

    let mut abr_target_kbps: Option<u32> = if let Some(cap_mb) = max_size_mb {
        let r_max = compute_max_size_bitrate_kbps(duration_sec, cap_mb, estimated_meta_bytes)?;
        if r_max < nominal_kbps {
            Some(r_max)
        } else {
            None
        }
    } else {
        None
    };

    // Sanitize inputs once so LAME never sees NaN/Inf or out-of-range floats.
    let clean_l: Vec<f32> = left.iter().copied().map(sanitize_unit_sample).collect();
    let clean_r: Vec<f32> = right.iter().copied().map(sanitize_unit_sample).collect();

    let encode_once = |abr_kbps: Option<u32>| -> Result<(), ExportError> {
        let mut builder = Builder::new()
            .ok_or_else(|| ExportError::Mp3Encode("failed to initialize LAME builder".to_owned()))?
            .with_num_channels(2)
            .map_err(|e| ExportError::Mp3Encode(format!("LAME channels failed: {e}")))?
            .with_sample_rate(sample_rate)
            .map_err(|e| ExportError::Mp3Encode(format!("LAME sample rate failed: {e}")))?
            .with_quality(Quality::Best)
            .map_err(|e| ExportError::Mp3Encode(format!("LAME quality failed: {e}")))?
            .with_to_write_vbr_tag(true)
            .map_err(|e| ExportError::Mp3Encode(format!("LAME VBR tag failed: {e}")))?;

        if let Some(kbps) = abr_kbps {
            builder = builder
                .with_vbr_mode(VbrMode::Abr)
                .map_err(|e| ExportError::Mp3Encode(format!("LAME ABR mode failed: {e}")))?;
            let rc_mean = unsafe {
                ffi::lame_set_VBR_mean_bitrate_kbps(builder.as_ptr(), kbps as c_int)
            };
            let rc_max = unsafe {
                ffi::lame_set_VBR_max_bitrate_kbps(builder.as_ptr(), kbps as c_int)
            };
            if rc_mean < 0 || rc_max < 0 {
                return Err(ExportError::Mp3Encode(format!(
                    "LAME failed to configure ABR bitrate {kbps} kbps"
                )));
            }
        } else {
            builder = builder
                .with_vbr_mode(VbrMode::Mtrh)
                .map_err(|e| ExportError::Mp3Encode(format!("LAME VBR mode failed: {e}")))?
                .with_vbr_quality(vbr_quality)
                .map_err(|e| ExportError::Mp3Encode(format!("LAME VBR quality failed: {e}")))?;
            if format == ExportFormat::Mp3Hq {
                let rc_max =
                    unsafe { ffi::lame_set_VBR_max_bitrate_kbps(builder.as_ptr(), 320) };
                if rc_max < 0 {
                    return Err(ExportError::Mp3Encode(
                        "LAME failed to set 320 kbps VBR cap".to_owned(),
                    ));
                }
            }
        }

        let mut encoder = builder
            .build()
            .map_err(|e| ExportError::Mp3Encode(format!("LAME init_params failed: {e}")))?;

        let mut mp3_bytes = Vec::with_capacity(clean_l.len() / 4 + 16_384);
        const CHUNK_FRAMES: usize = 16_384;
        for (cl, cr) in clean_l.chunks(CHUNK_FRAMES).zip(clean_r.chunks(CHUNK_FRAMES)) {
            let need = mp3lame_encoder::max_required_buffer_size(cl.len());
            mp3_bytes.reserve(need);
            let encoded = encoder
                .encode(DualPcm { left: cl, right: cr }, mp3_bytes.spare_capacity_mut())
                .map_err(|e| ExportError::Mp3Encode(format!("LAME encode failed: {e}")))?;
            let new_len = mp3_bytes.len() + encoded;
            unsafe {
                mp3_bytes.set_len(new_len);
            }
        }

        let flush_need = mp3lame_encoder::max_required_buffer_size(0);
        mp3_bytes.reserve(flush_need);
        let flushed = encoder
            .flush::<FlushNoGap>(mp3_bytes.spare_capacity_mut())
            .map_err(|e| ExportError::Mp3Encode(format!("LAME flush failed: {e}")))?;
        let final_len = mp3_bytes.len() + flushed;
        unsafe {
            mp3_bytes.set_len(final_len);
        }

        let file = File::create(path)?;
        let mut writer = BufWriter::with_capacity(128 * 1024, file);

        let tag_sz = encoder.lame_tag_size();
        if tag_sz > 0 {
            let boundary = encoder.id3v2_tag_size().min(mp3_bytes.len());
            let mut lame_tag_buf = vec![MaybeUninit::uninit(); tag_sz + 64];
            if let Some(actual_sz) = encoder.lame_tag_encode(&mut lame_tag_buf) {
                writer.write_all(&mp3_bytes[..boundary])?;
                let tag_slice = unsafe {
                    core::slice::from_raw_parts(
                        lame_tag_buf.as_ptr().cast::<u8>(),
                        actual_sz.get(),
                    )
                };
                writer.write_all(tag_slice)?;
                writer.write_all(&mp3_bytes[boundary..])?;
            } else {
                writer.write_all(&mp3_bytes)?;
            }
        } else {
            writer.write_all(&mp3_bytes)?;
        }
        writer.flush()?;

        // Write full ID3v2.4 metadata and cover art.
        let mut tag = Tag::new();
        tag.set_title(&meta.title);
        if let Some(artist) = &meta.artist {
            tag.set_artist(artist);
        }
        if let Some(album) = &meta.album {
            tag.set_album(album);
        }
        if let Ok(ts) = meta.date.parse::<Timestamp>() {
            tag.set_date_recorded(ts);
        } else {
            tag.add_frame(Frame::text("TDRC", &meta.date));
        }
        if let Some(bpm) = meta.bpm {
            tag.add_frame(Frame::text("TBPM", format!("{}", bpm.round() as u32)));
        }
        tag.add_frame(Frame::with_content(
            "COMM",
            Content::Comment(frame::Comment {
                lang: "eng".to_owned(),
                description: String::new(),
                text: meta.comment.clone(),
            }),
        ));
        if let Some(png) = cover_png {
            tag.add_frame(Frame::with_content(
                "APIC",
                Content::Picture(frame::Picture {
                    mime_type: "image/png".to_owned(),
                    picture_type: frame::PictureType::CoverFront,
                    description: "Rough/Cut Cover".to_owned(),
                    data: png.to_vec(),
                }),
            ));
        }

        tag.write_to_path(path, Version::Id3v24)
            .map_err(|e| ExportError::MetadataTag(format!("ID3v2.4 write failed: {e}")))?;
        Ok(())
    };

    encode_once(abr_target_kbps)?;
    let mut file_len = fs::metadata(path)?.len();

    if let Some(cap_mb) = max_size_mb {
        let cap_bytes = (f64::from(cap_mb) * 1_000_000.0).floor() as u64;
        if file_len > cap_bytes {
            let base_kbps = abr_target_kbps.unwrap_or(nominal_kbps);
            let tightened = ((f64::from(base_kbps) * 0.88).floor() as u32).max(32);
            if tightened < base_kbps {
                abr_target_kbps = Some(tightened);
                encode_once(abr_target_kbps)?;
                file_len = fs::metadata(path)?.len();
            }
            if file_len > cap_bytes {
                return Err(ExportError::MaxSizeTooSmall {
                    max_size_mb: cap_mb,
                    duration_sec,
                    required_min_kbps: 32,
                });
            }
        }
    }

    Ok((file_len, abr_target_kbps))
}

#[cfg(not(feature = "mp3"))]
#[allow(clippy::too_many_arguments)]
pub fn write_mp3(
    _path: &Path,
    _left: &[f32],
    _right: &[f32],
    _sample_rate: u32,
    _format: ExportFormat,
    _meta: &ExportMetadata,
    _cover_png: Option<&[u8]>,
    _max_size_mb: Option<f32>,
) -> Result<(u64, Option<u32>), ExportError> {
    Err(ExportError::FeatureDisabled("mp3"))
}
