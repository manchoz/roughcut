//! Pass 1 quiet-gap Cut detection and native Cue Marker conversion.

use crate::config::CutDefinition;
use crate::dsp::analysis::SessionAnalysis;
use crate::ingest::CueMarker;

/// Default quiet-gap threshold in dBFS.
pub const DEFAULT_GAP_THRESHOLD_DBFS: f32 = -45.0;

/// Default minimum quiet-gap duration in seconds required to split two Cuts.
pub const DEFAULT_MIN_GAP_SEC: f64 = 3.0;

/// Default minimum Cut duration in seconds kept after detection.
pub const DEFAULT_MIN_CUT_SEC: f64 = 15.0;

/// Default pre-roll / post-roll padding in seconds applied around each detected Cut.
pub const DEFAULT_CUT_PADDING_SEC: f64 = 0.5;

/// Configurable parameters for Pass 1 quiet-gap Cut detection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CutDetectionOptions {
    /// Bins strictly above this dBFS level count as active audio. Default: `-45.0 dBFS`.
    pub silence_threshold_dbfs: f32,
    /// Minimum contiguous quiet duration (seconds) required to split two Cuts. Default: `3.0 s`.
    pub min_gap_sec: f64,
    /// Minimum active Cut duration (seconds) retained (filters claps/tuning plucks). Default: `15.0 s`.
    pub min_cut_sec: f64,
    /// Pre-roll / post-roll padding (seconds) added around each detected Cut. Default: `0.5 s`.
    pub padding_sec: f64,
}

impl Default for CutDetectionOptions {
    fn default() -> Self {
        Self {
            silence_threshold_dbfs: DEFAULT_GAP_THRESHOLD_DBFS,
            min_gap_sec: DEFAULT_MIN_GAP_SEC,
            min_cut_sec: DEFAULT_MIN_CUT_SEC,
            padding_sec: DEFAULT_CUT_PADDING_SEC,
        }
    }
}

/// Detects auto-titled Cuts (`Cut 01`, `Cut 02`, ...) from a [`SessionAnalysis`] `100 ms` RMS envelope.
#[must_use]
pub fn detect_cuts(
    analysis: &SessionAnalysis,
    sample_rate: u32,
    total_frames: usize,
    options: &CutDetectionOptions,
) -> Vec<CutDefinition> {
    if sample_rate == 0 || total_frames == 0 {
        return Vec::new();
    }
    let hop_frames = (sample_rate as usize / 10).max(1);
    let bin_duration_sec = hop_frames as f64 / f64::from(sample_rate);
    let total_duration_sec = total_frames as f64 / f64::from(sample_rate);
    detect_cuts_from_envelope(
        &analysis.sum_rms_envelope_dbfs,
        bin_duration_sec,
        total_duration_sec,
        options,
    )
}

/// Detects auto-titled Cuts (`Cut 01`, `Cut 02`, ...) from a summed RMS envelope in dBFS.
#[must_use]
pub fn detect_cuts_from_envelope(
    envelope_dbfs: &[f32],
    bin_duration_sec: f64,
    total_duration_sec: f64,
    options: &CutDetectionOptions,
) -> Vec<CutDefinition> {
    if envelope_dbfs.is_empty()
        || !bin_duration_sec.is_finite()
        || bin_duration_sec <= 0.0
        || !total_duration_sec.is_finite()
        || total_duration_sec <= 0.0
    {
        return Vec::new();
    }

    let thresh = options.silence_threshold_dbfs;
    let is_active = |db: f32| db.is_finite() && db > thresh;

    let Some(first_active) = envelope_dbfs.iter().position(|&db| is_active(db)) else {
        return Vec::new();
    };
    let last_active = envelope_dbfs
        .iter()
        .rposition(|&db| is_active(db))
        .expect("first_active exists");

    let min_gap_bins = ((options.min_gap_sec.max(0.0) / bin_duration_sec).round() as usize).max(1);
    let min_cut_sec = options.min_cut_sec.max(0.0);
    let padding_sec = options.padding_sec.max(0.0);

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut seg_start = first_active;
    let mut i = first_active;
    while i <= last_active {
        if is_active(envelope_dbfs[i]) {
            i += 1;
        } else {
            let quiet_start = i;
            while i <= last_active && !is_active(envelope_dbfs[i]) {
                i += 1;
            }
            if i - quiet_start >= min_gap_bins {
                ranges.push((seg_start, quiet_start));
                seg_start = i;
            }
        }
    }
    ranges.push((seg_start, last_active + 1));

    let mut kept: Vec<(f64, f64)> = ranges
        .into_iter()
        .filter_map(|(start_bin, end_bin)| {
            let raw_start = (start_bin as f64 * bin_duration_sec).clamp(0.0, total_duration_sec);
            let raw_end = (end_bin as f64 * bin_duration_sec).clamp(0.0, total_duration_sec);
            if raw_end - raw_start + 1e-9 < min_cut_sec {
                return None;
            }
            let start_sec = (raw_start - padding_sec).clamp(0.0, total_duration_sec);
            let end_sec = (raw_end + padding_sec).clamp(0.0, total_duration_sec);
            (end_sec > start_sec).then_some((start_sec, end_sec))
        })
        .collect();

    // Clamp padded edges at midpoints when `min_gap_sec < 2 * padding_sec` so Cuts never overlap.
    for pair_idx in 0..kept.len().saturating_sub(1) {
        if kept[pair_idx].1 > kept[pair_idx + 1].0 {
            let midpoint = 0.5 * (kept[pair_idx].1 + kept[pair_idx + 1].0);
            kept[pair_idx].1 = midpoint;
            kept[pair_idx + 1].0 = midpoint;
        }
    }

    let width = kept.len().to_string().len().max(2);
    kept.into_iter()
        .enumerate()
        .map(|(idx, (start_sec, end_sec))| {
            CutDefinition::new(format!("Cut {:0width$}", idx + 1), start_sec, end_sec)
        })
        .collect()
}

/// Converts native [`CueMarker`] entries into Cuts spanning `[CueMarker[i], CueMarker[i+1])`
/// (with the last marker running to `total_duration_sec`), starting at `CueMarker[0]`.
///
/// Markers are sorted by timestamp ascending. Non-empty trimmed marker labels are used as Cut
/// titles; blank labels fall back to `Cut 01`, `Cut 02`, ...
#[must_use]
pub fn cuts_from_cue_markers(
    markers: &[CueMarker],
    total_duration_sec: f64,
) -> Vec<CutDefinition> {
    if markers.is_empty() || !total_duration_sec.is_finite() || total_duration_sec <= 0.0 {
        return Vec::new();
    }

    let mut sorted: Vec<&CueMarker> = markers
        .iter()
        .filter(|m| {
            m.time_seconds.is_finite()
                && m.time_seconds >= 0.0
                && m.time_seconds < total_duration_sec
        })
        .collect();
    if sorted.is_empty() {
        return Vec::new();
    }

    sorted.sort_by(|a, b| {
        a.time_seconds
            .total_cmp(&b.time_seconds)
            .then_with(|| a.cue_id.cmp(&b.cue_id))
    });
    sorted.dedup_by(|dup, keep| dup.time_seconds.total_cmp(&keep.time_seconds).is_eq());

    let width = sorted.len().to_string().len().max(2);
    let mut cuts = Vec::with_capacity(sorted.len());
    for (idx, marker) in sorted.iter().enumerate() {
        let start_sec = marker.time_seconds;
        let end_sec = sorted
            .get(idx + 1)
            .map_or(total_duration_sec, |next| next.time_seconds)
            .min(total_duration_sec);
        if end_sec <= start_sec {
            continue;
        }
        let trimmed = marker.label.trim();
        let title = if trimmed.is_empty() {
            format!("Cut {:0width$}", cuts.len() + 1)
        } else {
            trimmed.to_owned()
        };
        cuts.push(CutDefinition::new(title, start_sec, end_sec));
    }
    cuts
}
