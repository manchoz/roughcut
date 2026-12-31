//! Two-pass core DSP pipeline (`docs/SPECS.md` §3, `docs/DSP_MATH.md`).

pub mod ab_bypass;
pub mod analysis;
pub mod calibrate;
pub mod cut_detect;
pub mod flavor;
pub mod limiter;
pub mod master_macros;
pub mod pipeline;
pub mod precondition;
pub mod preview;
pub mod primitives;

#[cfg(test)]
mod tests;

pub use ab_bypass::{match_dry_buffer_to_wet_lufs, BypassMode, LoudnessMatchedBypass};
pub use analysis::{
    analyze_session, analyze_session_with_mode, analyze_stem, apply_auto_trim_policy,
    compute_independent_auto_trim_db, linked_auto_trim_db_from_rms, should_auto_tame,
    SessionAnalysis, StemAnalysis, StreamingSessionAnalyzer, RMS_ENVELOPE_BIN_SEC,
    TAME_KNEE_ENTRY_DBFS,
};
pub use cut_detect::{
    cuts_from_cue_markers, detect_cuts, detect_cuts_from_envelope, CutDetectionOptions,
    DEFAULT_CUT_PADDING_SEC, DEFAULT_GAP_THRESHOLD_DBFS, DEFAULT_MIN_CUT_SEC, DEFAULT_MIN_GAP_SEC,
};
pub use calibrate::{
    calc_auto_calibrate_gain, calc_auto_calibrate_gain_db,
    calc_auto_calibrate_gain_db_with_params, flavor_calibration_constants,
    measure_stereo_sum_metrics, StereoSumMetrics,
};
pub use flavor::{FlavorParams, MasteringFlavor, PassthroughFlavor};
pub use limiter::{
    limit_normalized_stereo, normalize_and_limit_stereo, normalize_stereo_lufs, FinalizerReport,
    FixedMonotonicMinDeque, TruePeakDetector4x, TruePeakLimiter, DEFAULT_TARGET_LUFS,
    LOSSLESS_CEILING_DBTP, LOSSY_CEILING_DBTP, OFFLINE_LOOKAHEAD_MS, PREVIEW_LOOKAHEAD_MS,
};
pub use master_macros::{
    glue_makeup_gain_db, glue_threshold_shift_db, glue_wet_mix, ToneTiltEq, WidthBassMono,
};
pub use pipeline::{
    prepare_session, prepare_session_owned, prepare_session_owned_with_progress,
    prepare_session_with_progress, process_prepared_session, process_session,
    process_session_with_progress, render_cuts_from_reader_with_progress,
    render_cuts_streaming_with_progress, render_master_bus,
    render_master_bus_from_reader_with_progress, render_master_bus_streaming_with_progress,
    render_master_bus_with_progress, FrameRange, MasterBusProcessor, MasterBusRender,
    PipelineOptions, PipelineOutput, PreparedSession,
};
pub use precondition::{
    balance_gains_stereo, pan_gains_mono, precondition_stems_in_place, precondition_stems_parallel,
    AutoPeakTamer, ChannelPreconditioner, PreconditionedStem,
};
pub use preview::{
    compute_live_calibration, compute_live_calibration_from_reader,
    compute_processed_waveform_overview,
    compute_processed_waveform_overview_from_reader_streaming,
    compute_processed_waveform_overview_streaming, compute_raw_waveform_overview,
    find_stem_analysis, flavor_engine_from_index, flavor_engine_index,
    live_track_params_from_resolved, AutoTrimState, LiveCalibrationTable, LiveChannelStrip,
    LivePreviewFrameParams, LiveTrackParams, ModeCrossfader, PreviewDspGraph, PreviewSpectrumTap,
    PreviewTelemetrySnapshot, ProgressiveWaveformBuilder, StereoCubicResampler, WaveformBin,
    WaveformOverview,
};
pub use primitives::{
    db_to_lin, db_to_lin_f32, flush_subnormal, lin_to_db, one_pole_coeff,
    soft_knee_gain_reduction_db, CytomicSvf64, DcBlocker1, OnePoleSmoother, OversampleProfile,
    Oversampler2x, SvfMode, SwitchingEnvelope, VuBallistics, EPS_FLOOR, SUBNORMAL_THRESHOLD,
};

use std::error::Error;
use std::fmt;

/// Errors returned by DSP analysis or processing stages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DspError {
    EmptyInput,
    InvalidSampleRate(u32),
    ChannelLengthMismatch,
    LoudnessMeter(String),
}

impl fmt::Display for DspError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => f.write_str("DSP input contains zero audio frames or active tracks"),
            Self::InvalidSampleRate(sr) => write!(f, "invalid audio sample rate: {sr} Hz"),
            Self::ChannelLengthMismatch => {
                f.write_str("left and right stereo channel buffers have mismatched lengths")
            }
            Self::LoudnessMeter(msg) => write!(f, "ITU-R BS.1770 / EBU R128 error: {msg}"),
        }
    }
}

impl Error for DspError {}
