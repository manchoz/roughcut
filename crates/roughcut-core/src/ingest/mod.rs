//! Multitrack audio ingestion (`docs/SPECS.md` §2, `docs/FEASIBILITY.md` §2).
//!
//! Supports zero-temp-file decoding of:
//! - Stem directories (`*.wav`, `*.flac`)
//! - Single interleaved multitrack WAV / RF64 files
//! - `.tp7/` lossless bundles (`manifest.json` v1 with `.flac` and `.wav.xz` payloads)
//! - StlipSeven `.mka` Matroska Audio archives (`manifest.json` legacy backups + `session.json` v1..v3 session archives)
//! - Multitrack `.wv` WavPack archives (via vendored `libwavpack` FFI or `wvunpack -r` pipe)

pub(crate) const MAX_PREALLOC_FRAMES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_ZERO_FILL_FRAMES: usize = 250_000_000;

pub mod flac;
pub mod mka;
pub(crate) mod mka_session;
pub mod riff;
pub mod stem_dir;
pub mod stream;
pub mod tp7;
pub mod wav;
pub mod wavpack;

pub use stream::{open_stream, AudioChunk, MultitrackChunkReader};

#[cfg(test)]
mod tests;

use std::env;
use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};

/// Supported multitrack input formats (`docs/SPECS.md` §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    StemDirectory,
    WavFile,
    Tp7Bundle,
    MkaArchive,
    WavPackArchive,
}

impl fmt::Display for SourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StemDirectory => f.write_str("stem-directory"),
            Self::WavFile => f.write_str("wav"),
            Self::Tp7Bundle => f.write_str("tp7-bundle"),
            Self::MkaArchive => f.write_str("mka"),
            Self::WavPackArchive => f.write_str("wavpack"),
        }
    }
}

/// How interleaved multitrack channels (>2 ch) in `.wav` and `.wv` files map onto stems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChannelGrouping {
    /// Pair channels `(1,2), (3,4), ...` into stereo stems, with a trailing odd channel as mono.
    #[default]
    StereoPairs,
    /// Expose every channel as an independent mono stem `(1,1), (2,2), ...`.
    IndividualMono,
}

/// Options controlling multitrack ingestion behavior.
#[derive(Debug, Clone, PartialEq)]
pub struct IngestOptions {
    /// Whether silent tracks are retained / zero-filled instead of omitted (`docs/SPECS.md` §2).
    pub include_silent: bool,
    /// Channel grouping strategy for interleaved >2-channel `.wav` and `.wv` files.
    pub channel_grouping: ChannelGrouping,
    /// Peak threshold in dBFS below or equal to which a stem is considered silent (`-70.0 dBFS`).
    pub silence_threshold_dbfs: f32,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            include_silent: false,
            channel_grouping: ChannelGrouping::StereoPairs,
            silence_threshold_dbfs: -70.0,
        }
    }
}

/// Per-stem planar audio samples in normalized `f32` (`[-1.0, 1.0]` nominal).
#[derive(Debug, Clone, PartialEq)]
pub enum StemChannels {
    Mono(Vec<f32>),
    Stereo([Vec<f32>; 2]),
}

impl StemChannels {
    /// Number of sample frames in this stem.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Mono(ch) => ch.len(),
            Self::Stereo([l, r]) => l.len().min(r.len()),
        }
    }

    /// Returns `true` if this stem contains zero frames.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of audio channels in this stem (`1` for mono, `2` for stereo).
    #[must_use]
    pub const fn num_channels(&self) -> usize {
        match self {
            Self::Mono(_) => 1,
            Self::Stereo(_) => 2,
        }
    }

    /// Linear sample peak across all channels.
    #[must_use]
    pub fn peak_linear(&self) -> f32 {
        match self {
            Self::Mono(ch) => ch.iter().fold(0.0_f32, |acc, &s| acc.max(s.abs())),
            Self::Stereo([l, r]) => l
                .iter()
                .chain(r.iter())
                .fold(0.0_f32, |acc, &s| acc.max(s.abs())),
        }
    }

    /// Sample peak in dBFS (`-inf` if completely silent).
    #[must_use]
    pub fn peak_dbfs(&self) -> f32 {
        let peak = self.peak_linear();
        if peak <= 0.0 {
            f32::NEG_INFINITY
        } else {
            20.0 * peak.log10()
        }
    }

    /// Zero-pads channel vectors up to `num_frames`.
    pub fn pad_to(&mut self, num_frames: usize) {
        match self {
            Self::Mono(ch) => {
                if ch.len() < num_frames {
                    ch.resize(num_frames, 0.0);
                }
            }
            Self::Stereo([l, r]) => {
                if l.len() < num_frames {
                    l.resize(num_frames, 0.0);
                }
                if r.len() < num_frames {
                    r.resize(num_frames, 0.0);
                }
            }
        }
    }
}

/// A single decoded stem track (`TRK 01..N`) in a multitrack session (`docs/FEASIBILITY.md` §2).
#[derive(Debug, Clone, PartialEq)]
pub struct StemTrack {
    /// 1-based original track index (`TRK 01..N`).
    pub track_index: usize,
    /// 1-based original channel range (e.g., `(1, 2)` or `(5, 5)` for mono).
    pub source_channels: (usize, usize),
    pub name: String,
    pub audio: StemChannels,
    pub is_silent: bool,
}

/// Broadcast Wave Format (`bext`) metadata chunk (EBU Tech 3285).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BwfMetadata {
    pub description: String,
    pub originator: String,
    pub originator_reference: String,
    pub origination_date: String,
    pub origination_time: String,
    pub time_reference_samples: u64,
    pub version: u16,
    pub umid: Option<[u8; 64]>,
    pub coding_history: String,
}

/// WAV `cue ` marker combined with optional `LIST/adtl/labl` label.
#[derive(Debug, Clone, PartialEq)]
pub struct CueMarker {
    pub cue_id: u32,
    pub sample_offset: u64,
    pub time_seconds: f64,
    pub label: String,
}

/// Verbatim RIFF chunk bytes preserved for lossless WAV export (`bext`, `acid`, `cue `, `LIST`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreservedRiffChunk {
    pub id: [u8; 4],
    pub data: Vec<u8>,
}

/// Session-wide technical metadata recovered from `.wav`, `.tp7/`, or `.wv`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionMetadata {
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub num_frames: usize,
    pub bpm_acid: Option<f32>,
    pub bpm_detected: Option<f32>,
    pub bwf: Option<BwfMetadata>,
    pub cue_markers: Vec<CueMarker>,
    pub raw_riff_chunks: Vec<PreservedRiffChunk>,
}

/// Loaded multitrack session ready for two-pass DSP analysis and rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct MultitrackSession {
    pub source_path: PathBuf,
    pub source_kind: SourceKind,
    pub name: String,
    pub metadata: SessionMetadata,
    pub tracks: Vec<StemTrack>,
}

/// Header-only summary of one track discovered without decoding audio frames.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackProbe {
    pub track_index: usize,
    pub source_channels: (usize, usize),
    pub name: String,
    pub is_stereo: bool,
    pub is_silent: Option<bool>,
    pub peak_dbfs: Option<f32>,
    pub rms_dbfs: Option<f32>,
}

/// Header-only session probe result returned by [`probe_session`] without decoding audio samples.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionProbe {
    pub source_path: PathBuf,
    pub source_kind: SourceKind,
    pub name: String,
    pub metadata: SessionMetadata,
    pub tracks: Vec<TrackProbe>,
}

/// Errors returned while detecting, probing, or decoding multitrack sources.
#[derive(Debug)]
pub enum IngestError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    UnsupportedSource(PathBuf),
    InvalidRiff(String),
    InvalidManifest(String),
    InvalidMatroska(String),
    UnsafeManifestPath(String),
    FlacDecode(String),
    LzmaDecode(String),
    WavPackDecode(String),
    WavPackToolMissing,
    SampleRateMismatch {
        expected: u32,
        found: u32,
        path: PathBuf,
    },
    EmptySession(PathBuf),
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "I/O error reading '{}': {source}", path.display())
            }
            Self::UnsupportedSource(path) => {
                write!(f, "unsupported multitrack source '{}'", path.display())
            }
            Self::InvalidRiff(msg) => write!(f, "invalid RIFF/WAV data: {msg}"),
            Self::InvalidManifest(msg) => write!(f, "invalid manifest.json: {msg}"),
            Self::InvalidMatroska(msg) => write!(f, "invalid Matroska (.mka) container: {msg}"),
            Self::UnsafeManifestPath(raw) => {
                write!(f, "unsafe stem filename in manifest.json: '{raw}'")
            }
            Self::FlacDecode(msg) => write!(f, "FLAC decode error: {msg}"),
            Self::LzmaDecode(msg) => write!(f, "LZMA (.wav.xz) decompression error: {msg}"),
            Self::WavPackDecode(msg) => write!(f, "WavPack (.wv) decode error: {msg}"),
            Self::WavPackToolMissing => {
                write!(
                    f,
                    "WavPack archive requires either the 'bundled-wavpack' C build or `wvunpack` on PATH"
                )
            }
            Self::SampleRateMismatch {
                expected,
                found,
                path,
            } => write!(
                f,
                "sample rate mismatch in '{}': expected {expected} Hz, found {found} Hz",
                path.display()
            ),
            Self::EmptySession(path) => {
                write!(f, "no decodable audio tracks found in '{}'", path.display())
            }
        }
    }
}

impl Error for IngestError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Unified zero-temp-file multitrack source abstraction (`docs/SPECS.md` §2).
pub trait MultitrackSource {
    fn kind(&self) -> SourceKind;
    fn probe(&self) -> Result<SessionMetadata, IngestError>;
    fn load(&self, options: &IngestOptions) -> Result<MultitrackSession, IngestError>;
}

/// Concrete dispatcher across all four supported multitrack source formats.
#[derive(Debug, Clone)]
pub enum AudioSource {
    StemDirectory(stem_dir::StemDirectorySource),
    WavFile(wav::WavSource),
    Tp7Bundle(tp7::Tp7BundleSource),
    MkaArchive(mka::MkaSource),
    WavPackArchive(wavpack::WavPackSource),
}

impl MultitrackSource for AudioSource {
    fn kind(&self) -> SourceKind {
        match self {
            Self::StemDirectory(src) => src.kind(),
            Self::WavFile(src) => src.kind(),
            Self::Tp7Bundle(src) => src.kind(),
            Self::MkaArchive(src) => src.kind(),
            Self::WavPackArchive(src) => src.kind(),
        }
    }

    fn probe(&self) -> Result<SessionMetadata, IngestError> {
        match self {
            Self::StemDirectory(src) => src.probe(),
            Self::WavFile(src) => src.probe(),
            Self::Tp7Bundle(src) => src.probe(),
            Self::MkaArchive(src) => src.probe(),
            Self::WavPackArchive(src) => src.probe(),
        }
    }

    fn load(&self, options: &IngestOptions) -> Result<MultitrackSession, IngestError> {
        match self {
            Self::StemDirectory(src) => src.load(options),
            Self::WavFile(src) => src.load(options),
            Self::Tp7Bundle(src) => src.load(options),
            Self::MkaArchive(src) => src.load(options),
            Self::WavPackArchive(src) => src.load(options),
        }
    }
}

/// Detects the source kind for a path (directory, `.tp7/`, `.wav`, or `.wv`).
pub fn detect_source_kind(path: impl AsRef<Path>) -> Result<SourceKind, IngestError> {
    let path = path.as_ref();
    if path.is_dir() {
        if path.join("manifest.json").is_file() {
            return Ok(SourceKind::Tp7Bundle);
        }
        return Ok(SourceKind::StemDirectory);
    }
    if path.is_file() {
        let is_manifest = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("manifest.json"));
        if is_manifest
            && path
                .parent()
                .and_then(|p| p.extension())
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("tp7"))
        {
            return Ok(SourceKind::Tp7Bundle);
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        return match ext.as_deref() {
            Some("mka") => Ok(SourceKind::MkaArchive),
            Some("wv") => Ok(SourceKind::WavPackArchive),
            Some("wav" | "rf64") => Ok(SourceKind::WavFile),
            _ => Err(IngestError::UnsupportedSource(path.to_path_buf())),
        };
    }
    Err(IngestError::UnsupportedSource(path.to_path_buf()))
}

/// Opens any supported multitrack source without writing temporary files.
pub fn open_source(path: impl AsRef<Path>) -> Result<AudioSource, IngestError> {
    let path = path.as_ref();
    match detect_source_kind(path)? {
        SourceKind::Tp7Bundle => Ok(AudioSource::Tp7Bundle(tp7::Tp7BundleSource::new(path)?)),
        SourceKind::MkaArchive => Ok(AudioSource::MkaArchive(mka::MkaSource::new(path))),
        SourceKind::StemDirectory => Ok(AudioSource::StemDirectory(
            stem_dir::StemDirectorySource::new(path),
        )),
        SourceKind::WavFile => Ok(AudioSource::WavFile(wav::WavSource::new(path))),
        SourceKind::WavPackArchive => Ok(AudioSource::WavPackArchive(
            wavpack::WavPackSource::new(path),
        )),
    }
}

/// Detects, probes, and decodes a multitrack session into memory.
pub fn load_session(
    path: impl AsRef<Path>,
    options: &IngestOptions,
) -> Result<MultitrackSession, IngestError> {
    open_source(path)?.load(options)
}

/// Header-only probe returning session metadata and track layout without decoding audio frames.
pub fn probe_session(
    path: impl AsRef<Path>,
    options: &IngestOptions,
) -> Result<SessionProbe, IngestError> {
    match open_source(path)? {
        AudioSource::Tp7Bundle(src) => src.probe_session(options),
        AudioSource::MkaArchive(src) => src.probe_session(options),
        AudioSource::WavFile(src) => src.probe_session(options),
        AudioSource::WavPackArchive(src) => src.probe_session(options),
        AudioSource::StemDirectory(src) => src.probe_session(),
    }
}

pub(crate) fn probe_tracks_for_channel_count(
    num_channels: usize,
    grouping: ChannelGrouping,
) -> Vec<TrackProbe> {
    if num_channels == 0 {
        return Vec::new();
    }
    if num_channels == 1 {
        return vec![TrackProbe {
            track_index: 1,
            source_channels: (1, 1),
            name: "TRK 01 (Ch 1)".to_owned(),
            is_stereo: false,
            is_silent: None,
            peak_dbfs: None,
            rms_dbfs: None,
        }];
    }
    if num_channels == 2 {
        return vec![TrackProbe {
            track_index: 1,
            source_channels: (1, 2),
            name: "TRK 01 (Ch 1-2)".to_owned(),
            is_stereo: true,
            is_silent: None,
            peak_dbfs: None,
            rms_dbfs: None,
        }];
    }

    let mut out = Vec::new();
    match grouping {
        ChannelGrouping::IndividualMono => {
            for ch in 1..=num_channels {
                out.push(TrackProbe {
                    track_index: ch,
                    source_channels: (ch, ch),
                    name: format!("TRK {ch:02} (Ch {ch})"),
                    is_stereo: false,
                    is_silent: None,
                    peak_dbfs: None,
                    rms_dbfs: None,
                });
            }
        }
        ChannelGrouping::StereoPairs => {
            let mut ch = 1usize;
            let mut trk = 1usize;
            while ch <= num_channels {
                if ch < num_channels {
                    out.push(TrackProbe {
                        track_index: trk,
                        source_channels: (ch, ch + 1),
                        name: format!("TRK {trk:02} (Ch {ch}-{})", ch + 1),
                        is_stereo: true,
                        is_silent: None,
                        peak_dbfs: None,
                        rms_dbfs: None,
                    });
                    ch += 2;
                } else {
                    out.push(TrackProbe {
                        track_index: trk,
                        source_channels: (ch, ch),
                        name: format!("TRK {trk:02} (Ch {ch})"),
                        is_stereo: false,
                        is_silent: None,
                        peak_dbfs: None,
                        rms_dbfs: None,
                    });
                    ch += 1;
                }
                trk += 1;
            }
        }
    }
    out
}

/// Derives a human-friendly session name from a source path.
pub(crate) fn derive_session_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .or_else(|| path.file_name())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    stem.unwrap_or("session").to_owned()
}

/// Locates an executable audio helper binary (`wvunpack`, `flac`, etc.) on `PATH` or common prefixes.
pub(crate) fn find_audio_binary(name: &str) -> Option<PathBuf> {
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
            #[cfg(windows)]
            {
                let exe_candidate = dir.join(format!("{name}.exe"));
                if is_executable_file(&exe_candidate) {
                    return Some(exe_candidate);
                }
            }
        }
    }

    for prefix in [
        "/usr/bin",
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/opt/local/bin",
    ] {
        let candidate = Path::new(prefix).join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file()
        && path
            .metadata()
            .is_ok_and(|m| (m.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}
