//! Configuration schema, domain enums, defaults, and validation (`docs/SPECS.md` §5).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

/// Schema version for persisted `config.toml` and `<session>.roughcut.toml` files.
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

/// Maximum number of recent sessions retained in `UiConfig`.
pub const MAX_RECENT_SESSIONS: usize = 5;

/// Errors returned when loading, validating, resolving, or persisting configuration.
#[derive(Debug)]
pub enum ConfigError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    TomlDeserialize {
        path: Option<PathBuf>,
        source: Box<toml::de::Error>,
    },
    TomlSerialize(toml::ser::Error),
    NoConfigDir,
    InvalidProfileName(String),
    SetupNotFound {
        name: String,
        path: PathBuf,
    },
    FlavorNotFound {
        name: String,
        path: PathBuf,
    },
    Validation(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "config I/O error at '{}': {source}", path.display())
            }
            Self::TomlDeserialize {
                path: Some(path),
                source,
            } => {
                write!(f, "failed to parse TOML at '{}': {source}", path.display())
            }
            Self::TomlDeserialize { path: None, source } => {
                write!(f, "failed to parse TOML: {source}")
            }
            Self::TomlSerialize(source) => {
                write!(f, "failed to serialize TOML config: {source}")
            }
            Self::NoConfigDir => {
                write!(f, "unable to determine OS configuration directory")
            }
            Self::InvalidProfileName(name) => {
                write!(
                    f,
                    "invalid profile name '{name}': must be non-empty and free of path separators or traversal"
                )
            }
            Self::SetupNotFound { name, path } => {
                write!(
                    f,
                    "setup profile '{name}' not found at '{}'",
                    path.display()
                )
            }
            Self::FlavorNotFound { name, path } => {
                write!(
                    f,
                    "flavor '{name}' is neither a built-in engine nor a saved preset at '{}'",
                    path.display()
                )
            }
            Self::Validation(msg) => write!(f, "invalid configuration: {msg}"),
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::TomlDeserialize { source, .. } => Some(source.as_ref()),
            Self::TomlSerialize(source) => Some(source),
            _ => None,
        }
    }
}

impl From<toml::ser::Error> for ConfigError {
    fn from(source: toml::ser::Error) -> Self {
        Self::TomlSerialize(source)
    }
}

/// Validates a setup or flavor profile name so it cannot traverse outside its directory.
pub fn validate_profile_name(name: &str) -> Result<(), ConfigError> {
    if name.is_empty()
        || name.trim() != name
        || name.starts_with('.')
        || name.contains("..")
        || name
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control())
    {
        return Err(ConfigError::InvalidProfileName(name.to_owned()));
    }
    Ok(())
}

pub(crate) fn validate_finite_range(
    field: &str,
    value: f32,
    min: f32,
    max: f32,
) -> Result<(), ConfigError> {
    if !value.is_finite() || !(min..=max).contains(&value) {
        return Err(ConfigError::Validation(format!(
            "{field} must be finite and within [{min}, {max}], got {value}"
        )));
    }
    Ok(())
}

fn validate_positive_finite(field: &str, value: f32) -> Result<(), ConfigError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(ConfigError::Validation(format!(
            "{field} must be finite and greater than 0.0, got {value}"
        )));
    }
    Ok(())
}

fn validate_subfolder_name(name: &str) -> Result<(), ConfigError> {
    if name.is_empty()
        || name.trim() != name
        || name == "."
        || name == ".."
        || name.contains("..")
        || name
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control())
    {
        return Err(ConfigError::Validation(format!(
            "export.output_subfolder '{name}' must be a valid single directory name"
        )));
    }
    Ok(())
}

/// Built-in mastering flavor engine archetype (`docs/SPECS.md` §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FlavorEngine {
    /// 1970s portable 15-ips field tape (`swiss-71`).
    #[default]
    Swiss71,
    /// 1960s vacuum tube console & vari-mu (`tube-60`).
    Tube60,
    /// 1970s UK transformer & diode-bridge (`brit-70`).
    Brit70,
    /// 1970s discrete op-amp & high-pass sidechain bus (`us-2520`).
    Us2520,
    /// Modern analog VCA bus & M/S stereo image (`vca-bus`).
    VcaBus,
}

impl FlavorEngine {
    const ALL: [Self; 5] = [
        Self::Swiss71,
        Self::Tube60,
        Self::Brit70,
        Self::Us2520,
        Self::VcaBus,
    ];

    /// All five built-in archetypes in UI order.
    #[must_use]
    pub const fn all() -> [Self; 5] {
        Self::ALL
    }

    /// Canonical kebab-case identifier used in CLI flags, TOML, and presets.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Swiss71 => "swiss-71",
            Self::Tube60 => "tube-60",
            Self::Brit70 => "brit-70",
            Self::Us2520 => "us-2520",
            Self::VcaBus => "vca-bus",
        }
    }

    /// Hardware faceplate label displayed in the UI (`docs/SPECS.md` §6).
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Swiss71 => "SWISS 71",
            Self::Tube60 => "TUBE 60",
            Self::Brit70 => "BRIT 70",
            Self::Us2520 => "US 2520",
            Self::VcaBus => "VCA BUS",
        }
    }

    /// Uppercase bracket tag used in exported filenames (`docs/SPECS.md` §4).
    #[must_use]
    pub const fn filename_tag(self) -> &'static str {
        match self {
            Self::Swiss71 => "SWISS-71",
            Self::Tube60 => "TUBE-60",
            Self::Brit70 => "BRIT-70",
            Self::Us2520 => "US-2520",
            Self::VcaBus => "VCA-BUS",
        }
    }
}

impl fmt::Display for FlavorEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl FromStr for FlavorEngine {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "swiss-71" => Ok(Self::Swiss71),
            "tube-60" => Ok(Self::Tube60),
            "brit-70" => Ok(Self::Brit70),
            "us-2520" => Ok(Self::Us2520),
            "vca-bus" => Ok(Self::VcaBus),
            _ => Err(ConfigError::Validation(format!(
                "unknown flavor engine '{s}'; expected one of: swiss-71, tube-60, brit-70, us-2520, vca-bus"
            ))),
        }
    }
}

/// Master macro knob values (`docs/DSP_MATH.md` §4).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MacroSettings {
    /// Input drive into harmonic/tape/tube/transformer stages (`0.0..=1.0`).
    pub drive: f32,
    /// Bus compression threshold & parallel mix (`0.0..=1.0`).
    pub glue: f32,
    /// Symmetric Baxandall tilt EQ (`-1.0..=1.0`).
    pub tone: f32,
    /// Mid/Side stereo width with 130 Hz LR4 bass-monoing (`0.0..=2.0`).
    pub width: f32,
}

impl Default for MacroSettings {
    fn default() -> Self {
        Self {
            drive: 0.5,
            glue: 0.5,
            tone: 0.0,
            width: 1.0,
        }
    }
}

impl MacroSettings {
    /// Clamps every macro knob to its documented operating bounds.
    #[must_use]
    pub fn clamped(&self) -> Self {
        Self {
            drive: self.drive.clamp(0.0, 1.0),
            glue: self.glue.clamp(0.0, 1.0),
            tone: self.tone.clamp(-1.0, 1.0),
            width: self.width.clamp(0.0, 2.0),
        }
    }

    /// Validates that all macro values are finite and within range.
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_finite_range("macros.drive", self.drive, 0.0, 1.0)?;
        validate_finite_range("macros.glue", self.glue, 0.0, 1.0)?;
        validate_finite_range("macros.tone", self.tone, -1.0, 1.0)?;
        validate_finite_range("macros.width", self.width, 0.0, 2.0)?;
        Ok(())
    }

    /// Applies any present macro overrides onto `self`.
    pub fn apply_overrides(&mut self, overrides: &MacroOverrides) {
        if let Some(drive) = overrides.drive {
            self.drive = drive;
        }
        if let Some(glue) = overrides.glue {
            self.glue = glue;
        }
        if let Some(tone) = overrides.tone {
            self.tone = tone;
        }
        if let Some(width) = overrides.width {
            self.width = width;
        }
    }
}

/// Partial overrides for the four master macro controls.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MacroOverrides {
    pub drive: Option<f32>,
    pub glue: Option<f32>,
    pub tone: Option<f32>,
    pub width: Option<f32>,
}

impl MacroOverrides {
    /// Validates any populated macro override fields.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(drive) = self.drive {
            validate_finite_range("macros.drive", drive, 0.0, 1.0)?;
        }
        if let Some(glue) = self.glue {
            validate_finite_range("macros.glue", glue, 0.0, 1.0)?;
        }
        if let Some(tone) = self.tone {
            validate_finite_range("macros.tone", tone, -1.0, 1.0)?;
        }
        if let Some(width) = self.width {
            validate_finite_range("macros.width", width, 0.0, 2.0)?;
        }
        Ok(())
    }
}

/// Supported export targets (`docs/SPECS.md` §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExportFormat {
    Wav,
    Flac,
    Mp3Hq,
    Mp3Chat,
    Mp3Light,
    Aac,
    Mp4,
}

impl ExportFormat {
    /// Canonical kebab-case CLI/TOML identifier.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::Mp3Hq => "mp3-hq",
            Self::Mp3Chat => "mp3-chat",
            Self::Mp3Light => "mp3-light",
            Self::Aac => "aac",
            Self::Mp4 => "mp4",
        }
    }

    /// Output file extension without leading dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::Mp3Hq | Self::Mp3Chat | Self::Mp3Light => "mp3",
            Self::Aac => "m4a",
            Self::Mp4 => "mp4",
        }
    }

    /// Returns `true` for perceptual lossy targets (`mp3-*`, `aac`, `mp4`).
    #[must_use]
    pub const fn is_lossy(self) -> bool {
        matches!(
            self,
            Self::Mp3Hq | Self::Mp3Chat | Self::Mp3Light | Self::Aac | Self::Mp4
        )
    }

    /// Format-aware True-Peak ceiling in dBTP (`-1.0` lossless, `-1.5` lossy).
    #[must_use]
    pub const fn true_peak_ceiling_dbtp(self) -> f32 {
        if self.is_lossy() {
            -1.5
        } else {
            -1.0
        }
    }

    /// Default silence-trimming policy (`true` for lossy chat exports, `false` for archival lossless).
    #[must_use]
    pub const fn default_trim_silence(self) -> bool {
        self.is_lossy()
    }
}

impl fmt::Display for ExportFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl FromStr for ExportFormat {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "wav" => Ok(Self::Wav),
            "flac" => Ok(Self::Flac),
            "mp3-hq" => Ok(Self::Mp3Hq),
            "mp3-chat" => Ok(Self::Mp3Chat),
            "mp3-light" => Ok(Self::Mp3Light),
            "aac" => Ok(Self::Aac),
            "mp4" => Ok(Self::Mp4),
            _ => Err(ConfigError::Validation(format!(
                "unknown export format '{s}'; expected one of: wav, flac, mp3-hq, mp3-chat, mp3-light, aac, mp4"
            ))),
        }
    }
}

/// Output frame aspect ratio preset for MP4 clip export (`[export.video]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub enum VideoAspect {
    #[default]
    #[serde(rename = "9:16")]
    Vertical9x16,
    #[serde(rename = "1:1")]
    Square1x1,
    #[serde(rename = "16:9")]
    Landscape16x9,
}

impl VideoAspect {
    /// Canonical TOML / CLI identifier.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Vertical9x16 => "9:16",
            Self::Square1x1 => "1:1",
            Self::Landscape16x9 => "16:9",
        }
    }

    /// Full 1080p-class `(width, height)` pixel dimensions.
    #[must_use]
    pub const fn dimensions_1080p(self) -> (u32, u32) {
        match self {
            Self::Vertical9x16 => (1080, 1920),
            Self::Square1x1 => (1080, 1080),
            Self::Landscape16x9 => (1920, 1080),
        }
    }

    /// Downscaled 720p-class `(width, height)` pixel dimensions (used when `--max-size` constrains video bitrate).
    #[must_use]
    pub const fn dimensions_720p(self) -> (u32, u32) {
        match self {
            Self::Vertical9x16 => (720, 1280),
            Self::Square1x1 => (720, 720),
            Self::Landscape16x9 => (1280, 720),
        }
    }
}

impl fmt::Display for VideoAspect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl FromStr for VideoAspect {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "9:16" => Ok(Self::Vertical9x16),
            "1:1" => Ok(Self::Square1x1),
            "16:9" => Ok(Self::Landscape16x9),
            _ => Err(ConfigError::Validation(format!(
                "unknown video aspect '{s}'; expected one of: 9:16, 1:1, 16:9"
            ))),
        }
    }
}

/// Visual signature preset for the MP4 Signal // Telemetry centerpiece (`[export.video]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VideoStyle {
    #[default]
    Auto,
    Ribbon,
    Crt,
    Terrain,
    Goniometer,
    Mirror,
}

impl VideoStyle {
    /// Canonical kebab-case identifier.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ribbon => "ribbon",
            Self::Crt => "crt",
            Self::Terrain => "terrain",
            Self::Goniometer => "goniometer",
            Self::Mirror => "mirror",
        }
    }
}

impl fmt::Display for VideoStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl FromStr for VideoStyle {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "ribbon" => Ok(Self::Ribbon),
            "crt" => Ok(Self::Crt),
            "terrain" => Ok(Self::Terrain),
            "goniometer" => Ok(Self::Goniometer),
            "mirror" => Ok(Self::Mirror),
            _ => Err(ConfigError::Validation(format!(
                "unknown video style '{s}'; expected one of: auto, ribbon, crt, terrain, goniometer, mirror"
            ))),
        }
    }
}

/// Supported constant frame rates for MP4 clip export (`[export.video]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub enum VideoFps {
    #[default]
    Fps30 = 30,
    Fps24 = 24,
}

impl VideoFps {
    /// Numeric frame rate value (`30` or `24`).
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

impl From<VideoFps> for u32 {
    fn from(fps: VideoFps) -> Self {
        fps.as_u32()
    }
}

impl TryFrom<u32> for VideoFps {
    type Error = ConfigError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            30 => Ok(Self::Fps30),
            24 => Ok(Self::Fps24),
            _ => Err(ConfigError::Validation(format!(
                "unsupported video fps {value}; expected 30 or 24"
            ))),
        }
    }
}

impl fmt::Display for VideoFps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_u32())
    }
}

impl FromStr for VideoFps {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parsed: u32 = s.trim().parse().map_err(|_| {
            ConfigError::Validation(format!(
                "invalid video fps '{s}'; expected 30 or 24"
            ))
        })?;
        Self::try_from(parsed)
    }
}

/// Video settings nested under `[export.video]` in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoExportConfig {
    pub aspect: VideoAspect,
    pub style: VideoStyle,
    pub fps: VideoFps,
    /// Overrides the default 90 s clip-duration guardrail when `true`.
    pub allow_long_video: bool,
}

/// Optional `[export.video]` overrides for sidecars and runtime CLI/GUI state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoExportOverrides {
    pub aspect: Option<VideoAspect>,
    pub style: Option<VideoStyle>,
    pub fps: Option<VideoFps>,
    pub allow_long_video: Option<bool>,
}

impl VideoExportOverrides {
    /// Copies non-`None` fields from `other` into `self`.
    pub fn merge(&mut self, other: &Self) {
        if other.aspect.is_some() {
            self.aspect = other.aspect;
        }
        if other.style.is_some() {
            self.style = other.style;
        }
        if other.fps.is_some() {
            self.fps = other.fps;
        }
        if other.allow_long_video.is_some() {
            self.allow_long_video = other.allow_long_video;
        }
    }
}

impl VideoExportConfig {
    /// Applies non-`None` fields from `overrides`.
    pub fn apply_overrides(&mut self, overrides: &VideoExportOverrides) {
        if let Some(aspect) = overrides.aspect {
            self.aspect = aspect;
        }
        if let Some(style) = overrides.style {
            self.style = style;
        }
        if let Some(fps) = overrides.fps {
            self.fps = fps;
        }
        if let Some(allow_long) = overrides.allow_long_video {
            self.allow_long_video = allow_long;
        }
    }
}

/// Bit depth / sample encoding for exported WAV files (`docs/SPECS.md` §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WavBitDepth {
    #[default]
    #[serde(rename = "24-bit")]
    Pcm24,
    #[serde(rename = "32-bit-float")]
    Float32,
}

/// Where rendered files are placed relative to the source session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputDirectoryMode {
    /// Write into `./<output_subfolder>/` (default `./RoughCut/`) inside or next to the source.
    #[default]
    Subfolder,
    /// Write alongside the source file/bundle.
    Alongside,
    /// Write into the explicit `output_dir` path.
    Custom,
}

/// Global user configuration stored in `config.toml` (`docs/SPECS.md` §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalConfig {
    pub version: u32,
    pub defaults: ProcessingDefaults,
    pub export: ExportConfig,
    pub metadata: MetadataConfig,
    pub ui: UiConfig,
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_SCHEMA_VERSION,
            defaults: ProcessingDefaults::default(),
            export: ExportConfig::default(),
            metadata: MetadataConfig::default(),
            ui: UiConfig::default(),
        }
    }
}

impl GlobalConfig {
    /// Validates every section of the global config.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.version != CONFIG_SCHEMA_VERSION {
            return Err(ConfigError::Validation(format!(
                "unsupported config version {}, expected {}",
                self.version, CONFIG_SCHEMA_VERSION
            )));
        }
        self.defaults.validate()?;
        self.export.validate()?;
        self.ui.validate()?;
        Ok(())
    }
}

/// Pass 1 Auto-Trim policy (`docs/adr/0001-input-gain-staging-and-calibration.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoTrimMode {
    /// One shared offset anchored to the loudest non-silent stem (preserves mix balance).
    #[default]
    Linked,
    /// Normalize each non-silent stem independently to `auto_gain_target_dbfs`.
    Independent,
    /// Disable automatic Pass 1 trim (`auto_trim_db = 0.0`).
    Off,
}

impl AutoTrimMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linked => "linked",
            Self::Independent => "independent",
            Self::Off => "off",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Linked => "LINKED",
            Self::Independent => "INDEP",
            Self::Off => "OFF",
        }
    }

    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::Linked, Self::Independent, Self::Off]
    }
}

impl fmt::Display for AutoTrimMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AutoTrimMode {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "linked" => Ok(Self::Linked),
            "independent" | "indep" => Ok(Self::Independent),
            "off" | "none" => Ok(Self::Off),
            other => Err(ConfigError::Validation(format!(
                "unknown auto_trim_mode '{other}': expected 'linked', 'independent', or 'off'"
            ))),
        }
    }
}

/// Default DSP and ingest behavior in `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessingDefaults {
    /// Built-in flavor ID or custom flavor profile name from `flavors/<name>.toml`.
    pub flavor: String,
    /// Optional default hardware setup profile name from `setups/<name>.toml`.
    pub setup: Option<String>,
    /// Auto-gain staging target level (`-18.0 dBFS` nominal).
    pub auto_gain_target_dbfs: f32,
    /// Pass 1 Auto-Trim policy (`linked` default preserves recorded mix balance).
    pub auto_trim_mode: AutoTrimMode,
    /// Master subsonic high-pass cutoff in Hz (`35.0 Hz` nominal).
    pub subsonic_hpf_hz: f32,
    /// Crest factor threshold above which per-channel `TAME` activates automatically (`16.0 dB`).
    pub tame_crest_threshold_db: f32,
    /// Whether silent tracks in `.tp7/` bundles are zero-filled instead of omitted.
    pub include_silent_tracks: bool,
    /// Default macro knob positions.
    pub macros: MacroSettings,
}

impl Default for ProcessingDefaults {
    fn default() -> Self {
        Self {
            flavor: FlavorEngine::default().id().to_owned(),
            setup: None,
            auto_gain_target_dbfs: -18.0,
            auto_trim_mode: AutoTrimMode::default(),
            subsonic_hpf_hz: 35.0,
            tame_crest_threshold_db: 16.0,
            include_silent_tracks: false,
            macros: MacroSettings::default(),
        }
    }
}

impl ProcessingDefaults {
    /// Validates processing defaults against documented operating limits.
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_profile_name(&self.flavor)?;
        if let Some(setup) = &self.setup {
            validate_profile_name(setup)?;
        }
        validate_processing_scalars(
            Some(self.auto_gain_target_dbfs),
            Some(self.subsonic_hpf_hz),
            Some(self.tame_crest_threshold_db),
        )?;
        self.macros.validate()
    }
}

/// Export configuration in `config.toml` and resolved output settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportConfig {
    pub formats: Vec<ExportFormat>,
    pub target_lufs: f32,
    pub lossless_true_peak_dbtp: f32,
    pub lossy_true_peak_dbtp: f32,
    pub wav_bit_depth: WavBitDepth,
    pub output_mode: OutputDirectoryMode,
    pub output_subfolder: String,
    pub output_dir: Option<PathBuf>,
    /// `None` uses format-aware defaults (`true` for lossy, `false` for lossless).
    pub trim_silence: Option<bool>,
    pub silence_threshold_dbfs: f32,
    pub silence_preroll_sec: f32,
    pub silence_fade_ms: f32,
    pub max_size_mb: Option<f32>,
    pub embed_cover_art: bool,
    pub video: VideoExportConfig,
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            formats: vec![ExportFormat::Wav, ExportFormat::Mp3Chat],
            target_lufs: -14.0,
            lossless_true_peak_dbtp: -1.0,
            lossy_true_peak_dbtp: -1.5,
            wav_bit_depth: WavBitDepth::Pcm24,
            output_mode: OutputDirectoryMode::Subfolder,
            output_subfolder: "RoughCut".to_owned(),
            output_dir: None,
            trim_silence: None,
            silence_threshold_dbfs: -55.0,
            silence_preroll_sec: 1.0,
            silence_fade_ms: 100.0,
            max_size_mb: None,
            embed_cover_art: true,
            video: VideoExportConfig::default(),
        }
    }
}

impl ExportConfig {
    /// Returns whether silence trimming should run for `format` (`SPECS.md` §4).
    #[must_use]
    pub fn should_trim_silence(&self, format: ExportFormat) -> bool {
        self.trim_silence
            .unwrap_or_else(|| format.default_trim_silence())
    }

    /// Returns the configured True-Peak ceiling for `format`.
    #[must_use]
    pub fn true_peak_ceiling_for(&self, format: ExportFormat) -> f32 {
        if format.is_lossy() {
            self.lossy_true_peak_dbtp
        } else {
            self.lossless_true_peak_dbtp
        }
    }

    /// Validates field values without enforcing cross-tier completeness on `output_dir`.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.formats.is_empty() {
            return Err(ConfigError::Validation(
                "export.formats must contain at least one target format".to_owned(),
            ));
        }
        validate_finite_range("export.target_lufs", self.target_lufs, -36.0, -5.0)?;
        validate_finite_range(
            "export.lossless_true_peak_dbtp",
            self.lossless_true_peak_dbtp,
            -6.0,
            0.0,
        )?;
        validate_finite_range(
            "export.lossy_true_peak_dbtp",
            self.lossy_true_peak_dbtp,
            -6.0,
            0.0,
        )?;
        validate_subfolder_name(&self.output_subfolder)?;
        if let Some(dir) = &self.output_dir {
            if dir.as_os_str().is_empty() {
                return Err(ConfigError::Validation(
                    "export.output_dir must not be empty".to_owned(),
                ));
            }
        }
        validate_finite_range(
            "export.silence_threshold_dbfs",
            self.silence_threshold_dbfs,
            -90.0,
            -20.0,
        )?;
        validate_finite_range(
            "export.silence_preroll_sec",
            self.silence_preroll_sec,
            0.0,
            10.0,
        )?;
        validate_finite_range("export.silence_fade_ms", self.silence_fade_ms, 0.0, 2000.0)?;
        if let Some(max_mb) = self.max_size_mb {
            validate_positive_finite("export.max_size_mb", max_mb)?;
        }
        Ok(())
    }

    /// Applies overrides from a session sidecar or CLI/GUI layer.
    pub fn apply_overrides(&mut self, overrides: &ExportOverrides) {
        if let Some(formats) = &overrides.formats {
            self.formats = formats.clone();
        }
        if let Some(lufs) = overrides.target_lufs {
            self.target_lufs = lufs;
        }
        if let Some(tp) = overrides.lossless_true_peak_dbtp {
            self.lossless_true_peak_dbtp = tp;
        }
        if let Some(tp) = overrides.lossy_true_peak_dbtp {
            self.lossy_true_peak_dbtp = tp;
        }
        if let Some(depth) = overrides.wav_bit_depth {
            self.wav_bit_depth = depth;
        }
        if let Some(mode) = overrides.output_mode {
            self.output_mode = mode;
        }
        if let Some(subfolder) = &overrides.output_subfolder {
            self.output_subfolder = subfolder.clone();
        }
        if let Some(dir) = &overrides.output_dir {
            self.output_dir = Some(dir.clone());
        }
        if let Some(trim) = overrides.trim_silence {
            self.trim_silence = Some(trim);
        }
        if let Some(max_mb) = overrides.max_size_mb {
            self.max_size_mb = Some(max_mb);
        }
        if let Some(cover) = overrides.embed_cover_art {
            self.embed_cover_art = cover;
        }
        self.video.apply_overrides(&overrides.video);
    }
}

/// Global metadata defaults in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetadataConfig {
    pub artist: Option<String>,
    pub album: Option<String>,
    pub comment_prefix: Option<String>,
    pub preserve_riff_chunks: bool,
}

impl Default for MetadataConfig {
    fn default() -> Self {
        Self {
            artist: None,
            album: None,
            comment_prefix: None,
            preserve_riff_chunks: true,
        }
    }
}

/// Top-level UI operating mode (`PLAYER` low-latency audition mixer vs. `MASTER` finalizing console).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiMode {
    Player,
    #[default]
    Master,
}

/// Persisted UI preferences & MRU session history (`docs/SPECS.md` §5–6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub recent_sessions: Vec<PathBuf>,
    pub stems_drawer_open: bool,
    pub rta_open: bool,
    pub mode: UiMode,
    pub window_width: Option<f32>,
    pub window_height: Option<f32>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            recent_sessions: Vec::new(),
            stems_drawer_open: true,
            rta_open: false,
            mode: UiMode::Master,
            window_width: None,
            window_height: None,
        }
    }
}

impl UiConfig {
    /// Inserts `path` at the front of `recent_sessions`, deduplicating and capping at 5 entries.
    pub fn push_recent_session(&mut self, path: PathBuf) {
        self.recent_sessions.retain(|existing| existing != &path);
        self.recent_sessions.insert(0, path);
        self.recent_sessions.truncate(MAX_RECENT_SESSIONS);
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(w) = self.window_width {
            validate_positive_finite("ui.window_width", w)?;
        }
        if let Some(h) = self.window_height {
            validate_positive_finite("ui.window_height", h)?;
        }
        Ok(())
    }
}

/// Per-track overrides stored as `[[tracks]]` in setup profiles and session sidecars.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackOverride {
    /// 1-based track index (`TRK 01..N`).
    pub track_index: usize,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub trim_db: Option<f32>,
    #[serde(default)]
    pub pan: Option<f32>,
    #[serde(default)]
    pub tame: Option<bool>,
    #[serde(default)]
    pub mute: Option<bool>,
    #[serde(default)]
    pub solo: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polarity_invert: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rumble_cut: Option<bool>,
}

impl TrackOverride {
    /// Constructs a new empty override targeting 1-based `track_index`.
    #[must_use]
    pub fn new(track_index: usize) -> Self {
        Self {
            track_index,
            label: None,
            trim_db: None,
            pan: None,
            tame: None,
            mute: None,
            solo: None,
            polarity_invert: None,
            rumble_cut: None,
        }
    }

    /// Validates 1-based indexing and per-track parameter ranges.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.track_index == 0 {
            return Err(ConfigError::Validation(
                "track_index is 1-based and must be >= 1".to_owned(),
            ));
        }
        if let Some(trim_db) = self.trim_db {
            validate_finite_range(
                &format!("tracks[{}].trim_db", self.track_index),
                trim_db,
                -24.0,
                24.0,
            )?;
        }
        if let Some(pan) = self.pan {
            validate_finite_range(&format!("tracks[{}].pan", self.track_index), pan, -1.0, 1.0)?;
        }
        Ok(())
    }
}

/// Hardware rig channel-map profile stored in `setups/<name>.toml` (`docs/SPECS.md` §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetupProfile {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub auto_gain_target_dbfs: Option<f32>,
    #[serde(default)]
    pub auto_trim_mode: Option<AutoTrimMode>,
    #[serde(default)]
    pub subsonic_hpf_hz: Option<f32>,
    #[serde(default)]
    pub tame_crest_threshold_db: Option<f32>,
    #[serde(default)]
    pub include_silent_tracks: Option<bool>,
    #[serde(default)]
    pub tracks: Vec<TrackOverride>,
}

impl SetupProfile {
    /// Creates a minimal named setup profile.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: None,
            auto_gain_target_dbfs: None,
            auto_trim_mode: None,
            subsonic_hpf_hz: None,
            tame_crest_threshold_db: None,
            include_silent_tracks: None,
            tracks: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_profile_name(&self.name)?;
        validate_processing_scalars(
            self.auto_gain_target_dbfs,
            self.subsonic_hpf_hz,
            self.tame_crest_threshold_db,
        )?;
        validate_tracks(&self.tracks)
    }
}

/// User-saved mastering flavor preset stored in `flavors/<name>.toml` (`docs/SPECS.md` §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlavorProfile {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub engine: FlavorEngine,
    #[serde(flatten, default)]
    pub macros: MacroOverrides,
}

impl FlavorProfile {
    /// Creates a named flavor preset targeting `engine`.
    #[must_use]
    pub fn new(name: impl Into<String>, engine: FlavorEngine) -> Self {
        Self {
            name: name.into(),
            description: None,
            engine,
            macros: MacroOverrides::default(),
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_profile_name(&self.name)?;
        self.macros.validate()
    }
}

/// Optional export field overrides shared by session sidecars and runtime CLI/GUI state.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportOverrides {
    pub formats: Option<Vec<ExportFormat>>,
    pub target_lufs: Option<f32>,
    pub lossless_true_peak_dbtp: Option<f32>,
    pub lossy_true_peak_dbtp: Option<f32>,
    pub wav_bit_depth: Option<WavBitDepth>,
    pub output_mode: Option<OutputDirectoryMode>,
    pub output_subfolder: Option<String>,
    pub output_dir: Option<PathBuf>,
    pub trim_silence: Option<bool>,
    pub max_size_mb: Option<f32>,
    pub embed_cover_art: Option<bool>,
    pub video: VideoExportOverrides,
}

impl ExportOverrides {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(formats) = &self.formats {
            if formats.is_empty() {
                return Err(ConfigError::Validation(
                    "export.formats override must contain at least one format".to_owned(),
                ));
            }
        }
        if let Some(lufs) = self.target_lufs {
            validate_finite_range("export.target_lufs", lufs, -36.0, -5.0)?;
        }
        if let Some(tp) = self.lossless_true_peak_dbtp {
            validate_finite_range("export.lossless_true_peak_dbtp", tp, -6.0, 0.0)?;
        }
        if let Some(tp) = self.lossy_true_peak_dbtp {
            validate_finite_range("export.lossy_true_peak_dbtp", tp, -6.0, 0.0)?;
        }
        if let Some(subfolder) = &self.output_subfolder {
            validate_subfolder_name(subfolder)?;
        }
        if let Some(dir) = &self.output_dir {
            if dir.as_os_str().is_empty() {
                return Err(ConfigError::Validation(
                    "export.output_dir override must not be empty".to_owned(),
                ));
            }
        }
        if let Some(max_mb) = self.max_size_mb {
            validate_positive_finite("export.max_size_mb", max_mb)?;
        }
        Ok(())
    }
}

/// Optional metadata overrides shared by session sidecars and runtime CLI/GUI state.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MetadataOverrides {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub bpm: Option<f32>,
    pub comment_prefix: Option<String>,
    pub preserve_riff_chunks: Option<bool>,
}

impl MetadataOverrides {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(bpm) = self.bpm {
            validate_finite_range("metadata.bpm", bpm, 20.0, 300.0)?;
        }
        Ok(())
    }
}

fn default_true() -> bool {
    true
}

/// Named `[start_sec, end_sec]` Cut persisted in `<session>.roughcut.toml` under `[[cuts]]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CutDefinition {
    pub title: String,
    pub start_sec: f64,
    pub end_sec: f64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_in_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_out_ms: Option<f32>,
}

impl CutDefinition {
    /// Creates an enabled [`CutDefinition`] with default edge fades.
    #[must_use]
    pub fn new(title: impl Into<String>, start_sec: f64, end_sec: f64) -> Self {
        Self {
            title: title.into(),
            start_sec,
            end_sec,
            enabled: true,
            fade_in_ms: None,
            fade_out_ms: None,
        }
    }

    /// Validates timestamps and optional fade durations for a single Cut.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.title.trim().is_empty() {
            return Err(ConfigError::Validation(
                "cut title cannot be empty".to_owned(),
            ));
        }
        if !self.start_sec.is_finite() || self.start_sec < 0.0 {
            return Err(ConfigError::Validation(format!(
                "cut '{}' has invalid start_sec '{}': must be finite and >= 0",
                self.title, self.start_sec
            )));
        }
        if !self.end_sec.is_finite() || self.end_sec < 0.0 {
            return Err(ConfigError::Validation(format!(
                "cut '{}' has invalid end_sec '{}': must be finite and >= 0",
                self.title, self.end_sec
            )));
        }
        if self.end_sec <= self.start_sec {
            return Err(ConfigError::Validation(format!(
                "cut '{}' has end_sec ({:.3}s) <= start_sec ({:.3}s)",
                self.title, self.end_sec, self.start_sec
            )));
        }
        if let Some(fade_in_ms) = self.fade_in_ms {
            if !fade_in_ms.is_finite() || fade_in_ms < 0.0 {
                return Err(ConfigError::Validation(format!(
                    "cut '{}' has invalid fade_in_ms '{fade_in_ms}': must be finite and >= 0",
                    self.title
                )));
            }
        }
        if let Some(fade_out_ms) = self.fade_out_ms {
            if !fade_out_ms.is_finite() || fade_out_ms < 0.0 {
                return Err(ConfigError::Validation(format!(
                    "cut '{}' has invalid fade_out_ms '{fade_out_ms}': must be finite and >= 0",
                    self.title
                )));
            }
        }
        Ok(())
    }

    /// Canonically orders Cuts by `start_sec` ascending, tie-breaking by `end_sec` ascending.
    pub fn sort_canonical(cuts: &mut [Self]) {
        cuts.sort_by(|a, b| {
            a.start_sec
                .total_cmp(&b.start_sec)
                .then_with(|| a.end_sec.total_cmp(&b.end_sec))
        });
    }
}

/// Validates a slice of [`CutDefinition`] entries.
pub fn validate_cuts(cuts: &[CutDefinition]) -> Result<(), ConfigError> {
    for cut in cuts {
        cut.validate()?;
    }
    Ok(())
}

/// Per-session overrides stored in `<session>.roughcut.toml` (`docs/SPECS.md` §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionSidecar {
    pub version: u32,
    pub setup: Option<String>,
    pub flavor: Option<String>,
    pub macros: MacroOverrides,
    pub auto_gain_target_dbfs: Option<f32>,
    pub auto_trim_mode: Option<AutoTrimMode>,
    pub subsonic_hpf_hz: Option<f32>,
    pub tame_crest_threshold_db: Option<f32>,
    pub include_silent_tracks: Option<bool>,
    pub export: ExportOverrides,
    pub metadata: MetadataOverrides,
    pub tracks: Vec<TrackOverride>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cuts: Vec<CutDefinition>,
}

impl Default for SessionSidecar {
    fn default() -> Self {
        Self {
            version: CONFIG_SCHEMA_VERSION,
            setup: None,
            flavor: None,
            macros: MacroOverrides::default(),
            auto_gain_target_dbfs: None,
            auto_trim_mode: None,
            subsonic_hpf_hz: None,
            tame_crest_threshold_db: None,
            include_silent_tracks: None,
            export: ExportOverrides::default(),
            metadata: MetadataOverrides::default(),
            tracks: Vec::new(),
            cuts: Vec::new(),
        }
    }
}

impl SessionSidecar {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.version != CONFIG_SCHEMA_VERSION {
            return Err(ConfigError::Validation(format!(
                "unsupported sidecar version {}, expected {}",
                self.version, CONFIG_SCHEMA_VERSION
            )));
        }
        if let Some(setup) = &self.setup {
            validate_profile_name(setup)?;
        }
        if let Some(flavor) = &self.flavor {
            validate_profile_name(flavor)?;
        }
        self.macros.validate()?;
        validate_processing_scalars(
            self.auto_gain_target_dbfs,
            self.subsonic_hpf_hz,
            self.tame_crest_threshold_db,
        )?;
        self.export.validate()?;
        self.metadata.validate()?;
        validate_tracks(&self.tracks)?;
        validate_cuts(&self.cuts)
    }

    /// Returns a canonically ordered copy of `self.cuts` (`start_sec` asc, tie-break `end_sec` asc).
    #[must_use]
    pub fn canonical_cuts(&self) -> Vec<CutDefinition> {
        let mut cuts = self.cuts.clone();
        CutDefinition::sort_canonical(&mut cuts);
        cuts
    }
}

/// Highest-precedence runtime overrides from CLI flags or live GUI state.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RuntimeOverrides {
    pub setup: Option<String>,
    pub flavor: Option<String>,
    pub macros: MacroOverrides,
    pub auto_gain_target_dbfs: Option<f32>,
    pub auto_trim_mode: Option<AutoTrimMode>,
    pub subsonic_hpf_hz: Option<f32>,
    pub tame_crest_threshold_db: Option<f32>,
    pub include_silent_tracks: Option<bool>,
    pub export: ExportOverrides,
    pub metadata: MetadataOverrides,
    pub tracks: Vec<TrackOverride>,
}

impl RuntimeOverrides {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(setup) = &self.setup {
            validate_profile_name(setup)?;
        }
        if let Some(flavor) = &self.flavor {
            validate_profile_name(flavor)?;
        }
        self.macros.validate()?;
        validate_processing_scalars(
            self.auto_gain_target_dbfs,
            self.subsonic_hpf_hz,
            self.tame_crest_threshold_db,
        )?;
        self.export.validate()?;
        self.metadata.validate()?;
        validate_tracks(&self.tracks)
    }
}

/// Fully merged per-track configuration keyed by 1-based `track_index`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTrackConfig {
    pub track_index: usize,
    pub label: Option<String>,
    pub trim_db: f32,
    pub pan: f32,
    /// `None` lets Pass 1 auto-peak detection decide (`CF > tame_crest_threshold_db`).
    pub tame: Option<bool>,
    pub mute: bool,
    pub solo: bool,
    pub polarity_invert: bool,
    pub rumble_cut: bool,
}

impl ResolvedTrackConfig {
    #[must_use]
    pub fn new(track_index: usize) -> Self {
        Self {
            track_index,
            label: None,
            trim_db: 0.0,
            pan: 0.0,
            tame: None,
            mute: false,
            solo: false,
            polarity_invert: false,
            rumble_cut: false,
        }
    }

    pub(crate) fn apply_override(&mut self, ov: &TrackOverride) {
        if let Some(label) = &ov.label {
            self.label = Some(label.clone());
        }
        if let Some(trim_db) = ov.trim_db {
            self.trim_db = trim_db;
        }
        if let Some(pan) = ov.pan {
            self.pan = pan;
        }
        if let Some(tame) = ov.tame {
            self.tame = Some(tame);
        }
        if let Some(mute) = ov.mute {
            self.mute = mute;
        }
        if let Some(solo) = ov.solo {
            self.solo = solo;
        }
        if let Some(polarity_invert) = ov.polarity_invert {
            self.polarity_invert = polarity_invert;
        }
        if let Some(rumble_cut) = ov.rumble_cut {
            self.rumble_cut = rumble_cut;
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.track_index == 0 {
            return Err(ConfigError::Validation(
                "track_index is 1-based and must be >= 1".to_owned(),
            ));
        }
        validate_finite_range(
            &format!("tracks[{}].trim_db", self.track_index),
            self.trim_db,
            -24.0,
            24.0,
        )?;
        validate_finite_range(
            &format!("tracks[{}].pan", self.track_index),
            self.pan,
            -1.0,
            1.0,
        )?;
        Ok(())
    }
}

/// Fully merged metadata configuration across global config, sidecar, and runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedMetadataConfig {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub bpm: Option<f32>,
    pub comment_prefix: Option<String>,
    pub preserve_riff_chunks: bool,
}

impl ResolvedMetadataConfig {
    pub fn apply_overrides(&mut self, overrides: &MetadataOverrides) {
        if let Some(title) = &overrides.title {
            self.title = Some(title.clone());
        }
        if let Some(artist) = &overrides.artist {
            self.artist = Some(artist.clone());
        }
        if let Some(album) = &overrides.album {
            self.album = Some(album.clone());
        }
        if let Some(bpm) = overrides.bpm {
            self.bpm = Some(bpm);
        }
        if let Some(comment_prefix) = &overrides.comment_prefix {
            self.comment_prefix = Some(comment_prefix.clone());
        }
        if let Some(preserve) = overrides.preserve_riff_chunks {
            self.preserve_riff_chunks = preserve;
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(bpm) = self.bpm {
            validate_finite_range("metadata.bpm", bpm, 20.0, 300.0)?;
        }
        Ok(())
    }
}

/// Final effective configuration produced after applying the 5-tier precedence chain.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedConfig {
    pub flavor_name: String,
    pub flavor_engine: FlavorEngine,
    pub setup_name: Option<String>,
    pub macros: MacroSettings,
    pub auto_gain_target_dbfs: f32,
    pub auto_trim_mode: AutoTrimMode,
    pub subsonic_hpf_hz: f32,
    pub tame_crest_threshold_db: f32,
    pub include_silent_tracks: bool,
    pub tracks: BTreeMap<usize, ResolvedTrackConfig>,
    pub export: ExportConfig,
    pub metadata: ResolvedMetadataConfig,
    pub ui: UiConfig,
}

impl ResolvedConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_profile_name(&self.flavor_name)?;
        if let Some(setup) = &self.setup_name {
            validate_profile_name(setup)?;
        }
        self.macros.validate()?;
        validate_processing_scalars(
            Some(self.auto_gain_target_dbfs),
            Some(self.subsonic_hpf_hz),
            Some(self.tame_crest_threshold_db),
        )?;
        for track in self.tracks.values() {
            track.validate()?;
        }
        self.export.validate()?;
        if self.export.output_mode == OutputDirectoryMode::Custom
            && self
                .export
                .output_dir
                .as_ref()
                .is_none_or(|p| p.as_os_str().is_empty())
        {
            return Err(ConfigError::Validation(
                "export.output_dir must be set when export.output_mode is 'custom'".to_owned(),
            ));
        }
        self.metadata.validate()?;
        self.ui.validate()?;
        Ok(())
    }
}

fn validate_processing_scalars(
    auto_gain_target_dbfs: Option<f32>,
    subsonic_hpf_hz: Option<f32>,
    tame_crest_threshold_db: Option<f32>,
) -> Result<(), ConfigError> {
    if let Some(target) = auto_gain_target_dbfs {
        validate_finite_range("auto_gain_target_dbfs", target, -48.0, 0.0)?;
    }
    if let Some(hpf) = subsonic_hpf_hz {
        validate_finite_range("subsonic_hpf_hz", hpf, 10.0, 120.0)?;
    }
    if let Some(crest) = tame_crest_threshold_db {
        validate_finite_range("tame_crest_threshold_db", crest, 0.0, 48.0)?;
    }
    Ok(())
}

fn validate_tracks(tracks: &[TrackOverride]) -> Result<(), ConfigError> {
    for track in tracks {
        track.validate()?;
    }
    Ok(())
}
