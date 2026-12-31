//! Multi-format export pipeline (`docs/SPECS.md` §4, `docs/FEASIBILITY.md` §3).
//!
//! Runs Pass 2 master bus processing once, applies format-aware silence trimming and
//! `-14.0 LUFS` normalization with dual True-Peak ceilings (`-1.0 dBTP` lossless / `-1.5 dBTP` lossy),
//! generates procedural 500×500 PNG cover art once, and encodes all requested targets in parallel.

pub mod aac;
pub mod cover;
pub mod cuts;
pub mod flac;
pub mod metadata;
pub mod mp3;
pub mod mp4;
pub mod quantize;
pub mod range;
pub mod silence;
pub mod video_render;
pub mod wav;

#[cfg(test)]
mod tests;

use crate::config::{
    ConfigError, ExportConfig, ExportFormat, OutputDirectoryMode, ResolvedConfig,
};
use crate::dsp::analysis::measure_stereo_lufs;
use crate::dsp::{
    limit_normalized_stereo, normalize_stereo_lufs, prepare_session_owned_with_progress,
    render_master_bus_from_reader_with_progress, render_master_bus_streaming_with_progress,
    render_master_bus_with_progress, BypassMode, DspError, FinalizerReport, MasterBusRender,
    MasteringFlavor, PipelineOptions, PreparedSession, SessionAnalysis, StereoSumMetrics,
    OFFLINE_LOOKAHEAD_MS,
};
use crate::ingest::{
    MultitrackChunkReader, MultitrackSession, PreservedRiffChunk, SessionMetadata, SessionProbe,
};
use crate::progress::{emit_progress, ProgressCallback, ProgressEvent, ProgressStage};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

pub use cover::render_cover_png;
pub use aac::find_ffmpeg_executable;
pub use cuts::{
    export_cuts_from_reader_with_analysis, export_cuts_streaming_with_analysis, resolve_cuts,
    select_cuts_by_query, CutExportReport, MultiCutExportReport, ResolvedCut,
};
pub use metadata::{build_export_metadata, build_output_filename, sanitize_filename_component, ExportMetadata};
pub use mp3::compute_max_size_bitrate_kbps;
pub use mp4::{
    compute_video_budget, validate_video_duration, VideoBitrateBudget,
    MAX_DEFAULT_VIDEO_DURATION_SEC,
};
pub use quantize::quantize_stereo_24bit_tpdf;
pub use range::{
    apply_raised_cosine_edge_fades, apply_raised_cosine_edge_fades_asymmetric, format_range_tag,
    parse_timestamp_sec, ExportRange, ResolvedRange, RANGE_EDGE_FADE_MS, RANGE_PREROLL_SEC,
};
pub use silence::{trim_silence_stereo, TrimmedStereo};

/// Errors returned during multi-format export.
#[derive(Debug)]
pub enum ExportError {
    Io(io::Error),
    Config(ConfigError),
    Dsp(DspError),
    InvalidInput(String),
    CoverArt(String),
    FlacEncode(String),
    Mp3Encode(String),
    AacEncode(String),
    Mp4Encode(String),
    MetadataTag(String),
    FeatureDisabled(&'static str),
    ExternalEncoderMissing {
        tool: &'static str,
        hint: &'static str,
    },
    MaxSizeTooSmall {
        max_size_mb: f32,
        duration_sec: f64,
        required_min_kbps: u32,
    },
    VideoTooLong {
        duration_sec: f64,
        limit_sec: f64,
    },
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "export I/O error: {err}"),
            Self::Config(err) => write!(f, "export configuration error: {err}"),
            Self::Dsp(err) => write!(f, "export DSP error: {err}"),
            Self::InvalidInput(msg) => write!(f, "invalid export input: {msg}"),
            Self::CoverArt(msg) => write!(f, "cover art generation failed: {msg}"),
            Self::FlacEncode(msg) => write!(f, "FLAC encoding failed: {msg}"),
            Self::Mp3Encode(msg) => write!(f, "MP3 encoding failed: {msg}"),
            Self::AacEncode(msg) => write!(f, "AAC encoding failed: {msg}"),
            Self::Mp4Encode(msg) => write!(f, "MP4 encoding failed: {msg}"),
            Self::MetadataTag(msg) => write!(f, "metadata tagging failed: {msg}"),
            Self::FeatureDisabled(feat) => {
                write!(f, "export format requires Cargo feature '{feat}' which is disabled")
            }
            Self::ExternalEncoderMissing { tool, hint } => {
                write!(f, "external encoder '{tool}' not found: {hint}")
            }
            Self::MaxSizeTooSmall {
                max_size_mb,
                duration_sec,
                required_min_kbps,
            } => write!(
                f,
                "--max-size {max_size_mb:.2} MB is too small for {duration_sec:.1}s audio (requires at least {required_min_kbps} kbps)"
            ),
            Self::VideoTooLong {
                duration_sec,
                limit_sec,
            } => write!(
                f,
                "MP4 clip duration {duration_sec:.1}s exceeds the {limit_sec:.0}s default limit; select a shorter range (--start/--end), export cuts (--cuts/--cut), or pass --allow-long-video (or set export.video.allow_long_video = true)"
            ),
        }
    }
}

impl Error for ExportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Config(err) => Some(err),
            Self::Dsp(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for ExportError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<ConfigError> for ExportError {
    fn from(err: ConfigError) -> Self {
        Self::Config(err)
    }
}

impl From<DspError> for ExportError {
    fn from(err: DspError) -> Self {
        Self::Dsp(err)
    }
}

/// Session-level metadata and RIFF context required by [`export_prepared_session`].
#[derive(Debug, Clone)]
pub struct ExportSessionContext {
    pub source_path: PathBuf,
    pub session_name: String,
    pub metadata: SessionMetadata,
}

impl ExportSessionContext {
    /// Extracts export context from a loaded [`MultitrackSession`].
    #[must_use]
    pub fn from_session(session: &MultitrackSession) -> Self {
        Self {
            source_path: session.source_path.clone(),
            session_name: session.name.clone(),
            metadata: session.metadata.clone(),
        }
    }

    /// Extracts export context from a header-only [`SessionProbe`] (for `> 15 min` streaming exports).
    #[must_use]
    pub fn from_probe(probe: &SessionProbe) -> Self {
        Self {
            source_path: probe.source_path.clone(),
            session_name: probe.name.clone(),
            metadata: probe.metadata.clone(),
        }
    }
}

/// Runtime options controlling [`export_session`] and [`export_prepared_session`].
#[derive(Clone, Default)]
pub struct ExportOptions {
    pub bypass: BypassMode,
    pub date_override: Option<String>,
    pub range: Option<ExportRange>,
    pub progress: Option<ProgressCallback>,
}

impl fmt::Debug for ExportOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportOptions")
            .field("bypass", &self.bypass)
            .field("date_override", &self.date_override)
            .field("range", &self.range)
            .field("has_progress", &self.progress.is_some())
            .finish()
    }
}

/// Metadata for a single rendered output file.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportArtifact {
    pub format: ExportFormat,
    pub path: PathBuf,
    pub bytes_written: u64,
    pub trimmed_leading_frames: usize,
    pub final_frames: usize,
    pub finalizer: FinalizerReport,
    pub bitrate_kbps: Option<u32>,
}

/// Complete report returned after a multi-target export run.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportReport {
    pub output_dir: PathBuf,
    pub artifacts: Vec<ExportArtifact>,
    pub analysis: SessionAnalysis,
    pub sum_metrics: StereoSumMetrics,
    pub auto_calibrate_gain_db: f32,
    pub max_flavor_gr_db: f32,
    pub avg_flavor_gr_db: f32,
}

/// Resolves the destination directory for exported files (`docs/SPECS.md` §4).
pub fn resolve_output_dir(
    source_path: &Path,
    export_cfg: &ExportConfig,
) -> Result<PathBuf, ExportError> {
    match export_cfg.output_mode {
        OutputDirectoryMode::Custom => {
            let dir = export_cfg
                .output_dir
                .as_ref()
                .filter(|p| !p.as_os_str().is_empty())
                .ok_or_else(|| {
                    ExportError::Config(ConfigError::Validation(
                        "export.output_dir must be set when export.output_mode is 'custom'"
                            .to_owned(),
                    ))
                })?;
            Ok(dir.clone())
        }
        OutputDirectoryMode::Alongside => Ok(anchor_dir_for_source(source_path)),
        OutputDirectoryMode::Subfolder => {
            Ok(anchor_dir_for_source(source_path).join(&export_cfg.output_subfolder))
        }
    }
}

fn anchor_dir_for_source(source_path: &Path) -> PathBuf {
    let normalized = if source_path.file_name() == Some(OsStr::new("manifest.json")) {
        if let Some(parent) = source_path.parent() {
            if parent
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("tp7"))
            {
                parent
            } else {
                source_path
            }
        } else {
            source_path
        }
    } else {
        source_path
    };

    let is_tp7_bundle = normalized
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tp7"));

    let anchor = if normalized.is_dir() && !is_tp7_bundle {
        normalized
    } else {
        normalized.parent().unwrap_or_else(|| Path::new("."))
    };

    if anchor.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        anchor.to_path_buf()
    }
}

#[derive(Debug, Clone)]
struct LimitedMaster {
    left: Vec<f32>,
    right: Vec<f32>,
    trimmed_leading_frames: usize,
    finalizer: FinalizerReport,
}

fn collect_unique_formats(config: &ResolvedConfig) -> Result<Vec<ExportFormat>, ExportError> {
    config.validate()?;
    let mut formats = Vec::with_capacity(config.export.formats.len());
    for &fmt in &config.export.formats {
        if !formats.contains(&fmt) {
            formats.push(fmt);
        }
    }
    if formats.is_empty() {
        return Err(ExportError::InvalidInput(
            "at least one export format must be specified".to_owned(),
        ));
    }
    Ok(formats)
}

fn resolve_session_range(
    session: &MultitrackSession,
    range: Option<ExportRange>,
) -> Result<Option<ResolvedRange>, ExportError> {
    let total_frames = session
        .tracks
        .iter()
        .map(|t| t.audio.len())
        .max()
        .unwrap_or(session.metadata.num_frames);
    range
        .map(|r| r.resolve(session.metadata.sample_rate, total_frames))
        .transpose()
}

/// Runs Pass 1 (reusing `existing_analysis` if provided) + streaming Pass 2 + multi-format export for `session`.
pub fn export_session_with_analysis(
    session: &MultitrackSession,
    existing_analysis: Option<&SessionAnalysis>,
    flavor: &mut dyn MasteringFlavor,
    config: &ResolvedConfig,
    options: &ExportOptions,
) -> Result<ExportReport, ExportError> {
    let _ = collect_unique_formats(config)?;
    let resolved_range = resolve_session_range(session, options.range)?;
    let mut pipeline_opts =
        PipelineOptions::from_resolved_config(config, config.export.lossless_true_peak_dbtp);
    pipeline_opts.bypass = options.bypass;
    pipeline_opts.range = resolved_range.map(|rr| rr.frames);

    let progress = options.progress.as_ref();
    let ctx = ExportSessionContext::from_session(session);
    let bus = render_master_bus_streaming_with_progress(
        session,
        existing_analysis,
        flavor,
        &pipeline_opts,
        progress,
    )?;
    finish_export_from_bus(
        &ctx,
        session.metadata.sample_rate,
        bus,
        config,
        options,
        resolved_range,
    )
}

/// Streams multitrack stems from `reader` through Pass 1 preconditioners and Pass 2 mastering,
/// buffering only the stereo `f32` master in RAM (`~11.5 MB/min` at 48 kHz) before finalizing.
pub fn export_stream_with_analysis(
    reader: &mut dyn MultitrackChunkReader,
    analysis: &SessionAnalysis,
    flavor: &mut dyn MasteringFlavor,
    config: &ResolvedConfig,
    options: &ExportOptions,
) -> Result<ExportReport, ExportError> {
    let _ = collect_unique_formats(config)?;
    let mut ctx = ExportSessionContext::from_probe(reader.probe());
    let sr = ctx.metadata.sample_rate;
    let resolved_range = options
        .range
        .map(|r| r.resolve(sr, ctx.metadata.num_frames))
        .transpose()?;
    let mut pipeline_opts =
        PipelineOptions::from_resolved_config(config, config.export.lossless_true_peak_dbtp);
    pipeline_opts.bypass = options.bypass;
    pipeline_opts.range = resolved_range.map(|rr| rr.frames);

    let progress = options.progress.as_ref();
    let bus = render_master_bus_from_reader_with_progress(
        reader,
        analysis,
        flavor,
        &pipeline_opts,
        progress,
    )?;
    ctx.metadata.num_frames = bus.left.len();
    finish_export_from_bus(&ctx, sr, bus, config, options, resolved_range)
}

/// Runs Pass 1 + Pass 2 + multi-format export for `session`.
pub fn export_session(
    session: &MultitrackSession,
    flavor: &mut dyn MasteringFlavor,
    config: &ResolvedConfig,
    options: &ExportOptions,
) -> Result<ExportReport, ExportError> {
    export_session_with_analysis(session, None, flavor, config, options)
}

/// Consumes `session`, runs in-place Pass 1 + Pass 2, drops stem buffers before finalizing, and exports all configured formats.
pub fn export_session_owned(
    session: MultitrackSession,
    flavor: &mut dyn MasteringFlavor,
    config: &ResolvedConfig,
    options: &ExportOptions,
) -> Result<ExportReport, ExportError> {
    let _ = collect_unique_formats(config)?;
    let sr = session.metadata.sample_rate;
    let resolved_range = resolve_session_range(&session, options.range)?;
    let ctx = ExportSessionContext::from_session(&session);
    let mut pipeline_opts =
        PipelineOptions::from_resolved_config(config, config.export.lossless_true_peak_dbtp);
    pipeline_opts.bypass = options.bypass;
    pipeline_opts.range = resolved_range.map(|rr| rr.frames);

    let progress = options.progress.as_ref();
    let bus = if resolved_range.is_some() {
        let bus = render_master_bus_streaming_with_progress(
            &session,
            None,
            flavor,
            &pipeline_opts,
            progress,
        )?;
        drop(session);
        bus
    } else {
        let prepared = prepare_session_owned_with_progress(session, &pipeline_opts, progress)?;
        let bus = render_master_bus_with_progress(&prepared, flavor, &pipeline_opts, progress)?;
        drop(prepared);
        bus
    };
    finish_export_from_bus(&ctx, sr, bus, config, options, resolved_range)
}

/// Executes Pass 2 once on `prepared` and renders all configured export formats in parallel.
pub fn export_prepared_session(
    ctx: &ExportSessionContext,
    prepared: &PreparedSession,
    flavor: &mut dyn MasteringFlavor,
    config: &ResolvedConfig,
    options: &ExportOptions,
) -> Result<ExportReport, ExportError> {
    if options.range.is_some() {
        return Err(ExportError::InvalidInput(
            "range export is not supported by export_prepared_session; use export_session or export_stream_with_analysis"
                .to_owned(),
        ));
    }
    let _ = collect_unique_formats(config)?;
    let mut pipeline_opts =
        PipelineOptions::from_resolved_config(config, config.export.lossless_true_peak_dbtp);
    pipeline_opts.bypass = options.bypass;

    let progress = options.progress.as_ref();
    let bus = render_master_bus_with_progress(prepared, flavor, &pipeline_opts, progress)?;
    finish_export_from_bus(ctx, prepared.sample_rate, bus, config, options, None)
}

fn finish_export_from_bus(
    ctx: &ExportSessionContext,
    sr: u32,
    bus: MasterBusRender,
    config: &ResolvedConfig,
    options: &ExportOptions,
    resolved_range: Option<ResolvedRange>,
) -> Result<ExportReport, ExportError> {
    let formats = collect_unique_formats(config)?;
    let progress = options.progress.as_ref();
    let is_explicit_range = resolved_range.is_some();
    if formats.contains(&ExportFormat::Mp4) && !config.export.video.allow_long_video {
        let trim_mp4 = !is_explicit_range && config.export.should_trim_silence(ExportFormat::Mp4);
        if !trim_mp4 {
            let dur_sec = bus.left.len() as f64 / f64::from(sr);
            validate_video_duration(dur_sec, false)?;
        }
    }
    let trim_for = |fmt: ExportFormat| !is_explicit_range && config.export.should_trim_silence(fmt);

    // 1. Group targets by `(trim_silence, ceiling_bits)` to avoid redundant LUFS & limiter passes.
    // Silence trimming is always skipped for explicit ranges; 15 ms edge fades are applied instead.
    emit_progress(
        progress,
        ProgressEvent::indeterminate(ProgressStage::Finalize, "LUFS & True-Peak"),
    );
    let mut trim_groups: BTreeMap<bool, Vec<i32>> = BTreeMap::new();
    for &fmt in &formats {
        let trim = trim_for(fmt);
        let ceiling_key = (config.export.true_peak_ceiling_for(fmt) * 100.0).round() as i32;
        let list = trim_groups.entry(trim).or_default();
        if !list.contains(&ceiling_key) {
            list.push(ceiling_key);
        }
    }

    // Process `trim = true` before `trim = false` so `bus_opt` is only moved on the final group.
    let mut ordered_groups: Vec<(bool, Vec<i32>)> = Vec::with_capacity(trim_groups.len());
    if let Some(ceilings) = trim_groups.remove(&true) {
        ordered_groups.push((true, ceilings));
    }
    if let Some(ceilings) = trim_groups.remove(&false) {
        ordered_groups.push((false, ceilings));
    }

    let mut limited_masters: BTreeMap<(bool, i32), Arc<LimitedMaster>> = BTreeMap::new();
    let group_count = ordered_groups.len();
    let mut bus_opt = Some((bus.left, bus.right));
    if is_explicit_range {
        if let Some((ref mut l, ref mut r)) = bus_opt {
            apply_raised_cosine_edge_fades(l, r, sr, RANGE_EDGE_FADE_MS);
        }
    }

    for (g_idx, (trim, ceilings)) in ordered_groups.into_iter().enumerate() {
        let is_last_group = g_idx + 1 == group_count;
        let (mut norm_l, mut norm_r, trimmed_leading_frames) = if trim {
            let (raw_l, raw_r) = if is_last_group {
                bus_opt.take().expect("bus buffer available")
            } else {
                bus_opt.as_ref().expect("bus buffer available").clone()
            };
            let trimmed = trim_silence_stereo(
                &raw_l,
                &raw_r,
                sr,
                config.export.silence_threshold_dbfs,
                config.export.silence_preroll_sec,
                config.export.silence_fade_ms,
            );
            (trimmed.left, trimmed.right, trimmed.trimmed_leading_frames)
        } else if is_last_group {
            let (l, r) = bus_opt.take().expect("bus buffer available");
            (l, r, 0)
        } else {
            let (l, r) = bus_opt.as_ref().expect("bus buffer available").clone();
            (l, r, 0)
        };

        let (pre_lufs, norm_gain_db) = if options.bypass == BypassMode::Raw {
            let pre_lufs = measure_stereo_lufs(&norm_l, &norm_r, sr)?;
            (pre_lufs, 0.0)
        } else {
            normalize_stereo_lufs(&mut norm_l, &mut norm_r, sr, config.export.target_lufs)?
        };

        let mut base_opt = Some((norm_l, norm_r));
        let ceiling_count = ceilings.len();
        for (idx, ceiling_key) in ceilings.into_iter().enumerate() {
            let (mut lim_l, mut lim_r) = if idx + 1 == ceiling_count {
                base_opt.take().expect("base normalized buffer")
            } else {
                base_opt.as_ref().expect("base normalized buffer").clone()
            };
            let ceiling_dbtp = ceiling_key as f32 / 100.0;
            let finalizer = limit_normalized_stereo(
                &mut lim_l,
                &mut lim_r,
                sr,
                ceiling_dbtp,
                OFFLINE_LOOKAHEAD_MS,
                pre_lufs,
                norm_gain_db,
            )?;
            limited_masters.insert(
                (trim, ceiling_key),
                Arc::new(LimitedMaster {
                    left: lim_l,
                    right: lim_r,
                    trimmed_leading_frames,
                    finalizer,
                }),
            );
        }
    }

    // 2. Build metadata & procedural 500x500 PNG cover art from the finalized non-WAV master.
    let label = metadata::ExportLabel::new(config, options.bypass);
    let export_meta = metadata::metadata_for_label(
        &ctx.session_name,
        &ctx.metadata,
        config,
        options.date_override.as_deref(),
        label,
    );
    let cover_format = formats
        .iter()
        .copied()
        .find(|f| !matches!(f, ExportFormat::Wav));
    let cover_png: Option<Arc<[u8]>> = if config.export.embed_cover_art {
        if let Some(fmt) = cover_format {
            emit_progress(
                progress,
                ProgressEvent::indeterminate(ProgressStage::CoverArt, "500x500 PNG"),
            );
            let trim = trim_for(fmt);
            let ceiling_key = (config.export.true_peak_ceiling_for(fmt) * 100.0).round() as i32;
            let master = &limited_masters[&(trim, ceiling_key)];
            Some(Arc::from(cover::cover_for_label(
                &master.left,
                &master.right,
                label,
            )?))
        } else {
            None
        }
    } else {
        None
    };

    // 3. Resolve output directory and fan out target encoders in parallel via `rayon`.
    let output_dir = resolve_output_dir(&ctx.source_path, &config.export)?;
    fs::create_dir_all(&output_dir)?;

    let disambiguate_mp3 = formats
        .iter()
        .filter(|f| matches!(f, ExportFormat::Mp3Hq | ExportFormat::Mp3Chat | ExportFormat::Mp3Light))
        .count()
        > 1;

    let raw_riff_chunks: &[PreservedRiffChunk] = &ctx.metadata.raw_riff_chunks;

    let range_tag = resolved_range.map(|rr| format_range_tag(rr.start_sec, rr.end_sec));
    let jobs: Vec<(ExportFormat, PathBuf, Arc<LimitedMaster>)> = formats
        .iter()
        .map(|&fmt| {
            let trim = trim_for(fmt);
            let ceiling_key = (config.export.true_peak_ceiling_for(fmt) * 100.0).round() as i32;
            let master = Arc::clone(&limited_masters[&(trim, ceiling_key)]);
            let filename = metadata::filename_for_label_with_range(
                &export_meta.date,
                &ctx.session_name,
                label,
                fmt,
                disambiguate_mp3,
                range_tag.as_deref(),
            );
            (fmt, output_dir.join(filename), master)
        })
        .collect();

    let total_targets = jobs.len();
    let completed_targets = AtomicUsize::new(0);
    emit_progress(
        progress,
        ProgressEvent::determinate(
            ProgressStage::Encode,
            0.0,
            format!("0/{total_targets} targets"),
        ),
    );

    let artifacts: Result<Vec<ExportArtifact>, ExportError> = jobs
        .into_par_iter()
        .map(|(fmt, out_path, master)| {
            let cover_slice = cover_png.as_deref();
            let (bytes_written, bitrate_kbps) = match fmt {
                ExportFormat::Wav => {
                    let bytes = wav::write_wav(
                        &out_path,
                        &master.left,
                        &master.right,
                        sr,
                        config.export.wav_bit_depth,
                        config.metadata.preserve_riff_chunks,
                        raw_riff_chunks,
                        master.trimmed_leading_frames,
                    )?;
                    (bytes, None)
                }
                ExportFormat::Flac => {
                    let bytes = flac::write_flac(
                        &out_path,
                        &master.left,
                        &master.right,
                        sr,
                        &export_meta,
                        cover_slice,
                    )?;
                    (bytes, None)
                }
                ExportFormat::Mp3Hq | ExportFormat::Mp3Chat | ExportFormat::Mp3Light => {
                    mp3::write_mp3(
                        &out_path,
                        &master.left,
                        &master.right,
                        sr,
                        fmt,
                        &export_meta,
                        cover_slice,
                        config.export.max_size_mb,
                    )?
                }
                ExportFormat::Aac => {
                    let (bytes, kbps) = aac::write_aac(
                        &out_path,
                        &master.left,
                        &master.right,
                        sr,
                        &export_meta,
                        cover_slice,
                        config.export.max_size_mb,
                    )?;
                    (bytes, Some(kbps))
                }
                ExportFormat::Mp4 => {
                    let (bytes, kbps) = mp4::write_mp4(
                        &master.left,
                        &master.right,
                        &mp4::Mp4EncodeParams {
                            path: &out_path,
                            sample_rate: sr,
                            video_cfg: config.export.video,
                            label,
                            meta: &export_meta,
                            cover_png: cover_slice,
                            max_size_mb: config.export.max_size_mb,
                            true_peak_ceiling_dbtp: config.export.true_peak_ceiling_for(fmt),
                        },
                    )?;
                    (bytes, Some(kbps))
                }
            };

            let done = completed_targets.fetch_add(1, Ordering::Relaxed) + 1;
            emit_progress(
                progress,
                ProgressEvent::determinate(
                    ProgressStage::Encode,
                    done as f32 / total_targets as f32,
                    format!("{done}/{total_targets} ({})", fmt.id()),
                ),
            );

            Ok(ExportArtifact {
                format: fmt,
                path: out_path,
                bytes_written,
                trimmed_leading_frames: master.trimmed_leading_frames,
                final_frames: master.left.len(),
                finalizer: master.finalizer,
                bitrate_kbps,
            })
        })
        .collect();

    Ok(ExportReport {
        output_dir,
        artifacts: artifacts?,
        analysis: bus.analysis,
        sum_metrics: bus.sum_metrics,
        auto_calibrate_gain_db: bus.auto_calibrate_gain_db,
        max_flavor_gr_db: bus.max_flavor_gr_db,
        avg_flavor_gr_db: bus.avg_flavor_gr_db,
    })
}

/// Writes a 24-bit integer stereo PCM WAV preview directly from normalized `f32` master buffers.
pub fn write_preview_wav_24bit(
    path: &Path,
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
) -> Result<(), io::Error> {
    if left.len() != right.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "left and right stereo buffers must have equal length",
        ));
    }
    if sample_rate == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "sample rate must be greater than zero",
        ));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).map_err(hound_to_io)?;
    const SCALE_24: f64 = 8_388_607.0;

    for (&l, &r) in left.iter().zip(right.iter()) {
        let ql = (f64::from(if l.is_finite() { l.clamp(-1.0, 1.0) } else { 0.0 }) * SCALE_24)
            .round() as i32;
        let qr = (f64::from(if r.is_finite() { r.clamp(-1.0, 1.0) } else { 0.0 }) * SCALE_24)
            .round() as i32;
        writer.write_sample(ql).map_err(hound_to_io)?;
        writer.write_sample(qr).map_err(hound_to_io)?;
    }

    writer.finalize().map_err(hound_to_io)
}

fn hound_to_io(err: hound::Error) -> io::Error {
    match err {
        hound::Error::IoError(io_err) => io_err,
        other => io::Error::other(other),
    }
}
