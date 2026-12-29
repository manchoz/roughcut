//! Five-tier configuration precedence resolution (`docs/SPECS.md` §5).
//!
//! Precedence order (lowest to highest):
//! 1. Built-in defaults (`GlobalConfig::default()`)
//! 2. `config.toml`
//! 3. `setup` / `flavor` profiles
//! 4. Session sidecar (`<session>.roughcut.toml`)
//! 5. Runtime overrides (CLI flags / live GUI state)

use crate::config::store::ConfigStore;
use crate::config::types::{
    validate_profile_name, AutoTrimMode, ConfigError, FlavorEngine, FlavorProfile, GlobalConfig,
    ResolvedConfig, ResolvedMetadataConfig, ResolvedTrackConfig, RuntimeOverrides, SessionSidecar,
    SetupProfile, TrackOverride,
};
use std::collections::BTreeMap;
use std::str::FromStr;

struct EffectiveProcessing {
    auto_gain_target_dbfs: f32,
    auto_trim_mode: AutoTrimMode,
    subsonic_hpf_hz: f32,
    tame_crest_threshold_db: f32,
    include_silent_tracks: bool,
}

impl EffectiveProcessing {
    fn apply(
        &mut self,
        auto_gain_target_dbfs: Option<f32>,
        auto_trim_mode: Option<AutoTrimMode>,
        subsonic_hpf_hz: Option<f32>,
        tame_crest_threshold_db: Option<f32>,
        include_silent_tracks: Option<bool>,
    ) {
        if let Some(v) = auto_gain_target_dbfs {
            self.auto_gain_target_dbfs = v;
        }
        if let Some(v) = auto_trim_mode {
            self.auto_trim_mode = v;
        }
        if let Some(v) = subsonic_hpf_hz {
            self.subsonic_hpf_hz = v;
        }
        if let Some(v) = tame_crest_threshold_db {
            self.tame_crest_threshold_db = v;
        }
        if let Some(v) = include_silent_tracks {
            self.include_silent_tracks = v;
        }
    }
}

/// Resolves an effective configuration in memory from all five precedence layers.
pub fn resolve_config(
    global: &GlobalConfig,
    setup: Option<&SetupProfile>,
    flavor_profile: Option<&FlavorProfile>,
    sidecar: Option<&SessionSidecar>,
    runtime: &RuntimeOverrides,
) -> Result<ResolvedConfig, ConfigError> {
    global.validate()?;
    if let Some(s) = setup {
        s.validate()?;
    }
    if let Some(fp) = flavor_profile {
        fp.validate()?;
    }
    if let Some(sc) = sidecar {
        sc.validate()?;
    }
    runtime.validate()?;

    let flavor_name = runtime
        .flavor
        .as_deref()
        .or_else(|| sidecar.and_then(|s| s.flavor.as_deref()))
        .unwrap_or(global.defaults.flavor.as_str())
        .to_owned();

    let flavor_engine = match flavor_profile {
        Some(fp) => fp.engine,
        None => FlavorEngine::from_str(&flavor_name)?,
    };

    let setup_name = runtime
        .setup
        .clone()
        .or_else(|| sidecar.and_then(|s| s.setup.clone()))
        .or_else(|| global.defaults.setup.clone());

    let mut macros = global.defaults.macros;
    let mut processing = EffectiveProcessing {
        auto_gain_target_dbfs: global.defaults.auto_gain_target_dbfs,
        auto_trim_mode: global.defaults.auto_trim_mode,
        subsonic_hpf_hz: global.defaults.subsonic_hpf_hz,
        tame_crest_threshold_db: global.defaults.tame_crest_threshold_db,
        include_silent_tracks: global.defaults.include_silent_tracks,
    };
    let mut tracks = BTreeMap::new();
    let mut export = global.export.clone();
    let mut metadata = ResolvedMetadataConfig {
        title: None,
        artist: global.metadata.artist.clone(),
        album: global.metadata.album.clone(),
        bpm: None,
        comment_prefix: global.metadata.comment_prefix.clone(),
        preserve_riff_chunks: global.metadata.preserve_riff_chunks,
    };

    // Tier 3: setup / flavor profiles.
    if let Some(s) = setup {
        processing.apply(
            s.auto_gain_target_dbfs,
            s.auto_trim_mode,
            s.subsonic_hpf_hz,
            s.tame_crest_threshold_db,
            s.include_silent_tracks,
        );
        merge_tracks(&mut tracks, &s.tracks);
    }
    if let Some(fp) = flavor_profile {
        macros.apply_overrides(&fp.macros);
    }

    // Tier 4: session sidecar.
    if let Some(sc) = sidecar {
        macros.apply_overrides(&sc.macros);
        processing.apply(
            sc.auto_gain_target_dbfs,
            sc.auto_trim_mode,
            sc.subsonic_hpf_hz,
            sc.tame_crest_threshold_db,
            sc.include_silent_tracks,
        );
        export.apply_overrides(&sc.export);
        metadata.apply_overrides(&sc.metadata);
        merge_tracks(&mut tracks, &sc.tracks);
    }

    // Tier 5: CLI flags / live GUI state.
    macros.apply_overrides(&runtime.macros);
    processing.apply(
        runtime.auto_gain_target_dbfs,
        runtime.auto_trim_mode,
        runtime.subsonic_hpf_hz,
        runtime.tame_crest_threshold_db,
        runtime.include_silent_tracks,
    );
    export.apply_overrides(&runtime.export);
    metadata.apply_overrides(&runtime.metadata);
    merge_tracks(&mut tracks, &runtime.tracks);

    let resolved = ResolvedConfig {
        flavor_name,
        flavor_engine,
        setup_name,
        macros,
        auto_gain_target_dbfs: processing.auto_gain_target_dbfs,
        auto_trim_mode: processing.auto_trim_mode,
        subsonic_hpf_hz: processing.subsonic_hpf_hz,
        tame_crest_threshold_db: processing.tame_crest_threshold_db,
        include_silent_tracks: processing.include_silent_tracks,
        tracks,
        export,
        metadata,
        ui: global.ui.clone(),
    };
    resolved.validate()?;
    Ok(resolved)
}

impl ConfigStore {
    /// Loads `config.toml` and referenced `setup`/`flavor` profiles, then merges `sidecar` and `runtime`.
    pub fn resolve_effective(
        &self,
        sidecar: Option<&SessionSidecar>,
        runtime: &RuntimeOverrides,
    ) -> Result<ResolvedConfig, ConfigError> {
        if let Some(sc) = sidecar {
            sc.validate()?;
        }
        runtime.validate()?;

        let global = self.load_global()?;

        let setup_name = runtime
            .setup
            .as_deref()
            .or_else(|| sidecar.and_then(|s| s.setup.as_deref()))
            .or(global.defaults.setup.as_deref());
        let setup_profile = match setup_name {
            Some(name) => Some(self.load_setup(name)?),
            None => None,
        };

        let flavor_name = runtime
            .flavor
            .as_deref()
            .or_else(|| sidecar.and_then(|s| s.flavor.as_deref()))
            .unwrap_or(global.defaults.flavor.as_str());
        validate_profile_name(flavor_name)?;

        let flavor_path = self.flavor_path(flavor_name)?;
        let flavor_profile = if flavor_path.exists() {
            Some(self.load_flavor(flavor_name)?)
        } else if FlavorEngine::from_str(flavor_name).is_ok() {
            None
        } else {
            return Err(ConfigError::FlavorNotFound {
                name: flavor_name.to_owned(),
                path: flavor_path,
            });
        };

        resolve_config(
            &global,
            setup_profile.as_ref(),
            flavor_profile.as_ref(),
            sidecar,
            runtime,
        )
    }
}

fn merge_tracks(dst: &mut BTreeMap<usize, ResolvedTrackConfig>, overrides: &[TrackOverride]) {
    for ov in overrides {
        let entry = dst
            .entry(ov.track_index)
            .or_insert_with(|| ResolvedTrackConfig::new(ov.track_index));
        entry.apply_override(ov);
    }
}
