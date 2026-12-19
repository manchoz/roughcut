//! Renders calibrated 24-bit WAV auditions in Bypass and across all 5 mastering flavors.
//!
//! Usage:
//! `cargo run --release -p roughcut-core --example audition_flavors -- [--max-seconds <SEC>] <INPUT_PATH> [OUT_DIR]`

use rayon::prelude::*;
use roughcut_core::config::FlavorEngine;
use roughcut_core::dsp::{
    prepare_session_owned, process_prepared_session, MasteringFlavor, PassthroughFlavor,
    PipelineOptions,
};
use roughcut_core::export::write_preview_wav_24bit;
use roughcut_core::flavors::create_flavor;
use roughcut_core::ingest::{load_session, IngestOptions, MultitrackSession, StemChannels};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "Usage: audition_flavors [--max-seconds <SEC>] <INPUT_PATH> [OUT_DIR]";

struct RenderRow {
    label: &'static str,
    filename: &'static str,
    lufs: f32,
    true_peak_dbtp: f32,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    if cfg!(debug_assertions) {
        eprintln!("note: running debug build; pass `--release` for full-speed multitrack rendering.");
    }

    let Some((input_path, out_dir, max_seconds)) = parse_args()? else {
        println!("{USAGE}");
        println!("Supports .wv, .mka, .tp7/, .wav/.rf64, or stem directory inputs.");
        println!("Options:");
        println!("  --max-seconds <SEC>  Truncate loaded stems to the first <SEC> seconds");
        println!("Default output directory: ./audition_out");
        return Ok(());
    };

    let total_start = Instant::now();
    eprintln!("[load] decoding '{}'...", input_path.display());
    let load_start = Instant::now();
    let mut session = load_session(&input_path, &IngestOptions::default())
        .map_err(|e| format!("failed to load '{}': {e}", input_path.display()))?;

    if let Some(sec) = max_seconds {
        truncate_session(&mut session, sec);
    }

    let meta = &session.metadata;
    let duration_sec = meta.num_frames as f64 / f64::from(meta.sample_rate.max(1));
    eprintln!(
        "[load] ready in {:.2}s: {} ({}) | {} Hz | {} active track(s) | {:.2}s ({} frames)",
        load_start.elapsed().as_secs_f64(),
        session.name,
        session.source_kind,
        meta.sample_rate,
        session.tracks.len(),
        duration_sec,
        meta.num_frames
    );

    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("failed to create output dir '{}': {e}", out_dir.display()))?;

    let default_opts = PipelineOptions::default();
    let bypass_opts = PipelineOptions {
        bypass: roughcut_core::dsp::BypassMode::Matched,
        ..PipelineOptions::default()
    };

    eprintln!("[pass1] analyzing and pre-conditioning stems once...");
    let pass1_start = Instant::now();
    let session_name = session.name.clone();
    let source_kind = session.source_kind;
    let sample_rate = session.metadata.sample_rate;
    let prepared = prepare_session_owned(session, &default_opts)
        .map_err(|e| format!("Pass 1 failed: {e}"))?;
    eprintln!(
        "[pass1] completed in {:.2}s ({} active stem(s), {} frames)",
        pass1_start.elapsed().as_secs_f64(),
        prepared.stems.len(),
        prepared.num_frames
    );

    let jobs: [(Option<FlavorEngine>, &str, &str); 6] = [
        (None, "bypass", "bypass.wav"),
        (Some(FlavorEngine::Swiss71), "swiss-71", "swiss71.wav"),
        (Some(FlavorEngine::Tube60), "tube-60", "tube60.wav"),
        (Some(FlavorEngine::Brit70), "brit-70", "brit70.wav"),
        (Some(FlavorEngine::Us2520), "us-2520", "us2520.wav"),
        (Some(FlavorEngine::VcaBus), "vca-bus", "vcabus.wav"),
    ];

    eprintln!("[pass2] rendering 6 audition WAVs in parallel...");
    let rows = jobs
        .par_iter()
        .map(|&(engine, label, filename)| {
            let job_start = Instant::now();
            let (mut flavor, opts): (Box<dyn MasteringFlavor>, &PipelineOptions) = match engine {
                None => (Box::new(PassthroughFlavor::transparent()), &bypass_opts),
                Some(eng) => (create_flavor(eng), &default_opts),
            };
            let out = process_prepared_session(&prepared, flavor.as_mut(), opts)
                .map_err(|e| format!("{label}: DSP pipeline failed: {e}"))?;
            let out_path = out_dir.join(filename);
            write_preview_wav_24bit(&out_path, &out.left, &out.right, sample_rate)
                .map_err(|e| format!("{label}: failed to write '{}': {e}", out_path.display()))?;

            let lufs = out.finalizer.final_lufs;
            let tp = out.finalizer.final_true_peak_dbtp;
            eprintln!(
                "[done] {filename:<11} ({} LUFS, {} dBTP) in {:.2}s",
                format_db(lufs),
                format_db(tp),
                job_start.elapsed().as_secs_f64()
            );

            Ok(RenderRow {
                label,
                filename,
                lufs,
                true_peak_dbtp: tp,
            })
        })
        .collect::<Result<Vec<RenderRow>, String>>()?;

    println!(
        "Session : {} ({}) | {} Hz | {} stem(s) | {:.2}s ({} frames)",
        session_name,
        source_kind,
        sample_rate,
        prepared.stems.len(),
        duration_sec,
        prepared.num_frames
    );
    println!(
        "Output  : {} (completed in {:.2}s)",
        out_dir.display(),
        total_start.elapsed().as_secs_f64()
    );
    println!();
    println!(
        "{:<10} {:<12} {:>10} {:>16}",
        "Render", "File", "LUFS", "True Peak (dBTP)"
    );
    println!("{:-<10} {:-<12} {:-<10} {:-<16}", "", "", "", "");
    for row in &rows {
        println!(
            "{:<10} {:<12} {:>10} {:>16}",
            row.label,
            row.filename,
            format_db(row.lufs),
            format_db(row.true_peak_dbtp)
        );
    }

    Ok(())
}

fn truncate_session(session: &mut MultitrackSession, max_seconds: f64) {
    let max_frames = (max_seconds * f64::from(session.metadata.sample_rate.max(1)))
        .round()
        .max(1.0) as usize;
    for track in &mut session.tracks {
        match &mut track.audio {
            StemChannels::Mono(ch) => {
                if ch.len() > max_frames {
                    ch.truncate(max_frames);
                    ch.shrink_to_fit();
                }
            }
            StemChannels::Stereo([l, r]) => {
                if l.len() > max_frames {
                    l.truncate(max_frames);
                    l.shrink_to_fit();
                }
                if r.len() > max_frames {
                    r.truncate(max_frames);
                    r.shrink_to_fit();
                }
            }
        }
    }
    session.metadata.num_frames = session.metadata.num_frames.min(max_frames);
}

fn parse_args() -> Result<Option<(PathBuf, PathBuf, Option<f64>)>, String> {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let mut positional: Vec<OsString> = Vec::with_capacity(2);
    let mut max_seconds: Option<f64> = None;

    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-h" || arg == "--help" {
            return Ok(None);
        }
        if arg == "--max-seconds" {
            i += 1;
            let raw = args
                .get(i)
                .ok_or_else(|| format!("missing value for --max-seconds\n{USAGE}"))?;
            max_seconds = Some(parse_positive_seconds(&raw.to_string_lossy())?);
        } else if let Some(val) = arg.to_string_lossy().strip_prefix("--max-seconds=") {
            max_seconds = Some(parse_positive_seconds(val)?);
        } else {
            positional.push(arg.clone());
        }
        i += 1;
    }

    if positional.is_empty() {
        return Err(USAGE.to_owned());
    }
    if positional.len() > 2 {
        return Err(format!("unexpected extra argument\n{USAGE}"));
    }

    let input_path = PathBuf::from(&positional[0]);
    let out_dir = positional
        .get(1)
        .map_or_else(|| PathBuf::from("./audition_out"), PathBuf::from);
    Ok(Some((input_path, out_dir, max_seconds)))
}

fn parse_positive_seconds(raw: &str) -> Result<f64, String> {
    let sec: f64 = raw
        .parse()
        .map_err(|_| format!("invalid --max-seconds value '{raw}'\n{USAGE}"))?;
    if !sec.is_finite() || sec <= 0.0 {
        return Err(format!(
            "--max-seconds must be a positive finite number, got '{raw}'\n{USAGE}"
        ));
    }
    Ok(sec)
}

fn format_db(val: f32) -> String {
    if val.is_finite() {
        format!("{val:+.2}")
    } else {
        "-inf".to_owned()
    }
}
