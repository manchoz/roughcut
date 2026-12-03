//! Silence trimming with pre-roll and raised-cosine edge fades (`docs/SPECS.md` §4).

use std::f64::consts::PI;

/// Result of [`trim_silence_stereo`].
#[derive(Debug, Clone, PartialEq)]
pub struct TrimmedStereo {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub trimmed_leading_frames: usize,
    pub trimmed_trailing_frames: usize,
}

/// Trims leading and trailing silence below `threshold_dbfs`, preserving `preroll_sec`
/// around the active region and applying `fade_ms` raised-cosine fades on trimmed edges.
///
/// If no sample exceeds `threshold_dbfs`, the full buffers are returned unmodified so
/// downstream loudness meters and encoders never receive empty inputs.
#[must_use]
pub fn trim_silence_stereo(
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
    threshold_dbfs: f32,
    preroll_sec: f32,
    fade_ms: f32,
) -> TrimmedStereo {
    let n = left.len().min(right.len());
    if n == 0 || sample_rate == 0 {
        return TrimmedStereo {
            left: left[..n].to_vec(),
            right: right[..n].to_vec(),
            trimmed_leading_frames: 0,
            trimmed_trailing_frames: 0,
        };
    }

    let thresh_lin = 10.0_f32.powf(threshold_dbfs / 20.0);
    let mut first_active: Option<usize> = None;
    let mut last_active: Option<usize> = None;

    for (i, (&l, &r)) in left[..n].iter().zip(&right[..n]).enumerate() {
        let level = l.abs().max(r.abs());
        if level.is_finite() && level > thresh_lin {
            if first_active.is_none() {
                first_active = Some(i);
            }
            last_active = Some(i);
        }
    }

    let (Some(first), Some(last)) = (first_active, last_active) else {
        return TrimmedStereo {
            left: left[..n].to_vec(),
            right: right[..n].to_vec(),
            trimmed_leading_frames: 0,
            trimmed_trailing_frames: 0,
        };
    };

    let preroll_frames = (f64::from(preroll_sec.max(0.0)) * f64::from(sample_rate)).round() as usize;
    let start = first.saturating_sub(preroll_frames);
    let end = last.saturating_add(1).saturating_add(preroll_frames).min(n);

    let mut out_l = left[start..end].to_vec();
    let mut out_r = right[start..end].to_vec();
    let out_len = out_l.len();

    let requested_fade =
        (f64::from(fade_ms.max(0.0)) * 1e-3 * f64::from(sample_rate)).round() as usize;
    let fade_len = requested_fade.min(out_len / 2);

    if fade_len > 0 {
        if start > 0 {
            let denom = fade_len as f64;
            for i in 0..fade_len {
                let w = (0.5 * (1.0 - (PI * i as f64 / denom).cos())) as f32;
                out_l[i] *= w;
                out_r[i] *= w;
            }
        }
        if end < n {
            let denom = fade_len as f64;
            let tail_start = out_len - fade_len;
            for i in 0..fade_len {
                let w = (0.5 * (1.0 + (PI * i as f64 / denom).cos())) as f32;
                out_l[tail_start + i] *= w;
                out_r[tail_start + i] *= w;
            }
        }
    }

    TrimmedStereo {
        left: out_l,
        right: out_r,
        trimmed_leading_frames: start,
        trimmed_trailing_frames: n.saturating_sub(end),
    }
}
