//! Directory resolution and TOML persistence for `config.toml`, profiles, and sidecars.

use crate::config::types::{
    validate_cuts, validate_profile_name, ConfigError, CutDefinition, FlavorProfile, GlobalConfig,
    SessionSidecar, SetupProfile,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Environment variable overriding the configuration directory (`docs/SPECS.md` §5).
pub const CONFIG_DIR_ENV: &str = "ROUGHCUT_CONFIG_DIR";

/// Persistent store managing `<config_dir>/{config.toml, setups/, flavors/}` and session sidecars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigStore {
    root: PathBuf,
}

impl ConfigStore {
    /// Resolves the configuration root via `--config-dir` -> `ROUGHCUT_CONFIG_DIR` -> OS default.
    pub fn resolve(cli_config_dir: Option<&Path>) -> Result<Self, ConfigError> {
        let env_val = std::env::var_os(CONFIG_DIR_ENV);
        Self::resolve_with_env(cli_config_dir, env_val.as_deref())
    }

    /// Pure precedence resolver for `--config-dir` -> env override -> OS-standard path.
    pub fn resolve_with_env(
        cli_config_dir: Option<&Path>,
        env_config_dir: Option<&OsStr>,
    ) -> Result<Self, ConfigError> {
        if let Some(dir) = cli_config_dir {
            return Ok(Self::from_dir(dir));
        }
        if let Some(env_dir) = env_config_dir.filter(|val| !val.is_empty()) {
            return Ok(Self::from_dir(PathBuf::from(env_dir)));
        }
        let default_dir = default_os_config_dir()?;
        Ok(Self::from_dir(default_dir))
    }

    /// Creates a store rooted at `root` without touching the filesystem.
    #[must_use]
    pub fn from_dir(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root configuration directory path.
    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// Path to `config.toml`.
    #[must_use]
    pub fn config_file_path(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    /// Path to `setups/` directory.
    #[must_use]
    pub fn setups_dir(&self) -> PathBuf {
        self.root.join("setups")
    }

    /// Path to `flavors/` directory.
    #[must_use]
    pub fn flavors_dir(&self) -> PathBuf {
        self.root.join("flavors")
    }

    /// Validated path to `setups/<name>.toml`.
    pub fn setup_path(&self, name: &str) -> Result<PathBuf, ConfigError> {
        validate_profile_name(name)?;
        Ok(self.setups_dir().join(format!("{name}.toml")))
    }

    /// Validated path to `flavors/<name>.toml`.
    pub fn flavor_path(&self, name: &str) -> Result<PathBuf, ConfigError> {
        validate_profile_name(name)?;
        Ok(self.flavors_dir().join(format!("{name}.toml")))
    }

    /// Initializes `<config_dir>`, `setups/`, `flavors/`, and default `config.toml` idempotently.
    ///
    /// Existing files are preserved untouched.
    pub fn init(&self) -> Result<PathBuf, ConfigError> {
        ensure_dir(&self.root)?;
        ensure_dir(&self.setups_dir())?;
        ensure_dir(&self.flavors_dir())?;

        let cfg_path = self.config_file_path();
        if !cfg_path.exists() {
            let defaults = GlobalConfig::default();
            write_toml_file(&cfg_path, &defaults)?;
        }
        Ok(cfg_path)
    }

    /// Loads and validates `config.toml`, returning `GlobalConfig::default()` if absent.
    pub fn load_global(&self) -> Result<GlobalConfig, ConfigError> {
        let path = self.config_file_path();
        match read_toml_optional::<GlobalConfig>(&path)? {
            Some(cfg) => {
                cfg.validate()?;
                Ok(cfg)
            }
            None => Ok(GlobalConfig::default()),
        }
    }

    /// Validates and persists `config.toml`.
    pub fn save_global(&self, config: &GlobalConfig) -> Result<(), ConfigError> {
        config.validate()?;
        ensure_dir(&self.root)?;
        write_toml_file(&self.config_file_path(), config)
    }

    /// Loads and validates `setups/<name>.toml`.
    pub fn load_setup(&self, name: &str) -> Result<SetupProfile, ConfigError> {
        let path = self.setup_path(name)?;
        match read_toml_optional::<SetupProfile>(&path)? {
            Some(profile) => {
                profile.validate()?;
                Ok(profile)
            }
            None => Err(ConfigError::SetupNotFound {
                name: name.to_owned(),
                path,
            }),
        }
    }

    /// Validates and writes `setups/<profile.name>.toml`.
    pub fn save_setup(&self, profile: &SetupProfile) -> Result<PathBuf, ConfigError> {
        profile.validate()?;
        ensure_dir(&self.setups_dir())?;
        let path = self.setup_path(&profile.name)?;
        write_toml_file(&path, profile)?;
        Ok(path)
    }

    /// Lists available setup profile names sorted alphabetically.
    pub fn list_setups(&self) -> Result<Vec<String>, ConfigError> {
        list_toml_stems(&self.setups_dir())
    }

    /// Loads and validates `flavors/<name>.toml`.
    pub fn load_flavor(&self, name: &str) -> Result<FlavorProfile, ConfigError> {
        let path = self.flavor_path(name)?;
        match read_toml_optional::<FlavorProfile>(&path)? {
            Some(profile) => {
                profile.validate()?;
                Ok(profile)
            }
            None => Err(ConfigError::FlavorNotFound {
                name: name.to_owned(),
                path,
            }),
        }
    }

    /// Validates and writes `flavors/<profile.name>.toml`.
    pub fn save_flavor(&self, profile: &FlavorProfile) -> Result<PathBuf, ConfigError> {
        profile.validate()?;
        ensure_dir(&self.flavors_dir())?;
        let path = self.flavor_path(&profile.name)?;
        write_toml_file(&path, profile)?;
        Ok(path)
    }

    /// Lists available flavor preset names sorted alphabetically.
    pub fn list_flavors(&self) -> Result<Vec<String>, ConfigError> {
        list_toml_stems(&self.flavors_dir())
    }

    /// Computes `<session>.roughcut.toml` placed next to the source `.wav`, `.wv`, `.mka`, `.tp7/`, or stem dir.
    #[must_use]
    pub fn sidecar_path_for_source(source: &Path) -> PathBuf {
        let target = normalize_tp7_manifest_path(source);
        let parent = target.parent().unwrap_or_else(|| Path::new(""));
        let stem = session_stem_for_path(target);
        parent.join(format!("{stem}.roughcut.toml"))
    }

    /// Loads and validates an optional session sidecar (`Ok(None)` if not present).
    ///
    /// Any `[[cuts]]` entries are canonically sorted by `start_sec` ascending (`end_sec` tie-break).
    pub fn load_sidecar(path: &Path) -> Result<Option<SessionSidecar>, ConfigError> {
        match read_toml_optional::<SessionSidecar>(path)? {
            Some(mut sidecar) => {
                sidecar.validate()?;
                crate::config::CutDefinition::sort_canonical(&mut sidecar.cuts);
                Ok(Some(sidecar))
            }
            None => Ok(None),
        }
    }

    /// Validates and persists a session sidecar file, canonically ordering any `[[cuts]]`.
    pub fn save_sidecar(path: &Path, sidecar: &SessionSidecar) -> Result<(), ConfigError> {
        sidecar.validate()?;
        let mut to_save = sidecar.clone();
        crate::config::CutDefinition::sort_canonical(&mut to_save.cuts);
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            ensure_dir(parent)?;
        }
        write_toml_file(path, &to_save)
    }
}

fn default_os_config_dir() -> Result<PathBuf, ConfigError> {
    #[cfg(target_os = "macos")]
    {
        // SPECS.md §5 mandates `~/.config/roughcut/` on macOS and Linux.
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|val| !val.is_empty()) {
            return Ok(PathBuf::from(xdg).join("roughcut"));
        }
        let base = directories::BaseDirs::new().ok_or(ConfigError::NoConfigDir)?;
        Ok(base.home_dir().join(".config").join("roughcut"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let dirs =
            directories::ProjectDirs::from("", "", "roughcut").ok_or(ConfigError::NoConfigDir)?;
        Ok(dirs.config_dir().to_path_buf())
    }
}

fn normalize_tp7_manifest_path(source: &Path) -> &Path {
    if source.file_name() == Some(OsStr::new("manifest.json")) {
        if let Some(parent) = source.parent() {
            if has_extension_icase(parent, "tp7") {
                return parent;
            }
        }
    }
    source
}

fn session_stem_for_path(path: &Path) -> String {
    let has_audio_ext = ["tp7", "wv", "wav", "rf64", "flac", "mka"]
        .iter()
        .any(|ext| has_extension_icase(path, ext));

    let raw_stem = if has_audio_ext {
        path.file_stem()
    } else {
        path.file_name()
    };

    raw_stem
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("session")
        .to_owned()
}

fn has_extension_icase(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
}

fn ensure_dir(path: &Path) -> Result<(), ConfigError> {
    fs::create_dir_all(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn read_toml_optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, ConfigError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let parsed = toml::from_str::<T>(&raw).map_err(|source| ConfigError::TomlDeserialize {
        path: Some(path.to_path_buf()),
        source: Box::new(source),
    })?;
    Ok(Some(parsed))
}

/// Formats `cuts` in canonical chronological order as standalone `[[cuts]]` TOML.
pub fn format_cuts_toml(cuts: &[CutDefinition]) -> Result<String, ConfigError> {
    #[derive(Serialize)]
    struct CutsTomlDoc<'a> {
        cuts: &'a [CutDefinition],
    }

    let mut ordered = cuts.to_vec();
    CutDefinition::sort_canonical(&mut ordered);
    validate_cuts(&ordered)?;
    toml::to_string_pretty(&CutsTomlDoc { cuts: &ordered }).map_err(ConfigError::from)
}

fn write_toml_file<T: Serialize>(path: &Path, value: &T) -> Result<(), ConfigError> {
    let serialized = toml::to_string_pretty(value)?;
    fs::write(path, serialized).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn list_toml_stems(dir: &Path) -> Result<Vec<String>, ConfigError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(ConfigError::Io {
                path: dir.to_path_buf(),
                source,
            });
        }
    };

    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| ConfigError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_file() && has_extension_icase(&path, "toml") {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                names.push(stem.to_owned());
            }
        }
    }
    names.sort();
    Ok(names)
}
