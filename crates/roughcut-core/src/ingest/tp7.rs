//! `.tp7/` lossless bundle ingestion (`docs/SPECS.md` §2, `docs/FEASIBILITY.md` §2.2–2.3).

use crate::ingest::flac;
use crate::ingest::riff::{self, RiffMetadata};
use crate::ingest::wav;
use crate::ingest::{
    derive_session_name, BwfMetadata, CueMarker, IngestError, IngestOptions, MultitrackSession,
    MultitrackSource, SessionMetadata, SessionProbe, SourceKind, StemChannels, StemTrack,
    TrackProbe, MAX_ZERO_FILL_FRAMES,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use rayon::prelude::*;
use serde::Deserialize;
use std::fs::File;
use std::io::{BufReader, Cursor};
#[cfg(feature = "native-lzma")]
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_RIFF_SLICE_BYTES: usize = 16 * 1024 * 1024;
const MAX_XZ_PREALLOC_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub(crate) struct Tp7Manifest {
    pub(crate) format_version: u32,
    #[serde(default)]
    pub(crate) backup_format: Option<String>,
    #[serde(default)]
    pub(crate) source_filename: Option<String>,
    pub(crate) sample_rate: u32,
    pub(crate) bit_depth: u16,
    #[serde(default = "default_sample_format")]
    pub(crate) sample_format: String,
    pub(crate) num_channels: u16,
    pub(crate) num_frames: usize,
    #[serde(default)]
    metadata_bpm: Option<f32>,
    #[serde(default)]
    detected_bpm: Option<f32>,
    #[serde(default)]
    bwf: Option<Tp7Bwf>,
    #[serde(default)]
    cue_markers: Vec<Tp7CueMarker>,
    #[serde(default)]
    pub(crate) stereo_pairs: Vec<Tp7StereoPair>,
    #[serde(default)]
    riff_header_b64: String,
    #[serde(default)]
    riff_trailer_b64: String,
}

fn default_sample_format() -> String {
    "pcm".to_owned()
}

#[derive(Debug, Deserialize)]
struct Tp7Bwf {
    #[serde(default)]
    description: String,
    #[serde(default)]
    originator: String,
    #[serde(default)]
    originator_reference: String,
    #[serde(default)]
    origination_date: String,
    #[serde(default)]
    origination_time: String,
    #[serde(default)]
    time_reference_samples: u64,
}

#[derive(Debug, Deserialize)]
struct Tp7CueMarker {
    cue_id: u32,
    sample_offset: u64,
    #[serde(default)]
    time_seconds: f64,
    #[serde(default)]
    label: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Tp7StereoPair {
    pub(crate) pair_index: usize,
    pub(crate) left_channel: usize,
    pub(crate) right_channel: usize,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) has_audio: bool,
    #[serde(default)]
    pub(crate) is_digital_zero: bool,
    #[serde(default)]
    pub(crate) peak_dbfs: Option<f32>,
    #[serde(default)]
    pub(crate) rms_dbfs: Option<f32>,
    #[serde(default)]
    pub(crate) flac_filename: Option<String>,
}

/// `.tp7/` directory bundle source (`manifest.json` v1 + `.flac` / `.wav.xz` stems).
#[derive(Debug, Clone)]
pub struct Tp7BundleSource {
    bundle_dir: PathBuf,
}

impl Tp7BundleSource {
    /// Constructs a `.tp7/` bundle source from either `<session>.tp7/` or `<session>.tp7/manifest.json`.
    pub fn new(path: impl AsRef<Path>) -> Result<Self, IngestError> {
        let p = path.as_ref();
        let bundle_dir = if p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("manifest.json"))
        {
            p.parent()
                .ok_or_else(|| IngestError::UnsupportedSource(p.to_path_buf()))?
                .to_path_buf()
        } else {
            p.to_path_buf()
        };

        if !bundle_dir.join("manifest.json").is_file() {
            return Err(IngestError::InvalidManifest(format!(
                "missing manifest.json inside '{}'",
                bundle_dir.display()
            )));
        }

        Ok(Self { bundle_dir })
    }

    fn load_manifest(&self) -> Result<Tp7Manifest, IngestError> {
        let manifest_path = self.bundle_dir.join("manifest.json");
        let bytes = std::fs::read(&manifest_path).map_err(|source| IngestError::Io {
            path: manifest_path.clone(),
            source,
        })?;
        parse_manifest_json(&bytes)
    }

    pub(crate) fn probe_session(
        &self,
        options: &IngestOptions,
    ) -> Result<SessionProbe, IngestError> {
        let manifest = self.load_manifest()?;
        let metadata = build_session_metadata(&manifest)?;
        let tracks = probe_manifest_tracks(&manifest, options);

        Ok(SessionProbe {
            source_path: self.bundle_dir.clone(),
            source_kind: SourceKind::Tp7Bundle,
            name: manifest_session_name(&manifest, &self.bundle_dir),
            metadata,
            tracks,
        })
    }
}

impl MultitrackSource for Tp7BundleSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Tp7Bundle
    }

    fn probe(&self) -> Result<SessionMetadata, IngestError> {
        let manifest = self.load_manifest()?;
        build_session_metadata(&manifest)
    }

    fn load(&self, options: &IngestOptions) -> Result<MultitrackSession, IngestError> {
        let manifest = self.load_manifest()?;
        let session_meta = build_session_metadata(&manifest)?;
        let canonical_dir = self
            .bundle_dir
            .canonicalize()
            .map_err(|source| IngestError::Io {
                path: self.bundle_dir.clone(),
                source,
            })?;

        let selected_pairs: Vec<&Tp7StereoPair> = manifest
            .stereo_pairs
            .iter()
            .filter(|pair| options.include_silent || (pair.has_audio && is_present_pair(pair)))
            .collect();

        let mut tracks: Vec<StemTrack> = selected_pairs
            .par_iter()
            .map(|pair| decode_pair(&canonical_dir, &manifest, pair, options))
            .collect::<Result<Vec<_>, _>>()?;

        tracks.sort_by_key(|t| t.track_index);

        if tracks.is_empty() {
            return Err(IngestError::EmptySession(self.bundle_dir.clone()));
        }

        let name = manifest_session_name(&manifest, &self.bundle_dir);

        Ok(MultitrackSession {
            source_path: self.bundle_dir.clone(),
            source_kind: SourceKind::Tp7Bundle,
            name,
            metadata: session_meta,
            tracks,
        })
    }
}

pub(crate) fn parse_manifest_json(bytes: &[u8]) -> Result<Tp7Manifest, IngestError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| IngestError::InvalidManifest(format!("manifest is not valid UTF-8: {e}")))?;
    let manifest: Tp7Manifest = serde_json::from_str(text)
        .map_err(|e| IngestError::InvalidManifest(format!("JSON parse error: {e}")))?;
    if manifest.format_version != 1 {
        return Err(IngestError::InvalidManifest(format!(
            "unsupported format_version {}, expected 1",
            manifest.format_version
        )));
    }
    if manifest.sample_rate == 0 || manifest.num_channels == 0 {
        return Err(IngestError::InvalidManifest(
            "manifest sample_rate and num_channels must be > 0".to_owned(),
        ));
    }
    if !matches!(manifest.bit_depth, 16 | 24 | 32) {
        return Err(IngestError::InvalidManifest(format!(
            "unsupported manifest bit_depth {}, expected 16, 24, or 32",
            manifest.bit_depth
        )));
    }
    let max_ch = usize::from(manifest.num_channels);
    for pair in &manifest.stereo_pairs {
        if pair.left_channel == 0
            || pair.left_channel > max_ch
            || pair.right_channel == 0
            || pair.right_channel > max_ch
        {
            return Err(IngestError::InvalidManifest(format!(
                "stereo_pairs entry {} channel indices ({}, {}) out of range 1..={max_ch}",
                pair.pair_index, pair.left_channel, pair.right_channel
            )));
        }
    }
    Ok(manifest)
}

pub(crate) fn is_present_pair(pair: &Tp7StereoPair) -> bool {
    pair.flac_filename
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
}

pub(crate) fn probe_manifest_tracks(
    manifest: &Tp7Manifest,
    options: &IngestOptions,
) -> Vec<TrackProbe> {
    let mut tracks: Vec<TrackProbe> = manifest
        .stereo_pairs
        .iter()
        .filter(|pair| options.include_silent || (pair.has_audio && is_present_pair(pair)))
        .map(|pair| {
            let is_stereo = pair.left_channel != pair.right_channel;
            TrackProbe {
                track_index: pair.pair_index,
                source_channels: (pair.left_channel, pair.right_channel),
                name: pair_track_name(pair, is_stereo),
                is_stereo,
                is_silent: Some(!pair.has_audio || pair.is_digital_zero),
                peak_dbfs: pair.peak_dbfs,
                rms_dbfs: pair.rms_dbfs,
            }
        })
        .collect();
    tracks.sort_by_key(|t| t.track_index);
    tracks
}

pub(crate) fn manifest_session_name(manifest: &Tp7Manifest, bundle_dir: &Path) -> String {
    manifest
        .source_filename
        .as_deref()
        .map(str::trim)
        .and_then(|s| s.rsplit(['/', '\\']).find(|part| !part.is_empty()))
        .filter(|base| !matches!(*base, "." | ".."))
        .and_then(|base| Path::new(base).file_stem())
        .and_then(|st| st.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !matches!(*s, "." | ".."))
        .map(str::to_owned)
        .unwrap_or_else(|| derive_session_name(bundle_dir))
}

pub(crate) fn pair_track_name(pair: &Tp7StereoPair, is_stereo: bool) -> String {
    let default_name = if is_stereo {
        format!(
            "TRK {:02} (Ch {}-{})",
            pair.pair_index, pair.left_channel, pair.right_channel
        )
    } else {
        format!("TRK {:02} (Ch {})", pair.pair_index, pair.left_channel)
    };
    pair.name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or(default_name)
}

pub(crate) fn build_session_metadata(manifest: &Tp7Manifest) -> Result<SessionMetadata, IngestError> {
    let mut riff_meta = RiffMetadata::default();

    if !manifest.riff_header_b64.trim().is_empty() {
        let hdr_bytes = decode_base64_slice("riff_header_b64", &manifest.riff_header_b64)?;
        let (_, hdr_meta) = riff::parse_riff_header_slice(&hdr_bytes)?;
        riff::merge_riff_metadata(&mut riff_meta, hdr_meta);
    }

    if !manifest.riff_trailer_b64.trim().is_empty() {
        let trl_bytes = decode_base64_slice("riff_trailer_b64", &manifest.riff_trailer_b64)?;
        let trl_meta = riff::parse_riff_trailer_slice(&trl_bytes, manifest.sample_rate);
        riff::merge_riff_metadata(&mut riff_meta, trl_meta);
    }

    if riff_meta.bwf.is_none() {
        if let Some(bwf) = &manifest.bwf {
            riff_meta.bwf = Some(BwfMetadata {
                description: bwf.description.clone(),
                originator: bwf.originator.clone(),
                originator_reference: bwf.originator_reference.clone(),
                origination_date: bwf.origination_date.clone(),
                origination_time: bwf.origination_time.clone(),
                time_reference_samples: bwf.time_reference_samples,
                version: 1,
                umid: None,
                coding_history: String::new(),
            });
        }
    }

    if riff_meta.bpm_acid.is_none() {
        riff_meta.bpm_acid = manifest
            .metadata_bpm
            .filter(|b| b.is_finite() && (20.0..=300.0).contains(b));
    }

    if riff_meta.cue_markers.is_empty() && !manifest.cue_markers.is_empty() {
        let sr = manifest.sample_rate.max(1) as f64;
        riff_meta.cue_markers = manifest
            .cue_markers
            .iter()
            .map(|c| CueMarker {
                cue_id: c.cue_id,
                sample_offset: c.sample_offset,
                time_seconds: if c.time_seconds > 0.0 {
                    c.time_seconds
                } else {
                    c.sample_offset as f64 / sr
                },
                label: c.label.clone(),
            })
            .collect();
    }

    Ok(SessionMetadata {
        sample_rate: manifest.sample_rate,
        bit_depth: manifest.bit_depth,
        num_frames: manifest.num_frames,
        bpm_acid: riff_meta.bpm_acid,
        bpm_detected: manifest.detected_bpm,
        bwf: riff_meta.bwf,
        cue_markers: riff_meta.cue_markers,
        raw_riff_chunks: riff_meta.raw_riff_chunks,
    })
}

fn decode_base64_slice(field: &str, encoded: &str) -> Result<Vec<u8>, IngestError> {
    let raw = BASE64_STANDARD
        .decode(encoded.trim())
        .map_err(|e| IngestError::InvalidManifest(format!("invalid base64 in {field}: {e}")))?;
    if raw.len() > MAX_RIFF_SLICE_BYTES {
        return Err(IngestError::InvalidManifest(format!(
            "{field} exceeds maximum size of {MAX_RIFF_SLICE_BYTES} bytes"
        )));
    }
    Ok(raw)
}

/// Validates a manifest stem filename against path traversal and unsafe characters (`backup.py:418`).
pub(crate) fn validate_manifest_filename(raw_filename: &str) -> Result<&str, IngestError> {
    let trimmed = raw_filename.trim();
    if trimmed.is_empty()
        || trimmed != raw_filename
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control())
    {
        return Err(IngestError::UnsafeManifestPath(raw_filename.to_owned()));
    }
    Ok(trimmed)
}

/// Resolves a manifest stem filename strictly within `canonical_bundle_dir` (`backup.py:418`).
fn resolve_safe_stem_path(
    canonical_bundle_dir: &Path,
    raw_filename: &str,
) -> Result<PathBuf, IngestError> {
    let trimmed = validate_manifest_filename(raw_filename)?;

    let joined = canonical_bundle_dir.join(trimmed);
    if !joined.is_file() {
        return Err(IngestError::Io {
            path: joined,
            source: std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("stem payload '{trimmed}' missing from .tp7/ bundle"),
            ),
        });
    }

    let canonical_target = joined.canonicalize().map_err(|source| IngestError::Io {
        path: joined,
        source,
    })?;
    if !canonical_target.starts_with(canonical_bundle_dir) {
        return Err(IngestError::UnsafeManifestPath(raw_filename.to_owned()));
    }
    Ok(canonical_target)
}

pub(crate) fn zero_filled_track(
    manifest: &Tp7Manifest,
    pair: &Tp7StereoPair,
) -> Result<StemTrack, IngestError> {
    let is_odd_mono = pair.right_channel == pair.left_channel;
    let name = pair_track_name(pair, !is_odd_mono);
    let n = manifest.num_frames;
    if n > MAX_ZERO_FILL_FRAMES {
        return Err(IngestError::InvalidManifest(format!(
            "manifest num_frames ({n}) exceeds maximum zero-fill limit ({MAX_ZERO_FILL_FRAMES})"
        )));
    }
    let audio = if is_odd_mono {
        StemChannels::Mono(vec![0.0; n])
    } else {
        StemChannels::Stereo([vec![0.0; n], vec![0.0; n]])
    };
    Ok(StemTrack {
        track_index: pair.pair_index,
        source_channels: (pair.left_channel, pair.right_channel),
        name,
        audio,
        is_silent: true,
    })
}

fn decode_pair(
    canonical_dir: &Path,
    manifest: &Tp7Manifest,
    pair: &Tp7StereoPair,
    options: &IngestOptions,
) -> Result<StemTrack, IngestError> {
    let is_odd_mono = pair.right_channel == pair.left_channel;
    let name = pair_track_name(pair, !is_odd_mono);

    let Some(stem_filename) = pair.flac_filename.as_deref().filter(|s| !s.trim().is_empty())
    else {
        return zero_filled_track(manifest, pair);
    };

    let stem_path = resolve_safe_stem_path(canonical_dir, stem_filename)?;
    let lower = stem_filename.to_ascii_lowercase();

    let (sample_rate, mut channels) = if lower.ends_with(".wav.xz") || lower.ends_with(".xz") {
        decode_wav_xz_in_memory(&stem_path, manifest)?
    } else if lower.ends_with(".flac") {
        let (info, ch) = flac::decode_flac_file(&stem_path)?;
        (info.sample_rate, ch)
    } else if lower.ends_with(".wav") || lower.ends_with(".rf64") {
        let (hdr, _, ch) = wav::decode_wav_file(&stem_path)?;
        (hdr.sample_rate, ch)
    } else {
        return Err(IngestError::InvalidManifest(format!(
            "unsupported stem payload extension '{stem_filename}'"
        )));
    };

    if sample_rate != manifest.sample_rate {
        return Err(IngestError::SampleRateMismatch {
            expected: manifest.sample_rate,
            found: sample_rate,
            path: stem_path,
        });
    }

    if channels.is_empty() {
        return Err(IngestError::InvalidManifest(format!(
            "decoded zero channels from stem '{stem_filename}'"
        )));
    }

    // Odd trailing mono channels in `.tp7/` are stored duplicated across L/R (`backup.py:685`).
    let audio = if is_odd_mono || channels.len() == 1 {
        StemChannels::Mono(channels.remove(0))
    } else {
        let right = channels.remove(1);
        let left = channels.remove(0);
        StemChannels::Stereo([left, right])
    };

    let is_silent = pair.is_digital_zero || audio.peak_dbfs() <= options.silence_threshold_dbfs;
    Ok(StemTrack {
        track_index: pair.pair_index,
        source_channels: (pair.left_channel, pair.right_channel),
        name,
        audio,
        is_silent,
    })
}

fn decode_wav_xz_in_memory(
    xz_path: &Path,
    manifest: &Tp7Manifest,
) -> Result<(u32, Vec<Vec<f32>>), IngestError> {
    let est_bytes = manifest
        .num_frames
        .saturating_mul(2)
        .saturating_mul(usize::from(manifest.bit_depth / 8).max(2))
        .saturating_add(4096)
        .min(MAX_XZ_PREALLOC_BYTES);
    let _ = &manifest.sample_format; // validated in WAV header inside XZ stream

    let file = File::open(xz_path).map_err(|source| IngestError::Io {
        path: xz_path.to_path_buf(),
        source,
    })?;
    #[cfg_attr(feature = "native-lzma", allow(unused_mut))]
    let mut reader = BufReader::new(file);
    let mut wav_bytes = Vec::with_capacity(est_bytes);

    #[cfg(feature = "native-lzma")]
    {
        let mut decoder = xz2::read::XzDecoder::new(reader);
        decoder
            .read_to_end(&mut wav_bytes)
            .map_err(|e| IngestError::LzmaDecode(format!("xz2 decompress failed: {e}")))?;
    }
    #[cfg(not(feature = "native-lzma"))]
    {
        lzma_rs::xz_decompress(&mut reader, &mut wav_bytes)
            .map_err(|e| IngestError::LzmaDecode(format!("lzma-rs decompress failed: {e}")))?;
    }

    let (hdr, _, channels) = wav::decode_wav_reader(Cursor::new(wav_bytes))?;
    Ok((hdr.sample_rate, channels))
}
