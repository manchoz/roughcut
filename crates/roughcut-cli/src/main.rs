use clap::Parser;
use roughcut_core::config::{ConfigStore, MacroOverrides, RuntimeOverrides};
use roughcut_core::dsp::{process_session, PipelineOptions, PipelineOutput};
use roughcut_core::flavors::create_flavor;
use roughcut_core::export::write_preview_wav_24bit;
use roughcut_core::ingest::{
    load_session, ChannelGrouping, IngestOptions, MultitrackSession, StemChannels,
};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(
    name = "roughcut",
    version,
    about = "Rough/Cut multitrack finalizer & analog bus processor"
)]
struct Cli {
    /// Input audio source: .wav/.rf64, .wv archive, .tp7/ bundle, or stem directory
    #[arg(value_name = "INPUT_PATH")]
    input_path: Option<PathBuf>,

    /// Override configuration directory (defaults to OS config path or ROUGHCUT_CONFIG_DIR)
    #[arg(long, value_name = "DIR")]
    config_dir: Option<PathBuf>,

    /// Initialize default config.toml, setups/, and flavors/ directories
    #[arg(long)]
    init_config: bool,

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

    /// Render loudness-matched dry A/B bypass signal instead of processed bus
    #[arg(long)]
    bypass: bool,

    /// Write a calibrated 24-bit WAV preview (-14.0 LUFS / -1.0 dBTP) for auditioning
    #[arg(long, value_name = "OUT_WAV")]
    preview_wav: Option<PathBuf>,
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
    let sidecar_path = ConfigStore::sidecar_path_for_source(input_path);
    let sidecar = ConfigStore::load_sidecar(&sidecar_path).map_err(|e| e.to_string())?;

    let runtime = RuntimeOverrides {
        setup: cli.setup.clone(),
        flavor: cli.flavor.clone(),
        macros: MacroOverrides {
            drive: cli.drive,
            glue: cli.glue,
            tone: cli.tone,
            width: cli.width,
        },
        include_silent_tracks: cli.include_silent.then_some(true),
        ..Default::default()
    };

    let resolved = store
        .resolve_effective(sidecar.as_ref(), &runtime)
        .map_err(|e| e.to_string())?;

    let ingest_opts = IngestOptions {
        include_silent: resolved.include_silent_tracks,
        channel_grouping: if cli.mono_channels {
            ChannelGrouping::IndividualMono
        } else {
            ChannelGrouping::StereoPairs
        },
        ..Default::default()
    };

    let session = load_session(input_path, &ingest_opts).map_err(|e| e.to_string())?;

    let mut flavor = create_flavor(resolved.flavor_engine);
    let mut pipeline_opts =
        PipelineOptions::from_resolved_config(&resolved, resolved.export.lossless_true_peak_dbtp);
    pipeline_opts.bypass = cli.bypass;

    let output =
        process_session(&session, flavor.as_mut(), &pipeline_opts).map_err(|e| e.to_string())?;

    let should_print_inspect = cli.inspect || cli.preview_wav.is_none();
    if should_print_inspect {
        print_inspection(&session, flavor.id(), &resolved.flavor_name, &output, cli.bypass);
    }

    if let Some(out_wav) = cli.preview_wav.as_deref() {
        write_preview_wav_24bit(
            out_wav,
            &output.left,
            &output.right,
            session.metadata.sample_rate,
        )
        .map_err(|e| format!("failed to write preview WAV '{}': {e}", out_wav.display()))?;
        println!(
            "Wrote 24-bit calibrated preview WAV: {} ({:.2} LUFS, {:.2} dBTP)",
            out_wav.display(),
            output.finalizer.final_lufs,
            output.finalizer.final_true_peak_dbtp
        );
    }

    Ok(())
}

fn print_inspection(
    session: &MultitrackSession,
    flavor_id: &str,
    flavor_name: &str,
    out: &PipelineOutput,
    bypass: bool,
) {
    let meta = &session.metadata;
    let duration_sec = meta.num_frames as f64 / f64::from(meta.sample_rate.max(1));

    println!("Session : {} ({})", session.name, session.source_path.display());
    println!(
        "Format  : {} | {} Hz | {}-bit | {} frames ({})",
        session.source_kind,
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

    println!();
    println!(
        "{:<6} {:<8} {:<16} {:>9} {:>9} {:>9} {:>8} {:>8} {:<5}",
        "TRK", "CH", "NAME", "PEAK", "RMS", "LUFS", "CREST", "TRIM", "TAME"
    );
    for (track, stem) in session.tracks.iter().zip(out.analysis.stems.iter()) {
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
        println!(
            "{:<6} {:<8} {:<16} {:>9} {:>9} {:>9} {:>8} {:>8} {:<5}",
            format!("{:02}", track.track_index),
            ch_desc,
            truncate_label(&track.name, 16),
            format_db(stem.peak_dbfs),
            format_db(stem.gated_rms_dbfs),
            format_db(stem.integrated_lufs),
            format!("{:.1} dB", stem.crest_factor_db),
            format!("{:+.1} dB", stem.auto_trim_db),
            tame_str
        );
    }

    println!();
    println!(
        "Raw Sum : LUFS={} | RMS={} | Peak={} | Crest={:.1} dB",
        format_db(out.analysis.raw_sum_lufs),
        format_db(out.analysis.raw_sum_rms_dbfs),
        format_db(out.analysis.raw_sum_peak_dbfs),
        out.analysis.raw_sum_crest_factor_db
    );
    if !out.analysis.top_energy_timestamps_sec.is_empty() {
        let markers: Vec<String> = out
            .analysis
            .top_energy_timestamps_sec
            .iter()
            .map(|&t| format_timestamp(t))
            .collect();
        println!("Markers : Top energy peaks at {}", markers.join(", "));
    }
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
        if bypass { " | A/B BYPASS=ON" } else { "" }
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
}
