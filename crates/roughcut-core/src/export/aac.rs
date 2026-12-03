//! Zero-temp-file LC-AAC `.m4a` encoder (`ffmpeg` stdin pipe) + MP4 `ilst` metadata (`docs/FEASIBILITY.md` §3.2).

use crate::export::metadata::ExportMetadata;
use crate::export::mp3::compute_max_size_bitrate_kbps;
use crate::export::quantize::sanitize_unit_sample;
use crate::export::ExportError;
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DEFAULT_AAC_BITRATE_KBPS: u32 = 256;

/// Encodes stereo `f32` audio into an `.m4a` LC-AAC container by streaming raw `f32le` frames
/// directly to `ffmpeg`'s `stdin` pipe (strictly zero temporary WAV files on disk) and injects
/// MP4 `ilst` metadata + optional 500×500 PNG cover art via `mp4ameta`.
pub fn write_aac(
    path: &Path,
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
    meta: &ExportMetadata,
    cover_png: Option<&[u8]>,
    max_size_mb: Option<f32>,
) -> Result<(u64, u32), ExportError> {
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

    let duration_sec = left.len() as f64 / f64::from(sample_rate);
    let estimated_meta_bytes = cover_png.map_or(0, <[u8]>::len) + 4096;
    let bitrate_kbps = if let Some(cap_mb) = max_size_mb {
        compute_max_size_bitrate_kbps(duration_sec, cap_mb, estimated_meta_bytes)?
            .min(DEFAULT_AAC_BITRATE_KBPS)
    } else {
        DEFAULT_AAC_BITRATE_KBPS
    };

    let ffmpeg = find_ffmpeg_executable().ok_or(ExportError::ExternalEncoderMissing {
        tool: "ffmpeg",
        hint: "install ffmpeg (e.g. `brew install ffmpeg` on macOS or `apt install ffmpeg` on Linux) for AAC export",
    })?;

    #[cfg(target_os = "macos")]
    let codecs: &[&str] = &["aac_at", "aac"];
    #[cfg(not(target_os = "macos"))]
    let codecs: &[&str] = &["aac"];

    let mut last_err = String::new();
    let mut encoded_ok = false;

    for &codec in codecs {
        match run_ffmpeg_aac_pipe(&ffmpeg, path, left, right, sample_rate, codec, bitrate_kbps) {
            Ok(()) => {
                encoded_ok = true;
                break;
            }
            Err(err) => {
                last_err = err;
            }
        }
    }

    if !encoded_ok {
        return Err(ExportError::AacEncode(last_err));
    }

    // Inject MP4 `ilst` metadata + cover art via `mp4ameta`.
    let mut tag = mp4ameta::Tag::read_from_path(path)
        .map_err(|e| ExportError::MetadataTag(format!("mp4ameta read failed: {e}")))?;
    tag.set_title(&meta.title);
    if let Some(artist) = &meta.artist {
        tag.set_artist(artist);
    }
    if let Some(album) = &meta.album {
        tag.set_album(album);
    }
    tag.set_year(&meta.date);
    if let Some(bpm) = meta.bpm {
        let rounded = bpm.round().clamp(1.0, f32::from(u16::MAX)) as u16;
        tag.set_bpm(rounded);
    }
    tag.set_comment(&meta.comment);
    if let Some(png) = cover_png {
        tag.set_artwork(mp4ameta::Img::png(png.to_vec()));
    }
    tag.write_to_path(path)
        .map_err(|e| ExportError::MetadataTag(format!("mp4ameta write failed: {e}")))?;

    let bytes_written = fs::metadata(path)?.len();
    Ok((bytes_written, bitrate_kbps))
}

fn run_ffmpeg_aac_pipe(
    ffmpeg: &Path,
    out_path: &Path,
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
    codec: &str,
    bitrate_kbps: u32,
) -> Result<(), String> {
    let out_str = out_path.to_str().ok_or_else(|| {
        format!(
            "output path '{}' is not valid UTF-8",
            out_path.display()
        )
    })?;

    let mut child = Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "f32le",
            "-ar",
            &sample_rate.to_string(),
            "-ac",
            "2",
            "-i",
            "pipe:0",
            "-c:a",
            codec,
            "-b:a",
            &format!("{bitrate_kbps}k"),
            "-movflags",
            "+faststart",
            out_str,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn ffmpeg ({}): {e}", ffmpeg.display()))?;

    let mut write_err: Option<String> = None;
    if let Some(mut stdin) = child.stdin.take() {
        const CHUNK_FRAMES: usize = 8192;
        let mut buf = Vec::with_capacity(CHUNK_FRAMES * 8);
        for (cl, cr) in left.chunks(CHUNK_FRAMES).zip(right.chunks(CHUNK_FRAMES)) {
            buf.clear();
            for (&l, &r) in cl.iter().zip(cr.iter()) {
                buf.extend_from_slice(&sanitize_unit_sample(l).to_le_bytes());
                buf.extend_from_slice(&sanitize_unit_sample(r).to_le_bytes());
            }
            if let Err(e) = stdin.write_all(&buf) {
                write_err = Some(format!("failed streaming f32le PCM to ffmpeg stdin: {e}"));
                break;
            }
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for ffmpeg: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            write_err.unwrap_or_else(|| format!("ffmpeg exited with status {}", output.status))
        } else {
            format!("ffmpeg ({codec}) failed: {stderr}")
        });
    }
    if let Some(err) = write_err {
        return Err(err);
    }
    Ok(())
}

/// Searches `PATH` and common Unix install locations for `ffmpeg`.
#[must_use]
pub(crate) fn find_ffmpeg_executable() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    #[cfg(unix)]
    {
        for fallback in [
            "/opt/homebrew/bin/ffmpeg",
            "/usr/local/bin/ffmpeg",
            "/usr/bin/ffmpeg",
        ] {
            let path = PathBuf::from(fallback);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}
