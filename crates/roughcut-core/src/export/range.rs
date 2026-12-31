//! Time-range parsing, validation, formatting, and edge fades for single-range exports.

use crate::dsp::FrameRange;
use crate::export::ExportError;
use std::f64::consts::PI;

/// Pre-roll settling duration (seconds) read before a range start so pre-bus filters settle.
pub const RANGE_PREROLL_SEC: f64 = 0.5;

/// Automatic raised-cosine fade-in/fade-out duration (milliseconds) applied at explicit range boundaries.
pub const RANGE_EDGE_FADE_MS: f32 = 15.0;

/// User-requested `[start, end]` export range in seconds.
///
/// `end_sec == None` extends to EOF.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExportRange {
    pub start_sec: f64,
    pub end_sec: Option<f64>,
}

/// Frame-resolved export range anchored to a concrete sample rate and session length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedRange {
    pub frames: FrameRange,
    pub start_sec: f64,
    pub end_sec: f64,
}

impl ExportRange {
    /// Creates an [`ExportRange`] from start and optional end timestamps in seconds.
    #[must_use]
    pub const fn new(start_sec: f64, end_sec: Option<f64>) -> Self {
        Self { start_sec, end_sec }
    }

    /// Validates range syntax/ordering without requiring session duration.
    pub fn validate(&self) -> Result<(), ExportError> {
        if !self.start_sec.is_finite() || self.start_sec < 0.0 {
            return Err(ExportError::InvalidInput(format!(
                "invalid --start value '{}': must be a finite non-negative timestamp",
                self.start_sec
            )));
        }
        if let Some(end_sec) = self.end_sec {
            if !end_sec.is_finite() || end_sec < 0.0 {
                return Err(ExportError::InvalidInput(format!(
                    "invalid --end value '{end_sec}': must be a finite non-negative timestamp"
                )));
            }
            if end_sec <= self.start_sec {
                return Err(ExportError::InvalidInput(format!(
                    "invalid range: --end ({end_sec:.3}s) must be greater than --start ({:.3}s)",
                    self.start_sec
                )));
            }
        }
        Ok(())
    }

    /// Resolves this range against `sample_rate` and `total_frames`, enforcing session bounds.
    pub fn resolve(
        &self,
        sample_rate: u32,
        total_frames: usize,
    ) -> Result<ResolvedRange, ExportError> {
        self.validate()?;
        if sample_rate == 0 {
            return Err(ExportError::InvalidInput(
                "cannot resolve range for sample rate 0 Hz".to_owned(),
            ));
        }

        let sr = f64::from(sample_rate);
        let start_frame = (self.start_sec * sr).round() as usize;
        if total_frames > 0 && start_frame >= total_frames {
            let dur_sec = total_frames as f64 / sr;
            return Err(ExportError::InvalidInput(format!(
                "--start ({:.3}s) is at or beyond session duration ({dur_sec:.3}s)",
                self.start_sec
            )));
        }

        let end_frame = match self.end_sec {
            Some(end_sec) => {
                let raw = (end_sec * sr).round() as usize;
                if total_frames > 0 {
                    raw.min(total_frames)
                } else {
                    raw
                }
            }
            None => {
                if total_frames == 0 {
                    return Err(ExportError::InvalidInput(
                        "--end is required when session duration is unknown".to_owned(),
                    ));
                }
                total_frames
            }
        };

        if end_frame <= start_frame {
            return Err(ExportError::InvalidInput(format!(
                "invalid range: end frame ({end_frame}) must be greater than start frame ({start_frame})"
            )));
        }

        let preroll_frames = (RANGE_PREROLL_SEC * sr).round() as usize;
        let preroll_start_frame = start_frame.saturating_sub(preroll_frames);

        Ok(ResolvedRange {
            frames: FrameRange {
                preroll_start_frame,
                start_frame,
                end_frame,
            },
            start_sec: start_frame as f64 / sr,
            end_sec: end_frame as f64 / sr,
        })
    }
}

/// Parses a timestamp string into finite non-negative seconds.
///
/// Supported formats:
/// - Decimal seconds: `72.5`, `0`, `12`
/// - `MM:SS(.frac)`: `01:12`, `1:12.5`
/// - `HH:MM:SS(.frac)`: `01:02:03`, `01:02:03.25`
pub fn parse_timestamp_sec(raw: &str) -> Result<f64, ExportError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ExportError::InvalidInput(
            "timestamp cannot be empty".to_owned(),
        ));
    }
    if trimmed.starts_with('-') {
        return Err(ExportError::InvalidInput(format!(
            "negative timestamp '{trimmed}' is not allowed"
        )));
    }

    let parts: Vec<&str> = trimmed.split(':').collect();
    let total_sec = match parts.as_slice() {
        [sec_str] => parse_nonneg_finite_f64(sec_str, trimmed)?,
        [min_str, sec_str] => {
            let minutes = parse_u64_field(min_str, "minutes", trimmed)?;
            let seconds = parse_nonneg_finite_f64(sec_str, trimmed)?;
            if seconds >= 60.0 {
                return Err(ExportError::InvalidInput(format!(
                    "invalid timestamp '{trimmed}': seconds must be < 60"
                )));
            }
            minutes as f64 * 60.0 + seconds
        }
        [hour_str, min_str, sec_str] => {
            let hours = parse_u64_field(hour_str, "hours", trimmed)?;
            let minutes = parse_u64_field(min_str, "minutes", trimmed)?;
            let seconds = parse_nonneg_finite_f64(sec_str, trimmed)?;
            if minutes >= 60 {
                return Err(ExportError::InvalidInput(format!(
                    "invalid timestamp '{trimmed}': minutes must be < 60"
                )));
            }
            if seconds >= 60.0 {
                return Err(ExportError::InvalidInput(format!(
                    "invalid timestamp '{trimmed}': seconds must be < 60"
                )));
            }
            hours as f64 * 3600.0 + minutes as f64 * 60.0 + seconds
        }
        _ => {
            return Err(ExportError::InvalidInput(format!(
                "invalid timestamp '{trimmed}': expected seconds, MM:SS(.frac), or HH:MM:SS(.frac)"
            )));
        }
    };

    if !total_sec.is_finite() || total_sec < 0.0 {
        return Err(ExportError::InvalidInput(format!(
            "invalid timestamp '{trimmed}': must be a finite non-negative value"
        )));
    }
    Ok(total_sec)
}

fn parse_nonneg_finite_f64(field: &str, full: &str) -> Result<f64, ExportError> {
    if field.is_empty() || field.starts_with('-') || field.starts_with('+') {
        return Err(ExportError::InvalidInput(format!(
            "invalid timestamp '{full}': malformed numeric value '{field}'"
        )));
    }
    let val: f64 = field.parse().map_err(|_| {
        ExportError::InvalidInput(format!(
            "invalid timestamp '{full}': could not parse '{field}'"
        ))
    })?;
    if !val.is_finite() || val < 0.0 {
        return Err(ExportError::InvalidInput(format!(
            "invalid timestamp '{full}': must be finite and non-negative"
        )));
    }
    Ok(val)
}

fn parse_u64_field(field: &str, label: &str, full: &str) -> Result<u64, ExportError> {
    if field.is_empty() || !field.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ExportError::InvalidInput(format!(
            "invalid timestamp '{full}': malformed {label} '{field}'"
        )));
    }
    field.parse().map_err(|_| {
        ExportError::InvalidInput(format!(
            "invalid timestamp '{full}': {label} out of range"
        ))
    })
}

/// Formats a compact range tag for filenames, e.g. `01m12s-04m38s` or `01h02m03s-01h05m00s`.
#[must_use]
pub fn format_range_tag(start_sec: f64, end_sec: f64) -> String {
    format!(
        "{}-{}",
        format_timestamp_compact(start_sec),
        format_timestamp_compact(end_sec)
    )
}

fn format_timestamp_compact(sec: f64) -> String {
    let total_secs = sec.max(0.0).floor() as u64;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h:02}h{m:02}m{s:02}s")
    } else {
        format!("{m:02}m{s:02}s")
    }
}

/// Applies raised-cosine fade-in and fade-out of `fade_ms` at both edges of a stereo buffer.
///
/// Clamps the fade length to `len / 2` so very short excerpts never overlap fades or panic.
pub fn apply_raised_cosine_edge_fades(
    left: &mut [f32],
    right: &mut [f32],
    sample_rate: u32,
    fade_ms: f32,
) {
    apply_raised_cosine_edge_fades_asymmetric(left, right, sample_rate, fade_ms, fade_ms);
}

/// Applies independent raised-cosine fade-in and fade-out durations (milliseconds) at buffer edges.
///
/// Each fade length is clamped to `len / 2` so very short Cuts never overlap fades or panic.
pub fn apply_raised_cosine_edge_fades_asymmetric(
    left: &mut [f32],
    right: &mut [f32],
    sample_rate: u32,
    fade_in_ms: f32,
    fade_out_ms: f32,
) {
    let n = left.len().min(right.len());
    if n == 0 || sample_rate == 0 {
        return;
    }
    let max_fade = n / 2;

    if fade_in_ms.is_finite() && fade_in_ms > 0.0 {
        let fade_len = ((f64::from(fade_in_ms) * 1e-3 * f64::from(sample_rate)).round() as usize)
            .min(max_fade);
        if fade_len == 1 {
            left[0] = 0.0;
            right[0] = 0.0;
        } else if fade_len > 1 {
            let denom = (fade_len - 1) as f64;
            for i in 0..fade_len {
                let phase = PI * i as f64 / denom;
                let w_in = (0.5 * (1.0 - phase.cos())) as f32;
                left[i] *= w_in;
                right[i] *= w_in;
            }
        }
    }

    if fade_out_ms.is_finite() && fade_out_ms > 0.0 {
        let fade_len = ((f64::from(fade_out_ms) * 1e-3 * f64::from(sample_rate)).round() as usize)
            .min(max_fade);
        if fade_len == 1 {
            left[n - 1] = 0.0;
            right[n - 1] = 0.0;
        } else if fade_len > 1 {
            let denom = (fade_len - 1) as f64;
            let tail_start = n - fade_len;
            for i in 0..fade_len {
                let phase = PI * i as f64 / denom;
                let w_out = (0.5 * (1.0 + phase.cos())) as f32;
                left[tail_start + i] *= w_out;
                right[tail_start + i] *= w_out;
            }
        }
    }
}
