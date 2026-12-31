mod progress;

use clap::{Parser, ValueEnum};
use progress::CliProgress;
use roughcut_core::config::{
    AutoTrimMode, ConfigStore, CutDefinition, ExportFormat, ExportOverrides, MacroOverrides,
    OutputDirectoryMode, ResolvedTrackConfig, RuntimeOverrides, TrackOverride, VideoAspect,
    VideoExportOverrides, VideoFps, VideoStyle, WavBitDepth,
};
use roughcut_core::dsp::{
    analyze_session_with_mode, detect_cuts, process_session_with_progress, BypassMode,
    CutDetectionOptions, PipelineOptions, PipelineOutput, SessionAnalysis,
    DEFAULT_CUT_PADDING_SEC, DEFAULT_GAP_THRESHOLD_DBFS, DEFAULT_MIN_CUT_SEC, DEFAULT_MIN_GAP_SEC,
};
use roughcut_core::export::{
    export_cuts_streaming_with_analysis, export_session_owned, parse_timestamp_sec,
    select_cuts_by_query, validate_video_duration, write_preview_wav_24bit, ExportOptions,
    ExportRange, ExportReport, MultiCutExportReport,
};
use roughcut_core::flavors::create_flavor;
use roughcut_core::ingest::{
    load_session, probe_session, ChannelGrouping, IngestOptions, MultitrackSession,
    SessionMetadata, SessionProbe, SourceKind, StemChannels,
};
use roughcut_core::progress::{ProgressEvent, ProgressStage};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliBypassMode {
    Matched,
    Raw,
}

fn bypass_mode_from_cli(value: Option<CliBypassMode>) -> BypassMode {
    match value {
        None => BypassMode::Off,
        Some(CliBypassMode::Matched) => BypassMode::Matched,
        Some(CliBypassMode::Raw) => BypassMode::Raw,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliAutoTrimMode {
    Linked,
    Independent,
    Off,
}

impl From<CliAutoTrimMode> for AutoTrimMode {
    fn from(val: CliAutoTrimMode) -> Self {
        match val {
            CliAutoTrimMode::Linked => Self::Linked,
            CliAutoTrimMode::Independent => Self::Independent,
            CliAutoTrimMode::Off => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliWavBitDepth {
    #[value(name = "24-bit")]
    Pcm24,
    #[value(name = "32-bit-float")]
    Float32,
}

impl From<CliWavBitDepth> for WavBitDepth {
    fn from(val: CliWavBitDepth) -> Self {
        match val {
            CliWavBitDepth::Pcm24 => Self::Pcm24,
            CliWavBitDepth::Float32 => Self::Float32,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "roughcut",
    version,
    about = "Rough/Cut multitrack finalizer & analog bus processor"
)]
struct Cli {
    /// Input audio source: .wav/.rf64, .wv archive, .mka archive, .tp7/ bundle, or stem directory
    #[arg(value_name = "INPUT_PATH")]
    input_path: Option<PathBuf>,

    /// Override configuration directory (defaults to OS config path or ROUGHCUT_CONFIG_DIR)
    #[arg(long, value_name = "DIR")]
    config_dir: Option<PathBuf>,

    /// Initialize default config.toml, setups/, and flavors/ directories
    #[arg(long)]
    init_config: bool,

    /// Instant header-only metadata and track layout probe without decoding audio
    #[arg(long)]
    probe: bool,

    /// Inspect session metadata, active tracks, Pass 1 levels, and Pass 2 calibration
    #[arg(long)]
    inspect: bool,

    /// Mastering flavor calibration target or saved preset (swiss-71, tube-60, brit-70, us-2520, vca-bus)
    #[arg(long, value_name = "NAME")]
    flavor: Option<String>,

    /// Hardware setup profile name from setups/<name>.toml
    #[arg(long, value_name = "NAME")]
    setup: Option<String>,

    /// Harmonic/tape/tube/transformer drive (0.0 .. 1.0)
    #[arg(long, value_name = "VAL")]
    drive: Option<f32>,

    /// Bus compressor threshold & parallel mix (0.0 .. 1.0)
    #[arg(long, value_name = "VAL")]
    glue: Option<f32>,

    /// Symmetric Baxandall tilt EQ (-1.0 warm .. +1.0 air)
    #[arg(long, value_name = "VAL", allow_hyphen_values = true)]
    tone: Option<f32>,

    /// Stereo width with 130 Hz LR4 bass-monoing (0.0 mono .. 2.0 wide)
    #[arg(long, value_name = "VAL")]
    width: Option<f32>,

    /// Zero-fill / retain silent tracks instead of omitting them
    #[arg(long)]
    include_silent: bool,

    /// Treat interleaved >2-channel .wav/.wv channels as individual mono tracks
    #[arg(long)]
    mono_channels: bool,

    /// Pass 1 Auto-Trim policy (linked preserves jam balance; independent levels each stem; off disables)
    #[arg(long, value_enum, value_name = "MODE")]
    auto_trim: Option<CliAutoTrimMode>,

    /// Render the dry mix. Bare --bypass uses matched loudness. --bypass=raw skips LUFS normalization. Both retain true-peak limiting.
    #[arg(
        long,
        value_enum,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "matched",
        value_name = "MODE"
    )]
    bypass: Option<CliBypassMode>,

    /// Write a 24-bit WAV preview with the selected bypass mode and lossless peak ceiling
    #[arg(long, value_name = "OUT_WAV", conflicts_with = "out")]
    preview_wav: Option<PathBuf>,

    /// Comma-separated export targets (wav,flac,mp3-hq,mp3-chat,mp3-light,aac,mp4)
    #[arg(long, value_delimiter = ',', value_name = "FORMATS")]
    out: Option<Vec<ExportFormat>>,

    /// Override output directory (defaults to ./RoughCut/ subfolder next to source)
    #[arg(long, value_name = "DIR")]
    out_dir: Option<PathBuf>,

    /// Force leading/trailing silence trimming (-55 dBFS, 1.0 s pre-roll, 100 ms fades)
    #[arg(long, conflicts_with = "no_trim_silence")]
    trim_silence: bool,

    /// Disable silence trimming across all export targets
    #[arg(long, conflicts_with = "trim_silence")]
    no_trim_silence: bool,

    /// Maximum file size in decimal MB for lossy exports (e.g. 95)
    #[arg(long, value_name = "MB")]
    max_size: Option<f32>,

    /// Bit depth for exported WAV files
    #[arg(long, value_enum, value_name = "DEPTH")]
    wav_bit_depth: Option<CliWavBitDepth>,

    /// Disable procedural 500x500 PNG cover art embedding
    #[arg(long)]
    no_cover: bool,

    /// Output frame aspect ratio for MP4 clip export (9:16, 1:1, or 16:9)
    #[arg(long, value_name = "RATIO")]
    video_aspect: Option<VideoAspect>,

    /// Visual signature style for MP4 clip export (auto, ribbon, crt, terrain, goniometer, or mirror)
    #[arg(long, value_name = "STYLE")]
    video_style: Option<VideoStyle>,

    /// Constant frame rate for MP4 clip export (24 or 30)
    #[arg(long, value_name = "FPS")]
    video_fps: Option<VideoFps>,

    /// Override the default 90 s clip duration guardrail for MP4 export
    #[arg(long)]
    allow_long_video: bool,

    /// Save CLI overrides into <session>.roughcut.toml next to the input source
    #[arg(long)]
    save_session: bool,

    /// Exclude (mute) 1-based track indices (stereo pairs or mono tracks), e.g. --exclude 2,4
    #[arg(long, visible_alias = "mute", value_delimiter = ',', value_name = "TRACKS")]
    exclude: Option<Vec<usize>>,

    /// Include only (solo) 1-based track indices (stereo pairs or mono tracks), e.g. --only 1,3
    #[arg(long, visible_alias = "solo", value_delimiter = ',', value_name = "TRACKS")]
    only: Option<Vec<usize>>,

    /// Invert polarity (Ø) on 1-based track indices, e.g. --invert 2,4
    #[arg(
        long,
        visible_alias = "polarity",
        value_delimiter = ',',
        value_name = "TRACKS"
    )]
    invert: Option<Vec<usize>>,

    /// Enable 100 Hz Rumble Cut (HPF) on 1-based track indices, e.g. --hpf 1,3
    #[arg(
        long,
        visible_alias = "rumble-cut",
        value_delimiter = ',',
        value_name = "TRACKS"
    )]
    hpf: Option<Vec<usize>>,

    /// Disable the interactive terminal throbber / progress bar on stderr
    #[arg(long)]
    no_progress: bool,

    /// Start time for single-range export (decimal seconds, MM:SS(.frac), or HH:MM:SS(.frac))
    #[arg(long, value_name = "TIME", allow_hyphen_values = true)]
    start: Option<String>,

    /// End time for single-range export (decimal seconds, MM:SS(.frac), or HH:MM:SS(.frac))
    #[arg(long, value_name = "TIME", allow_hyphen_values = true)]
    end: Option<String>,

    /// Export all enabled [[cuts]] from <session>.roughcut.toml in a single pass
    #[arg(long)]
    cuts: bool,

    /// Export a specific Cut by 1-based index or case-insensitive title (repeatable)
    #[arg(long = "cut", value_name = "INDEX_OR_TITLE")]
    cut_selectors: Vec<String>,

    /// Auto-detect Cut boundaries from Pass 1 100 ms RMS envelope quiet gaps
    #[arg(long)]
    detect_cuts: bool,

    /// Quiet-gap threshold in dBFS for --detect-cuts (default: -45.0)
    #[arg(long, value_name = "DB", allow_hyphen_values = true)]
    gap_threshold: Option<f32>,

    /// Minimum quiet-gap duration in seconds for --detect-cuts (default: 3.0)
    #[arg(long, value_name = "SEC")]
    min_gap: Option<f64>,

    /// Minimum Cut length in seconds for --detect-cuts (default: 15.0)
    #[arg(long, value_name = "SEC")]
    min_cut: Option<f64>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let store = match ConfigStore::resolve(cli.config_dir.as_deref()) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    if cli.init_config {
        match store.init() {
            Ok(path) => {
                println!("Initialized Rough/Cut config at {}", path.display());
                if cli.input_path.is_none() {
                    return ExitCode::SUCCESS;
                }
            }
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let Some(input_path) = cli.input_path.as_deref() else {
        return match store.load_global() {
            Ok(cfg) => {
                println!(
                    "Rough/Cut CLI ready (config: {}, default flavor: {})",
                    store.config_file_path().display(),
                    cfg.defaults.flavor
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        };
    };

    match run_session(&store, input_path, &cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run_session(store: &ConfigStore, input_path: &Path, cli: &Cli) -> Result<(), String> {
    let has_range_flags = cli.start.is_some() || cli.end.is_some();
    let has_cut_flags = cli.cuts || !cli.cut_selectors.is_empty();
    let has_detect_param_flags =
        cli.gap_threshold.is_some() || cli.min_gap.is_some() || cli.min_cut.is_some();
    if has_range_flags && has_cut_flags {
        return Err(
            "--cuts / --cut cannot be combined with --start / --end".to_owned(),
        );
    }
    if cli.cuts && !cli.cut_selectors.is_empty() {
        return Err("--cuts cannot be combined with --cut".to_owned());
    }
    if has_detect_param_flags && !cli.detect_cuts {
        return Err("--gap-threshold / --min-gap / --min-cut require --detect-cuts".to_owned());
    }
    if cli.detect_cuts && has_range_flags {
        return Err("--detect-cuts cannot be combined with --start / --end".to_owned());
    }
    if cli.detect_cuts && has_cut_flags {
        return Err("--detect-cuts cannot be combined with --cuts / --cut".to_owned());
    }
    if cli.detect_cuts && cli.preview_wav.is_some() {
        return Err("--detect-cuts cannot be combined with --preview-wav".to_owned());
    }
    let detect_opts = if cli.detect_cuts {
        Some(parse_cli_detect_options(
            cli.gap_threshold,
            cli.min_gap,
            cli.min_cut,
        )?)
    } else {
        None
    };

    let export_range = parse_cli_export_range(cli.start.as_deref(), cli.end.as_deref())?;

    let sidecar_path = ConfigStore::sidecar_path_for_source(input_path);
    let existing_sidecar = ConfigStore::load_sidecar(&sidecar_path).map_err(|e| e.to_string())?;

    let selected_cuts: Option<Vec<CutDefinition>> = if has_cut_flags {
        let all_cuts = existing_sidecar
            .as_ref()
            .map(|s| s.cuts.as_slice())
            .unwrap_or(&[]);
        if cli.cuts {
            let enabled: Vec<CutDefinition> =
                all_cuts.iter().filter(|c| c.enabled).cloned().collect();
            if enabled.is_empty() {
                return Err(
                    "no enabled [[cuts]] found in session sidecar".to_owned(),
                );
            }
            Some(enabled)
        } else {
            Some(
                select_cuts_by_query(all_cuts, &cli.cut_selectors)
                    .map_err(|e| e.to_string())?,
            )
        }
    } else {
        None
    };

    let trim_override = if cli.trim_silence {
        Some(true)
    } else if cli.no_trim_silence {
        Some(false)
    } else {
        None
    };

    let export_overrides = ExportOverrides {
        formats: cli.out.clone(),
        output_mode: cli.out_dir.as_ref().map(|_| OutputDirectoryMode::Custom),
        output_dir: cli.out_dir.clone(),
        trim_silence: trim_override,
        max_size_mb: cli.max_size,
        wav_bit_depth: cli.wav_bit_depth.map(Into::into),
        embed_cover_art: cli.no_cover.then_some(false),
        video: VideoExportOverrides {
            aspect: cli.video_aspect,
            style: cli.video_style,
            fps: cli.video_fps,
            allow_long_video: cli.allow_long_video.then_some(true),
        },
        ..Default::default()
    };

    let track_overrides = build_cli_track_overrides(
        cli.exclude.as_deref(),
        cli.only.as_deref(),
        cli.invert.as_deref(),
        cli.hpf.as_deref(),
    );

    if cli.save_session && !cli.detect_cuts {
        save_cli_sidecar(
            &sidecar_path,
            existing_sidecar.as_ref(),
            cli,
            &export_overrides,
            &track_overrides,
            None,
        )?;
        println!("Saved session sidecar: {}", sidecar_path.display());
    }

    let runtime = RuntimeOverrides {
        setup: cli.setup.clone(),
        flavor: cli.flavor.clone(),
        macros: MacroOverrides {
            drive: cli.drive,
            glue: cli.glue,
            tone: cli.tone,
            width: cli.width,
        },
        auto_trim_mode: cli.auto_trim.map(AutoTrimMode::from),
        include_silent_tracks: cli.include_silent.then_some(true),
        export: export_overrides.clone(),
        tracks: track_overrides.clone(),
        ..Default::default()
    };

    let mut resolved = store
        .resolve_effective(existing_sidecar.as_ref(), &runtime)
        .map_err(|e| e.to_string())?;
    if let Some(only_indices) = cli.only.as_deref() {
        for (&idx, cfg) in &mut resolved.tracks {
            if !only_indices.contains(&idx) {
                cfg.solo = false;
            }
        }
    }

    let ingest_opts = IngestOptions {
        include_silent: resolved.include_silent_tracks,
        channel_grouping: if cli.mono_channels {
            ChannelGrouping::IndividualMono
        } else {
            ChannelGrouping::StereoPairs
        },
        ..Default::default()
    };

    if cli.probe && !cli.detect_cuts && cli.out.is_none() && cli.preview_wav.is_none() {
        let probed = probe_session(input_path, &ingest_opts).map_err(|e| e.to_string())?;
        let available: Vec<usize> = probed.tracks.iter().map(|t| t.track_index).collect();
        warn_missing_track_overrides(&resolved.tracks, &available, None);
        print_probe(&probed, &resolved.tracks);
        return Ok(());
    }

    let wants_mp4_export = (selected_cuts.is_some()
        || cli.out.is_some()
        || (!cli.inspect && !cli.probe && cli.preview_wav.is_none() && !cli.save_session))
        && !cli.detect_cuts
        && resolved.export.formats.contains(&ExportFormat::Mp4)
        && !resolved.export.video.allow_long_video;
    if wants_mp4_export {
        if let Some(cuts) = selected_cuts.as_deref() {
            for cut in cuts {
                validate_video_duration(cut.end_sec - cut.start_sec, false)
                    .map_err(|e| e.to_string())?;
            }
        } else if let Some(range) = export_range {
            if let Some(end) = range.end_sec {
                if end > range.start_sec {
                    validate_video_duration(end - range.start_sec, false)
                        .map_err(|e| e.to_string())?;
                }
            }
        }
    }

    let mut progress = CliProgress::start(
        !cli.no_progress,
        ProgressStage::Ingest,
        input_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("session"),
    );

    let session = load_session(input_path, &ingest_opts).map_err(|e| e.to_string())?;

    let available: Vec<usize> = session.tracks.iter().map(|t| t.track_index).collect();
    warn_missing_track_overrides(&resolved.tracks, &available, Some(&progress));

    let mut flavor = create_flavor(resolved.flavor_engine);
    let progress_cb = progress.callback();

    if let Some(opts) = detect_opts {
        let sample_rate = session.metadata.sample_rate;
        let total_frames = session
            .tracks
            .iter()
            .map(|t| t.audio.len())
            .max()
            .unwrap_or(session.metadata.num_frames);
        let analysis = analyze_session_with_mode(
            &session,
            resolved.auto_gain_target_dbfs,
            resolved.tame_crest_threshold_db,
            resolved.auto_trim_mode,
        );
        let detected = detect_cuts(&analysis, sample_rate, total_frames, &opts);

        if cli.save_session {
            save_cli_sidecar(
                &sidecar_path,
                existing_sidecar.as_ref(),
                cli,
                &export_overrides,
                &track_overrides,
                Some(&detected),
            )?;
            progress.println_stderr(&format!(
                "Saved session sidecar: {} ({} detected cuts)",
                sidecar_path.display(),
                detected.len()
            ));
        }

        if cli.out.is_some() {
            if detected.is_empty() {
                progress.finish();
                return Err("no Cuts detected matching the requested thresholds".to_owned());
            }
            let engine = resolved.flavor_engine;
            let mut make_flavor = move || create_flavor(engine);
            let bypass = bypass_mode_from_cli(cli.bypass);
            let report = export_cuts_streaming_with_analysis(
                &session,
                Some(&analysis),
                &mut make_flavor,
                &resolved,
                &detected,
                &ExportOptions {
                    bypass,
                    date_override: None,
                    range: None,
                    progress: progress_cb.clone(),
                },
            )
            .map_err(|e| e.to_string())?;
            progress.finish();
            if cli.probe {
                print_detected_cuts(&session, &detected, &opts);
            }
            print_multi_cut_report(&report, sample_rate);
        } else {
            progress.finish();
            print_detected_cuts(&session, &detected, &opts);
        }
        return Ok(());
    }

    let should_export = selected_cuts.is_some()
        || cli.out.is_some()
        || (!cli.inspect && !cli.probe && cli.preview_wav.is_none() && !cli.save_session);

    if should_export {
        let sample_rate = session.metadata.sample_rate;
        let bypass = bypass_mode_from_cli(cli.bypass);

        if wants_mp4_export && selected_cuts.is_none() && sample_rate > 0 {
            let total_frames = session
                .tracks
                .iter()
                .map(|t| t.audio.len())
                .max()
                .unwrap_or(session.metadata.num_frames);
            let total_sec = total_frames as f64 / f64::from(sample_rate);
            let dur_to_check = match export_range {
                Some(range) => {
                    let end = range.end_sec.unwrap_or(total_sec);
                    (end > range.start_sec).then_some(end - range.start_sec)
                }
                None if !resolved.export.should_trim_silence(ExportFormat::Mp4) => {
                    Some(total_sec)
                }
                None => None,
            };
            if let Some(dur_sec) = dur_to_check {
                if let Err(err) = validate_video_duration(dur_sec, false) {
                    progress.finish();
                    return Err(err.to_string());
                }
            }
        }

        if let Some(cuts) = selected_cuts.as_deref() {
            let engine = resolved.flavor_engine;
            let mut make_flavor = move || create_flavor(engine);
            let report = export_cuts_streaming_with_analysis(
                &session,
                None,
                &mut make_flavor,
                &resolved,
                cuts,
                &ExportOptions {
                    bypass,
                    date_override: None,
                    range: None,
                    progress: progress_cb.clone(),
                },
            )
            .map_err(|e| e.to_string())?;
            progress.finish();
            print_multi_cut_report(&report, sample_rate);
            return Ok(());
        }

        let session_name = session.name.clone();
        let source_path = session.source_path.clone();
        let report = export_session_owned(
            session,
            flavor.as_mut(),
            &resolved,
            &ExportOptions {
                bypass,
                date_override: None,
                range: export_range,
                progress: progress_cb.clone(),
            },
        )
        .map_err(|e| e.to_string())?;

        progress.finish();

        if cli.inspect {
            let summary = ExportSessionSummary {
                name: &session_name,
                source_path: &source_path,
                available_tracks: &available,
            };
            print_export_session_header(
                &summary,
                flavor.id(),
                &resolved.flavor_name,
                &report,
                &resolved.tracks,
                bypass,
            );
        }
        print_export_report(&report, sample_rate);

        return Ok(());
    }

    if cli.preview_wav.is_none() {
        progress.update(ProgressEvent::indeterminate(
            ProgressStage::Analysis,
            format!("{} tracks", session.tracks.len()),
        ));
        let analysis = analyze_session_with_mode(
            &session,
            resolved.auto_gain_target_dbfs,
            resolved.tame_crest_threshold_db,
            resolved.auto_trim_mode,
        );
        progress.finish();
        print_pass1_inspection(&session, &analysis, &resolved.tracks);
        return Ok(());
    }

    let bypass = bypass_mode_from_cli(cli.bypass);
    let mut pipeline_opts =
        PipelineOptions::from_resolved_config(&resolved, resolved.export.lossless_true_peak_dbtp);
    pipeline_opts.bypass = bypass;

    let output = process_session_with_progress(
        &session,
        flavor.as_mut(),
        &pipeline_opts,
        progress_cb.as_ref(),
    )
    .map_err(|e| e.to_string())?;

    if let Some(out_wav) = cli.preview_wav.as_deref() {
        progress.update(ProgressEvent::indeterminate(
            ProgressStage::Encode,
            "preview WAV",
        ));
        write_preview_wav_24bit(
            out_wav,
            &output.left,
            &output.right,
            session.metadata.sample_rate,
        )
        .map_err(|e| format!("failed to write preview WAV '{}': {e}", out_wav.display()))?;
    }

    progress.finish();

    if cli.inspect {
        print_inspection(
            &session,
            flavor.id(),
            &resolved.flavor_name,
            &output,
            &resolved.tracks,
            bypass,
        );
    }

    if let Some(out_wav) = cli.preview_wav.as_deref() {
        println!(
            "Wrote 24-bit preview WAV: {} ({:.2} LUFS, {:.2} dBTP)",
            out_wav.display(),
            output.finalizer.final_lufs,
            output.finalizer.final_true_peak_dbtp
        );
    }

    Ok(())
}

fn parse_cli_export_range(
    start: Option<&str>,
    end: Option<&str>,
) -> Result<Option<ExportRange>, String> {
    if start.is_none() && end.is_none() {
        return Ok(None);
    }
    let start_sec = match start {
        Some(raw) => parse_timestamp_sec(raw).map_err(|e| e.to_string())?,
        None => 0.0,
    };
    let end_sec = match end {
        Some(raw) => Some(parse_timestamp_sec(raw).map_err(|e| e.to_string())?),
        None => None,
    };
    let range = ExportRange::new(start_sec, end_sec);
    range.validate().map_err(|e| e.to_string())?;
    Ok(Some(range))
}

fn warn_missing_track_overrides(
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    available: &[usize],
    progress: Option<&CliProgress>,
) {
    let missing_tracks: Vec<usize> = track_configs
        .keys()
        .copied()
        .filter(|idx| !available.contains(idx))
        .collect();
    if !missing_tracks.is_empty() {
        let msg = format!(
            "warning: track override index {:?} not present in session (available: {:?})",
            missing_tracks, available
        );
        if let Some(progress) = progress {
            progress.println_stderr(&msg);
        } else {
            eprintln!("{msg}");
        }
    }
}

fn build_cli_track_overrides(
    exclude: Option<&[usize]>,
    only: Option<&[usize]>,
    invert: Option<&[usize]>,
    hpf: Option<&[usize]>,
) -> Vec<TrackOverride> {
    let mut by_idx: BTreeMap<usize, TrackOverride> = BTreeMap::new();
    if let Some(indices) = exclude {
        for &idx in indices {
            let entry = by_idx.entry(idx).or_insert_with(|| TrackOverride::new(idx));
            entry.mute = Some(true);
        }
    }
    if let Some(indices) = only {
        for &idx in indices {
            let is_excluded = exclude.is_some_and(|ex| ex.contains(&idx));
            let entry = by_idx.entry(idx).or_insert_with(|| TrackOverride::new(idx));
            entry.solo = Some(true);
            if !is_excluded {
                entry.mute = Some(false);
            }
        }
    }
    if let Some(indices) = invert {
        for &idx in indices {
            let entry = by_idx.entry(idx).or_insert_with(|| TrackOverride::new(idx));
            entry.polarity_invert = Some(true);
        }
    }
    if let Some(indices) = hpf {
        for &idx in indices {
            let entry = by_idx.entry(idx).or_insert_with(|| TrackOverride::new(idx));
            entry.rumble_cut = Some(true);
        }
    }
    by_idx.into_values().collect()
}

fn track_override_is_empty(ov: &TrackOverride) -> bool {
    ov.label.is_none()
        && ov.trim_db.is_none()
        && ov.pan.is_none()
        && ov.tame.is_none()
        && ov.mute.is_none()
        && ov.solo.is_none()
        && ov.polarity_invert.is_none()
        && ov.rumble_cut.is_none()
}

fn merge_track_overrides_into_sidecar(
    dst: &mut Vec<TrackOverride>,
    incoming: &[TrackOverride],
    clear_previous_solos: bool,
) {
    if clear_previous_solos {
        for existing in dst.iter_mut() {
            existing.solo = None;
        }
    }
    for ov in incoming {
        if let Some(existing) = dst.iter_mut().find(|t| t.track_index == ov.track_index) {
            if ov.mute.is_some() {
                existing.mute = ov.mute;
            }
            if ov.solo.is_some() {
                existing.solo = ov.solo;
            }
            if ov.polarity_invert.is_some() {
                existing.polarity_invert = ov.polarity_invert;
            }
            if ov.rumble_cut.is_some() {
                existing.rumble_cut = ov.rumble_cut;
            }
        } else {
            dst.push(ov.clone());
        }
    }
    dst.retain(|t| !track_override_is_empty(t));
    dst.sort_by_key(|t| t.track_index);
}

fn apply_export_overrides_to_sidecar(dst: &mut ExportOverrides, src: &ExportOverrides) {
    if src.formats.is_some() {
        dst.formats = src.formats.clone();
    }
    if src.output_mode.is_some() {
        dst.output_mode = src.output_mode;
    }
    if src.output_dir.is_some() {
        dst.output_dir = src.output_dir.clone();
    }
    if src.trim_silence.is_some() {
        dst.trim_silence = src.trim_silence;
    }
    if src.max_size_mb.is_some() {
        dst.max_size_mb = src.max_size_mb;
    }
    if src.wav_bit_depth.is_some() {
        dst.wav_bit_depth = src.wav_bit_depth;
    }
    if src.embed_cover_art.is_some() {
        dst.embed_cover_art = src.embed_cover_art;
    }
    if src.video.aspect.is_some() {
        dst.video.aspect = src.video.aspect;
    }
    if src.video.style.is_some() {
        dst.video.style = src.video.style;
    }
    if src.video.fps.is_some() {
        dst.video.fps = src.video.fps;
    }
    if src.video.allow_long_video.is_some() {
        dst.video.allow_long_video = src.video.allow_long_video;
    }
}

struct ExportSessionSummary<'a> {
    name: &'a str,
    source_path: &'a Path,
    available_tracks: &'a [usize],
}

fn print_export_session_header(
    session: &ExportSessionSummary<'_>,
    flavor_id: &str,
    flavor_name: &str,
    report: &ExportReport,
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    bypass: BypassMode,
) {
    let flavor_label = if flavor_name == flavor_id {
        flavor_id.to_owned()
    } else {
        format!("{flavor_name} [{flavor_id}]")
    };
    let any_solo = session
        .available_tracks
        .iter()
        .any(|idx| track_configs.get(idx).is_some_and(|c| c.solo));
    let excluded: Vec<String> = session
        .available_tracks
        .iter()
        .filter(|idx| {
            let cfg = track_configs.get(idx);
            let muted = cfg.is_some_and(|c| c.mute);
            let soloed = cfg.is_some_and(|c| c.solo);
            muted || (any_solo && !soloed)
        })
        .map(|idx| format!("{idx:02}"))
        .collect();

    println!("Session : {} ({})", session.name, session.source_path.display());
    if !excluded.is_empty() {
        println!("Tracks  : excluded [{}]", excluded.join(", "));
    }
    println!(
        "Pass 2  : Flavor={} | GR max={:.2} dB, avg={:.2} dB | Pre-Cal Sum={} (Crest {:.1} dB) | Auto-Cal={:+.2} dB{}",
        flavor_label,
        report.max_flavor_gr_db,
        report.avg_flavor_gr_db,
        format_db(report.sum_metrics.integrated_lufs),
        report.sum_metrics.crest_factor_db,
        report.auto_calibrate_gain_db,
        match bypass {
            BypassMode::Off => "",
            BypassMode::Matched => " | A/B BYPASS=MATCH",
            BypassMode::Raw => " | A/B BYPASS=RAW",
        }
    );
}

fn print_export_report(report: &ExportReport, sample_rate: u32) {
    println!("Export  : {}", report.output_dir.display());
    for art in &report.artifacts {
        let dur_sec = art.final_frames as f64 / f64::from(sample_rate.max(1));
        let size_str = format_byte_size(art.bytes_written);
        let rate_str = art
            .bitrate_kbps
            .map_or_else(String::new, |k| format!(" | {k} kbps"));
        println!(
            "  [{:<9}] {:<48} {:>8} | {} LUFS | {} dBTP | {}{}",
            art.format.id(),
            art.path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("output"),
            size_str,
            format_db(art.finalizer.final_lufs),
            format_db(art.finalizer.final_true_peak_dbtp),
            format_timestamp(dur_sec),
            rate_str
        );
    }
}

fn save_cli_sidecar(
    sidecar_path: &Path,
    existing_sidecar: Option<&roughcut_core::config::SessionSidecar>,
    cli: &Cli,
    export_overrides: &ExportOverrides,
    track_overrides: &[TrackOverride],
    cuts: Option<&[CutDefinition]>,
) -> Result<(), String> {
    let mut sidecar = existing_sidecar.cloned().unwrap_or_default();
    if let Some(setup) = &cli.setup {
        sidecar.setup = Some(setup.clone());
    }
    if let Some(flavor) = &cli.flavor {
        sidecar.flavor = Some(flavor.clone());
    }
    if cli.drive.is_some() {
        sidecar.macros.drive = cli.drive;
    }
    if cli.glue.is_some() {
        sidecar.macros.glue = cli.glue;
    }
    if cli.tone.is_some() {
        sidecar.macros.tone = cli.tone;
    }
    if cli.width.is_some() {
        sidecar.macros.width = cli.width;
    }
    if cli.include_silent {
        sidecar.include_silent_tracks = Some(true);
    }
    if let Some(mode) = cli.auto_trim {
        sidecar.auto_trim_mode = Some(AutoTrimMode::from(mode));
    }
    apply_export_overrides_to_sidecar(&mut sidecar.export, export_overrides);
    merge_track_overrides_into_sidecar(
        &mut sidecar.tracks,
        track_overrides,
        cli.only.is_some(),
    );
    if let Some(detected) = cuts {
        sidecar.cuts = detected.to_vec();
    }
    ConfigStore::save_sidecar(sidecar_path, &sidecar).map_err(|e| e.to_string())
}

fn parse_cli_detect_options(
    gap_threshold: Option<f32>,
    min_gap: Option<f64>,
    min_cut: Option<f64>,
) -> Result<CutDetectionOptions, String> {
    let silence_threshold_dbfs = gap_threshold.unwrap_or(DEFAULT_GAP_THRESHOLD_DBFS);
    if !silence_threshold_dbfs.is_finite() {
        return Err(format!(
            "invalid --gap-threshold '{silence_threshold_dbfs}': must be finite"
        ));
    }
    let min_gap_sec = min_gap.unwrap_or(DEFAULT_MIN_GAP_SEC);
    if !min_gap_sec.is_finite() || min_gap_sec < 0.0 {
        return Err(format!(
            "invalid --min-gap '{min_gap_sec}': must be finite and >= 0"
        ));
    }
    let min_cut_sec = min_cut.unwrap_or(DEFAULT_MIN_CUT_SEC);
    if !min_cut_sec.is_finite() || min_cut_sec < 0.0 {
        return Err(format!(
            "invalid --min-cut '{min_cut_sec}': must be finite and >= 0"
        ));
    }
    Ok(CutDetectionOptions {
        silence_threshold_dbfs,
        min_gap_sec,
        min_cut_sec,
        padding_sec: DEFAULT_CUT_PADDING_SEC,
    })
}

fn print_detected_cuts(
    session: &MultitrackSession,
    cuts: &[CutDefinition],
    opts: &CutDetectionOptions,
) {
    print_session_header(
        &session.name,
        &session.source_path,
        session.source_kind,
        &session.metadata,
    );
    println!(
        "Detect  : threshold {:.1} dBFS | min gap {:.1} s | min cut {:.1} s | padding {:.1} s",
        opts.silence_threshold_dbfs, opts.min_gap_sec, opts.min_cut_sec, opts.padding_sec
    );
    if cuts.is_empty() {
        println!("Cuts    : 0 detected");
        return;
    }
    println!();
    println!("{:<4} {:<16} {:>10} {:>10} {:>10}", "#", "TITLE", "START", "END", "DURATION");
    println!("{}", "-".repeat(54));
    for (idx, cut) in cuts.iter().enumerate() {
        println!(
            "{:<4} {:<16} {:>10} {:>10} {:>10}",
            idx + 1,
            truncate_label(&cut.title, 16),
            format_timestamp(cut.start_sec),
            format_timestamp(cut.end_sec),
            format_timestamp(cut.end_sec - cut.start_sec),
        );
    }
}

fn print_multi_cut_report(report: &MultiCutExportReport, sample_rate: u32) {
    println!("Export  : {} ({} cuts)", report.output_dir.display(), report.cuts.len());
    let total = report.cuts.len();
    let width = total.to_string().len().max(2);
    for cut in &report.cuts {
        println!(
            "Cut {:0width$}/{total:0width$} : {} ({} - {}, Auto-Cal {:+.1} dB)",
            cut.track_num,
            cut.title,
            format_timestamp(cut.start_sec),
            format_timestamp(cut.end_sec),
            cut.auto_calibrate_gain_db,
        );
        for art in &cut.artifacts {
            let dur_sec = art.final_frames as f64 / f64::from(sample_rate.max(1));
            let size_str = format_byte_size(art.bytes_written);
            let rate_str = art
                .bitrate_kbps
                .map_or_else(String::new, |k| format!(" | {k} kbps"));
            println!(
                "  [{:<9}] {:<48} {:>8} | {} LUFS | {} dBTP | {}{}",
                art.format.id(),
                art.path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("output"),
                size_str,
                format_db(art.finalizer.final_lufs),
                format_db(art.finalizer.final_true_peak_dbtp),
                format_timestamp(dur_sec),
                rate_str
            );
        }
    }
}

fn format_byte_size(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.2} MB", bytes as f64 / 1_000_000.0)
    } else {
        format!("{:.1} KB", bytes as f64 / 1_000.0)
    }
}

fn print_session_header(
    name: &str,
    source_path: &Path,
    source_kind: SourceKind,
    meta: &SessionMetadata,
) {
    let duration_sec = meta.num_frames as f64 / f64::from(meta.sample_rate.max(1));

    println!("Session : {} ({})", name, source_path.display());
    println!(
        "Format  : {} | {} Hz | {}-bit | {} frames ({})",
        source_kind,
        meta.sample_rate,
        meta.bit_depth,
        meta.num_frames,
        format_timestamp(duration_sec)
    );

    if meta.bpm_acid.is_some() || meta.bpm_detected.is_some() {
        println!(
            "Tempo   : acid={} | detected={}",
            meta.bpm_acid
                .map_or_else(|| "-".to_owned(), |b| format!("{b:.2} BPM")),
            meta.bpm_detected
                .map_or_else(|| "-".to_owned(), |b| format!("{b:.2} BPM"))
        );
    }
    if let Some(bwf) = &meta.bwf {
        println!(
            "BWF     : originator=\"{}\" date={} {} time_ref={} desc=\"{}\"",
            bwf.originator,
            bwf.origination_date,
            bwf.origination_time,
            bwf.time_reference_samples,
            bwf.description
        );
    }
    if !meta.cue_markers.is_empty() {
        let preview: Vec<String> = meta
            .cue_markers
            .iter()
            .take(5)
            .map(|c| {
                if c.label.is_empty() {
                    format!("#{}@{}", c.cue_id, format_timestamp(c.time_seconds))
                } else {
                    format!(
                        "#{}({}@{})",
                        c.cue_id,
                        c.label,
                        format_timestamp(c.time_seconds)
                    )
                }
            })
            .collect();
        println!("Cues    : {} [{}]", meta.cue_markers.len(), preview.join(", "));
    }
    if !meta.raw_riff_chunks.is_empty() {
        let ids: Vec<String> = meta
            .raw_riff_chunks
            .iter()
            .map(|c| String::from_utf8_lossy(&c.id).into_owned())
            .collect();
        println!("RIFF    : preserved chunks [{}]", ids.join(", "));
    }
}

fn track_state_label(
    track_index: usize,
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    any_solo: bool,
) -> &'static str {
    let cfg = track_configs.get(&track_index);
    let muted = cfg.is_some_and(|c| c.mute);
    let soloed = cfg.is_some_and(|c| c.solo);
    if muted || (any_solo && !soloed) {
        "EXCL"
    } else if soloed {
        "SOLO"
    } else {
        "ON"
    }
}

fn print_probe(probed: &SessionProbe, track_configs: &BTreeMap<usize, ResolvedTrackConfig>) {
    print_session_header(
        &probed.name,
        &probed.source_path,
        probed.source_kind,
        &probed.metadata,
    );

    println!();
    println!(
        "{:<6} {:<8} {:<16} {:>9} {:>9} {:<5}",
        "TRK", "CH", "NAME", "PEAK", "RMS", "STATE"
    );
    let any_solo = probed
        .tracks
        .iter()
        .any(|t| track_configs.get(&t.track_index).is_some_and(|c| c.solo));
    for trk in &probed.tracks {
        let ch_desc = if trk.is_stereo {
            format!("S({}-{})", trk.source_channels.0, trk.source_channels.1)
        } else {
            format!("M({})", trk.source_channels.0)
        };
        let state_str = if trk.is_silent == Some(true) {
            "SIL"
        } else {
            track_state_label(trk.track_index, track_configs, any_solo)
        };
        println!(
            "{:<6} {:<8} {:<16} {:>9} {:>9} {:<5}",
            format!("{:02}", trk.track_index),
            ch_desc,
            truncate_label(&trk.name, 16),
            trk.peak_dbfs.map_or_else(|| "-".to_owned(), format_db),
            trk.rms_dbfs.map_or_else(|| "-".to_owned(), format_db),
            state_str
        );
    }
}

fn print_pass1_inspection(
    session: &MultitrackSession,
    analysis: &SessionAnalysis,
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
) {
    print_session_header(
        &session.name,
        &session.source_path,
        session.source_kind,
        &session.metadata,
    );
    print_pass1_tracks_and_sum(session, analysis, track_configs);
}

fn print_pass1_tracks_and_sum(
    session: &MultitrackSession,
    analysis: &SessionAnalysis,
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
) {
    println!();
    println!(
        "{:<6} {:<8} {:<16} {:>9} {:>9} {:>9} {:>8} {:>8} {:<5} {:<5}",
        "TRK", "CH", "NAME", "PEAK", "RMS", "LUFS", "CREST", "TRIM", "TAME", "STATE"
    );
    let any_solo = session
        .tracks
        .iter()
        .any(|t| track_configs.get(&t.track_index).is_some_and(|c| c.solo));
    for (track, stem) in session.tracks.iter().zip(analysis.stems.iter()) {
        let ch_desc = match &track.audio {
            StemChannels::Mono(_) => format!("M({})", track.source_channels.0),
            StemChannels::Stereo(_) => {
                format!("S({}-{})", track.source_channels.0, track.source_channels.1)
            }
        };
        let tame_str = if stem.is_silent {
            "SIL"
        } else if stem.auto_tame_recommended {
            "ON"
        } else {
            "off"
        };
        let state_str = track_state_label(track.track_index, track_configs, any_solo);
        println!(
            "{:<6} {:<8} {:<16} {:>9} {:>9} {:>9} {:>8} {:>8} {:<5} {:<5}",
            format!("{:02}", track.track_index),
            ch_desc,
            truncate_label(&track.name, 16),
            format_db(stem.peak_dbfs),
            format_db(stem.gated_rms_dbfs),
            format_db(stem.integrated_lufs),
            format!("{:.1} dB", stem.crest_factor_db),
            format!("{:+.1} dB", stem.auto_trim_db),
            tame_str,
            state_str
        );
    }

    println!();
    println!(
        "Raw Sum : LUFS={} | RMS={} | Peak={} | Crest={:.1} dB",
        format_db(analysis.raw_sum_lufs),
        format_db(analysis.raw_sum_rms_dbfs),
        format_db(analysis.raw_sum_peak_dbfs),
        analysis.raw_sum_crest_factor_db
    );
    if !analysis.top_energy_timestamps_sec.is_empty() {
        let markers: Vec<String> = analysis
            .top_energy_timestamps_sec
            .iter()
            .map(|&t| format_timestamp(t))
            .collect();
        println!("Markers : Top energy peaks at {}", markers.join(", "));
    }
}

fn print_inspection(
    session: &MultitrackSession,
    flavor_id: &str,
    flavor_name: &str,
    out: &PipelineOutput,
    track_configs: &BTreeMap<usize, ResolvedTrackConfig>,
    bypass: BypassMode,
) {
    print_session_header(
        &session.name,
        &session.source_path,
        session.source_kind,
        &session.metadata,
    );
    print_pass1_tracks_and_sum(session, &out.analysis, track_configs);
    let flavor_label = if flavor_name == flavor_id {
        flavor_id.to_owned()
    } else {
        format!("{flavor_name} [{flavor_id}]")
    };
    println!(
        "Pass 2  : Flavor={} | GR max={:.2} dB, avg={:.2} dB | Pre-Cal Sum={} (Crest {:.1} dB) | Auto-Cal={:+.2} dB{}",
        flavor_label,
        out.max_flavor_gr_db,
        out.avg_flavor_gr_db,
        format_db(out.sum_metrics.integrated_lufs),
        out.sum_metrics.crest_factor_db,
        out.auto_calibrate_gain_db,
        match bypass {
            BypassMode::Off => "",
            BypassMode::Matched => " | A/B BYPASS=MATCH",
            BypassMode::Raw => " | A/B BYPASS=RAW",
        }
    );
    println!(
        "Final   : Pre-Norm={} | Norm={:+.2} dB | Final={} | TruePeak={} | LimGR={:.2} dB",
        format_db(out.finalizer.pre_lufs),
        out.finalizer.norm_gain_db,
        format_db(out.finalizer.final_lufs),
        format_db(out.finalizer.final_true_peak_dbtp),
        out.finalizer.max_limiter_gr_db
    );
}

fn format_db(val: f32) -> String {
    if val.is_finite() {
        format!("{val:+.2}")
    } else {
        "-inf".to_owned()
    }
}

fn format_timestamp(seconds: f64) -> String {
    let clamped = seconds.max(0.0);
    let mins = (clamped / 60.0).floor() as u64;
    let rem = clamped - (mins as f64 * 60.0);
    format!("{mins:02}:{rem:05.2}")
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_owned()
    } else if max_chars <= 3 {
        s.chars().take(max_chars).collect()
    } else {
        let mut out: String = s.chars().take(max_chars - 3).collect();
        out.push_str("...");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static CLI_TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let id = CLI_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "roughcut_cli_{prefix}_{}_{}",
                std::process::id(),
                id
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self { path: dir }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_test_stereo_wav(path: &Path, sample_rate: u32, frames: usize) {
        let l: Vec<f32> = (0..frames)
            .map(|i| 0.25 * (2.0 * PI * 440.0 * i as f32 / sample_rate as f32).sin())
            .collect();
        let r: Vec<f32> = (0..frames)
            .map(|i| 0.20 * (2.0 * PI * 660.0 * i as f32 / sample_rate as f32).sin())
            .collect();
        write_preview_wav_24bit(path, &l, &r, sample_rate).expect("write test input wav");
    }

    #[test]
    fn cli_run_session_inspect_and_preview_wav() {
        let dir = TempDirGuard::new("inspect_preview");
        let cfg_dir = dir.path().join("cfg");
        let in_wav = dir.path().join("input.wav");
        let out_wav = dir.path().join("out_preview.wav");
        let sr = 48_000u32;
        let frames = sr as usize;

        write_test_stereo_wav(&in_wav, sr, frames);

        let cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--inspect",
            "--flavor",
            "swiss-71",
            "--tone",
            "-0.25",
            "--width",
            "1.1",
            "--preview-wav",
            out_wav.to_str().unwrap(),
            in_wav.to_str().unwrap(),
        ])
        .expect("parse cli args");

        let store = ConfigStore::resolve(cli.config_dir.as_deref()).expect("resolve config store");
        run_session(&store, &in_wav, &cli).expect("run_session preview");

        let reloaded = load_session(&out_wav, &IngestOptions::default()).expect("reload output wav");
        assert_eq!(reloaded.metadata.sample_rate, sr);
        assert_eq!(reloaded.metadata.bit_depth, 24);
        assert_eq!(reloaded.metadata.num_frames, frames);
        assert_eq!(reloaded.tracks.len(), 1);
    }

    #[test]
    fn cli_run_session_bypass_preview_wav() {
        let dir = TempDirGuard::new("bypass_preview");
        let cfg_dir = dir.path().join("cfg");
        let in_wav = dir.path().join("input.wav");
        let out_wav = dir.path().join("out_bypass.wav");
        let sr = 48_000u32;
        let frames = sr as usize;

        write_test_stereo_wav(&in_wav, sr, frames);

        let cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--bypass",
            "--preview-wav",
            out_wav.to_str().unwrap(),
            in_wav.to_str().unwrap(),
        ])
        .expect("parse bypass cli args");

        let store = ConfigStore::resolve(cli.config_dir.as_deref()).expect("resolve config store");
        run_session(&store, &in_wav, &cli).expect("run_session bypass preview");

        let reloaded = load_session(&out_wav, &IngestOptions::default()).expect("reload bypass wav");
        assert_eq!(reloaded.metadata.num_frames, frames);
    }

    #[test]
    fn cli_bypass_modes_parse_and_render_raw_preview() {
        let dir = TempDirGuard::new("bypass_modes");
        let cfg_dir = dir.path().join("cfg");
        let in_wav = dir.path().join("input.wav");
        let raw_wav = dir.path().join("out_raw.wav");
        let sr = 48_000u32;
        let frames = sr as usize;

        write_test_stereo_wav(&in_wav, sr, frames);

        // Omitted -> Off
        let omitted = Cli::try_parse_from(["roughcut", in_wav.to_str().unwrap()])
            .expect("parse omitted bypass");
        assert_eq!(bypass_mode_from_cli(omitted.bypass), BypassMode::Off);

        // Bare `--bypass` -> Matched (and does NOT consume positional input path)
        let bare = Cli::try_parse_from(["roughcut", "--bypass", in_wav.to_str().unwrap()])
            .expect("parse bare bypass");
        assert_eq!(bypass_mode_from_cli(bare.bypass), BypassMode::Matched);
        assert_eq!(bare.input_path.as_deref(), Some(in_wav.as_path()));

        // Explicit `--bypass=matched`
        let matched =
            Cli::try_parse_from(["roughcut", "--bypass=matched", in_wav.to_str().unwrap()])
                .expect("parse matched bypass");
        assert_eq!(bypass_mode_from_cli(matched.bypass), BypassMode::Matched);

        // Explicit `--bypass=raw` + end-to-end preview WAV render
        let raw = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--bypass=raw",
            "--preview-wav",
            raw_wav.to_str().unwrap(),
            in_wav.to_str().unwrap(),
        ])
        .expect("parse raw bypass");
        assert_eq!(bypass_mode_from_cli(raw.bypass), BypassMode::Raw);

        let store = ConfigStore::resolve(raw.config_dir.as_deref()).expect("resolve config store");
        run_session(&store, &in_wav, &raw).expect("run_session raw bypass preview");
        let reloaded =
            load_session(&raw_wav, &IngestOptions::default()).expect("reload raw bypass wav");
        assert_eq!(reloaded.metadata.num_frames, frames);
    }

    #[test]
    fn cli_drive_and_glue_flags_override_macros_and_validate_bounds() {
        let dir = TempDirGuard::new("drive_glue");
        let cfg_dir = dir.path().join("cfg");
        let in_wav = dir.path().join("input.wav");
        let out_wav = dir.path().join("out_macros.wav");
        let sr = 48_000u32;
        let frames = sr as usize;

        write_test_stereo_wav(&in_wav, sr, frames);

        let cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--inspect",
            "--flavor",
            "vca-bus",
            "--drive",
            "0.85",
            "--glue",
            "0.25",
            "--preview-wav",
            out_wav.to_str().unwrap(),
            in_wav.to_str().unwrap(),
        ])
        .expect("parse drive and glue cli args");

        assert_eq!(cli.drive, Some(0.85));
        assert_eq!(cli.glue, Some(0.25));

        let store = ConfigStore::resolve(cli.config_dir.as_deref()).expect("resolve config store");
        let runtime = RuntimeOverrides {
            flavor: cli.flavor.clone(),
            macros: MacroOverrides {
                drive: cli.drive,
                glue: cli.glue,
                tone: cli.tone,
                width: cli.width,
            },
            ..Default::default()
        };
        let resolved = store
            .resolve_effective(None, &runtime)
            .expect("resolve config with drive/glue");
        assert_eq!(resolved.macros.drive, 0.85);
        assert_eq!(resolved.macros.glue, 0.25);

        run_session(&store, &in_wav, &cli).expect("run_session with --drive and --glue");
        let reloaded =
            load_session(&out_wav, &IngestOptions::default()).expect("reload macro preview wav");
        assert_eq!(reloaded.metadata.num_frames, frames);

        // Out-of-range --drive or --glue values are rejected cleanly during validation.
        let bad_drive = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--drive",
            "1.5",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse out-of-range drive");
        let err = run_session(&store, &in_wav, &bad_drive).unwrap_err();
        assert!(
            err.contains("macros.drive"),
            "expected drive range validation error, got: {err}"
        );

        let bad_glue = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--glue",
            "1.2",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse out-of-range glue");
        let err = run_session(&store, &in_wav, &bad_glue).unwrap_err();
        assert!(
            err.contains("macros.glue"),
            "expected glue range validation error, got: {err}"
        );
    }

    #[test]
    fn cli_out_multi_format_export_and_save_session_roundtrip() {
        let dir = TempDirGuard::new("cli_export");
        let cfg_dir = dir.path().join("cfg");
        let out_dir = dir.path().join("rendered");
        let in_wav = dir.path().join("jam_test.wav");
        let sr = 48_000u32;
        let frames = sr as usize * 3;

        write_test_stereo_wav(&in_wav, sr, frames);

        let cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--flavor",
            "brit-70",
            "--drive",
            "0.7",
            "--out",
            "wav,flac,mp3-chat",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--trim-silence",
            "--max-size",
            "2.0",
            "--save-session",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse multi-format export cli args");

        let store = ConfigStore::resolve(cli.config_dir.as_deref()).expect("resolve config store");
        run_session(&store, &in_wav, &cli).expect("run_session multi-format export");

        let sidecar_path = ConfigStore::sidecar_path_for_source(&in_wav);
        assert!(sidecar_path.is_file(), "expected saved session sidecar");
        let loaded_sidecar = ConfigStore::load_sidecar(&sidecar_path)
            .expect("load saved sidecar")
            .expect("sidecar present");
        assert_eq!(loaded_sidecar.flavor.as_deref(), Some("brit-70"));
        assert_eq!(loaded_sidecar.macros.drive, Some(0.7));
        assert_eq!(loaded_sidecar.export.trim_silence, Some(true));
        assert_eq!(loaded_sidecar.export.max_size_mb, Some(2.0));

        let entries: Vec<String> = fs::read_dir(&out_dir)
            .expect("read out_dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 3, "expected 3 exported files: {entries:?}");
        assert!(entries.iter().any(|n| n.ends_with(".wav")));
        assert!(entries.iter().any(|n| n.ends_with(".flac")));
        assert!(entries.iter().any(|n| n.ends_with(".mp3")));
    }

    #[test]
    fn cli_exclude_and_only_tracks_mute_stems_and_persist_sidecar() {
        let dir = TempDirGuard::new("cli_exclude");
        let cfg_dir = dir.path().join("cfg");
        let stems_dir = dir.path().join("stems");
        let out_wav = dir.path().join("excluded_preview.wav");
        fs::create_dir_all(&stems_dir).expect("create stems dir");

        let sr = 48_000u32;
        let frames = sr as usize;
        // Track 1: silent; Track 2: loud 440 Hz tone. Excluding Track 2 must yield silence.
        let zeros = vec![0.0_f32; frames];
        let tone: Vec<f32> = (0..frames)
            .map(|i| 0.4 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        write_preview_wav_24bit(&stems_dir.join("01_quiet.wav"), &zeros, &zeros, sr)
            .expect("write stem 1");
        write_preview_wav_24bit(&stems_dir.join("02_loud.wav"), &tone, &tone, sr)
            .expect("write stem 2");

        let cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--include-silent",
            "--exclude",
            "2",
            "--no-progress",
            "--save-session",
            "--preview-wav",
            out_wav.to_str().unwrap(),
            stems_dir.to_str().unwrap(),
        ])
        .expect("parse --exclude cli args");

        let store = ConfigStore::resolve(cli.config_dir.as_deref()).expect("resolve config store");
        run_session(&store, &stems_dir, &cli).expect("run_session with --exclude 2");

        let reloaded = load_session(
            &out_wav,
            &IngestOptions {
                include_silent: true,
                ..Default::default()
            },
        )
        .expect("reload preview wav");
        let peak = reloaded.tracks[0].audio.peak_linear();
        assert!(
            peak < 1e-4,
            "excluding loud track 2 should yield silence, got peak {peak}"
        );

        let sidecar_path = ConfigStore::sidecar_path_for_source(&stems_dir);
        let sidecar = ConfigStore::load_sidecar(&sidecar_path)
            .expect("load sidecar")
            .expect("sidecar saved");
        assert!(sidecar
            .tracks
            .iter()
            .any(|t| t.track_index == 2 && t.mute == Some(true)));
    }

    #[test]
    fn cli_probe_and_pass1_only_inspect_produce_no_output_files() {
        let dir = TempDirGuard::new("cli_probe_inspect");
        let cfg_dir = dir.path().join("cfg");
        let in_wav = dir.path().join("jam.wav");
        write_test_stereo_wav(&in_wav, 48_000, 48_000);

        let probe_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--probe",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --probe");

        let store =
            ConfigStore::resolve(probe_cli.config_dir.as_deref()).expect("resolve config store");
        run_session(&store, &in_wav, &probe_cli).expect("run --probe");

        let inspect_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--inspect",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --inspect");
        run_session(&store, &in_wav, &inspect_cli).expect("run Pass-1-only --inspect");

        // Neither --probe nor Pass-1-only --inspect should create ./RoughCut/ output artifacts.
        assert!(!dir.path().join("RoughCut").exists());
    }

    #[test]
    fn cli_preview_wav_conflicts_with_out() {
        let parsed = Cli::try_parse_from([
            "roughcut",
            "--out",
            "wav",
            "--preview-wav",
            "preview.wav",
            "input.wav",
        ]);
        assert!(
            parsed.is_err(),
            "--preview-wav and --out should conflict in CLI argument parsing"
        );
    }

    #[test]
    fn cli_save_session_and_default_export_from_sidecar() {
        let dir = TempDirGuard::new("cli_default_export");
        let cfg_dir = dir.path().join("cfg");
        let in_wav = dir.path().join("sidecar_jam.wav");
        let default_out_dir = dir.path().join("RoughCut");
        write_test_stereo_wav(&in_wav, 48_000, 48_000 * 2);

        // 1) --flavor tube-60 --save-session (without --out) creates sidecar only, no export.
        let save_only_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--flavor",
            "tube-60",
            "--no-progress",
            "--save-session",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse save-only cli");
        let store =
            ConfigStore::resolve(save_only_cli.config_dir.as_deref()).expect("resolve store");
        run_session(&store, &in_wav, &save_only_cli).expect("run save-only session");

        let sidecar_path = ConfigStore::sidecar_path_for_source(&in_wav);
        assert!(sidecar_path.is_file(), "expected saved sidecar");
        assert!(
            !default_out_dir.exists(),
            "--save-session without --out must not create RoughCut/ export dir"
        );

        // 2) --out flac --flavor tube-60 --save-session saves formats=[Flac] and exports;
        //    after removing RoughCut/, running with no --out flag re-exports .flac from sidecar.
        let save_flac_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "flac",
            "--flavor",
            "tube-60",
            "--no-progress",
            "--save-session",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --out flac --save-session");
        run_session(&store, &in_wav, &save_flac_cli).expect("run --out flac --save-session");

        let loaded_sidecar = ConfigStore::load_sidecar(&sidecar_path)
            .expect("load sidecar")
            .expect("sidecar present");
        assert_eq!(loaded_sidecar.flavor.as_deref(), Some("tube-60"));
        assert_eq!(
            loaded_sidecar.export.formats.as_deref(),
            Some(&[ExportFormat::Flac][..])
        );
        assert!(default_out_dir.is_dir(), "expected export dir from --out flac");
        fs::remove_dir_all(&default_out_dir).expect("remove initial export dir");

        let default_run_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse bare default export cli");
        run_session(&store, &in_wav, &default_run_cli).expect("run default export from sidecar");

        let entries: Vec<String> = fs::read_dir(&default_out_dir)
            .expect("read default RoughCut dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 1, "expected 1 .flac file: {entries:?}");
        assert!(
            entries[0].ends_with(".flac") && entries[0].contains("[TUBE-60]"),
            "expected tube-60 .flac export from sidecar, got {entries:?}"
        );
    }

    fn tone_energy_at_hz(samples: &[f32], sample_rate: u32, freq_hz: f32) -> f64 {
        let mut re = 0.0_f64;
        let mut im = 0.0_f64;
        let step = 2.0 * std::f64::consts::PI * f64::from(freq_hz) / f64::from(sample_rate);
        for (i, &s) in samples.iter().enumerate() {
            let phase = step * i as f64;
            re += f64::from(s) * phase.cos();
            im += f64::from(s) * phase.sin();
        }
        (re * re + im * im).sqrt() / samples.len().max(1) as f64
    }

    #[test]
    fn cli_only_overrides_previous_sidecar_only_and_exclude() {
        let dir = TempDirGuard::new("cli_only_authoritative");
        let cfg_dir = dir.path().join("cfg");
        let stems_dir = dir.path().join("stems");
        let first_preview = dir.path().join("preview_step1.wav");
        let second_preview = dir.path().join("preview_step2.wav");
        fs::create_dir_all(&stems_dir).expect("create stems dir");

        let sr = 48_000u32;
        let frames = sr as usize;
        // Track 1: 220 Hz tone; Track 2: 880 Hz tone.
        let trk1: Vec<f32> = (0..frames)
            .map(|i| 0.35 * (2.0 * PI * 220.0 * i as f32 / sr as f32).sin())
            .collect();
        let trk2: Vec<f32> = (0..frames)
            .map(|i| 0.35 * (2.0 * PI * 880.0 * i as f32 / sr as f32).sin())
            .collect();
        write_preview_wav_24bit(&stems_dir.join("01_bass.wav"), &trk1, &trk1, sr)
            .expect("write stem 1");
        write_preview_wav_24bit(&stems_dir.join("02_lead.wav"), &trk2, &trk2, sr)
            .expect("write stem 2");

        // Step 1: Save --only 1 --exclude 2 --save-session (sidecar has trk 1 solo, trk 2 mute).
        let step1_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--only",
            "1",
            "--exclude",
            "2",
            "--no-progress",
            "--save-session",
            "--preview-wav",
            first_preview.to_str().unwrap(),
            stems_dir.to_str().unwrap(),
        ])
        .expect("parse step 1");
        let store = ConfigStore::resolve(step1_cli.config_dir.as_deref()).expect("resolve store");
        run_session(&store, &stems_dir, &step1_cli).expect("run step 1");

        // Step 2: Run --only 2 --preview-wav ... without --save-session.
        // Must play ONLY track 2 (880 Hz, non-silent) and NOT track 1 (220 Hz).
        let step2_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--only",
            "2",
            "--no-progress",
            "--preview-wav",
            second_preview.to_str().unwrap(),
            stems_dir.to_str().unwrap(),
        ])
        .expect("parse step 2");
        run_session(&store, &stems_dir, &step2_cli).expect("run step 2");

        let reloaded = load_session(&second_preview, &IngestOptions::default())
            .expect("reload step 2 preview");
        let left = match &reloaded.tracks[0].audio {
            StemChannels::Stereo([l, _]) | StemChannels::Mono(l) => l.as_slice(),
        };
        let e220 = tone_energy_at_hz(left, sr, 220.0);
        let e880 = tone_energy_at_hz(left, sr, 880.0);
        assert!(
            e880 > 0.05 && e880 > e220 * 20.0,
            "expected ONLY track 2 (880 Hz) to play, got e880={e880:.6}, e220={e220:.6}"
        );
    }

    #[test]
    fn cli_single_range_export_and_validation_errors() {
        let dir = TempDirGuard::new("cli_single_range");
        let cfg_dir = dir.path().join("cfg");
        let out_dir = dir.path().join("out");
        let in_wav = dir.path().join("rehearsal.wav");

        let sr = 48_000u32;
        let total_frames = 3 * sr as usize;
        let tone: Vec<f32> = (0..total_frames)
            .map(|i| 0.35 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        write_preview_wav_24bit(&in_wav, &tone, &tone, sr).expect("write input wav");

        let store = ConfigStore::resolve(Some(&cfg_dir)).expect("resolve store");

        // Invalid range: end <= start fails before rendering.
        let bad_order = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "wav",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--start",
            "00:02",
            "--end",
            "00:01",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse bad order");
        assert!(run_session(&store, &in_wav, &bad_order).is_err());

        // Invalid range: negative start fails fast.
        let bad_neg = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "wav",
            "--start",
            "-1.0",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse negative start");
        assert!(run_session(&store, &in_wav, &bad_neg).is_err());

        // Invalid range: start beyond session duration fails fast.
        let bad_oob = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "wav",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--start",
            "10.0",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse out-of-bounds start");
        assert!(run_session(&store, &in_wav, &bad_oob).is_err());
        assert!(!out_dir.exists(), "invalid range must not create output directory");

        // Invalid range: non-finite / unparseable timestamps fail fast.
        for bad_start in ["NaN", "inf", "abc"] {
            let bad_cli = Cli::try_parse_from([
                "roughcut",
                "--config-dir",
                cfg_dir.to_str().unwrap(),
                "--out",
                "wav",
                "--start",
                bad_start,
                "--no-progress",
                in_wav.to_str().unwrap(),
            ])
            .expect("parse invalid start");
            assert!(
                run_session(&store, &in_wav, &bad_cli).is_err(),
                "expected error for --start {bad_start}"
            );
        }

        // Valid range with MM:SS(.frac) and omitted --start defaulting to 0.
        let ok_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "wav",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--end",
            "00:01.5",
            "--no-progress",
            "--no-cover",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse valid range");
        run_session(&store, &in_wav, &ok_cli).expect("run valid range export");

        let entries: Vec<String> = fs::read_dir(&out_dir)
            .expect("read out dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 1, "expected 1 output file: {entries:?}");
        assert!(
            entries[0].contains("_00m00s-00m01s_["),
            "expected range suffix before flavor tag, got {:?}",
            entries[0]
        );
        let exported = load_session(out_dir.join(&entries[0]), &IngestOptions::default())
            .expect("reload exported wav");
        assert_eq!(exported.metadata.num_frames, (1.5 * sr as f64) as usize);

        // Valid range with HH:MM:SS.frac and omitted --end defaulting to EOF.
        let eof_out_dir = dir.path().join("out_eof");
        let eof_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "wav",
            "--out-dir",
            eof_out_dir.to_str().unwrap(),
            "--start",
            "00:00:01.5",
            "--no-progress",
            "--no-cover",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse HH:MM:SS.frac range");
        run_session(&store, &in_wav, &eof_cli).expect("run EOF range export");
        let eof_entries: Vec<String> = fs::read_dir(&eof_out_dir)
            .expect("read eof out dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(eof_entries.len(), 1);
        assert!(eof_entries[0].contains("_00m01s-00m03s_["));
        let eof_exported = load_session(eof_out_dir.join(&eof_entries[0]), &IngestOptions::default())
            .expect("reload eof exported wav");
        assert_eq!(eof_exported.metadata.num_frames, (1.5 * sr as f64) as usize);
    }

    #[test]
    fn cli_single_range_respects_max_size_mb() {
        let dir = TempDirGuard::new("cli_single_range_max_size");
        let cfg_dir = dir.path().join("cfg");
        let out_dir = dir.path().join("out");
        let in_wav = dir.path().join("long_jam.wav");

        let sr = 48_000u32;
        let total_frames = 10 * sr as usize;
        let tone: Vec<f32> = (0..total_frames)
            .map(|i| 0.3 * (2.0 * PI * 330.0 * i as f32 / sr as f32).sin())
            .collect();
        write_preview_wav_24bit(&in_wav, &tone, &tone, sr).expect("write long input wav");

        let store = ConfigStore::resolve(Some(&cfg_dir)).expect("resolve store");
        let cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "mp3-hq",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--start",
            "2.0",
            "--end",
            "7.0",
            "--max-size",
            "0.1",
            "--no-cover",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse mp3 range max-size");
        run_session(&store, &in_wav, &cli).expect("run mp3 range max-size export");

        let entries: Vec<PathBuf> = fs::read_dir(&out_dir)
            .expect("read out dir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        assert_eq!(entries.len(), 1);
        let size_bytes = fs::metadata(&entries[0]).expect("stat mp3").len();
        assert!(
            size_bytes <= 100_000,
            "expected range mp3 <= 0.1 MB (100_000 bytes), got {size_bytes} bytes"
        );
    }

    #[test]
    fn cli_multi_cut_export_selection_and_conflicts() {
        let dir = TempDirGuard::new("cli_multi_cut");
        let cfg_dir = dir.path().join("cfg");
        let out_dir = dir.path().join("out");
        let in_wav = dir.path().join("set.wav");

        let sr = 48_000u32;
        let total_frames = 8 * sr as usize;
        let tone: Vec<f32> = (0..total_frames)
            .map(|i| 0.3 * (2.0 * PI * 330.0 * i as f32 / sr as f32).sin())
            .collect();
        write_preview_wav_24bit(&in_wav, &tone, &tone, sr).expect("write set wav");

        let sidecar_path = ConfigStore::sidecar_path_for_source(&in_wav);
        let sidecar = roughcut_core::config::SessionSidecar {
            cuts: vec![
                CutDefinition::new("Opener", 0.5, 2.5),
                CutDefinition {
                    title: "Soundcheck".to_owned(),
                    start_sec: 2.5,
                    end_sec: 4.5,
                    enabled: false,
                    fade_in_ms: None,
                    fade_out_ms: None,
                },
                CutDefinition::new("Closer", 4.5, 7.5),
            ],
            ..Default::default()
        };
        ConfigStore::save_sidecar(&sidecar_path, &sidecar).expect("save sidecar");

        let store = ConfigStore::resolve(Some(&cfg_dir)).expect("resolve store");

        // Conflict: --cuts with --start/--end rejected before rendering.
        let conflict1 = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--cuts",
            "--start",
            "0",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse conflict 1");
        assert!(run_session(&store, &in_wav, &conflict1).is_err());
        assert!(!out_dir.exists());

        // Conflict: --cut with --end rejected before rendering.
        let conflict2 = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--cut",
            "1",
            "--end",
            "2",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse conflict 2");
        assert!(run_session(&store, &in_wav, &conflict2).is_err());
        assert!(!out_dir.exists());

        // Conflict: --cuts with --cut rejected before rendering.
        let conflict3 = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--cuts",
            "--cut",
            "Opener",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse conflict 3");
        assert!(run_session(&store, &in_wav, &conflict3).is_err());
        assert!(!out_dir.exists());

        // --cuts exports only enabled Cuts (Opener + Closer), skipping disabled Soundcheck.
        let cuts_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "mp3-hq",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--cuts",
            "--max-size",
            "0.1",
            "--no-cover",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --cuts");
        run_session(&store, &in_wav, &cuts_cli).expect("run --cuts");

        let subdirs: Vec<PathBuf> = fs::read_dir(&out_dir)
            .expect("read out dir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        assert_eq!(subdirs.len(), 1);
        let mut names: Vec<String> = fs::read_dir(&subdirs[0])
            .expect("read cuts subdir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names.len(), 2, "expected 2 enabled cuts, got {names:?}");
        assert!(names[0].starts_with("01_Opener_["), "got {}", names[0]);
        assert!(names[1].starts_with("02_Closer_["), "got {}", names[1]);
        for name in &names {
            let sz = fs::metadata(subdirs[0].join(name)).expect("stat mp3").len();
            assert!(sz <= 100_000, "expected {name} <= 0.1 MB, got {sz} bytes");
        }

        // Repeatable --cut with 1-based index and case-insensitive title.
        let sel_out = dir.path().join("sel_out");
        let sel_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "wav",
            "--out-dir",
            sel_out.to_str().unwrap(),
            "--cut",
            "1",
            "--cut",
            "closer",
            "--no-cover",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --cut selectors");
        run_session(&store, &in_wav, &sel_cli).expect("run --cut selectors");

        let sel_subdirs: Vec<PathBuf> = fs::read_dir(&sel_out)
            .expect("read sel out dir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        assert_eq!(sel_subdirs.len(), 1);
        let mut sel_names: Vec<String> = fs::read_dir(&sel_subdirs[0])
            .expect("read sel subdir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        sel_names.sort();
        assert_eq!(sel_names.len(), 2);
        assert!(sel_names[0].starts_with("01_Opener_["));
        assert!(sel_names[1].starts_with("02_Closer_["));
    }

    #[test]
    fn cli_detect_cuts_conflicts_probe_save_session_and_export() {
        let dir = TempDirGuard::new("detect_cuts_cli");
        let cfg_dir = dir.path().join("cfg");
        let out_dir = dir.path().join("out");
        let in_wav = dir.path().join("jam_detect.wav");
        let sr = 48_000u32;

        // Build a 10 s session: [0..0.5s silence] [0.5..3.0s tone] [3.0..6.0s silence] [6.0..9.0s tone] [9.0..10.0s silence]
        let total = sr as usize * 10;
        let s1_start = sr as usize / 2;
        let s1_end = sr as usize * 3;
        let s2_start = sr as usize * 6;
        let s2_end = sr as usize * 9;
        let samples: Vec<f32> = (0..total)
            .map(|i| {
                let active = (i >= s1_start && i < s1_end) || (i >= s2_start && i < s2_end);
                if active {
                    0.25 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / sr as f32).sin()
                } else {
                    0.0
                }
            })
            .collect();
        write_preview_wav_24bit(&in_wav, &samples, &samples, sr).expect("write wav");

        let store = ConfigStore::resolve(Some(&cfg_dir)).expect("config store");

        // 1) Mutual exclusivity with --start / --end and --cuts / --cut.
        for bad_args in [
            vec!["--detect-cuts", "--start", "0", "--end", "2"],
            vec!["--detect-cuts", "--cuts"],
            vec!["--detect-cuts", "--cut", "1"],
            vec!["--detect-cuts", "--preview-wav", "out.wav"],
            vec!["--gap-threshold", "-40"],
        ] {
            let mut argv = vec!["roughcut", "--config-dir", cfg_dir.to_str().unwrap()];
            argv.extend(bad_args);
            argv.push("--no-progress");
            argv.push(in_wav.to_str().unwrap());
            let cli = Cli::try_parse_from(argv).expect("parse conflict args");
            let err = run_session(&store, &in_wav, &cli).expect_err("expected conflict error");
            assert!(!err.is_empty());
        }
        assert!(!out_dir.exists());

        // 2) --detect-cuts --probe prints table without rendering or writing sidecar.
        let probe_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--detect-cuts",
            "--gap-threshold",
            "-40",
            "--min-gap",
            "2.0",
            "--min-cut",
            "1.5",
            "--probe",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --detect-cuts --probe");
        run_session(&store, &in_wav, &probe_cli).expect("run --detect-cuts --probe");
        let sidecar_path = ConfigStore::sidecar_path_for_source(&in_wav);
        assert!(!sidecar_path.exists(), "--probe must not create sidecar");
        assert!(!out_dir.exists(), "--probe must not create output dir");

        // 3) --detect-cuts --save-session writes detected cuts to <session>.roughcut.toml without rendering.
        let save_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--detect-cuts",
            "--gap-threshold",
            "-40",
            "--min-gap",
            "2.0",
            "--min-cut",
            "1.5",
            "--save-session",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --detect-cuts --save-session");
        run_session(&store, &in_wav, &save_cli).expect("run --detect-cuts --save-session");
        let saved = ConfigStore::load_sidecar(&sidecar_path)
            .expect("load saved sidecar")
            .expect("sidecar should exist");
        assert_eq!(saved.cuts.len(), 2, "expected 2 detected cuts: {:?}", saved.cuts);
        assert_eq!(saved.cuts[0].title, "Cut 01");
        assert_eq!(saved.cuts[1].title, "Cut 02");
        assert!((saved.cuts[0].start_sec - 0.0).abs() < 0.15);
        assert!((saved.cuts[0].end_sec - 3.5).abs() < 0.15);
        assert!((saved.cuts[1].start_sec - 5.5).abs() < 0.15);
        assert!((saved.cuts[1].end_sec - 9.5).abs() < 0.15);

        // 4) --detect-cuts --out wav renders all detected Cuts directly.
        let export_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--detect-cuts",
            "--gap-threshold",
            "-40",
            "--min-gap",
            "2.0",
            "--min-cut",
            "1.5",
            "--out",
            "wav",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--no-cover",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --detect-cuts --out wav");
        run_session(&store, &in_wav, &export_cli).expect("run --detect-cuts --out wav");

        let subdirs: Vec<PathBuf> = fs::read_dir(&out_dir)
            .expect("read out dir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        assert_eq!(subdirs.len(), 1);
        let mut names: Vec<String> = fs::read_dir(&subdirs[0])
            .expect("read cuts subdir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names.len(), 2, "expected 2 rendered cuts, got {names:?}");
        assert!(names[0].starts_with("01_Cut 01_["), "got {}", names[0]);
        assert!(names[1].starts_with("02_Cut 02_["), "got {}", names[1]);
    }

    fn ffmpeg_available() -> bool {
        let bin = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                if dir.join(bin).is_file() {
                    return true;
                }
            }
        }
        #[cfg(unix)]
        for candidate in [
            "/opt/homebrew/bin/ffmpeg",
            "/usr/local/bin/ffmpeg",
            "/usr/bin/ffmpeg",
        ] {
            if Path::new(candidate).is_file() {
                return true;
            }
        }
        false
    }

    #[test]
    fn cli_video_flags_parse_reject_invalid_and_override_config() {
        for (raw, expected) in [
            ("9:16", VideoAspect::Vertical9x16),
            ("1:1", VideoAspect::Square1x1),
            ("16:9", VideoAspect::Landscape16x9),
        ] {
            let cli = Cli::try_parse_from(["roughcut", "--video-aspect", raw, "in.wav"])
                .expect("parse valid --video-aspect");
            assert_eq!(cli.video_aspect, Some(expected));
        }
        for (raw, expected) in [
            ("auto", VideoStyle::Auto),
            ("ribbon", VideoStyle::Ribbon),
            ("crt", VideoStyle::Crt),
            ("terrain", VideoStyle::Terrain),
            ("goniometer", VideoStyle::Goniometer),
            ("mirror", VideoStyle::Mirror),
        ] {
            let cli = Cli::try_parse_from(["roughcut", "--video-style", raw, "in.wav"])
                .expect("parse valid --video-style");
            assert_eq!(cli.video_style, Some(expected));
        }
        for (raw, expected) in [("24", VideoFps::Fps24), ("30", VideoFps::Fps30)] {
            let cli = Cli::try_parse_from(["roughcut", "--video-fps", raw, "in.wav"])
                .expect("parse valid --video-fps");
            assert_eq!(cli.video_fps, Some(expected));
        }

        assert!(Cli::try_parse_from(["roughcut", "--video-aspect", "4:3", "in.wav"]).is_err());
        assert!(Cli::try_parse_from(["roughcut", "--video-style", "plasma", "in.wav"]).is_err());
        assert!(Cli::try_parse_from(["roughcut", "--video-fps", "60", "in.wav"]).is_err());
        assert!(Cli::try_parse_from(["roughcut", "--video-fps", "abc", "in.wav"]).is_err());

        // Precedence: config.toml -> sidecar -> CLI flags (and --save-session persists them).
        let dir = TempDirGuard::new("video_flag_precedence");
        let cfg_dir = dir.path().join("cfg");
        let in_wav = dir.path().join("clip.wav");
        let sr = 48_000u32;
        write_test_stereo_wav(&in_wav, sr, sr as usize);

        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        fs::write(
            cfg_dir.join("config.toml"),
            r#"
[export.video]
aspect = "16:9"
style = "terrain"
fps = 24
allow_long_video = false
"#,
        )
        .expect("write global config.toml");
        let store = ConfigStore::resolve(Some(&cfg_dir)).expect("resolve store");

        let sidecar_path = ConfigStore::sidecar_path_for_source(&in_wav);
        let cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--save-session",
            "--probe",
            "--video-aspect",
            "1:1",
            "--video-style",
            "crt",
            "--video-fps",
            "30",
            "--allow-long-video",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse video override flags");
        run_session(&store, &in_wav, &cli).expect("run probe with --save-session");

        let sidecar = ConfigStore::load_sidecar(&sidecar_path)
            .expect("load saved sidecar")
            .expect("sidecar should exist");
        assert_eq!(sidecar.export.video.aspect, Some(VideoAspect::Square1x1));
        assert_eq!(sidecar.export.video.style, Some(VideoStyle::Crt));
        assert_eq!(sidecar.export.video.fps, Some(VideoFps::Fps30));
        assert_eq!(sidecar.export.video.allow_long_video, Some(true));

        let resolved = store
            .resolve_effective(Some(&sidecar), &RuntimeOverrides::default())
            .expect("resolve effective with sidecar");
        assert_eq!(resolved.export.video.aspect, VideoAspect::Square1x1);
        assert_eq!(resolved.export.video.style, VideoStyle::Crt);
        assert_eq!(resolved.export.video.fps, VideoFps::Fps30);
        assert!(resolved.export.video.allow_long_video);

        // Runtime CLI overrides beat both config.toml and sidecar values.
        let runtime = RuntimeOverrides {
            export: ExportOverrides {
                video: VideoExportOverrides {
                    aspect: Some(VideoAspect::Vertical9x16),
                    style: Some(VideoStyle::Mirror),
                    fps: Some(VideoFps::Fps24),
                    allow_long_video: Some(false),
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let resolved_cli = store
            .resolve_effective(Some(&sidecar), &runtime)
            .expect("resolve effective with runtime CLI overrides");
        assert_eq!(resolved_cli.export.video.aspect, VideoAspect::Vertical9x16);
        assert_eq!(resolved_cli.export.video.style, VideoStyle::Mirror);
        assert_eq!(resolved_cli.export.video.fps, VideoFps::Fps24);
        assert!(!resolved_cli.export.video.allow_long_video);
    }

    #[test]
    fn cli_mp4_rejects_over_90s_without_allow_long_video() {
        let dir = TempDirGuard::new("mp4_over_90s");
        let cfg_dir = dir.path().join("cfg");
        let out_dir = dir.path().join("out");
        let in_wav = dir.path().join("long.wav");
        let sr = 48_000u32;
        write_test_stereo_wav(&in_wav, sr, (91 * sr) as usize);

        let store = ConfigStore::resolve(Some(&cfg_dir)).expect("resolve store");
        let cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "mp4",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--no-trim-silence",
            "--no-cover",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --out mp4 for long file");
        let err = run_session(&store, &in_wav, &cli).expect_err("91s MP4 must fail without flag");
        assert!(err.contains("--start/--end"), "got: {err}");
        assert!(err.contains("--cuts/--cut"), "got: {err}");
        assert!(err.contains("--allow-long-video"), "got: {err}");

        // Explicit --start/--end > 90 s fails fast before load_session (even on a missing file).
        let missing = dir.path().join("does_not_exist.wav");
        let range_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "mp4",
            "--start",
            "0",
            "--end",
            "95",
            "--no-progress",
            missing.to_str().unwrap(),
        ])
        .expect("parse --start 0 --end 95");
        let err = run_session(&store, &missing, &range_cli)
            .expect_err("95s explicit range must fail before ingest");
        assert!(err.contains("--allow-long-video"), "got: {err}");

        // Sidecar cut > 90 s fails fast before load_session.
        let sidecar_path = ConfigStore::sidecar_path_for_source(&missing);
        let sidecar = roughcut_core::config::SessionSidecar {
            cuts: vec![CutDefinition::new("LongJam", 0.0, 91.0)],
            ..Default::default()
        };
        ConfigStore::save_sidecar(&sidecar_path, &sidecar).expect("save long cut sidecar");
        let cuts_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--cuts",
            "--out",
            "mp4",
            "--no-progress",
            missing.to_str().unwrap(),
        ])
        .expect("parse --cuts with 91s cut");
        let err = run_session(&store, &missing, &cuts_cli)
            .expect_err("91s cut must fail before ingest");
        assert!(err.contains("--allow-long-video"), "got: {err}");
    }

    #[test]
    fn cli_mp4_and_wav_mp4_export_range_cuts_and_max_size() {
        let dir = TempDirGuard::new("mp4_export_cli");
        let cfg_dir = dir.path().join("cfg");
        let in_wav = dir.path().join("take.wav");
        let sr = 48_000u32;
        write_test_stereo_wav(&in_wav, sr, (3 * sr) as usize);

        let store = ConfigStore::resolve(Some(&cfg_dir)).expect("resolve store");
        let has_ffmpeg = ffmpeg_available();

        // 1. Single-range --out mp4 with --max-size and explicit video flags.
        let out_mp4_dir = dir.path().join("out_mp4");
        let cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "mp4",
            "--out-dir",
            out_mp4_dir.to_str().unwrap(),
            "--video-aspect",
            "1:1",
            "--video-style",
            "ribbon",
            "--video-fps",
            "24",
            "--max-size",
            "2.0",
            "--start",
            "0.5",
            "--end",
            "1.5",
            "--no-cover",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --out mp4 range");
        let res = run_session(&store, &in_wav, &cli);
        if !has_ffmpeg {
            let err = res.expect_err("missing ffmpeg must fail cleanly");
            assert!(err.contains("ffmpeg"), "got: {err}");
            assert!(err.contains("install ffmpeg"), "got: {err}");
            return;
        }
        res.expect("run --out mp4 range");
        let mp4_files: Vec<PathBuf> = fs::read_dir(&out_mp4_dir)
            .expect("read out_mp4_dir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        assert_eq!(mp4_files.len(), 1);
        assert_eq!(mp4_files[0].extension().and_then(|e| e.to_str()), Some("mp4"));
        let mp4_size = fs::metadata(&mp4_files[0]).expect("stat mp4").len();
        assert!(mp4_size > 0 && mp4_size <= 2_000_000, "size={mp4_size}");

        // 2. Combined --out wav,mp4 with --start/--end.
        let out_combo_dir = dir.path().join("out_combo");
        let combo_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--out",
            "wav,mp4",
            "--out-dir",
            out_combo_dir.to_str().unwrap(),
            "--video-aspect",
            "16:9",
            "--video-style",
            "crt",
            "--video-fps",
            "24",
            "--start",
            "0.0",
            "--end",
            "1.0",
            "--no-cover",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --out wav,mp4");
        run_session(&store, &in_wav, &combo_cli).expect("run --out wav,mp4");
        let mut exts: Vec<String> = fs::read_dir(&out_combo_dir)
            .expect("read out_combo_dir")
            .filter_map(|e| e.ok())
            .filter_map(|e| e.path().extension().map(|s| s.to_string_lossy().into_owned()))
            .collect();
        exts.sort();
        assert_eq!(exts, vec!["mp4", "wav"]);

        // 3. --cuts with --out mp4.
        let sidecar_path = ConfigStore::sidecar_path_for_source(&in_wav);
        let sidecar = roughcut_core::config::SessionSidecar {
            cuts: vec![CutDefinition::new("Snippet", 0.2, 1.2)],
            ..Default::default()
        };
        ConfigStore::save_sidecar(&sidecar_path, &sidecar).expect("save sidecar");

        let out_cuts_dir = dir.path().join("out_cuts");
        let cuts_cli = Cli::try_parse_from([
            "roughcut",
            "--config-dir",
            cfg_dir.to_str().unwrap(),
            "--cuts",
            "--out",
            "mp4",
            "--out-dir",
            out_cuts_dir.to_str().unwrap(),
            "--video-fps",
            "24",
            "--no-cover",
            "--no-progress",
            in_wav.to_str().unwrap(),
        ])
        .expect("parse --cuts --out mp4");
        run_session(&store, &in_wav, &cuts_cli).expect("run --cuts --out mp4");
        let subdirs: Vec<PathBuf> = fs::read_dir(&out_cuts_dir)
            .expect("read out_cuts_dir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        assert_eq!(subdirs.len(), 1);
        let cut_files: Vec<PathBuf> = fs::read_dir(&subdirs[0])
            .expect("read cuts subdir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        assert_eq!(cut_files.len(), 1);
        assert_eq!(cut_files[0].extension().and_then(|e| e.to_str()), Some("mp4"));
    }
}
