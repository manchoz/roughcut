//! Audio-reactive MP4 (H.264 + LC-AAC) encoder and muxer via external `ffmpeg` (`docs/adr/0003-mp4-video-export-architecture.md`).
//!
//! Streams raw premultiplied RGBA frames from [`VideoRenderer`] directly over `stdin` (`pipe:0`)
//! while passing the finalized `-1.5 dBTP` stereo audio slice via an RAII temporary `.wav` file,
//! then tags the resulting `.mp4` container with `mp4ameta`.

use crate::config::{VideoAspect, VideoExportConfig};
use crate::export::aac::find_ffmpeg_executable;
use crate::export::metadata::{ExportLabel, ExportMetadata};
use crate::export::quantize::sanitize_unit_sample;
use crate::export::video_render::{
    ResolvedVideoStyle, VideoFrameMetadata, VideoRenderSpec, VideoRenderer,
};
use crate::export::ExportError;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// Default maximum clip duration (seconds) before requiring `allow_long_video = true`.
pub const MAX_DEFAULT_VIDEO_DURATION_SEC: f64 = 90.0;

const DEFAULT_VIDEO_BITRATE_KBPS: u32 = 3000;
const DEFAULT_VIDEO_MAXRATE_KBPS: u32 = 3500;
const DEFAULT_VIDEO_BUFSIZE_KBPS: u32 = 7000;
const DEFAULT_AUDIO_BITRATE_KBPS: u32 = 192;
const MID_AUDIO_BITRATE_KBPS: u32 = 128;
const MIN_AUDIO_BITRATE_KBPS: u32 = 96;
const MIN_VIDEO_BITRATE_KBPS: u32 = 350;
const HIGH_VIDEO_THRESHOLD_KBPS: u32 = 1500;
const MID_AUDIO_HEADROOM_KBPS: u32 = 200;
const DOWNSCALE_720P_THRESHOLD_KBPS: u32 = 900;
const MUX_OVERHEAD_FACTOR: f64 = 0.94;
const RENDER_BATCH_FRAMES: usize = 16;

static TEMP_WAV_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolved resolution and bitrate budget for a single MP4 clip encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoBitrateBudget {
    pub width: u32,
    pub height: u32,
    pub video_kbps: u32,
    pub maxrate_kbps: u32,
    pub bufsize_kbps: u32,
    pub audio_kbps: u32,
    pub downscaled_to_720p: bool,
}

/// Validates clip duration against the 90 s default guardrail.
pub fn validate_video_duration(
    duration_sec: f64,
    allow_long_video: bool,
) -> Result<(), ExportError> {
    if !allow_long_video && duration_sec > MAX_DEFAULT_VIDEO_DURATION_SEC {
        return Err(ExportError::VideoTooLong {
            duration_sec,
            limit_sec: MAX_DEFAULT_VIDEO_DURATION_SEC,
        });
    }
    Ok(())
}

/// Computes resolution and H.264/AAC bitrate targets honoring optional `--max-size <MB>`.
///
/// Reserves 128–192 kbps for AAC (stepping down to the 96 kbps floor only near the minimum cap)
/// plus a 6% mux margin. Auto-downscales to 720p when the video budget drops below `900 kbps`,
/// and fails with [`ExportError::MaxSizeTooSmall`] below `350 kbps` video + `96 kbps` audio.
pub fn compute_video_budget(
    duration_sec: f64,
    aspect: VideoAspect,
    max_size_mb: Option<f32>,
) -> Result<VideoBitrateBudget, ExportError> {
    if !duration_sec.is_finite() || duration_sec <= 0.0 {
        return Err(ExportError::InvalidInput(
            "video duration must be finite and greater than zero".to_owned(),
        ));
    }

    let Some(cap_mb) = max_size_mb else {
        let (width, height) = aspect.dimensions_1080p();
        return Ok(VideoBitrateBudget {
            width,
            height,
            video_kbps: DEFAULT_VIDEO_BITRATE_KBPS,
            maxrate_kbps: DEFAULT_VIDEO_MAXRATE_KBPS,
            bufsize_kbps: DEFAULT_VIDEO_BUFSIZE_KBPS,
            audio_kbps: DEFAULT_AUDIO_BITRATE_KBPS,
            downscaled_to_720p: false,
        });
    };

    if !cap_mb.is_finite() || cap_mb <= 0.0 {
        return Err(ExportError::InvalidInput(
            "max_size_mb must be finite and greater than zero".to_owned(),
        ));
    }

    let total_bits = f64::from(cap_mb) * 1_000_000.0 * 8.0 * MUX_OVERHEAD_FACTOR;
    let total_kbps = (total_bits / (duration_sec * 1000.0)).floor().max(0.0) as u32;

    let min_total_kbps = MIN_VIDEO_BITRATE_KBPS + MIN_AUDIO_BITRATE_KBPS;
    if total_kbps < min_total_kbps {
        return Err(ExportError::MaxSizeTooSmall {
            max_size_mb: cap_mb,
            duration_sec,
            required_min_kbps: min_total_kbps,
        });
    }

    let audio_kbps = if total_kbps >= HIGH_VIDEO_THRESHOLD_KBPS + DEFAULT_AUDIO_BITRATE_KBPS {
        DEFAULT_AUDIO_BITRATE_KBPS
    } else if total_kbps >= MIN_VIDEO_BITRATE_KBPS + MID_AUDIO_BITRATE_KBPS + MID_AUDIO_HEADROOM_KBPS
    {
        MID_AUDIO_BITRATE_KBPS
    } else {
        MIN_AUDIO_BITRATE_KBPS
    };

    let video_kbps = total_kbps.saturating_sub(audio_kbps);
    let downscaled_to_720p = video_kbps < DOWNSCALE_720P_THRESHOLD_KBPS;
    let (width, height) = if downscaled_to_720p {
        aspect.dimensions_720p()
    } else {
        aspect.dimensions_1080p()
    };

    let capped_video = video_kbps.min(DEFAULT_VIDEO_MAXRATE_KBPS);
    let maxrate_kbps = capped_video;
    let bufsize_kbps = maxrate_kbps.saturating_mul(2);

    Ok(VideoBitrateBudget {
        width,
        height,
        video_kbps: capped_video,
        maxrate_kbps,
        bufsize_kbps,
        audio_kbps,
        downscaled_to_720p,
    })
}

/// Bundled parameters for [`write_mp4`].
pub(crate) struct Mp4EncodeParams<'a> {
    pub path: &'a Path,
    pub sample_rate: u32,
    pub video_cfg: VideoExportConfig,
    pub label: ExportLabel,
    pub meta: &'a ExportMetadata,
    pub cover_png: Option<&'a [u8]>,
    pub max_size_mb: Option<f32>,
    pub true_peak_ceiling_dbtp: f32,
}

/// RAII guard that removes a temporary `.wav` file on drop.
struct TempWavGuard(PathBuf);

impl Drop for TempWavGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Encodes stereo `f32` audio + audio-reactive Signal // Telemetry frames into an `.mp4` file.
///
/// Returns `(bytes_written, total_bitrate_kbps)`.
pub(crate) fn write_mp4(
    left: &[f32],
    right: &[f32],
    params: &Mp4EncodeParams<'_>,
) -> Result<(u64, u32), ExportError> {
    if left.len() != right.len() {
        return Err(ExportError::InvalidInput(
            "left and right stereo buffers must have equal length".to_owned(),
        ));
    }
    if params.sample_rate == 0 {
        return Err(ExportError::InvalidInput(
            "sample rate must be greater than zero".to_owned(),
        ));
    }

    let duration_sec = left.len() as f64 / f64::from(params.sample_rate);
    validate_video_duration(duration_sec, params.video_cfg.allow_long_video)?;

    let budget = compute_video_budget(duration_sec, params.video_cfg.aspect, params.max_size_mb)?;

    let ffmpeg = find_ffmpeg_executable().ok_or(ExportError::ExternalEncoderMissing {
        tool: "ffmpeg",
        hint: "install ffmpeg (e.g. `brew install ffmpeg` on macOS or `apt install ffmpeg` on Linux) for MP4 export",
    })?;

    if let Some(parent) = params.path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    // Build static HUD metadata (omit LUFS/TP telemetry in RAW bypass mode).
    let (target_lufs, true_peak_dbtp) = match params.label {
        ExportLabel::Raw => (None, None),
        ExportLabel::Flavor(_, lufs) | ExportLabel::Match(lufs) => {
            (Some(lufs), Some(params.true_peak_ceiling_dbtp))
        }
    };
    let subtitle = params
        .meta
        .artist
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map_or_else(
            || format!("ROUGHCUT MASTERING CONSOLE  ·  {}", params.meta.date),
            |artist| format!("{artist}  ·  {}", params.meta.date),
        );
    let footer_spec = format!(
        "{}KHZ · {} FPS · H.264",
        params.sample_rate / 1000,
        params.video_cfg.fps.as_u32()
    );
    let frame_meta = VideoFrameMetadata {
        title: params.meta.title.clone(),
        subtitle,
        badge_label: params.label.display_name().to_owned(),
        target_lufs,
        true_peak_dbtp,
        footer_spec,
    };

    let resolved_style = ResolvedVideoStyle::resolve(params.video_cfg.style, params.label);
    let renderer = VideoRenderer::new(
        left,
        right,
        VideoRenderSpec {
            width: budget.width,
            height: budget.height,
            aspect: params.video_cfg.aspect,
            style: resolved_style,
            label: params.label,
            fps: params.video_cfg.fps.as_u32(),
            sample_rate: params.sample_rate,
            meta: &frame_meta,
        },
    )
    .ok_or_else(|| ExportError::Mp4Encode("failed to allocate video frame pixmap".to_owned()))?;

    // Write finalized stereo audio to a small RAII temporary WAV file.
    let temp_wav = write_temp_wav(left, right, params.sample_rate)?;

    let attempts = encoder_fallback_chain();
    let mut last_err = String::new();
    let mut encoded_ok = false;
    let is_size_capped = params.max_size_mb.is_some();

    for &(vcodec, acodec) in attempts {
        let job = FfmpegMp4Job {
            ffmpeg: &ffmpeg,
            out_path: params.path,
            temp_wav: &temp_wav.0,
            renderer: &renderer,
            fps: params.video_cfg.fps.as_u32(),
            budget,
            is_size_capped,
            vcodec,
            acodec,
        };
        match run_ffmpeg_mp4_pipe(&job) {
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
        let _ = fs::remove_file(params.path);
        return Err(ExportError::Mp4Encode(last_err));
    }

    tag_mp4(params.path, params.meta, params.cover_png)?;

    let bytes_written = fs::metadata(params.path)?.len();
    if let Some(cap_mb) = params.max_size_mb {
        let cap_bytes = (f64::from(cap_mb) * 1_000_000.0).floor() as u64;
        if bytes_written > cap_bytes {
            let _ = fs::remove_file(params.path);
            return Err(ExportError::MaxSizeTooSmall {
                max_size_mb: cap_mb,
                duration_sec,
                required_min_kbps: MIN_VIDEO_BITRATE_KBPS + MIN_AUDIO_BITRATE_KBPS,
            });
        }
    }
    Ok((bytes_written, budget.video_kbps + budget.audio_kbps))
}

fn encoder_fallback_chain() -> &'static [(&'static str, &'static str)] {
    // Prefer libx264 first: hardware CBR/ABR encoders smear sharp 2D text & dark UI lines
    // at low-to-medium bitrates and undershoot --max-size budgets with -bf 0.
    #[cfg(target_os = "macos")]
    {
        &[
            ("libx264", "aac_at"),
            ("libx264", "aac"),
            ("h264_videotoolbox", "aac_at"),
            ("h264_videotoolbox", "aac"),
            ("libopenh264", "aac"),
        ]
    }
    #[cfg(target_os = "windows")]
    {
        &[
            ("libx264", "aac"),
            ("h264_mf", "aac"),
            ("libopenh264", "aac"),
        ]
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        &[("libx264", "aac"), ("libopenh264", "aac")]
    }
}

fn write_temp_wav(left: &[f32], right: &[f32], sample_rate: u32) -> Result<TempWavGuard, ExportError> {
    let seq = TEMP_WAV_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "roughcut_mp4_audio_{}_{seq}.wav",
        std::process::id()
    ));
    let guard = TempWavGuard(path);
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&guard.0, spec)
        .map_err(|e| ExportError::Mp4Encode(format!("failed to create temp WAV: {e}")))?;
    const SCALE_24: f32 = 8_388_607.0;
    for (&l, &r) in left.iter().zip(right.iter()) {
        let ql = (sanitize_unit_sample(l) * SCALE_24).round() as i32;
        let qr = (sanitize_unit_sample(r) * SCALE_24).round() as i32;
        writer
            .write_sample(ql)
            .map_err(|e| ExportError::Mp4Encode(format!("failed to write temp WAV: {e}")))?;
        writer
            .write_sample(qr)
            .map_err(|e| ExportError::Mp4Encode(format!("failed to write temp WAV: {e}")))?;
    }
    writer
        .finalize()
        .map_err(|e| ExportError::Mp4Encode(format!("failed to finalize temp WAV: {e}")))?;
    Ok(guard)
}

struct FfmpegMp4Job<'a> {
    ffmpeg: &'a Path,
    out_path: &'a Path,
    temp_wav: &'a Path,
    renderer: &'a VideoRenderer,
    fps: u32,
    budget: VideoBitrateBudget,
    is_size_capped: bool,
    vcodec: &'a str,
    acodec: &'a str,
}

fn run_ffmpeg_mp4_pipe(job: &FfmpegMp4Job<'_>) -> Result<(), String> {
    let out_str = job
        .out_path
        .to_str()
        .ok_or_else(|| format!("output path '{}' is not valid UTF-8", job.out_path.display()))?;
    let wav_str = job
        .temp_wav
        .to_str()
        .ok_or_else(|| format!("temp wav path '{}' is not valid UTF-8", job.temp_wav.display()))?;

    let mut args = vec![
        "-v".to_owned(),
        "error".to_owned(),
        "-y".to_owned(),
        "-f".to_owned(),
        "rawvideo".to_owned(),
        "-pix_fmt".to_owned(),
        "rgba".to_owned(),
        "-s".to_owned(),
        format!("{}x{}", job.budget.width, job.budget.height),
        "-r".to_owned(),
        job.fps.to_string(),
        "-i".to_owned(),
        "pipe:0".to_owned(),
        "-i".to_owned(),
        wav_str.to_owned(),
        "-map".to_owned(),
        "0:v:0".to_owned(),
        "-map".to_owned(),
        "1:a:0".to_owned(),
        "-vf".to_owned(),
        "scale=out_color_matrix=bt709:out_range=tv:flags=accurate_rnd+full_chroma_int,format=yuv420p"
            .to_owned(),
        "-pix_fmt".to_owned(),
        "yuv420p".to_owned(),
        "-c:v".to_owned(),
        job.vcodec.to_owned(),
    ];

    if job.vcodec == "libx264" {
        args.extend(["-preset".to_owned(), "fast".to_owned()]);
        if job.is_size_capped {
            args.extend([
                "-b:v".to_owned(),
                format!("{}k", job.budget.video_kbps),
                "-maxrate".to_owned(),
                format!("{}k", job.budget.maxrate_kbps),
                "-bufsize".to_owned(),
                format!("{}k", job.budget.bufsize_kbps),
            ]);
        } else {
            args.extend([
                "-crf".to_owned(),
                "18".to_owned(),
                "-maxrate".to_owned(),
                format!("{}k", job.budget.maxrate_kbps),
                "-bufsize".to_owned(),
                format!("{}k", job.budget.bufsize_kbps),
            ]);
        }
        args.extend([
            "-x264-params".to_owned(),
            "colorprim=bt709:transfer=bt709:colormatrix=bt709".to_owned(),
        ]);
    } else {
        args.extend([
            "-b:v".to_owned(),
            format!("{}k", job.budget.video_kbps),
            "-maxrate".to_owned(),
            format!("{}k", job.budget.maxrate_kbps),
            "-bufsize".to_owned(),
            format!("{}k", job.budget.bufsize_kbps),
        ]);
    }

    args.extend([
        "-profile:v".to_owned(),
        "main".to_owned(),
        "-level:v".to_owned(),
        "4.1".to_owned(),
        "-bf".to_owned(),
        "0".to_owned(),
        "-g".to_owned(),
        (job.fps.saturating_mul(2)).to_string(),
        "-color_primaries".to_owned(),
        "bt709".to_owned(),
        "-color_trc".to_owned(),
        "bt709".to_owned(),
        "-colorspace".to_owned(),
        "bt709".to_owned(),
        "-fps_mode".to_owned(),
        "cfr".to_owned(),
        "-c:a".to_owned(),
        job.acodec.to_owned(),
        "-b:a".to_owned(),
        format!("{}k", job.budget.audio_kbps),
        "-ar".to_owned(),
        "48000".to_owned(),
        "-ac".to_owned(),
        "2".to_owned(),
        "-movflags".to_owned(),
        "+faststart".to_owned(),
        "-shortest".to_owned(),
        out_str.to_owned(),
    ]);

    let mut child = Command::new(job.ffmpeg)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn ffmpeg ({}): {e}", job.ffmpeg.display()))?;

    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        })
    });

    let mut write_err: Option<String> = None;
    if let Some(mut stdin) = child.stdin.take() {
        let total = job.renderer.total_frames();
        'stream: for start in (0..total).step_by(RENDER_BATCH_FRAMES) {
            let end = (start + RENDER_BATCH_FRAMES).min(total);
            let frames = job.renderer.render_batch(start, end);
            for pm in &frames {
                if let Err(e) = stdin.write_all(pm.data()) {
                    write_err = Some(format!("failed streaming RGBA frame to ffmpeg stdin: {e}"));
                    break 'stream;
                }
            }
        }
    }

    let status = child
        .wait()
        .map_err(|e| format!("failed waiting for ffmpeg: {e}"))?;
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        return Err(if stderr.is_empty() {
            write_err.unwrap_or_else(|| format!("ffmpeg exited with status {status}"))
        } else {
            format!("ffmpeg ({}/{}) failed: {stderr}", job.vcodec, job.acodec)
        });
    }
    if let Some(err) = write_err {
        return Err(err);
    }
    Ok(())
}

fn tag_mp4(path: &Path, meta: &ExportMetadata, cover_png: Option<&[u8]>) -> Result<(), ExportError> {
    let mut tag = mp4ameta::Tag::read_from_path(path)
        .map_err(|e| ExportError::MetadataTag(format!("mp4ameta read failed: {e}")))?;
    tag.set_title(&meta.title);
    if let Some(artist) = &meta.artist {
        tag.set_artist(artist);
    }
    if let Some(album) = &meta.album {
        tag.set_album(album);
    }
    if let Some((num, total)) = meta.track {
        tag.set_track(
            num.min(u32::from(u16::MAX)) as u16,
            total.min(u32::from(u16::MAX)) as u16,
        );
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        CutDefinition, ExportFormat, FlavorEngine, GlobalConfig, MacroSettings, RuntimeOverrides,
        VideoFps, VideoStyle,
    };
    use crate::export::cuts::export_cuts_streaming_with_analysis;
    use crate::export::ExportOptions;
    use crate::flavors::create_flavor;
    use crate::ingest::{MultitrackSession, SessionMetadata, SourceKind, StemChannels, StemTrack};
    use std::f32::consts::PI;

    #[test]
    fn bitrate_budget_uncapped_downscale_and_floor() {
        // Uncapped default: 1080p, 3000k target / 3500k maxrate / 7000k bufsize, 192k AAC.
        let uncapped = compute_video_budget(30.0, VideoAspect::Vertical9x16, None)
            .expect("uncapped budget");
        assert_eq!((uncapped.width, uncapped.height), (1080, 1920));
        assert_eq!(uncapped.video_kbps, 3000);
        assert_eq!(uncapped.maxrate_kbps, 3500);
        assert_eq!(uncapped.bufsize_kbps, 7000);
        assert_eq!(uncapped.audio_kbps, 192);
        assert!(!uncapped.downscaled_to_720p);

        // 30 s @ 10 MB -> plenty of bitrate, stays 1080p.
        let ten_mb_30s = compute_video_budget(30.0, VideoAspect::Square1x1, Some(10.0))
            .expect("30s 10MB budget");
        assert_eq!((ten_mb_30s.width, ten_mb_30s.height), (1080, 1080));
        assert!(!ten_mb_30s.downscaled_to_720p);
        assert_eq!(ten_mb_30s.audio_kbps, 192);

        // 90 s @ 10 MB -> drops below 900 kbps video, auto-downscales to 720p for each aspect.
        for (aspect, expected_720p) in [
            (VideoAspect::Vertical9x16, (720, 1280)),
            (VideoAspect::Square1x1, (720, 720)),
            (VideoAspect::Landscape16x9, (1280, 720)),
        ] {
            let b = compute_video_budget(90.0, aspect, Some(10.0)).expect("90s 10MB budget");
            assert!(b.downscaled_to_720p);
            assert_eq!((b.width, b.height), expected_720p);
            assert!(b.video_kbps < 900);
            assert!(b.video_kbps >= 350);
            assert!(b.audio_kbps >= 96);
        }

        // Below 350 kbps video + 96 kbps audio floor -> MaxSizeTooSmall.
        let err = compute_video_budget(90.0, VideoAspect::Vertical9x16, Some(4.0))
            .expect_err("4 MB for 90s must fail");
        assert!(matches!(err, ExportError::MaxSizeTooSmall { .. }));
    }

    #[test]
    fn duration_guardrail_single_and_per_cut() {
        assert!(validate_video_duration(90.0, false).is_ok());
        assert!(validate_video_duration(90.1, true).is_ok());
        let err = validate_video_duration(90.5, false).expect_err("90.5s must fail");
        assert!(matches!(err, ExportError::VideoTooLong { .. }));
        let msg = err.to_string();
        assert!(msg.contains("allow_long_video"));

        // Per-cut guardrail must fail fast before rendering if any enabled cut > 90 s.
        let sr = 8_000_u32;
        let frames = sr as usize * 95;
        let session = MultitrackSession {
            source_path: PathBuf::from("/tmp/long_session.wav"),
            source_kind: SourceKind::WavFile,
            name: "LongSession".to_owned(),
            tracks: vec![StemTrack {
                track_index: 1,
                source_channels: (1, 1),
                name: "Mono".to_owned(),
                audio: StemChannels::Mono(vec![0.1; frames]),
                is_silent: false,
            }],
            metadata: SessionMetadata {
                sample_rate: sr,
                bit_depth: 24,
                num_frames: frames,
                bpm_acid: None,
                bpm_detected: None,
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
        };
        let mut global = GlobalConfig::default();
        global.export.formats = vec![ExportFormat::Mp4];
        let resolved = crate::config::resolve_config(
            &global,
            None,
            None,
            None,
            &RuntimeOverrides::default(),
        )
        .expect("resolve config");
        let cuts = vec![
            CutDefinition::new("Short", 0.0, 10.0),
            CutDefinition::new("TooLong", 2.0, 94.0),
        ];
        let err = export_cuts_streaming_with_analysis(
            &session,
            None,
            &mut || create_flavor(FlavorEngine::Swiss71),
            &resolved,
            &cuts,
            &ExportOptions::default(),
        )
        .expect_err("cut > 90s must fail fast for MP4");
        assert!(matches!(err, ExportError::VideoTooLong { .. }));
    }

    #[test]
    fn mp4_encode_smoke_when_ffmpeg_available() {
        if find_ffmpeg_executable().is_none() {
            return;
        }
        let sr = 48_000_u32;
        let frames = sr as usize / 5; // 0.2 s
        let left: Vec<f32> = (0..frames)
            .map(|i| 0.3 * (2.0 * PI * 220.0 * i as f32 / sr as f32).sin())
            .collect();
        let right: Vec<f32> = (0..frames)
            .map(|i| 0.3 * (2.0 * PI * 330.0 * i as f32 / sr as f32).sin())
            .collect();

        let dir = std::env::temp_dir().join(format!("roughcut_mp4_smoke_{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        let out_mp4 = dir.join("smoke.mp4");

        let meta = ExportMetadata {
            title: "Smoke Clip".to_owned(),
            artist: Some("RoughCut Test".to_owned()),
            album: Some("Session".to_owned()),
            track: Some((1, 2)),
            date: "2026-12-31".to_owned(),
            bpm: Some(120.0),
            comment: "Rough/Cut [Swiss-71]".to_owned(),
            flavor_engine: FlavorEngine::Swiss71,
            flavor_label: "Swiss-71".to_owned(),
            macros: MacroSettings::default(),
            target_lufs: -14.0,
        };

        let (bytes, kbps) = write_mp4(
            &left,
            &right,
            &Mp4EncodeParams {
                path: &out_mp4,
                sample_rate: sr,
                video_cfg: VideoExportConfig {
                    aspect: VideoAspect::Square1x1,
                    style: VideoStyle::Auto,
                    fps: VideoFps::Fps24,
                    allow_long_video: false,
                },
                label: ExportLabel::Flavor(FlavorEngine::Swiss71, -14.0),
                meta: &meta,
                cover_png: None,
                max_size_mb: None,
                true_peak_ceiling_dbtp: -1.5,
            },
        )
        .expect("write_mp4 smoke");
        assert!(bytes > 0);
        assert!(kbps > 0);

        let tag = mp4ameta::Tag::read_from_path(&out_mp4).expect("read mp4ameta tags");
        assert_eq!(tag.title(), Some("Smoke Clip"));
        assert_eq!(tag.artist(), Some("RoughCut Test"));
        assert_eq!(tag.bpm(), Some(120));

        let _ = fs::remove_dir_all(&dir);
    }
}
