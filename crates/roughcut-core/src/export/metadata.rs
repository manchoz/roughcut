//! Export metadata resolution and filename formatting (`docs/SPECS.md` §4).

use crate::config::{ExportFormat, FlavorEngine, MacroSettings, ResolvedConfig};
use crate::ingest::SessionMetadata;
use std::time::{SystemTime, UNIX_EPOCH};

/// Resolved metadata tags shared across all export formats.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportMetadata {
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub date: String,
    pub bpm: Option<f32>,
    pub comment: String,
    pub flavor_engine: FlavorEngine,
    pub flavor_label: String,
    pub macros: MacroSettings,
    pub target_lufs: f32,
}

/// Builds [`ExportMetadata`] from session metadata and the resolved 5-tier configuration.
#[must_use]
pub fn build_export_metadata(
    session_name: &str,
    session_meta: &SessionMetadata,
    resolved: &ResolvedConfig,
    date_override: Option<&str>,
) -> ExportMetadata {
    let title = resolved
        .metadata
        .title
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| session_name.to_owned());

    let bpm = resolved
        .metadata
        .bpm
        .or(session_meta.bpm_acid)
        .or(session_meta.bpm_detected);

    let date = date_override
        .and_then(normalize_iso_date)
        .or_else(|| {
            session_meta
                .bwf
                .as_ref()
                .and_then(|bwf| normalize_iso_date(&bwf.origination_date))
        })
        .unwrap_or_else(today_utc_iso_date);

    let flavor_label = resolved.flavor_engine.display_name().to_owned();
    let dsp_summary = format!(
        "Rough/Cut [{}] DRIVE={:.2} GLUE={:.2} TONE={:+.2} WIDTH={:.2}",
        flavor_label,
        resolved.macros.drive,
        resolved.macros.glue,
        resolved.macros.tone,
        resolved.macros.width
    );
    let comment = match resolved
        .metadata
        .comment_prefix
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(prefix) => format!("{prefix} | {dsp_summary}"),
        None => dsp_summary,
    };

    ExportMetadata {
        title,
        artist: resolved
            .metadata
            .artist
            .clone()
            .filter(|s| !s.trim().is_empty()),
        album: resolved
            .metadata
            .album
            .clone()
            .filter(|s| !s.trim().is_empty()),
        date,
        bpm,
        comment,
        flavor_engine: resolved.flavor_engine,
        flavor_label,
        macros: resolved.macros,
        target_lufs: resolved.export.target_lufs,
    }
}

/// Sanitizes a session name or title for safe cross-platform filename inclusion.
#[must_use]
pub fn sanitize_filename_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            out.push('-');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim().trim_matches('.');
    if trimmed.is_empty() {
        "session".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Formats `<YYYY-MM-DD>_<session>_[<FLAVOR>]_<LUFS>LUFS.<ext>` (`docs/SPECS.md` §4).
///
/// When `disambiguate_mp3` is `true` (multiple MP3 profiles requested in a single run),
/// `_hq`, `_chat`, or `_light` is appended before `.mp3` so outputs never collide.
#[must_use]
pub fn build_output_filename(
    date: &str,
    session_name: &str,
    flavor_engine: FlavorEngine,
    target_lufs: f32,
    format: ExportFormat,
    disambiguate_mp3: bool,
) -> String {
    let clean_session = sanitize_filename_component(session_name);
    let lufs_str = if (target_lufs - target_lufs.round()).abs() < 0.05 {
        format!("{}LUFS", target_lufs.round() as i32)
    } else {
        format!("{target_lufs:.1}LUFS")
    };
    let mp3_suffix = if disambiguate_mp3 {
        match format {
            ExportFormat::Mp3Hq => "_hq",
            ExportFormat::Mp3Chat => "_chat",
            ExportFormat::Mp3Light => "_light",
            _ => "",
        }
    } else {
        ""
    };
    format!(
        "{date}_{clean_session}_[{}]_{lufs_str}{mp3_suffix}.{}",
        flavor_engine.filename_tag(),
        format.extension()
    )
}

fn normalize_iso_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != 10 {
        return None;
    }
    let normalized = trimmed.replace(':', "-");
    let bytes = normalized.as_bytes();
    let valid = bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit);
    if !valid {
        return None;
    }
    let month: u32 = normalized[5..7].parse().ok()?;
    let day: u32 = normalized[8..10].parse().ok()?;
    if (1..=12).contains(&month) && (1..=31).contains(&day) {
        Some(normalized)
    } else {
        None
    }
}

fn today_utc_iso_date() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Howard Hinnant's pure-arithmetic Gregorian calendar conversion from Unix epoch days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}
