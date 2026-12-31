//! UI session, track, export, and profile state management.

use roughcut_core::config::{
    ConfigStore, CutDefinition, ExportConfig, ExportFormat, ExportOverrides, FlavorEngine,
    FlavorProfile, GlobalConfig, MacroOverrides, MacroSettings, MetadataOverrides, ResolvedConfig,
    ResolvedMetadataConfig, ResolvedTrackConfig, SessionSidecar, SetupProfile, TrackOverride,
    UiMode,
};
use roughcut_core::dsp::{
    cuts_from_cue_markers, detect_cuts, BypassMode, CutDetectionOptions, LiveCalibrationTable,
    LiveTrackParams, SessionAnalysis, WaveformOverview,
};
use roughcut_core::export::{ExportRange, ExportReport};
use roughcut_core::ingest::{CueMarker, MultitrackSession, SessionProbe, SourceKind};
use roughcut_core::progress::ProgressEvent;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

/// Per-stem UI control & Pass 1 metric snapshot for the collapsible `STEMS` drawer.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackUiState {
    pub track_index: usize,
    pub name: String,
    pub is_stereo: bool,
    pub is_silent: bool,
    pub auto_trim_db: f32,
    pub crest_factor_db: f32,
    pub gated_rms_dbfs: f32,
    pub auto_tame_recommended: bool,
    pub trim_db: f32,
    pub pan: f32,
    pub tame: bool,
    pub mute: bool,
    pub solo: bool,
    pub polarity_invert: bool,
    pub rumble_cut: bool,
    /// `true` once explicitly set by a Setup Profile, session sidecar, or manual user edit;
    /// prevents `.tp7/` provisional values or async Pass 1 reconciliation from overwriting it.
    pub user_touched: bool,
}

/// Explicit export scope selected alongside the `RENDER` control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportScope {
    #[default]
    Full,
    Loop,
    Cuts,
}

/// Export workflow phase displayed in the bottom-bar render cluster.
#[derive(Debug, Clone, PartialEq)]
pub enum ExportUiState {
    Idle,
    ConfirmSolo,
    Rendering(ProgressEvent),
    Done(ExportReport),
    Failed(String),
}

/// Cached header-only metadata for a recent session entry (probed asynchronously off the UI thread).
#[derive(Debug, Clone, PartialEq)]
pub struct RecentSessionMeta {
    pub exists: bool,
    pub size_bytes: u64,
    pub has_sidecar: bool,
    pub source_kind: Option<SourceKind>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u16>,
    pub duration_sec: Option<f64>,
    pub track_count: Option<usize>,
    pub bpm: Option<f32>,
}

/// Loaded multitrack session buffers, analysis, waveforms, and per-track UI state.
#[derive(Debug, Clone)]
pub struct LoadedSessionState {
    pub session: Option<Arc<MultitrackSession>>,
    pub probe: SessionProbe,
    pub size_bytes: u64,
    pub analysis: Option<SessionAnalysis>,
    pub sidecar_path: PathBuf,
    pub has_sidecar: bool,
    pub sidecar_metadata: MetadataOverrides,
    pub cuts: Vec<CutDefinition>,
    pub raw_waveform: WaveformOverview,
    pub processed_waveform: Option<WaveformOverview>,
    pub processed_waveform_ready_bins: usize,
    pub calibration: LiveCalibrationTable,
    pub tracks: Vec<TrackUiState>,
    pub loop_range: Option<(usize, usize)>,
    pub loop_enabled: bool,
    pub peak1_frame: usize,
    pub supports_direct_seek: bool,
    pub decoded_watermark_frames: usize,
    pub is_ram_promoted: bool,
}

impl LoadedSessionState {
    #[must_use]
    pub fn total_frames(&self) -> usize {
        if let Some(sess) = &self.session {
            sess.tracks
                .iter()
                .map(|t| t.audio.len())
                .max()
                .unwrap_or(sess.metadata.num_frames)
        } else {
            self.probe.metadata.num_frames
        }
    }

    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.session
            .as_ref()
            .map_or(self.probe.metadata.sample_rate, |s| s.metadata.sample_rate)
            .max(1)
    }

    #[must_use]
    pub fn source_path(&self) -> &Path {
        self.session
            .as_ref()
            .map_or(self.probe.source_path.as_path(), |s| s.source_path.as_path())
    }

    #[must_use]
    pub const fn is_analysis_ready(&self) -> bool {
        self.analysis.is_some()
    }

    #[must_use]
    pub fn duration_sec(&self) -> f64 {
        let total = self.total_frames();
        if total == 0 {
            0.0
        } else {
            total as f64 / f64::from(self.sample_rate())
        }
    }

    #[must_use]
    pub fn cue_markers(&self) -> &[CueMarker] {
        self.session
            .as_ref()
            .map_or(self.probe.metadata.cue_markers.as_slice(), |s| {
                s.metadata.cue_markers.as_slice()
            })
    }

    #[must_use]
    pub fn has_rms_envelope(&self) -> bool {
        self.analysis
            .as_ref()
            .is_some_and(|a| !a.sum_rms_envelope_dbfs.is_empty())
    }
}

/// Effect of applying a [`SetupProfile`] onto active processing state and any loaded session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupApplyEffect {
    ControlsOnly,
    ReanalyzePass1,
    ReloadSession,
}

/// Complete GUI application state synchronized with `ConfigStore` and live audio parameters.
#[derive(Debug, Clone)]
pub struct AppState {
    pub store: ConfigStore,
    pub global_config: GlobalConfig,
    pub available_setups: Vec<String>,
    pub available_flavors: Vec<String>,

    // Active processing state
    pub flavor_engine: FlavorEngine,
    pub active_flavor_preset: Option<String>,
    pub active_setup: Option<String>,
    pub macros: MacroSettings,
    pub bypass: BypassMode,
    pub monitor_gain_db: f32,
    /// Ephemeral post-limiter monitor-only Mono Check state (never persisted).
    pub monitor_mono: bool,
    pub auto_gain_target_dbfs: f32,
    pub auto_trim_mode: roughcut_core::config::AutoTrimMode,
    pub subsonic_hpf_hz: f32,
    pub tame_crest_threshold_db: f32,
    pub include_silent_tracks: bool,

    // Active export controls
    pub export_config: ExportConfig,
    pub export_scope: ExportScope,

    // UI chrome state
    pub ui_mode: UiMode,
    pub stems_drawer_open: bool,
    pub cuts_drawer_open: bool,
    pub selected_cut_index: Option<usize>,
    pub rta_open: bool,
    pub session: Option<LoadedSessionState>,
    pub loading_path: Option<PathBuf>,
    pub loading_progress: Option<ProgressEvent>,
    pub recent_meta: HashMap<PathBuf, RecentSessionMeta>,
    pub export_state: ExportUiState,
    pub status_toast: Option<(String, bool)>,
}

impl AppState {
    /// Initializes application state from `store`, loading `config.toml` and available profile lists.
    #[must_use]
    pub fn new(store: ConfigStore) -> Self {
        let global_config = store.load_global().unwrap_or_default();
        let mut macros = global_config.defaults.macros.clamped();
        let (flavor_engine, active_flavor_preset) =
            if let Ok(profile) = store.load_flavor(&global_config.defaults.flavor) {
                macros.apply_overrides(&profile.macros);
                macros = macros.clamped();
                (profile.engine, Some(profile.name))
            } else {
                let engine = FlavorEngine::from_str(&global_config.defaults.flavor).unwrap_or_default();
                (engine, None)
            };

        let mut state = Self {
            store,
            active_setup: global_config.defaults.setup.clone(),
            flavor_engine,
            active_flavor_preset,
            macros,
            bypass: BypassMode::Off,
            monitor_gain_db: 0.0,
            monitor_mono: false,
            auto_gain_target_dbfs: global_config.defaults.auto_gain_target_dbfs,
            auto_trim_mode: global_config.defaults.auto_trim_mode,
            subsonic_hpf_hz: global_config.defaults.subsonic_hpf_hz,
            tame_crest_threshold_db: global_config.defaults.tame_crest_threshold_db,
            include_silent_tracks: global_config.defaults.include_silent_tracks,
            export_config: global_config.export.clone(),
            export_scope: ExportScope::Full,
            ui_mode: global_config.ui.mode,
            stems_drawer_open: global_config.ui.stems_drawer_open,
            cuts_drawer_open: false,
            selected_cut_index: None,
            rta_open: global_config.ui.rta_open,
            available_setups: Vec::new(),
            available_flavors: Vec::new(),
            global_config,
            session: None,
            loading_path: None,
            loading_progress: None,
            recent_meta: HashMap::new(),
            export_state: ExportUiState::Idle,
            status_toast: None,
        };
        state.refresh_profile_lists();
        state
    }

    /// Reloads available setup and flavor preset names from disk.
    pub fn refresh_profile_lists(&mut self) {
        self.available_setups = self.store.list_setups().unwrap_or_default();
        self.available_flavors = self.store.list_flavors().unwrap_or_default();
    }

    /// Initializes a live streaming [`LoadedSessionState`] immediately from a header-only probe
    /// (before Pass 1 analysis or RAM promotion finishes), respecting `user_touched` precedence.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_probed_session(
        &mut self,
        probe: SessionProbe,
        size_bytes: u64,
        sidecar_path: PathBuf,
        has_sidecar: bool,
        sidecar_metadata: MetadataOverrides,
        provisional_auto_trims: &[f32],
        provisional_tames: &[bool],
        resolved_config: ResolvedConfig,
        supports_direct_seek: bool,
        explicit_user_touched: &[bool],
    ) {
        self.refresh_profile_lists();
        self.flavor_engine = resolved_config.flavor_engine;
        self.active_flavor_preset = (!resolved_config.flavor_name.is_empty()
            && self
                .available_flavors
                .iter()
                .any(|f| f == &resolved_config.flavor_name))
        .then_some(resolved_config.flavor_name);
        self.active_setup = resolved_config.setup_name;
        self.macros = resolved_config.macros.clamped();
        self.auto_gain_target_dbfs = resolved_config.auto_gain_target_dbfs;
        self.auto_trim_mode = resolved_config.auto_trim_mode;
        self.subsonic_hpf_hz = resolved_config.subsonic_hpf_hz;
        self.tame_crest_threshold_db = resolved_config.tame_crest_threshold_db;
        self.include_silent_tracks = resolved_config.include_silent_tracks;
        self.export_config = resolved_config.export;

        let tracks: Vec<TrackUiState> = probe
            .tracks
            .iter()
            .enumerate()
            .map(|(i, tp)| {
                let cfg = resolved_config.tracks.get(&tp.track_index);
                let is_silent = tp.is_silent.unwrap_or(false);
                let touched = explicit_user_touched.get(i).copied().unwrap_or(false);
                let auto_trim_db = if is_silent {
                    0.0
                } else {
                    provisional_auto_trims.get(i).copied().unwrap_or(0.0)
                };
                let auto_tame_recommended = !is_silent
                    && provisional_tames.get(i).copied().unwrap_or(false);
                let crest_factor_db = match (tp.peak_dbfs, tp.rms_dbfs) {
                    (Some(p), Some(r)) if p.is_finite() && r.is_finite() => (p - r).max(0.0),
                    _ => 0.0,
                };
                TrackUiState {
                    track_index: tp.track_index,
                    name: cfg
                        .and_then(|c| c.label.clone())
                        .unwrap_or_else(|| tp.name.clone()),
                    is_stereo: tp.is_stereo,
                    is_silent,
                    auto_trim_db,
                    crest_factor_db,
                    gated_rms_dbfs: tp.rms_dbfs.unwrap_or(f32::NEG_INFINITY),
                    auto_tame_recommended,
                    trim_db: cfg.map_or(0.0, |c| c.trim_db),
                    pan: cfg.map_or(0.0, |c| c.pan),
                    tame: if is_silent {
                        false
                    } else if touched {
                        cfg.and_then(|c| c.tame).unwrap_or(auto_tame_recommended)
                    } else {
                        auto_tame_recommended
                    },
                    mute: cfg.is_some_and(|c| c.mute),
                    solo: cfg.is_some_and(|c| c.solo),
                    polarity_invert: cfg.is_some_and(|c| c.polarity_invert),
                    rumble_cut: cfg.is_some_and(|c| c.rumble_cut),
                    user_touched: touched,
                }
            })
            .collect();

        let total_frames = probe.metadata.num_frames;
        let sample_rate = probe.metadata.sample_rate.max(1);
        let raw_waveform = WaveformOverview {
            bins: Vec::new(),
            left_bins: Vec::new(),
            right_bins: Vec::new(),
            total_frames,
            sample_rate,
        };

        self.session = Some(LoadedSessionState {
            session: None,
            probe,
            size_bytes,
            analysis: None,
            sidecar_path,
            has_sidecar,
            sidecar_metadata,
            cuts: Vec::new(),
            raw_waveform,
            processed_waveform: None,
            processed_waveform_ready_bins: 0,
            calibration: LiveCalibrationTable::default(),
            tracks,
            loop_range: None,
            loop_enabled: false,
            peak1_frame: 0,
            supports_direct_seek,
            decoded_watermark_frames: 0,
            is_ram_promoted: false,
        });
        self.loading_path = None;
        self.loading_progress = None;
        self.export_state = ExportUiState::Idle;
        self.export_scope = ExportScope::Full;
        self.selected_cut_index = None;
    }

    /// Returns the active `[A, B]` loop range in seconds when a non-empty loop range exists.
    #[must_use]
    pub fn valid_loop_range_secs(&self) -> Option<(f64, f64)> {
        let sess = self.session.as_ref()?;
        let (start_frame, end_frame) = sess.loop_range?;
        if end_frame <= start_frame {
            return None;
        }
        let sr = f64::from(sess.sample_rate());
        Some((start_frame as f64 / sr, end_frame as f64 / sr))
    }

    /// Replaces the loaded session's Cuts list in canonical chronological order.
    pub fn set_session_cuts(&mut self, mut cuts: Vec<CutDefinition>) {
        CutDefinition::sort_canonical(&mut cuts);
        if let Some(sess) = &mut self.session {
            sess.cuts = cuts;
        }
        self.selected_cut_index = None;
        self.sync_export_scope_validity();
    }

    /// Runs Pass 1 quiet-gap Cut detection against the in-memory `100 ms` RMS envelope
    /// (zero disk re-read) and replaces the session's Cuts. Returns the number of Cuts detected.
    pub fn detect_cuts_from_analysis(&mut self, options: &CutDetectionOptions) -> usize {
        let Some(sess) = &self.session else {
            return 0;
        };
        let Some(analysis) = &sess.analysis else {
            return 0;
        };
        let detected = detect_cuts(analysis, sess.sample_rate(), sess.total_frames(), options);
        let count = detected.len();
        self.set_session_cuts(detected);
        count
    }

    /// Converts the session's native Cue Markers into titled Cuts and replaces the session's Cuts.
    /// Returns the number of Cuts created.
    pub fn replace_cuts_from_cue_markers(&mut self) -> usize {
        let Some(sess) = &self.session else {
            return 0;
        };
        let created = cuts_from_cue_markers(sess.cue_markers(), sess.duration_sec());
        let count = created.len();
        self.set_session_cuts(created);
        count
    }

    /// Updates the `[start_sec, end_sec]` boundaries of the Cut at `index`, clamped to
    /// `[0.0, duration_sec]` with `end_sec > start_sec`. Keeps canonical ordering and returns
    /// the Cut's resulting index (or `None` if `index` is out of bounds or duration is zero).
    pub fn update_cut_bounds(
        &mut self,
        index: usize,
        start_sec: f64,
        end_sec: f64,
    ) -> Option<usize> {
        let sess = self.session.as_mut()?;
        let duration = sess.duration_sec();
        if duration <= 0.0 || index >= sess.cuts.len() {
            return None;
        }
        let min_span = (1.0 / f64::from(sess.sample_rate())).min(duration);
        let mut s = if start_sec.is_finite() {
            start_sec.clamp(0.0, duration)
        } else {
            0.0
        };
        let mut e = if end_sec.is_finite() {
            end_sec.clamp(0.0, duration)
        } else {
            duration
        };
        if e - s < min_span {
            if e + min_span <= duration {
                e = s + min_span;
            } else {
                s = (e - min_span).max(0.0);
            }
        }
        if e <= s {
            return None;
        }

        let cut = &mut sess.cuts[index];
        if (cut.start_sec - s).abs() < 1e-9 && (cut.end_sec - e).abs() < 1e-9 {
            return Some(index);
        }
        let target_title = cut.title.clone();
        let prev_selected = self.selected_cut_index.and_then(|sel| {
            sess.cuts.get(sel).map(|c| {
                let (cs, ce) = if sel == index {
                    (s, e)
                } else {
                    (c.start_sec, c.end_sec)
                };
                (sel, cs, ce, c.title.clone())
            })
        });
        let cut = &mut sess.cuts[index];
        cut.start_sec = s;
        cut.end_sec = e;
        CutDefinition::sort_canonical(&mut sess.cuts);
        let new_idx = sess
            .cuts
            .iter()
            .position(|c| {
                (c.start_sec - s).abs() < 1e-9
                    && (c.end_sec - e).abs() < 1e-9
                    && c.title == target_title
            })
            .unwrap_or(index);
        if let Some((sel_idx, sel_s, sel_e, sel_title)) = prev_selected {
            self.selected_cut_index = if sel_idx == index {
                Some(new_idx)
            } else {
                sess.cuts.iter().position(|c| {
                    (c.start_sec - sel_s).abs() < 1e-9
                        && (c.end_sec - sel_e).abs() < 1e-9
                        && c.title == sel_title
                })
            };
        }
        Some(new_idx)
    }

    /// Number of currently enabled Cuts in the loaded session.
    #[must_use]
    pub fn enabled_cuts_count(&self) -> usize {
        self.session
            .as_ref()
            .map_or(0, |s| s.cuts.iter().filter(|c| c.enabled).count())
    }

    /// Clones all currently enabled Cuts in canonical order.
    #[must_use]
    pub fn enabled_cuts(&self) -> Vec<CutDefinition> {
        let Some(sess) = &self.session else {
            return Vec::new();
        };
        let mut cuts: Vec<CutDefinition> =
            sess.cuts.iter().filter(|c| c.enabled).cloned().collect();
        CutDefinition::sort_canonical(&mut cuts);
        cuts
    }

    /// Promotes the active `[A, B]` loop range into a new enabled Cut in canonical order.
    /// Returns the index of the newly inserted Cut, or `None` if no valid loop range exists.
    pub fn add_cut_from_loop(&mut self) -> Option<usize> {
        let (start_sec, end_sec) = self.valid_loop_range_secs()?;
        let sess = self.session.as_mut()?;
        let next_num = sess.cuts.len() + 1;
        let title = format!("Cut {next_num}");
        let new_cut = CutDefinition::new(title.clone(), start_sec, end_sec);
        sess.cuts.push(new_cut);
        CutDefinition::sort_canonical(&mut sess.cuts);
        sess.cuts
            .iter()
            .position(|c| (c.start_sec - start_sec).abs() < 1e-9 && (c.end_sec - end_sec).abs() < 1e-9 && c.title == title)
    }

    /// Toggles or sets the `enabled` flag for the Cut at `index`.
    pub fn set_cut_enabled(&mut self, index: usize, enabled: bool) -> bool {
        let Some(sess) = &mut self.session else {
            return false;
        };
        let Some(cut) = sess.cuts.get_mut(index) else {
            return false;
        };
        if cut.enabled == enabled {
            return false;
        }
        cut.enabled = enabled;
        self.sync_export_scope_validity();
        true
    }

    /// Renames the Cut at `index` if the index exists.
    pub fn rename_cut(&mut self, index: usize, title: String) -> bool {
        let Some(sess) = &mut self.session else {
            return false;
        };
        let Some(cut) = sess.cuts.get_mut(index) else {
            return false;
        };
        if cut.title == title {
            return false;
        }
        cut.title = title;
        true
    }

    /// Deletes the Cut at `index`. Returns `true` if a Cut was removed.
    pub fn delete_cut(&mut self, index: usize) -> bool {
        let Some(sess) = &mut self.session else {
            return false;
        };
        if index >= sess.cuts.len() {
            return false;
        }
        sess.cuts.remove(index);
        self.selected_cut_index = match self.selected_cut_index {
            Some(sel) if sel == index => None,
            Some(sel) if sel > index => Some(sel - 1),
            other => other,
        };
        self.sync_export_scope_validity();
        true
    }

    /// Loads the Cut at `index` into the player `[A, B]` loop range, enables looping, and
    /// returns the loop range `(start_frame, end_frame)`.
    pub fn audition_cut(&mut self, index: usize) -> Option<(usize, usize)> {
        let sess = self.session.as_mut()?;
        let cut = sess.cuts.get(index)?;
        let sr = f64::from(sess.sample_rate());
        let total = sess.total_frames();
        if total == 0 {
            return None;
        }
        let raw_start = (cut.start_sec.max(0.0) * sr).round() as usize;
        if raw_start >= total {
            return None;
        }
        let start_frame = raw_start;
        let end_frame = ((cut.end_sec.max(0.0) * sr).round() as usize)
            .max(start_frame + 1)
            .min(total);
        if end_frame <= start_frame {
            return None;
        }
        sess.loop_range = Some((start_frame, end_frame));
        sess.loop_enabled = true;
        self.selected_cut_index = Some(index);
        Some((start_frame, end_frame))
    }

    fn sync_export_scope_validity(&mut self) {
        if (self.export_scope == ExportScope::Cuts && self.enabled_cuts_count() == 0)
            || (self.export_scope == ExportScope::Loop && self.valid_loop_range_secs().is_none())
        {
            self.export_scope = ExportScope::Full;
        }
    }

    /// Returns the active export scope, falling back to `Full` if no loop/cuts are available.
    #[must_use]
    pub fn effective_export_scope(&self) -> ExportScope {
        match self.export_scope {
            ExportScope::Loop if self.valid_loop_range_secs().is_some() => ExportScope::Loop,
            ExportScope::Cuts if self.enabled_cuts_count() > 0 => ExportScope::Cuts,
            _ => ExportScope::Full,
        }
    }

    /// Sets the export scope, clamping unavailable scopes back to `Full`.
    /// Returns `true` if the stored scope changed.
    pub fn set_export_scope(&mut self, scope: ExportScope) -> bool {
        let next = match scope {
            ExportScope::Loop if self.valid_loop_range_secs().is_some() => ExportScope::Loop,
            ExportScope::Cuts if self.enabled_cuts_count() > 0 => ExportScope::Cuts,
            _ => ExportScope::Full,
        };
        if self.export_scope == next {
            false
        } else {
            self.export_scope = next;
            true
        }
    }

    /// Converts the active `[A, B]` loop range to an [`ExportRange`] in seconds when scope is `Loop`.
    #[must_use]
    pub fn active_export_range(&self) -> Option<ExportRange> {
        if self.effective_export_scope() != ExportScope::Loop {
            return None;
        }
        let (start_sec, end_sec) = self.valid_loop_range_secs()?;
        Some(ExportRange::new(start_sec, Some(end_sec)))
    }

    /// Persists the current `global_config` (including `ui.mode`) cleanly to disk.
    pub fn save_global_config(&self) {
        let _ = self.store.save_global(&self.global_config);
    }

    /// Updates `global_config.export.video` from `export_config.video` and writes `config.toml`.
    pub fn persist_video_export_config(&mut self) {
        self.global_config.export.video = self.export_config.video;
        self.save_global_config();
    }

    /// Returns the active default MP4 clip duration limit when `Mp4` is selected and
    /// `allow_long_video` is disabled.
    #[must_use]
    pub fn active_mp4_duration_limit_sec(&self) -> Option<f64> {
        (self.export_config.formats.contains(&ExportFormat::Mp4)
            && !self.export_config.video.allow_long_video)
            .then_some(roughcut_core::export::MAX_DEFAULT_VIDEO_DURATION_SEC)
    }

    /// Returns `Some(duration_sec)` when `ExportFormat::Mp4` is selected, long video is not
    /// explicitly allowed, and the active export scope exceeds `MAX_DEFAULT_VIDEO_DURATION_SEC`.
    #[must_use]
    pub fn mp4_scope_duration_exceeds_limit(&self) -> Option<f64> {
        let limit_sec = self.active_mp4_duration_limit_sec()?;
        let sess = self.session.as_ref()?;
        let max_dur = match self.effective_export_scope() {
            ExportScope::Full => sess.duration_sec(),
            ExportScope::Loop => {
                let (start_sec, end_sec) = self.valid_loop_range_secs()?;
                end_sec - start_sec
            }
            ExportScope::Cuts => self
                .enabled_cuts()
                .iter()
                .map(|c| c.end_sec - c.start_sec)
                .fold(0.0_f64, f64::max),
        };
        (max_dur > limit_sec).then_some(max_dur)
    }

    /// Format-aware preview True-Peak ceiling (`-1.5 dBTP` when lossy-only, else `-1.0 dBTP`).
    #[must_use]
    pub fn active_preview_ceiling_dbtp(&self) -> f32 {
        if !self.export_config.formats.is_empty()
            && self.export_config.formats.iter().all(|f| f.is_lossy())
        {
            self.export_config.lossy_true_peak_dbtp
        } else {
            self.export_config.lossless_true_peak_dbtp
        }
    }

    /// Strict solo status (`AGENTS.md` §3.6): depends solely on `t.solo`, ignoring `t.mute`.
    #[must_use]
    pub fn any_solo_active(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.tracks.iter().any(|t| t.solo))
    }

    /// Switches to a built-in Flavor engine while preserving current macro knobs intact.
    pub fn select_flavor_engine(&mut self, engine: FlavorEngine) {
        self.flavor_engine = engine;
        self.active_flavor_preset = None;
    }

    /// Loads a saved [`FlavorProfile`] from `ConfigStore`, applying both engine and stored macros.
    pub fn apply_flavor_preset(&mut self, name: &str) -> Result<(), String> {
        let profile = self.store.load_flavor(name).map_err(|e| e.to_string())?;
        self.flavor_engine = profile.engine;
        self.active_flavor_preset = Some(profile.name);
        self.macros.apply_overrides(&profile.macros);
        self.macros = self.macros.clamped();
        Ok(())
    }

    /// Applies (or clears with `None`) a saved [`SetupProfile`] onto active processing & track controls.
    pub fn apply_setup_profile(&mut self, name: Option<&str>) -> Result<SetupApplyEffect, String> {
        let setup = match name {
            Some(profile_name) => {
                Some(self.store.load_setup(profile_name).map_err(|e| e.to_string())?)
            }
            None => None,
        };

        let prev_include_silent = self.include_silent_tracks;
        let prev_ag = self.auto_gain_target_dbfs;
        let prev_auto_trim_mode = self.auto_trim_mode;
        let prev_hpf = self.subsonic_hpf_hz;
        let prev_tame = self.tame_crest_threshold_db;

        self.auto_gain_target_dbfs = self.global_config.defaults.auto_gain_target_dbfs;
        self.auto_trim_mode = self.global_config.defaults.auto_trim_mode;
        self.subsonic_hpf_hz = self.global_config.defaults.subsonic_hpf_hz;
        self.tame_crest_threshold_db = self.global_config.defaults.tame_crest_threshold_db;
        self.include_silent_tracks = self.global_config.defaults.include_silent_tracks;

        if let Some(ref s) = setup {
            self.active_setup = Some(s.name.clone());
            if let Some(v) = s.auto_gain_target_dbfs {
                self.auto_gain_target_dbfs = v;
            }
            if let Some(v) = s.auto_trim_mode {
                self.auto_trim_mode = v;
            }
            if let Some(v) = s.subsonic_hpf_hz {
                self.subsonic_hpf_hz = v;
            }
            if let Some(v) = s.tame_crest_threshold_db {
                self.tame_crest_threshold_db = v;
            }
            if let Some(v) = s.include_silent_tracks {
                self.include_silent_tracks = v;
            }
        } else {
            self.active_setup = None;
        }

        if self.session.is_none() {
            return Ok(SetupApplyEffect::ControlsOnly);
        }
        if self.include_silent_tracks != prev_include_silent {
            return Ok(SetupApplyEffect::ReloadSession);
        }

        let needs_reanalyze = (self.auto_gain_target_dbfs - prev_ag).abs() > 1e-5
            || self.auto_trim_mode != prev_auto_trim_mode
            || (self.subsonic_hpf_hz - prev_hpf).abs() > 1e-5
            || (self.tame_crest_threshold_db - prev_tame).abs() > 1e-5;

        if needs_reanalyze {
            let has_ram = self
                .session
                .as_ref()
                .is_some_and(|s| s.session.is_some());
            if !has_ram {
                if let Some(sess) = &mut self.session {
                    for (idx, track) in sess.tracks.iter_mut().enumerate() {
                        let raw_name = sess.probe.tracks.get(idx).map(|t| t.name.as_str());
                        apply_setup_track_overrides(track, raw_name, setup.as_ref());
                    }
                }
                return Ok(SetupApplyEffect::ReloadSession);
            }
            let new_analysis_opt = {
                let sess = self.session.as_ref().expect("session checked above");
                sess.session.as_ref().map(|arc| {
                    roughcut_core::dsp::analyze_session_with_mode(
                        arc,
                        self.auto_gain_target_dbfs,
                        self.tame_crest_threshold_db,
                        self.auto_trim_mode,
                    )
                })
            };
            if let Some(new_analysis) = new_analysis_opt {
                if let Some(sess) = &mut self.session {
                    for (idx, track) in sess.tracks.iter_mut().enumerate() {
                        let stem_analysis = roughcut_core::dsp::find_stem_analysis(
                            &new_analysis,
                            idx,
                            track.track_index,
                        );
                        let raw_silent = sess
                            .session
                            .as_ref()
                            .and_then(|s| s.tracks.get(idx))
                            .is_some_and(|t| t.is_silent);
                        let is_silent = stem_analysis.map_or(raw_silent, |a| a.is_silent);
                        track.is_silent = is_silent;
                        track.auto_trim_db = if is_silent {
                            0.0
                        } else {
                            stem_analysis.map_or(0.0, |a| a.auto_trim_db)
                        };
                        track.crest_factor_db = stem_analysis.map_or(0.0, |a| a.crest_factor_db);
                        track.gated_rms_dbfs =
                            stem_analysis.map_or(f32::NEG_INFINITY, |a| a.gated_rms_dbfs);
                        track.auto_tame_recommended =
                            !is_silent && stem_analysis.is_some_and(|a| a.auto_tame_recommended);

                        let raw_name = sess
                            .session
                            .as_ref()
                            .and_then(|s| s.tracks.get(idx))
                            .map(|t| t.name.as_str());
                        apply_setup_track_overrides(track, raw_name, setup.as_ref());
                    }
                    sess.analysis = Some(new_analysis);
                }
                let track_map = self.resolved_track_map(false);
                if let Some(sess) = &mut self.session {
                    if let (Some(arc), Some(an)) = (&sess.session, &sess.analysis) {
                        sess.calibration = roughcut_core::dsp::compute_live_calibration(
                            arc,
                            an,
                            &track_map,
                            self.subsonic_hpf_hz,
                            self.export_config.target_lufs,
                            true,
                        );
                    }
                }
            }
            return Ok(SetupApplyEffect::ReanalyzePass1);
        }

        if let Some(sess) = &mut self.session {
            for (idx, track) in sess.tracks.iter_mut().enumerate() {
                let raw_name = sess
                    .session
                    .as_ref()
                    .and_then(|s| s.tracks.get(idx))
                    .map(|t| t.name.as_str())
                    .or_else(|| sess.probe.tracks.get(idx).map(|t| t.name.as_str()));
                apply_setup_track_overrides(track, raw_name, setup.as_ref());
            }
        }

        Ok(SetupApplyEffect::ControlsOnly)
    }

    /// Switches `auto_trim_mode` and re-applies the Pass 1 trim policy in place when analysis exists.
    /// Returns updated `AutoTrimState` entries if live audio strips should be reconciled.
    pub fn set_auto_trim_mode(
        &mut self,
        mode: roughcut_core::config::AutoTrimMode,
    ) -> Option<Vec<roughcut_core::dsp::AutoTrimState>> {
        if self.auto_trim_mode == mode {
            return None;
        }
        self.auto_trim_mode = mode;
        let sess = self.session.as_mut()?;
        let an = sess.analysis.as_mut()?;
        roughcut_core::dsp::apply_auto_trim_policy(
            &mut an.stems,
            self.auto_gain_target_dbfs,
            self.tame_crest_threshold_db,
            mode,
        );
        let mut states = Vec::with_capacity(sess.tracks.len());
        for (idx, track) in sess.tracks.iter_mut().enumerate() {
            if let Some(sa) =
                roughcut_core::dsp::find_stem_analysis(an, idx, track.track_index)
            {
                track.is_silent = sa.is_silent;
                track.auto_trim_db = if sa.is_silent { 0.0 } else { sa.auto_trim_db };
                track.auto_tame_recommended = sa.auto_tame_recommended;
                if !track.user_touched {
                    track.tame = !sa.is_silent && sa.auto_tame_recommended;
                }
            }
            states.push(roughcut_core::dsp::AutoTrimState {
                auto_trim_db: track.auto_trim_db,
                is_silent: track.is_silent,
            });
        }
        Some(states)
    }

    /// Toggles `fmt` in `export_config.formats`, keeping at least one active format selected.
    pub fn toggle_export_format(&mut self, fmt: ExportFormat) {
        if let Some(pos) = self.export_config.formats.iter().position(|&f| f == fmt) {
            if self.export_config.formats.len() > 1 {
                self.export_config.formats.remove(pos);
            }
        } else {
            self.export_config.formats.push(fmt);
        }
    }

    /// Produces real-time per-stem parameter snapshots aligned with `session.tracks`.
    #[must_use]
    pub fn live_track_params(&self) -> Vec<LiveTrackParams> {
        let Some(sess) = &self.session else {
            return Vec::new();
        };
        sess.tracks
            .iter()
            .map(|t| LiveTrackParams {
                trim_db: t.trim_db,
                pan: t.pan,
                tame: t.tame,
                mute: t.mute,
                solo: t.solo,
                polarity_invert: t.polarity_invert,
                rumble_cut: t.rumble_cut,
            })
            .collect()
    }

    /// Builds a validated per-track configuration map keyed by 1-based `track_index`.
    #[must_use]
    pub fn resolved_track_map(&self, clear_solo: bool) -> BTreeMap<usize, ResolvedTrackConfig> {
        let mut map = BTreeMap::new();
        let Some(sess) = &self.session else {
            return map;
        };
        for t in &sess.tracks {
            map.insert(
                t.track_index,
                ResolvedTrackConfig {
                    track_index: t.track_index,
                    label: Some(t.name.clone()),
                    trim_db: t.trim_db,
                    pan: t.pan,
                    tame: Some(t.tame),
                    mute: t.mute,
                    solo: if clear_solo { false } else { t.solo },
                    polarity_invert: t.polarity_invert,
                    rumble_cut: t.rumble_cut,
                },
            );
        }
        map
    }

    /// Builds and validates a complete [`ResolvedConfig`] snapshot for export or background preview.
    pub fn build_resolved_config(&self, clear_solo: bool) -> Result<ResolvedConfig, String> {
        let flavor_name = self
            .active_flavor_preset
            .clone()
            .unwrap_or_else(|| self.flavor_engine.id().to_owned());
        let session_bpm = self.session.as_ref().and_then(|s| {
            s.session
                .as_ref()
                .and_then(|arc| arc.metadata.bpm_acid.or(arc.metadata.bpm_detected))
                .or(s.probe.metadata.bpm_acid.or(s.probe.metadata.bpm_detected))
        });
        let meta_ov = self.session.as_ref().map(|s| &s.sidecar_metadata);

        let resolved = ResolvedConfig {
            flavor_name,
            flavor_engine: self.flavor_engine,
            setup_name: self.active_setup.clone(),
            macros: self.macros.clamped(),
            auto_gain_target_dbfs: self.auto_gain_target_dbfs,
            auto_trim_mode: self.auto_trim_mode,
            subsonic_hpf_hz: self.subsonic_hpf_hz,
            tame_crest_threshold_db: self.tame_crest_threshold_db,
            include_silent_tracks: self.include_silent_tracks,
            tracks: self.resolved_track_map(clear_solo),
            export: self.export_config.clone(),
            metadata: ResolvedMetadataConfig {
                title: meta_ov.and_then(|m| m.title.clone()),
                artist: meta_ov
                    .and_then(|m| m.artist.clone())
                    .or_else(|| self.global_config.metadata.artist.clone()),
                album: meta_ov
                    .and_then(|m| m.album.clone())
                    .or_else(|| self.global_config.metadata.album.clone()),
                bpm: meta_ov.and_then(|m| m.bpm).or(session_bpm),
                comment_prefix: meta_ov
                    .and_then(|m| m.comment_prefix.clone())
                    .or_else(|| self.global_config.metadata.comment_prefix.clone()),
                preserve_riff_chunks: meta_ov
                    .and_then(|m| m.preserve_riff_chunks)
                    .unwrap_or(self.global_config.metadata.preserve_riff_chunks),
            },
            ui: self.global_config.ui.clone(),
        };
        resolved.validate().map_err(|e| e.to_string())?;
        Ok(resolved)
    }

    /// Serializes the loaded session's Cuts in canonical order as standalone `[[cuts]]` TOML
    /// without modifying `<session>.roughcut.toml`.
    pub fn cuts_to_toml(&self) -> Result<String, String> {
        let sess = self
            .session
            .as_ref()
            .ok_or_else(|| "no session loaded".to_owned())?;
        if sess.cuts.is_empty() {
            return Err("no Cuts to export".to_owned());
        }
        roughcut_core::config::format_cuts_toml(&sess.cuts).map_err(|e| e.to_string())
    }

    /// Default filename suggested when exporting standalone Cuts TOML (`<session>.cuts.toml`).
    #[must_use]
    pub fn cuts_toml_default_filename(&self) -> String {
        let stem = self
            .session
            .as_ref()
            .and_then(|s| s.source_path().file_stem())
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("session");
        format!("{stem}.cuts.toml")
    }

    /// Saves the current session controls into `<session>.roughcut.toml`.
    pub fn save_sidecar(&mut self) -> Result<PathBuf, String> {
        let sess = self
            .session
            .as_mut()
            .ok_or_else(|| "no session loaded".to_owned())?;

        let tracks = sess.tracks.iter().map(track_ui_to_override).collect();

        let macros = self.macros.clamped();
        let mut cuts = sess.cuts.clone();
        CutDefinition::sort_canonical(&mut cuts);

        let sidecar = SessionSidecar {
            version: roughcut_core::config::CONFIG_SCHEMA_VERSION,
            setup: self.active_setup.clone(),
            flavor: Some(
                self.active_flavor_preset
                    .clone()
                    .unwrap_or_else(|| self.flavor_engine.id().to_owned()),
            ),
            macros: MacroOverrides {
                drive: Some(macros.drive),
                glue: Some(macros.glue),
                tone: Some(macros.tone),
                width: Some(macros.width),
            },
            auto_gain_target_dbfs: Some(self.auto_gain_target_dbfs),
            auto_trim_mode: Some(self.auto_trim_mode),
            subsonic_hpf_hz: Some(self.subsonic_hpf_hz),
            tame_crest_threshold_db: Some(self.tame_crest_threshold_db),
            include_silent_tracks: Some(self.include_silent_tracks),
            export: ExportOverrides {
                formats: Some(self.export_config.formats.clone()),
                target_lufs: Some(self.export_config.target_lufs),
                lossless_true_peak_dbtp: Some(self.export_config.lossless_true_peak_dbtp),
                lossy_true_peak_dbtp: Some(self.export_config.lossy_true_peak_dbtp),
                wav_bit_depth: Some(self.export_config.wav_bit_depth),
                output_mode: Some(self.export_config.output_mode),
                output_subfolder: Some(self.export_config.output_subfolder.clone()),
                output_dir: self.export_config.output_dir.clone(),
                trim_silence: self.export_config.trim_silence,
                max_size_mb: self.export_config.max_size_mb,
                embed_cover_art: Some(self.export_config.embed_cover_art),
                video: roughcut_core::config::VideoExportOverrides {
                    aspect: Some(self.export_config.video.aspect),
                    style: Some(self.export_config.video.style),
                    fps: Some(self.export_config.video.fps),
                    allow_long_video: Some(self.export_config.video.allow_long_video),
                },
            },
            metadata: sess.sidecar_metadata.clone(),
            tracks,
            cuts,
        };

        ConfigStore::save_sidecar(&sess.sidecar_path, &sidecar).map_err(|e| e.to_string())?;
        sess.has_sidecar = true;
        Ok(sess.sidecar_path.clone())
    }

    /// Saves current channel-map and Pass 1 thresholds as `setups/<name>.toml`.
    pub fn save_setup_profile(&mut self, name: &str) -> Result<PathBuf, String> {
        let tracks = self
            .session
            .as_ref()
            .map(|sess| sess.tracks.iter().map(track_ui_to_override).collect())
            .unwrap_or_default();

        let profile = SetupProfile {
            name: name.to_owned(),
            description: None,
            auto_gain_target_dbfs: Some(self.auto_gain_target_dbfs),
            auto_trim_mode: Some(self.auto_trim_mode),
            subsonic_hpf_hz: Some(self.subsonic_hpf_hz),
            tame_crest_threshold_db: Some(self.tame_crest_threshold_db),
            include_silent_tracks: Some(self.include_silent_tracks),
            tracks,
        };
        let path = self.store.save_setup(&profile).map_err(|e| e.to_string())?;
        self.active_setup = Some(profile.name);
        self.refresh_profile_lists();
        Ok(path)
    }

    /// Saves current flavor engine and macro knobs as `flavors/<name>.toml`.
    pub fn save_flavor_preset(&mut self, name: &str) -> Result<PathBuf, String> {
        let macros = self.macros.clamped();
        let profile = FlavorProfile {
            name: name.to_owned(),
            description: None,
            engine: self.flavor_engine,
            macros: MacroOverrides {
                drive: Some(macros.drive),
                glue: Some(macros.glue),
                tone: Some(macros.tone),
                width: Some(macros.width),
            },
        };
        let path = self.store.save_flavor(&profile).map_err(|e| e.to_string())?;
        self.active_flavor_preset = Some(profile.name);
        self.refresh_profile_lists();
        Ok(path)
    }

    /// Pushes `path` onto MRU recent sessions and persists `config.toml`.
    pub fn record_recent_session(&mut self, path: PathBuf) {
        self.global_config.ui.push_recent_session(path);
        let _ = self.store.save_global(&self.global_config);
    }

    /// Persists `stems_drawer_open`, `rta_open`, and window dimensions into `config.toml`.
    pub fn persist_ui_prefs(&mut self, width: f32, height: f32) {
        self.global_config.ui.stems_drawer_open = self.stems_drawer_open;
        self.global_config.ui.rta_open = self.rta_open;
        if width.is_finite() && width > 0.0 {
            self.global_config.ui.window_width = Some(width);
        }
        if height.is_finite() && height > 0.0 {
            self.global_config.ui.window_height = Some(height);
        }
        let _ = self.store.save_global(&self.global_config);
    }
}

fn track_ui_to_override(t: &TrackUiState) -> TrackOverride {
    TrackOverride {
        track_index: t.track_index,
        label: Some(t.name.clone()),
        trim_db: Some(t.trim_db),
        pan: Some(t.pan),
        tame: Some(t.tame),
        mute: Some(t.mute),
        solo: Some(t.solo),
        polarity_invert: Some(t.polarity_invert),
        rumble_cut: Some(t.rumble_cut),
    }
}

fn apply_setup_track_overrides(
    track: &mut TrackUiState,
    raw_name: Option<&str>,
    setup: Option<&SetupProfile>,
) {
    if let Some(name) = raw_name {
        track.name = name.to_owned();
    }
    track.trim_db = 0.0;
    track.pan = 0.0;
    track.tame = if track.is_silent {
        false
    } else {
        track.auto_tame_recommended
    };
    track.mute = false;
    track.solo = false;
    track.polarity_invert = false;
    track.rumble_cut = false;

    if let Some(s) = setup {
        for ov in s.tracks.iter().filter(|ov| ov.track_index == track.track_index) {
            if let Some(label) = &ov.label {
                track.name = label.clone();
            }
            if let Some(trim_db) = ov.trim_db {
                track.trim_db = trim_db;
                track.user_touched = true;
            }
            if let Some(pan) = ov.pan {
                track.pan = pan;
            }
            if let Some(tame) = ov.tame {
                track.tame = if track.is_silent { false } else { tame };
                track.user_touched = true;
            }
            if let Some(mute) = ov.mute {
                track.mute = mute;
            }
            if let Some(solo) = ov.solo {
                track.solo = solo;
            }
            if let Some(polarity_invert) = ov.polarity_invert {
                track.polarity_invert = polarity_invert;
            }
            if let Some(rumble_cut) = ov.rumble_cut {
                track.rumble_cut = rumble_cut;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roughcut_core::ingest::StemChannels;
    use roughcut_core::dsp::{WaveformBin, WaveformOverview};
    use roughcut_core::ingest::{SessionMetadata, SourceKind, StemTrack, TrackProbe};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_config_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "roughcut_ui_state_test_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn make_test_session(num_tracks: usize) -> (Arc<MultitrackSession>, SessionAnalysis) {
        let tracks: Vec<StemTrack> = (1..=num_tracks)
            .map(|i| StemTrack {
                track_index: i,
                source_channels: (i, i),
                name: format!("TRK {i:02}"),
                audio: StemChannels::Mono(vec![0.1; 1024]),
                is_silent: false,
            })
            .collect();
        let session = Arc::new(MultitrackSession {
            source_path: PathBuf::from("/tmp/test_session.wav"),
            source_kind: SourceKind::WavFile,
            name: "test_session".to_owned(),
            metadata: SessionMetadata {
                sample_rate: 48_000,
                bit_depth: 24,
                num_frames: 1024,
                bpm_acid: Some(120.0),
                bpm_detected: None,
                bwf: None,
                cue_markers: Vec::new(),
                raw_riff_chunks: Vec::new(),
            },
            tracks,
        });
        let analysis = roughcut_core::dsp::analyze_session(&session, -18.0, 16.0);
        (session, analysis)
    }

    fn make_test_probe(session: &MultitrackSession) -> SessionProbe {
        let tracks = session
            .tracks
            .iter()
            .map(|t| TrackProbe {
                track_index: t.track_index,
                source_channels: t.source_channels,
                name: t.name.clone(),
                is_stereo: matches!(t.audio, StemChannels::Stereo(_)),
                is_silent: Some(t.is_silent),
                peak_dbfs: None,
                rms_dbfs: None,
            })
            .collect();
        SessionProbe {
            source_path: session.source_path.clone(),
            source_kind: session.source_kind,
            name: session.name.clone(),
            metadata: session.metadata.clone(),
            tracks,
        }
    }

    #[test]
    fn state_flavor_switch_preserves_macros_while_preset_applies_macros() {
        let dir = temp_config_dir("flavor_macros");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");

        let mut state = AppState::new(store);
        state.macros = MacroSettings {
            drive: 0.82,
            glue: 0.71,
            tone: -0.35,
            width: 1.40,
        };
        state.flavor_engine = FlavorEngine::Swiss71;
        state.save_flavor_preset("warm-tape").expect("save preset");
        assert_eq!(state.active_flavor_preset.as_deref(), Some("warm-tape"));

        // Switching to a built-in Flavor engine keeps custom macros intact and clears preset badge.
        state.macros = MacroSettings {
            drive: 0.25,
            glue: 0.90,
            tone: 0.45,
            width: 0.75,
        };
        state.select_flavor_engine(FlavorEngine::Brit70);
        assert_eq!(state.flavor_engine, FlavorEngine::Brit70);
        assert_eq!(state.active_flavor_preset, None);
        assert!((state.macros.drive - 0.25).abs() < 1e-6);
        assert!((state.macros.glue - 0.90).abs() < 1e-6);
        assert!((state.macros.tone - 0.45).abs() < 1e-6);
        assert!((state.macros.width - 0.75).abs() < 1e-6);

        // Applying saved FlavorProfile restores both engine and stored macros.
        state
            .apply_flavor_preset("warm-tape")
            .expect("apply preset");
        assert_eq!(state.flavor_engine, FlavorEngine::Swiss71);
        assert_eq!(state.active_flavor_preset.as_deref(), Some("warm-tape"));
        assert!((state.macros.drive - 0.82).abs() < 1e-6);
        assert!((state.macros.glue - 0.71).abs() < 1e-6);
        assert!((state.macros.tone - (-0.35)).abs() < 1e-6);
        assert!((state.macros.width - 1.40).abs() < 1e-6);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_ceiling_selection_and_strict_solo() {
        let dir = temp_config_dir("ceiling_solo");
        let store = ConfigStore::from_dir(&dir);
        let mut state = AppState::new(store);

        // Default formats contain WAV + Mp3Chat -> lossless ceiling (-1.0 dBTP).
        assert!((state.active_preview_ceiling_dbtp() - (-1.0)).abs() < 1e-6);

        // Remove WAV leaving only lossy Mp3Chat -> lossy ceiling (-1.5 dBTP).
        state.toggle_export_format(ExportFormat::Wav);
        assert_eq!(state.export_config.formats, vec![ExportFormat::Mp3Chat]);
        assert!((state.active_preview_ceiling_dbtp() - (-1.5)).abs() < 1e-6);

        // Cannot deselect the final remaining format.
        state.toggle_export_format(ExportFormat::Mp3Chat);
        assert_eq!(state.export_config.formats, vec![ExportFormat::Mp3Chat]);

        // Adding FLAC switches back to lossless ceiling (-1.0 dBTP).
        state.toggle_export_format(ExportFormat::Flac);
        assert!((state.active_preview_ceiling_dbtp() - (-1.0)).abs() < 1e-6);

        // Strict solo semantics: solo && mute on same track still counts as active solo.
        let (session, analysis) = make_test_session(2);
        let probe = make_test_probe(&session);
        let resolved = state.build_resolved_config(false).expect("resolved");
        let raw_wf = WaveformOverview {
            bins: vec![WaveformBin::default(); 4],
            left_bins: vec![WaveformBin::default(); 4],
            right_bins: vec![WaveformBin::default(); 4],
            total_frames: 1024,
            sample_rate: 48_000,
        };
        let n_tracks = probe.tracks.len();
        state.apply_probed_session(
            probe,
            0,
            dir.join("test.roughcut.toml"),
            false,
            MetadataOverrides::default(),
            &vec![0.0; n_tracks],
            &vec![false; n_tracks],
            resolved,
            true,
            &vec![false; n_tracks],
        );
        if let Some(s) = &mut state.session {
            s.session = Some(session);
            s.analysis = Some(analysis);
            s.raw_waveform = raw_wf;
            s.is_ram_promoted = true;
        }
        assert!(!state.any_solo_active());
        {
            let sess = state.session.as_mut().expect("session");
            sess.tracks[0].solo = true;
            sess.tracks[0].mute = true;
        }
        assert!(state.any_solo_active());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_build_resolved_config_clear_solo_clears_solo_flags() {
        let dir = temp_config_dir("clear_solo");
        let store = ConfigStore::from_dir(&dir);
        let mut state = AppState::new(store);
        let (session, analysis) = make_test_session(2);
        let probe = make_test_probe(&session);
        let initial_resolved = state.build_resolved_config(false).expect("resolved");
        let raw_wf = WaveformOverview {
            bins: vec![WaveformBin::default(); 4],
            left_bins: vec![WaveformBin::default(); 4],
            right_bins: vec![WaveformBin::default(); 4],
            total_frames: 1024,
            sample_rate: 48_000,
        };
        let n_tracks = probe.tracks.len();
        let prov_trims: Vec<f32> = analysis.stems.iter().map(|s| s.auto_trim_db).collect();
        state.apply_probed_session(
            probe,
            0,
            dir.join("test.roughcut.toml"),
            false,
            MetadataOverrides::default(),
            &prov_trims,
            &vec![false; n_tracks],
            initial_resolved,
            true,
            &vec![false; n_tracks],
        );
        if let Some(s) = &mut state.session {
            s.session = Some(session);
            s.analysis = Some(analysis);
            s.raw_waveform = raw_wf;
            s.is_ram_promoted = true;
        }

        {
            let sess = state.session.as_mut().expect("session");
            sess.tracks[0].solo = true;
            sess.tracks[1].mute = true;
        }

        let kept = state.build_resolved_config(false).expect("kept");
        assert!(kept.tracks[&1].solo);
        assert!(kept.tracks[&2].mute);

        let cleared = state.build_resolved_config(true).expect("cleared");
        assert!(!cleared.tracks[&1].solo);
        assert!(!cleared.tracks[&2].solo);
        assert!(cleared.tracks[&2].mute);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_sidecar_metadata_preserved_and_applied_in_resolved_config() {
        let dir = temp_config_dir("sidecar_meta");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");
        let mut state = AppState::new(store);
        state.global_config.metadata.artist = Some("Global Artist".to_owned());
        state.global_config.metadata.album = Some("Global Album".to_owned());
        state.global_config.metadata.comment_prefix = Some("Global Comment".to_owned());
        state.global_config.metadata.preserve_riff_chunks = true;

        let (session, analysis) = make_test_session(2);
        let probe = make_test_probe(&session);
        let initial_resolved = state.build_resolved_config(false).expect("resolved");
        let sidecar_path = dir.join("test_session.roughcut.toml");
        let sidecar_meta = MetadataOverrides {
            title: Some("Custom Session Title".to_owned()),
            artist: Some("Sidecar Artist".to_owned()),
            album: None,
            bpm: Some(128.0),
            comment_prefix: None,
            preserve_riff_chunks: Some(false),
        };
        let raw_wf = WaveformOverview {
            bins: vec![WaveformBin::default(); 4],
            left_bins: vec![WaveformBin::default(); 4],
            right_bins: vec![WaveformBin::default(); 4],
            total_frames: 1024,
            sample_rate: 48_000,
        };
        let n_tracks = probe.tracks.len();
        state.apply_probed_session(
            probe,
            0,
            sidecar_path.clone(),
            true,
            sidecar_meta.clone(),
            &vec![0.0; n_tracks],
            &vec![false; n_tracks],
            initial_resolved,
            true,
            &vec![false; n_tracks],
        );
        if let Some(s) = &mut state.session {
            s.session = Some(session);
            s.analysis = Some(analysis);
            s.raw_waveform = raw_wf;
            s.is_ram_promoted = true;
        }

        let resolved = state.build_resolved_config(false).expect("resolved with meta");
        assert_eq!(resolved.metadata.title.as_deref(), Some("Custom Session Title"));
        assert_eq!(resolved.metadata.artist.as_deref(), Some("Sidecar Artist"));
        assert_eq!(resolved.metadata.album.as_deref(), Some("Global Album"));
        assert_eq!(resolved.metadata.bpm, Some(128.0));
        assert_eq!(
            resolved.metadata.comment_prefix.as_deref(),
            Some("Global Comment")
        );
        assert!(!resolved.metadata.preserve_riff_chunks);

        let saved_path = state.save_sidecar().expect("save sidecar");
        assert_eq!(saved_path, sidecar_path);
        let reloaded = ConfigStore::load_sidecar(&saved_path)
            .expect("load sidecar")
            .expect("sidecar exists");
        assert_eq!(reloaded.metadata, sidecar_meta);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_apply_setup_profile_returns_reload_and_reanalyze_effects() {
        let dir = temp_config_dir("setup_effects");
        let store = ConfigStore::from_dir(&dir);
        store.init().expect("init store");

        let setup_reanalyze = SetupProfile {
            name: "hot-ag".to_owned(),
            description: None,
            auto_gain_target_dbfs: Some(-12.0),
            auto_trim_mode: None,
            subsonic_hpf_hz: Some(45.0),
            tame_crest_threshold_db: Some(14.0),
            include_silent_tracks: None,
            tracks: vec![TrackOverride {
                track_index: 1,
                label: Some("Kick".to_owned()),
                trim_db: Some(1.5),
                pan: Some(-0.2),
                tame: Some(true),
                mute: Some(false),
                solo: Some(false),
                polarity_invert: Some(true),
                rumble_cut: Some(false),
            }],
        };
        store.save_setup(&setup_reanalyze).expect("save setup_reanalyze");

        let setup_reload = SetupProfile {
            name: "with-silent".to_owned(),
            description: None,
            auto_gain_target_dbfs: None,
            auto_trim_mode: None,
            subsonic_hpf_hz: None,
            tame_crest_threshold_db: None,
            include_silent_tracks: Some(true),
            tracks: Vec::new(),
        };
        store.save_setup(&setup_reload).expect("save setup_reload");

        let mut state = AppState::new(store);
        let (session, analysis) = make_test_session(2);
        let probe = make_test_probe(&session);
        let initial_resolved = state.build_resolved_config(false).expect("resolved");
        let raw_wf = WaveformOverview {
            bins: vec![WaveformBin::default(); 4],
            left_bins: vec![WaveformBin::default(); 4],
            right_bins: vec![WaveformBin::default(); 4],
            total_frames: 1024,
            sample_rate: 48_000,
        };
        let n_tracks = probe.tracks.len();
        let prov_trims: Vec<f32> = analysis.stems.iter().map(|s| s.auto_trim_db).collect();
        state.apply_probed_session(
            probe,
            0,
            dir.join("test.roughcut.toml"),
            false,
            MetadataOverrides::default(),
            &prov_trims,
            &vec![false; n_tracks],
            initial_resolved,
            true,
            &vec![false; n_tracks],
        );
        if let Some(s) = &mut state.session {
            s.session = Some(session);
            s.analysis = Some(analysis);
            s.raw_waveform = raw_wf;
            s.is_ram_promoted = true;
        }

        let initial_auto_trim = state.session.as_ref().expect("session").tracks[0].auto_trim_db;

        let effect1 = state
            .apply_setup_profile(Some("hot-ag"))
            .expect("apply hot-ag");
        assert_eq!(effect1, SetupApplyEffect::ReanalyzePass1);
        let sess = state.session.as_ref().expect("session");
        assert_eq!(sess.tracks[0].name, "Kick");
        assert!((sess.tracks[0].trim_db - 1.5).abs() < 1e-6);
        assert!(
            (sess.tracks[0].auto_trim_db - (initial_auto_trim + 6.0)).abs() < 0.25,
            "expected ~+6 dB auto_trim_db change from -18 -> -12 dBFS, got {} -> {}",
            initial_auto_trim,
            sess.tracks[0].auto_trim_db
        );

        // Re-applying same thresholds only updates controls.
        let effect2 = state
            .apply_setup_profile(Some("hot-ag"))
            .expect("reapply hot-ag");
        assert_eq!(effect2, SetupApplyEffect::ControlsOnly);

        // Changing include_silent_tracks requires ReloadSession without mutating current tracks.
        let effect3 = state
            .apply_setup_profile(Some("with-silent"))
            .expect("apply with-silent");
        assert_eq!(effect3, SetupApplyEffect::ReloadSession);
        assert_eq!(state.session.as_ref().expect("session").tracks[0].name, "Kick");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mp4_video_config_persists_and_checks_scope_duration() {
        use roughcut_core::config::{VideoAspect, VideoFps, VideoStyle};

        let dir = temp_config_dir("mp4_video_cfg");
        let store = ConfigStore::from_dir(&dir);
        let mut state = AppState::new(store);

        state.toggle_export_format(ExportFormat::Mp4);
        assert!(state.export_config.formats.contains(&ExportFormat::Mp4));

        state.export_config.video.aspect = VideoAspect::Landscape16x9;
        state.export_config.video.style = VideoStyle::Goniometer;
        state.export_config.video.fps = VideoFps::Fps24;
        state.persist_video_export_config();

        let reloaded = ConfigStore::from_dir(&dir)
            .load_global()
            .expect("reload global config");
        assert_eq!(reloaded.export.video.aspect, VideoAspect::Landscape16x9);
        assert_eq!(reloaded.export.video.style, VideoStyle::Goniometer);
        assert_eq!(reloaded.export.video.fps, VideoFps::Fps24);

        // Attach a 120 s session so Full exceeds the 90 s default limit.
        let (mut session, analysis) = make_test_session(1);
        Arc::make_mut(&mut session).metadata.num_frames = 48_000 * 120;
        let probe = make_test_probe(&session);
        let resolved = state.build_resolved_config(false).expect("resolved");
        let raw_wf = WaveformOverview {
            bins: vec![WaveformBin::default(); 4],
            left_bins: vec![WaveformBin::default(); 4],
            right_bins: vec![WaveformBin::default(); 4],
            total_frames: session.metadata.num_frames,
            sample_rate: 48_000,
        };
        let n_tracks = probe.tracks.len();
        state.apply_probed_session(
            probe,
            0,
            dir.join("long.roughcut.toml"),
            false,
            MetadataOverrides::default(),
            &vec![0.0; n_tracks],
            &vec![false; n_tracks],
            resolved,
            true,
            &vec![false; n_tracks],
        );
        if let Some(s) = &mut state.session {
            s.session = None;
            s.analysis = Some(analysis);
            s.raw_waveform = raw_wf;
            s.is_ram_promoted = true;
        }

        assert!(state
            .mp4_scope_duration_exceeds_limit()
            .is_some_and(|d| (d - 120.0).abs() < 0.1));

        // Selecting a <= 90 s Loop clears the warning.
        if let Some(s) = &mut state.session {
            s.loop_range = Some((0, 48_000 * 30));
            s.loop_enabled = true;
        }
        assert!(state.set_export_scope(ExportScope::Loop));
        assert!(state.mp4_scope_duration_exceeds_limit().is_none());

        // Switching to Cuts with a > 90 s cut triggers warning again.
        if let Some(s) = &mut state.session {
            s.cuts = vec![CutDefinition {
                title: "Long Cut".to_owned(),
                start_sec: 0.0,
                end_sec: 95.0,
                enabled: true,
                fade_in_ms: None,
                fade_out_ms: None,
            }];
        }
        assert!(state.set_export_scope(ExportScope::Cuts));
        assert!(state
            .mp4_scope_duration_exceeds_limit()
            .is_some_and(|d| (d - 95.0).abs() < 0.1));

        // Enabling allow_long_video suppresses the guardrail.
        state.export_config.video.allow_long_video = true;
        assert!(state.mp4_scope_duration_exceeds_limit().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
