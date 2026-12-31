//! Multi-Cut export orchestration (`<output_dir>/<YYYY-MM-DD>_<session>/<NN>_<CutTitle>_...`).

use crate::config::{CutDefinition, ExportFormat, ResolvedConfig};
use crate::dsp::analysis::measure_stereo_lufs;
use crate::dsp::{
    limit_normalized_stereo, normalize_stereo_lufs, render_cuts_from_reader_with_progress,
    render_cuts_streaming_with_progress, BypassMode, FrameRange, MasterBusRender,
    MasteringFlavor, PipelineOptions, SessionAnalysis, StereoSumMetrics, OFFLINE_LOOKAHEAD_MS,
};
use crate::export::{
    aac, collect_unique_formats, cover, flac, metadata, mp3, mp4, resolve_output_dir, wav,
    ExportArtifact, ExportError, ExportOptions, ExportSessionContext, LimitedMaster,
    RANGE_EDGE_FADE_MS, RANGE_PREROLL_SEC,
};
use crate::export::range::apply_raised_cosine_edge_fades_asymmetric;
use crate::ingest::{MultitrackChunkReader, MultitrackSession, PreservedRiffChunk};
use crate::progress::{emit_progress, ProgressEvent, ProgressStage};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Frame-resolved Cut ready for single-pass streaming export.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedCut {
    pub track_num: u32,
    pub total_tracks: u32,
    pub title: String,
    pub frames: FrameRange,
    pub start_sec: f64,
    pub end_sec: f64,
    pub fade_in_ms: f32,
    pub fade_out_ms: f32,
}

/// Export report for a single Cut within a multi-Cut run.
#[derive(Debug, Clone, PartialEq)]
pub struct CutExportReport {
    pub track_num: u32,
    pub title: String,
    pub start_sec: f64,
    pub end_sec: f64,
    pub artifacts: Vec<ExportArtifact>,
    pub sum_metrics: StereoSumMetrics,
    pub auto_calibrate_gain_db: f32,
    pub max_flavor_gr_db: f32,
    pub avg_flavor_gr_db: f32,
}

/// Complete report returned by a multi-Cut export run.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiCutExportReport {
    pub output_dir: PathBuf,
    pub analysis: SessionAnalysis,
    pub cuts: Vec<CutExportReport>,
}

/// Selects Cuts from canonically ordered `cuts` using 1-based indices or case-insensitive titles.
pub fn select_cuts_by_query(
    cuts: &[CutDefinition],
    selectors: &[String],
) -> Result<Vec<CutDefinition>, ExportError> {
    if cuts.is_empty() {
        return Err(ExportError::InvalidInput(
            "session sidecar defines no [[cuts]]".to_owned(),
        ));
    }
    let mut canonical = cuts.to_vec();
    CutDefinition::sort_canonical(&mut canonical);

    let mut selected = Vec::with_capacity(selectors.len());
    let mut seen = vec![false; canonical.len()];

    for raw in selectors {
        let query = raw.trim();
        if query.is_empty() {
            return Err(ExportError::InvalidInput(
                "empty --cut selector".to_owned(),
            ));
        }

        let matched_idx = if let Ok(idx_1based) = query.parse::<usize>() {
            if idx_1based == 0 || idx_1based > canonical.len() {
                return Err(ExportError::InvalidInput(format!(
                    "--cut index {idx_1based} is out of range (1..={})",
                    canonical.len()
                )));
            }
            Some(idx_1based - 1)
        } else {
            let lower = query.to_ascii_lowercase();
            let matches: Vec<usize> = canonical
                .iter()
                .enumerate()
                .filter(|(_, c)| c.title.trim().to_ascii_lowercase() == lower)
                .map(|(i, _)| i)
                .collect();
            match matches.as_slice() {
                [] => None,
                [idx] => Some(*idx),
                _ => {
                    return Err(ExportError::InvalidInput(format!(
                        "--cut '{query}' matches multiple Cuts; specify a 1-based index instead"
                    )));
                }
            }
        };

        let Some(idx) = matched_idx else {
            return Err(ExportError::InvalidInput(format!(
                "--cut '{query}' did not match any Cut title or 1-based index"
            )));
        };

        if !seen[idx] {
            seen[idx] = true;
            selected.push(canonical[idx].clone());
        }
    }

    if selected.is_empty() {
        return Err(ExportError::InvalidInput(
            "no Cuts matched the requested --cut selectors".to_owned(),
        ));
    }
    CutDefinition::sort_canonical(&mut selected);
    Ok(selected)
}

/// Validates, canonically orders, and frame-resolves `cuts` against `sample_rate` and `total_frames`.
pub fn resolve_cuts(
    cuts: &[CutDefinition],
    sample_rate: u32,
    total_frames: usize,
) -> Result<Vec<ResolvedCut>, ExportError> {
    if cuts.is_empty() {
        return Err(ExportError::InvalidInput(
            "no Cuts selected for multi-Cut export".to_owned(),
        ));
    }
    if sample_rate == 0 {
        return Err(ExportError::InvalidInput(
            "cannot resolve Cuts for sample rate 0 Hz".to_owned(),
        ));
    }

    let mut ordered = cuts.to_vec();
    for cut in &ordered {
        cut.validate()?;
    }
    CutDefinition::sort_canonical(&mut ordered);

    let sr = f64::from(sample_rate);
    let preroll_frames = (RANGE_PREROLL_SEC * sr).round() as usize;
    let total_tracks = ordered.len() as u32;
    let mut resolved = Vec::with_capacity(ordered.len());

    for (idx, cut) in ordered.into_iter().enumerate() {
        let start_frame = (cut.start_sec * sr).round() as usize;
        if total_frames > 0 && start_frame >= total_frames {
            let dur_sec = total_frames as f64 / sr;
            return Err(ExportError::InvalidInput(format!(
                "cut '{}' start ({:.3}s) is at or beyond session duration ({dur_sec:.3}s)",
                cut.title, cut.start_sec
            )));
        }
        let raw_end = (cut.end_sec * sr).round() as usize;
        let end_frame = if total_frames > 0 {
            raw_end.min(total_frames)
        } else {
            raw_end
        };
        if end_frame <= start_frame {
            return Err(ExportError::InvalidInput(format!(
                "cut '{}' has end frame ({end_frame}) <= start frame ({start_frame})",
                cut.title
            )));
        }

        resolved.push(ResolvedCut {
            track_num: (idx as u32) + 1,
            total_tracks,
            title: cut.title,
            frames: FrameRange {
                preroll_start_frame: start_frame.saturating_sub(preroll_frames),
                start_frame,
                end_frame,
            },
            start_sec: start_frame as f64 / sr,
            end_sec: end_frame as f64 / sr,
            fade_in_ms: cut.fade_in_ms.unwrap_or(RANGE_EDGE_FADE_MS),
            fade_out_ms: cut.fade_out_ms.unwrap_or(RANGE_EDGE_FADE_MS),
        });
    }

    Ok(resolved)
}

fn validate_cuts_for_video(
    formats: &[ExportFormat],
    config: &ResolvedConfig,
    resolved_cuts: &[ResolvedCut],
) -> Result<(), ExportError> {
    if formats.contains(&ExportFormat::Mp4) && !config.export.video.allow_long_video {
        for cut in resolved_cuts {
            mp4::validate_video_duration(cut.end_sec - cut.start_sec, false)?;
        }
    }
    Ok(())
}

/// Runs single-pass multi-Cut export over an in-memory [`MultitrackSession`].
///
/// Matches [`export_cuts_from_reader_with_analysis`] bit-for-bit.
pub fn export_cuts_streaming_with_analysis(
    session: &MultitrackSession,
    existing_analysis: Option<&SessionAnalysis>,
    make_flavor: &mut dyn FnMut() -> Box<dyn MasteringFlavor>,
    config: &ResolvedConfig,
    cuts: &[CutDefinition],
    options: &ExportOptions,
) -> Result<MultiCutExportReport, ExportError> {
    let formats = collect_unique_formats(config)?;
    let total_frames = session
        .tracks
        .iter()
        .map(|t| t.audio.len())
        .max()
        .unwrap_or(session.metadata.num_frames);
    let sr = session.metadata.sample_rate;
    let resolved_cuts = resolve_cuts(cuts, sr, total_frames)?;
    validate_cuts_for_video(&formats, config, &resolved_cuts)?;
    let ranges: Vec<FrameRange> = resolved_cuts.iter().map(|c| c.frames).collect();

    let ctx = ExportSessionContext::from_session(session);
    let base_out_dir = resolve_output_dir(&ctx.source_path, &config.export)?;
    let label = metadata::ExportLabel::new(config, options.bypass);
    let session_meta = metadata::metadata_for_label(
        &ctx.session_name,
        &ctx.metadata,
        config,
        options.date_override.as_deref(),
        label,
    );
    let cuts_dir = base_out_dir.join(format!(
        "{}_{}",
        session_meta.date,
        metadata::sanitize_filename_component(&ctx.session_name)
    ));
    fs::create_dir_all(&cuts_dir)?;

    let mut pipeline_opts =
        PipelineOptions::from_resolved_config(config, config.export.lossless_true_peak_dbtp);
    pipeline_opts.bypass = options.bypass;

    let mut reports: Vec<Option<CutExportReport>> = vec![None; resolved_cuts.len()];

    let ectx = CutExportCtx {
        session: &ctx,
        cuts_dir: &cuts_dir,
        sr,
        formats: &formats,
        config,
        options,
        label,
        session_meta: &session_meta,
    };
    let analysis = render_cuts_streaming_with_progress(
        session,
        existing_analysis,
        &ranges,
        make_flavor,
        &pipeline_opts,
        options.progress.as_ref(),
        &mut |idx, bus| -> Result<(), ExportError> {
            reports[idx] = Some(finish_cut_from_bus(&ectx, &resolved_cuts[idx], bus)?);
            Ok(())
        },
    )?;

    let finalized_cuts: Vec<CutExportReport> = reports.into_iter().flatten().collect();
    Ok(MultiCutExportReport {
        output_dir: cuts_dir,
        analysis,
        cuts: finalized_cuts,
    })
}

/// Runs single-pass streaming multi-Cut export over a [`MultitrackChunkReader`].
///
/// Seeks/skips to `max(0, first_cut.start - 0.5s)`, fans decoded chunks across all active
/// (including overlapping) Cuts, finalizes and flushes each Cut immediately upon passing
/// its `end`, stops at `max(cut.end)`, and matches [`export_cuts_streaming_with_analysis`]
/// bit-for-bit.
pub fn export_cuts_from_reader_with_analysis(
    reader: &mut dyn MultitrackChunkReader,
    analysis: &SessionAnalysis,
    make_flavor: &mut dyn FnMut() -> Box<dyn MasteringFlavor>,
    config: &ResolvedConfig,
    cuts: &[CutDefinition],
    options: &ExportOptions,
) -> Result<MultiCutExportReport, ExportError> {
    let formats = collect_unique_formats(config)?;
    let ctx = ExportSessionContext::from_probe(reader.probe());
    let sr = ctx.metadata.sample_rate;
    let resolved_cuts = resolve_cuts(cuts, sr, ctx.metadata.num_frames)?;
    validate_cuts_for_video(&formats, config, &resolved_cuts)?;
    let ranges: Vec<FrameRange> = resolved_cuts.iter().map(|c| c.frames).collect();

    let base_out_dir = resolve_output_dir(&ctx.source_path, &config.export)?;
    let label = metadata::ExportLabel::new(config, options.bypass);
    let session_meta = metadata::metadata_for_label(
        &ctx.session_name,
        &ctx.metadata,
        config,
        options.date_override.as_deref(),
        label,
    );
    let cuts_dir = base_out_dir.join(format!(
        "{}_{}",
        session_meta.date,
        metadata::sanitize_filename_component(&ctx.session_name)
    ));
    fs::create_dir_all(&cuts_dir)?;

    let mut pipeline_opts =
        PipelineOptions::from_resolved_config(config, config.export.lossless_true_peak_dbtp);
    pipeline_opts.bypass = options.bypass;

    let mut reports: Vec<Option<CutExportReport>> = vec![None; resolved_cuts.len()];

    let ectx = CutExportCtx {
        session: &ctx,
        cuts_dir: &cuts_dir,
        sr,
        formats: &formats,
        config,
        options,
        label,
        session_meta: &session_meta,
    };
    render_cuts_from_reader_with_progress(
        reader,
        analysis,
        &ranges,
        make_flavor,
        &pipeline_opts,
        options.progress.as_ref(),
        &mut |idx, bus| -> Result<(), ExportError> {
            reports[idx] = Some(finish_cut_from_bus(&ectx, &resolved_cuts[idx], bus)?);
            Ok(())
        },
    )?;

    let finalized_cuts: Vec<CutExportReport> = reports.into_iter().flatten().collect();
    Ok(MultiCutExportReport {
        output_dir: cuts_dir,
        analysis: analysis.clone(),
        cuts: finalized_cuts,
    })
}

struct CutExportCtx<'a> {
    session: &'a ExportSessionContext,
    cuts_dir: &'a Path,
    sr: u32,
    formats: &'a [ExportFormat],
    config: &'a ResolvedConfig,
    options: &'a ExportOptions,
    label: metadata::ExportLabel,
    session_meta: &'a metadata::ExportMetadata,
}

fn finish_cut_from_bus(
    ectx: &CutExportCtx<'_>,
    cut: &ResolvedCut,
    mut bus: MasterBusRender,
) -> Result<CutExportReport, ExportError> {
    let ctx = ectx.session;
    let cuts_dir = ectx.cuts_dir;
    let sr = ectx.sr;
    let formats = ectx.formats;
    let config = ectx.config;
    let options = ectx.options;
    let label = ectx.label;
    let session_meta = ectx.session_meta;
    let progress = options.progress.as_ref();

    // Silence trimming is always skipped for Cuts; apply per-Cut (or 15 ms default) edge fades.
    apply_raised_cosine_edge_fades_asymmetric(
        &mut bus.left,
        &mut bus.right,
        sr,
        cut.fade_in_ms,
        cut.fade_out_ms,
    );

    emit_progress(
        progress,
        ProgressEvent::indeterminate(
            ProgressStage::Finalize,
            format!(
                "Cut {}/{} — {}",
                cut.track_num, cut.total_tracks, cut.title
            ),
        ),
    );

    // Group unique True-Peak ceilings (e.g. -1.0 lossless / -1.5 lossy).
    let mut ceilings: Vec<i32> = Vec::new();
    for &fmt in formats {
        let key = (config.export.true_peak_ceiling_for(fmt) * 100.0).round() as i32;
        if !ceilings.contains(&key) {
            ceilings.push(key);
        }
    }

    let (pre_lufs, norm_gain_db) = if options.bypass == BypassMode::Raw {
        let pre_lufs = measure_stereo_lufs(&bus.left, &bus.right, sr)?;
        (pre_lufs, 0.0)
    } else {
        normalize_stereo_lufs(&mut bus.left, &mut bus.right, sr, config.export.target_lufs)?
    };

    let mut limited_masters: BTreeMap<i32, Arc<LimitedMaster>> = BTreeMap::new();
    let mut base_opt = Some((bus.left, bus.right));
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
            ceiling_key,
            Arc::new(LimitedMaster {
                left: lim_l,
                right: lim_r,
                trimmed_leading_frames: 0,
                finalizer,
            }),
        );
    }

    // Build per-Cut metadata: title = CutTitle, album = configured album or SessionTitle, track = NN/total.
    let mut cut_meta = session_meta.clone();
    cut_meta.title = cut.title.clone();
    if cut_meta.album.is_none() {
        cut_meta.album = Some(session_meta.title.clone());
    }
    cut_meta.track = Some((cut.track_num, cut.total_tracks));

    let cover_format = formats.iter().copied().find(|f| !matches!(f, ExportFormat::Wav));
    let cover_png: Option<Arc<[u8]>> = if config.export.embed_cover_art {
        if let Some(fmt) = cover_format {
            let ceiling_key = (config.export.true_peak_ceiling_for(fmt) * 100.0).round() as i32;
            let master = &limited_masters[&ceiling_key];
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

    let disambiguate_mp3 = formats
        .iter()
        .filter(|f| matches!(f, ExportFormat::Mp3Hq | ExportFormat::Mp3Chat | ExportFormat::Mp3Light))
        .count()
        > 1;
    let raw_riff_chunks: &[PreservedRiffChunk] = &ctx.metadata.raw_riff_chunks;

    let jobs: Vec<(ExportFormat, PathBuf, Arc<LimitedMaster>)> = formats
        .iter()
        .map(|&fmt| {
            let ceiling_key = (config.export.true_peak_ceiling_for(fmt) * 100.0).round() as i32;
            let master = Arc::clone(&limited_masters[&ceiling_key]);
            let filename = metadata::filename_for_cut(
                cut.track_num,
                cut.total_tracks,
                &cut.title,
                label,
                fmt,
                disambiguate_mp3,
            );
            (fmt, cuts_dir.join(filename), master)
        })
        .collect();

    let total_targets = jobs.len();
    let completed = AtomicUsize::new(0);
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
                        0,
                    )?;
                    (bytes, None)
                }
                ExportFormat::Flac => {
                    let bytes = flac::write_flac(
                        &out_path,
                        &master.left,
                        &master.right,
                        sr,
                        &cut_meta,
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
                        &cut_meta,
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
                        &cut_meta,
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
                            meta: &cut_meta,
                            cover_png: cover_slice,
                            max_size_mb: config.export.max_size_mb,
                            true_peak_ceiling_dbtp: config.export.true_peak_ceiling_for(fmt),
                        },
                    )?;
                    (bytes, Some(kbps))
                }
            };

            let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
            emit_progress(
                progress,
                ProgressEvent::determinate(
                    ProgressStage::Encode,
                    done as f32 / total_targets as f32,
                    format!(
                        "Cut {}/{} — Encoding…",
                        cut.track_num, cut.total_tracks
                    ),
                ),
            );

            Ok(ExportArtifact {
                format: fmt,
                path: out_path,
                bytes_written,
                trimmed_leading_frames: 0,
                final_frames: master.left.len(),
                finalizer: master.finalizer,
                bitrate_kbps,
            })
        })
        .collect();

    Ok(CutExportReport {
        track_num: cut.track_num,
        title: cut.title.clone(),
        start_sec: cut.start_sec,
        end_sec: cut.end_sec,
        artifacts: artifacts?,
        sum_metrics: bus.sum_metrics,
        auto_calibrate_gain_db: bus.auto_calibrate_gain_db,
        max_flavor_gr_db: bus.max_flavor_gr_db,
        avg_flavor_gr_db: bus.avg_flavor_gr_db,
    })
}
