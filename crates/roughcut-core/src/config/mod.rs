//! Configuration schema, TOML persistence, and precedence resolution (`docs/SPECS.md` §5).

pub mod resolve;
pub mod store;
pub mod types;

pub use resolve::resolve_config;
pub use store::{format_cuts_toml, ConfigStore, CONFIG_DIR_ENV};
pub use types::{
    validate_cuts, validate_profile_name, AutoTrimMode, ConfigError, CutDefinition, ExportConfig,
    ExportFormat, ExportOverrides, FlavorEngine, FlavorProfile, GlobalConfig, MacroOverrides,
    MacroSettings, MetadataConfig, MetadataOverrides, OutputDirectoryMode, ProcessingDefaults,
    ResolvedConfig, ResolvedMetadataConfig, ResolvedTrackConfig, RuntimeOverrides, SessionSidecar,
    SetupProfile, TrackOverride, UiConfig, UiMode, VideoAspect, VideoExportConfig,
    VideoExportOverrides, VideoFps, VideoStyle, WavBitDepth, CONFIG_SCHEMA_VERSION,
    MAX_RECENT_SESSIONS,
};

#[cfg(test)]
mod tests;
