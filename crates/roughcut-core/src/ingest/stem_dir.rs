//! Directory-of-stems ingestion (`*.wav`, `*.flac`) with parallel `rayon` decoding (`docs/SPECS.md` §2).

use crate::ingest::flac;
use crate::ingest::riff::RiffMetadata;
use crate::ingest::wav::{self, decode_wav_file};
use crate::ingest::{
    derive_session_name, IngestError, IngestOptions, MultitrackSession, MultitrackSource,
    SessionMetadata, SessionProbe, SourceKind, StemChannels, StemTrack, TrackProbe,
};
use rayon::prelude::*;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Time-aligned stem directory source (`*.wav`, `*.flac`).
#[derive(Debug, Clone)]
pub struct StemDirectorySource {
    dir: PathBuf,
}

impl StemDirectorySource {
    #[must_use]
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
        }
    }

    pub(crate) fn probe_session(&self) -> Result<SessionProbe, IngestError> {
        let files = self.discover_stem_files()?;
        let mut sample_rate = None;
        let mut bit_depth = 24u16;
        let mut max_frames = 0usize;
        let mut merged_meta = RiffMetadata::default();
        let mut tracks = Vec::with_capacity(files.len());

        for (idx, path) in files.iter().enumerate() {
            let track_index = idx + 1;
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("stem")
                .to_owned();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            match ext.as_deref() {
                Some("wav" | "rf64") => {
                    let file = std::fs::File::open(path).map_err(|source| IngestError::Io {
                        path: path.clone(),
                        source,
                    })?;
                    let mut reader = std::io::BufReader::new(file);
                    let (hdr, meta) = crate::ingest::riff::parse_wav_stream(&mut reader)?;
                    if let Some(expected) = sample_rate {
                        if hdr.sample_rate != expected {
                            return Err(IngestError::SampleRateMismatch {
                                expected,
                                found: hdr.sample_rate,
                                path: path.clone(),
                            });
                        }
                    } else {
                        sample_rate = Some(hdr.sample_rate);
                        bit_depth = hdr.bit_depth;
                    }
                    max_frames = max_frames.max(hdr.num_frames);
                    if merged_meta.bwf.is_none() {
                        merged_meta.bwf = meta.bwf;
                    }
                    if merged_meta.bpm_acid.is_none() {
                        merged_meta.bpm_acid = meta.bpm_acid;
                    }
                    if merged_meta.cue_markers.is_empty() {
                        merged_meta.cue_markers = meta.cue_markers;
                    }
                    if merged_meta.raw_riff_chunks.is_empty() {
                        merged_meta.raw_riff_chunks = meta.raw_riff_chunks;
                    }
                    let is_stereo = hdr.num_channels >= 2;
                    tracks.push(TrackProbe {
                        track_index,
                        source_channels: if is_stereo { (1, 2) } else { (1, 1) },
                        name,
                        is_stereo,
                        is_silent: None,
                        peak_dbfs: None,
                        rms_dbfs: None,
                    });
                }
                Some("flac") => {
                    let info = flac::read_flac_streaminfo_file(path)?;
                    if let Some(expected) = sample_rate {
                        if info.sample_rate != expected {
                            return Err(IngestError::SampleRateMismatch {
                                expected,
                                found: info.sample_rate,
                                path: path.clone(),
                            });
                        }
                    } else {
                        sample_rate = Some(info.sample_rate);
                        bit_depth = info.bits_per_sample;
                    }
                    if let Some(frames) = info.total_samples {
                        max_frames = max_frames.max(frames as usize);
                    }
                    let is_stereo = info.channels >= 2;
                    tracks.push(TrackProbe {
                        track_index,
                        source_channels: if is_stereo { (1, 2) } else { (1, 1) },
                        name,
                        is_stereo,
                        is_silent: None,
                        peak_dbfs: None,
                        rms_dbfs: None,
                    });
                }
                _ => {}
            }
        }

        Ok(SessionProbe {
            source_path: self.dir.clone(),
            source_kind: SourceKind::StemDirectory,
            name: derive_session_name(&self.dir),
            metadata: SessionMetadata {
                sample_rate: sample_rate.unwrap_or(48_000),
                bit_depth,
                num_frames: max_frames,
                bpm_acid: merged_meta.bpm_acid,
                bpm_detected: None,
                bwf: merged_meta.bwf,
                cue_markers: merged_meta.cue_markers,
                raw_riff_chunks: merged_meta.raw_riff_chunks,
            },
            tracks,
        })
    }

    fn discover_stem_files(&self) -> Result<Vec<PathBuf>, IngestError> {
        let entries = std::fs::read_dir(&self.dir).map_err(|source| IngestError::Io {
            path: self.dir.clone(),
            source,
        })?;
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| IngestError::Io {
                path: self.dir.clone(),
                source,
            })?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let is_hidden = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'));
            if is_hidden {
                continue;
            }
            let is_audio = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "wav" | "rf64" | "flac"));
            if is_audio {
                files.push(path);
            }
        }
        files.sort_by(|a, b| {
            let na = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let nb = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
            natural_cmp(na, nb)
        });
        if files.is_empty() {
            return Err(IngestError::EmptySession(self.dir.clone()));
        }
        Ok(files)
    }
}

impl MultitrackSource for StemDirectorySource {
    fn kind(&self) -> SourceKind {
        SourceKind::StemDirectory
    }

    fn probe(&self) -> Result<SessionMetadata, IngestError> {
        let files = self.discover_stem_files()?;
        let mut sample_rate = None;
        let mut bit_depth = 24u16;
        let mut max_frames = 0usize;
        let mut merged_meta = RiffMetadata::default();

        for path in &files {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            match ext.as_deref() {
                Some("wav" | "rf64") => {
                    let meta = wav::WavSource::new(path).probe()?;
                    if let Some(expected) = sample_rate {
                        if meta.sample_rate != expected {
                            return Err(IngestError::SampleRateMismatch {
                                expected,
                                found: meta.sample_rate,
                                path: path.clone(),
                            });
                        }
                    } else {
                        sample_rate = Some(meta.sample_rate);
                        bit_depth = meta.bit_depth;
                    }
                    max_frames = max_frames.max(meta.num_frames);
                    if merged_meta.bwf.is_none() {
                        merged_meta.bwf = meta.bwf;
                    }
                    if merged_meta.bpm_acid.is_none() {
                        merged_meta.bpm_acid = meta.bpm_acid;
                    }
                    if merged_meta.cue_markers.is_empty() {
                        merged_meta.cue_markers = meta.cue_markers;
                    }
                    if merged_meta.raw_riff_chunks.is_empty() {
                        merged_meta.raw_riff_chunks = meta.raw_riff_chunks;
                    }
                }
                Some("flac") => {
                    let info = flac::read_flac_streaminfo_file(path)?;
                    if let Some(expected) = sample_rate {
                        if info.sample_rate != expected {
                            return Err(IngestError::SampleRateMismatch {
                                expected,
                                found: info.sample_rate,
                                path: path.clone(),
                            });
                        }
                    } else {
                        sample_rate = Some(info.sample_rate);
                        bit_depth = info.bits_per_sample;
                    }
                    if let Some(frames) = info.total_samples {
                        max_frames = max_frames.max(frames as usize);
                    }
                }
                _ => {}
            }
        }

        Ok(SessionMetadata {
            sample_rate: sample_rate.unwrap_or(48_000),
            bit_depth,
            num_frames: max_frames,
            bpm_acid: merged_meta.bpm_acid,
            bpm_detected: None,
            bwf: merged_meta.bwf,
            cue_markers: merged_meta.cue_markers,
            raw_riff_chunks: merged_meta.raw_riff_chunks,
        })
    }

    fn load(&self, options: &IngestOptions) -> Result<MultitrackSession, IngestError> {
        let files = self.discover_stem_files()?;

        let decoded: Vec<DecodedStemFile> = files
            .par_iter()
            .enumerate()
            .map(|(idx, path)| decode_stem_file(idx + 1, path))
            .collect::<Result<Vec<_>, _>>()?;

        let expected_sr = decoded[0].sample_rate;
        let bit_depth = decoded[0].bit_depth;
        let mut max_frames = 0usize;
        let mut merged_meta = RiffMetadata::default();

        for item in &decoded {
            if item.sample_rate != expected_sr {
                return Err(IngestError::SampleRateMismatch {
                    expected: expected_sr,
                    found: item.sample_rate,
                    path: item.path.clone(),
                });
            }
            let item_frames = item.channels.first().map_or(0, Vec::len);
            max_frames = max_frames.max(item_frames);
            if merged_meta.bwf.is_none() {
                merged_meta.bwf = item.meta.bwf.clone();
            }
            if merged_meta.bpm_acid.is_none() {
                merged_meta.bpm_acid = item.meta.bpm_acid;
            }
            if merged_meta.cue_markers.is_empty() && !item.meta.cue_markers.is_empty() {
                merged_meta.cue_markers = item.meta.cue_markers.clone();
            }
            if merged_meta.raw_riff_chunks.is_empty() && !item.meta.raw_riff_chunks.is_empty() {
                merged_meta.raw_riff_chunks = item.meta.raw_riff_chunks.clone();
            }
        }

        let mut tracks = Vec::with_capacity(decoded.len());
        let mut next_ch_cursor = 1usize;

        for mut item in decoded {
            let mut audio = if item.channels.len() >= 2 {
                let right = item.channels.remove(1);
                let left = item.channels.remove(0);
                StemChannels::Stereo([left, right])
            } else {
                StemChannels::Mono(item.channels.remove(0))
            };
            audio.pad_to(max_frames);
            let ch_count = audio.num_channels();
            let source_channels = (next_ch_cursor, next_ch_cursor + ch_count - 1);
            next_ch_cursor += ch_count;
            let is_silent = audio.peak_dbfs() <= options.silence_threshold_dbfs;

            tracks.push(StemTrack {
                track_index: item.track_index,
                source_channels,
                name: item.name,
                audio,
                is_silent,
            });
        }

        if !options.include_silent && tracks.iter().any(|t| !t.is_silent) {
            tracks.retain(|t| !t.is_silent);
        }

        Ok(MultitrackSession {
            source_path: self.dir.clone(),
            source_kind: SourceKind::StemDirectory,
            name: derive_session_name(&self.dir),
            metadata: SessionMetadata {
                sample_rate: expected_sr,
                bit_depth,
                num_frames: max_frames,
                bpm_acid: merged_meta.bpm_acid,
                bpm_detected: None,
                bwf: merged_meta.bwf,
                cue_markers: merged_meta.cue_markers,
                raw_riff_chunks: merged_meta.raw_riff_chunks,
            },
            tracks,
        })
    }
}

struct DecodedStemFile {
    track_index: usize,
    path: PathBuf,
    name: String,
    sample_rate: u32,
    bit_depth: u16,
    meta: RiffMetadata,
    channels: Vec<Vec<f32>>,
}

fn decode_stem_file(track_index: usize, path: &Path) -> Result<DecodedStemFile, IngestError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("stem")
        .to_owned();

    match ext.as_deref() {
        Some("wav" | "rf64") => {
            let (hdr, meta, channels) = decode_wav_file(path)?;
            if channels.is_empty() {
                return Err(IngestError::EmptySession(path.to_path_buf()));
            }
            Ok(DecodedStemFile {
                track_index,
                path: path.to_path_buf(),
                name,
                sample_rate: hdr.sample_rate,
                bit_depth: hdr.bit_depth,
                meta,
                channels,
            })
        }
        Some("flac") => {
            let (info, channels) = flac::decode_flac_file(path)?;
            if channels.is_empty() {
                return Err(IngestError::EmptySession(path.to_path_buf()));
            }
            Ok(DecodedStemFile {
                track_index,
                path: path.to_path_buf(),
                name,
                sample_rate: info.sample_rate,
                bit_depth: info.bits_per_sample,
                meta: RiffMetadata::default(),
                channels,
            })
        }
        _ => Err(IngestError::UnsupportedSource(path.to_path_buf())),
    }
}

/// Natural numeric sort comparator so `stem_2.wav` sorts before `stem_10.wav`.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.as_bytes();
    let mut ib = b.as_bytes();

    while !ia.is_empty() && !ib.is_empty() {
        if ia[0].is_ascii_digit() && ib[0].is_ascii_digit() {
            let na_len = ia.iter().take_while(|c| c.is_ascii_digit()).count();
            let nb_len = ib.iter().take_while(|c| c.is_ascii_digit()).count();
            let na_trim = trim_leading_zeros(&ia[..na_len]);
            let nb_trim = trim_leading_zeros(&ib[..nb_len]);
            match na_trim.len().cmp(&nb_trim.len()) {
                Ordering::Equal => match na_trim.cmp(nb_trim) {
                    Ordering::Equal => match na_len.cmp(&nb_len) {
                        Ordering::Equal => {
                            ia = &ia[na_len..];
                            ib = &ib[nb_len..];
                        }
                        ord => return ord,
                    },
                    ord => return ord,
                },
                ord => return ord,
            }
        } else {
            let ca = ia[0].to_ascii_lowercase();
            let cb = ib[0].to_ascii_lowercase();
            match ca.cmp(&cb) {
                Ordering::Equal => {
                    ia = &ia[1..];
                    ib = &ib[1..];
                }
                ord => return ord,
            }
        }
    }
    ia.len().cmp(&ib.len())
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
    let first_non_zero = digits.iter().position(|&b| b != b'0').unwrap_or(digits.len());
    &digits[first_non_zero..]
}
