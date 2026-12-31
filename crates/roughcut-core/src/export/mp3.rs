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

    let mut tag = Tag::new();
    tag.set_title(&meta.title);
    if let Some(artist) = &meta.artist {
        tag.set_artist(artist);
    }
    if let Some(album) = &meta.album {
        tag.set_album(album);
    }
    if let Some((num, total)) = meta.track {
        tag.add_frame(Frame::text(
            "TRCK",
            crate::export::metadata::format_track_tag(num, total),
        ));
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

    let mut id3_bytes = Vec::new();
    tag.write_to(&mut id3_bytes, Version::Id3v24)
        .map_err(|e| ExportError::MetadataTag(format!("ID3v2.4 serialize failed: {e}")))?;

    let duration_sec = left.len() as f64 / f64::from(sample_rate);
    let mut abr_target_kbps: Option<u32> = if let Some(cap_mb) = max_size_mb {
        let r_max = compute_max_size_bitrate_kbps(duration_sec, cap_mb, id3_bytes.len())?;
        if r_max < nominal_kbps {
            Some(r_max)
        } else {
            None
        }
    } else {
        None
    };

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

        let mut mp3_bytes = Vec::with_capacity(left.len() / 4 + 16_384);
        const CHUNK_FRAMES: usize = 16_384;
        let mut chunk_l = vec![0.0_f32; CHUNK_FRAMES];
        let mut chunk_r = vec![0.0_f32; CHUNK_FRAMES];
        for (cl, cr) in left.chunks(CHUNK_FRAMES).zip(right.chunks(CHUNK_FRAMES)) {
            for (dst, &src) in chunk_l[..cl.len()].iter_mut().zip(cl.iter()) {
                *dst = sanitize_unit_sample(src);
            }
            for (dst, &src) in chunk_r[..cr.len()].iter_mut().zip(cr.iter()) {
                *dst = sanitize_unit_sample(src);
            }
            let need = mp3lame_encoder::max_required_buffer_size(cl.len());
            mp3_bytes.reserve(need);
            let encoded = encoder
                .encode(
                    DualPcm {
                        left: &chunk_l[..cl.len()],
                        right: &chunk_r[..cr.len()],
                    },
                    mp3_bytes.spare_capacity_mut(),
                )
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

        let id3v2_size = encoder.id3v2_tag_size();
        if id3v2_size == 0 {
            writer.write_all(&id3_bytes)?;
        }

        let tag_sz = encoder.lame_tag_size();
        if tag_sz > 0 {
            let boundary = id3v2_size.min(mp3_bytes.len());
            let mut lame_tag_buf = vec![MaybeUninit::uninit(); tag_sz + 64];
            if let Some(actual_sz) = encoder.lame_tag_encode(&mut lame_tag_buf) {
                let tag_slice = unsafe {
                    core::slice::from_raw_parts(
                        lame_tag_buf.as_ptr().cast::<u8>(),
                        actual_sz.get(),
                    )
                };
                let skip_end = (boundary + actual_sz.get()).min(mp3_bytes.len());
                writer.write_all(&mp3_bytes[..boundary])?;
                writer.write_all(tag_slice)?;
                writer.write_all(&mp3_bytes[skip_end..])?;
            } else {
                writer.write_all(&mp3_bytes)?;
            }
        } else {
            writer.write_all(&mp3_bytes)?;
        }
        writer.flush()?;
        drop(writer);

        if id3v2_size > 0 {
            tag.write_to_path(path, Version::Id3v24)
                .map_err(|e| ExportError::MetadataTag(format!("ID3v2.4 write failed: {e}")))?;
        }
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
                let _ = fs::remove_file(path);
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

#[cfg(all(test, feature = "mp3"))]
mod tests {
    use super::*;
    use crate::config::{FlavorEngine, MacroSettings};
    use std::f32::consts::PI;
    use std::fs;
    use std::path::PathBuf;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "roughcut_mp3_test_{name}_{}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn xing_stream_bytes_matches_mp3_stream_after_id3v2() {
        let dir = TempDirGuard::new("xing_stream_bytes");
        let sr = 48_000_u32;
        let frames = sr as usize * 3;
        let left: Vec<f32> = (0..frames)
            .map(|i| 0.35 * (2.0 * PI * 220.0 * i as f32 / sr as f32).sin())
            .collect();
        let right: Vec<f32> = (0..frames)
            .map(|i| 0.30 * (2.0 * PI * 330.0 * i as f32 / sr as f32).sin())
            .collect();

        let meta = ExportMetadata {
            title: "Xing Header Check".to_owned(),
            artist: Some("Tester".to_owned()),
            album: Some("Tape".to_owned()),
            track: None,
            date: "2026-12-03".to_owned(),
            bpm: Some(120.0),
            comment: "Rough/Cut [Tube-60]".to_owned(),
            flavor_engine: FlavorEngine::Tube60,
            flavor_label: "Tube-60".to_owned(),
            macros: MacroSettings::default(),
            target_lufs: -14.0,
        };

        let out_mp3 = dir.0.join("xing_check.mp3");
        let (written_len, _) = write_mp3(
            &out_mp3,
            &left,
            &right,
            sr,
            ExportFormat::Mp3Hq,
            &meta,
            None,
            None,
        )
        .expect("write_mp3 should succeed");

        let bytes = fs::read(&out_mp3).expect("read written mp3");
        assert_eq!(bytes.len() as u64, written_len);
        assert!(bytes.len() > 10 && &bytes[0..3] == b"ID3");

        let id3_payload_len = ((usize::from(bytes[6]) & 0x7f) << 21)
            | ((usize::from(bytes[7]) & 0x7f) << 14)
            | ((usize::from(bytes[8]) & 0x7f) << 7)
            | (usize::from(bytes[9]) & 0x7f);
        let has_footer = (bytes[5] & 0x10) != 0;
        let id3_header_len = 10 + id3_payload_len + if has_footer { 10 } else { 0 };
        assert!(id3_header_len < bytes.len());

        let mp3_stream = &bytes[id3_header_len..];
        let search_window = &mp3_stream[..mp3_stream.len().min(2048)];
        let xing_pos = search_window
            .windows(4)
            .position(|w| w == b"Xing" || w == b"Info")
            .expect("Xing or Info header present after ID3v2");

        let flags = u32::from_be_bytes(
            mp3_stream[xing_pos + 4..xing_pos + 8]
                .try_into()
                .expect("4-byte Xing flags"),
        );
        let mut cursor = xing_pos + 8;
        if flags & 0x01 != 0 {
            cursor += 4;
        }
        assert_ne!(
            flags & 0x02,
            0,
            "Xing/Info header must carry stream_bytes flag (0x02)"
        );
        let stream_bytes = u32::from_be_bytes(
            mp3_stream[cursor..cursor + 4]
                .try_into()
                .expect("4-byte stream_bytes"),
        ) as usize;

        assert_eq!(stream_bytes, bytes.len() - id3_header_len);
    }
}
