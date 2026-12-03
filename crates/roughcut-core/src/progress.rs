//! UI-agnostic progress reporting for long-running ingest, DSP, and export stages.

use std::fmt;
use std::sync::Arc;

/// High-level pipeline stage reported to CLI or GUI progress observers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressStage {
    Ingest,
    Analysis,
    Precondition,
    MasterBus,
    CoverArt,
    Finalize,
    Encode,
}

impl ProgressStage {
    /// Short human-readable stage label suitable for terminal and UI status bars.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ingest => "Ingest",
            Self::Analysis => "Pass 1 Analysis",
            Self::Precondition => "Pass 1 Precondition",
            Self::MasterBus => "Pass 2 Master Bus",
            Self::CoverArt => "Cover Art",
            Self::Finalize => "Finalize & Limit",
            Self::Encode => "Encode",
        }
    }
}

impl fmt::Display for ProgressStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Progress snapshot emitted by `roughcut-core` processing and export pipelines.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressEvent {
    pub stage: ProgressStage,
    /// `Some(0.0..=1.0)` for determinate stages, `None` for indeterminate throbber stages.
    pub fraction: Option<f32>,
    pub detail: String,
}

impl ProgressEvent {
    /// Creates an indeterminate progress event (rendered as a spinner/throbber).
    #[must_use]
    pub fn indeterminate(stage: ProgressStage, detail: impl Into<String>) -> Self {
        Self {
            stage,
            fraction: None,
            detail: detail.into(),
        }
    }

    /// Creates a determinate progress event with `fraction` clamped to `[0.0, 1.0]`.
    #[must_use]
    pub fn determinate(stage: ProgressStage, fraction: f32, detail: impl Into<String>) -> Self {
        Self {
            stage,
            fraction: Some(fraction.clamp(0.0, 1.0)),
            detail: detail.into(),
        }
    }
}

/// Thread-safe progress callback shared across sequential and `rayon`-parallel stages.
pub type ProgressCallback = Arc<dyn Fn(ProgressEvent) + Send + Sync>;

/// Helper that emits a [`ProgressEvent`] when a callback is attached.
#[inline]
pub fn emit_progress(cb: Option<&ProgressCallback>, event: ProgressEvent) {
    if let Some(sink) = cb {
        sink(event);
    }
}
