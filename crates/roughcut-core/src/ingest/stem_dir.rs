//! Directory-of-stems ingestion (`*.wav`, `*.flac`) with parallel `rayon` decoding (`docs/SPECS.md` §2).

use crate::ingest::flac;
use crate::ingest::riff::RiffMetadata;
use crate::ingest::wav::decode_wav_file;
use crate::ingest::{
    derive_session_name, IngestError, IngestOptions, MultitrackSession, MultitrackSource,
    SessionMetadata, SessionProbe, SourceKind, StemChannels, StemTrack, TrackProbe,
};
use rayon::prelude::*;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Lockstep random-access streaming reader across a directory of `*.wav`/`*.flac` stems.
pub struct StemDirChunkReader {
    probe: SessionProbe,
    readers: Vec<StemFileReader>,
    total_frames: usize,
    has_unknown_length: bool,
    eof: bool,
    current_frame: usize,
}

enum StemFileReader {
    Wav(Box<crate::ingest::wav::WavChunkReader>),
    Flac(Box<flac::StreamingFlacReader>),
}

impl crate::ingest::stream::MultitrackChunkReader for StemDirChunkReader {
    fn probe(&self) -> &SessionProbe {
        &self.probe
    }

    fn supports_direct_seek(&self) -> bool {
        true
    }

    fn current_frame(&self) -> usize {
        self.current_frame
    }

    fn read_chunk(
        &mut self,
        max_frames: usize,
    ) -> Result<Option<crate::ingest::stream::AudioChunk>, IngestError> {
        if max_frames == 0
            || self.eof
            || (!self.has_unknown_length && self.current_frame >= self.total_frames)
        {
            return Ok(None);
        }
        let start_frame = self.current_frame;
        let want = if self.has_unknown_length {
            max_frames
        } else {
            max_frames.min(self.total_frames - start_frame)
        };
        let mut tracks = Vec::with_capacity(self.readers.len());
        let mut actual_len = 0usize;

        for reader in &mut self.readers {
            match reader {
                StemFileReader::Wav(wav_r) => {
                    let ch_opt = wav_r.read_chunk(want)?;
                    let is_stereo = wav_r.probe().tracks.len() >= 2;
                    if let Some(chunk) = ch_opt {
                        actual_len = actual_len.max(chunk.num_frames);
                        let mut iter = chunk.tracks.into_iter().map(|s| match s {
                            StemChannels::Mono(v) => v,
                            StemChannels::Stereo([l, _]) => l,
                        });
                        if is_stereo {
                            let l = iter.next().unwrap_or_default();
                            let r = iter.next().unwrap_or_default();
                            tracks.push(StemChannels::Stereo([l, r]));
                        } else {
                            let m = iter.next().unwrap_or_default();
                            tracks.push(StemChannels::Mono(m));
                        }
                    } else if is_stereo {
                        tracks.push(StemChannels::Stereo([Vec::new(), Vec::new()]));
                    } else {
                        tracks.push(StemChannels::Mono(Vec::new()));
                    }
                }
                StemFileReader::Flac(flac_r) => {
                    let ch_count = flac_r.channels();
                    let mut bufs: Vec<Vec<f32>> =
                        (0..ch_count).map(|_| Vec::with_capacity(want)).collect();
                    let n = flac_r.read_frames(want, &mut bufs)?;
                    actual_len = actual_len.max(n);
                    if ch_count >= 2 {
                        let r = bufs.remove(1);
                        let l = bufs.remove(0);
                        tracks.push(StemChannels::Stereo([l, r]));
                    } else {
                        let m = bufs.remove(0);
                        tracks.push(StemChannels::Mono(m));
                    }
                }
            }
        }

        if actual_len == 0 {
            self.eof = true;
            self.total_frames = self.current_frame;
            return Ok(None);
        }

        for track in &mut tracks {
            match track {
                StemChannels::Mono(m) => m.resize(actual_len, 0.0),
                StemChannels::Stereo([l, r]) => {
                    l.resize(actual_len, 0.0);
                    r.resize(actual_len, 0.0);
                }
            }
        }

        self.current_frame += actual_len;
        if self.has_unknown_length {
            self.total_frames = self.total_frames.max(self.current_frame);
        }
        Ok(Some(crate::ingest::stream::AudioChunk {
            start_frame,
            num_frames: actual_len,
            tracks,
        }))
    }

    fn seek_frame(&mut self, target_frame: usize) -> Result<(), IngestError> {
        let clamped = if !self.has_unknown_length || self.eof {
            target_frame.min(self.total_frames)
        } else {
            target_frame
        };
        for reader in &mut self.readers {
            match reader {
                StemFileReader::Wav(wav_r) => wav_r.seek_frame(clamped)?,
                StemFileReader::Flac(flac_r) => flac_r.seek_frame(clamped)?,
            }
        }
        self.current_frame = clamped;
        if clamped < self.total_frames || self.has_unknown_length {
            self.eof = false;
        }
        Ok(())
    }
}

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
        let mut next_ch_cursor = 1usize;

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
                    let ch_count = if is_stereo { 2 } else { 1 };
                    let source_channels = (next_ch_cursor, next_ch_cursor + ch_count - 1);
                    next_ch_cursor += ch_count;
                    tracks.push(TrackProbe {
                        track_index,
                        source_channels,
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
                    let ch_count = if is_stereo { 2 } else { 1 };
                    let source_channels = (next_ch_cursor, next_ch_cursor + ch_count - 1);
                    next_ch_cursor += ch_count;
                    tracks.push(TrackProbe {
                        track_index,
                        source_channels,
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

    pub(crate) fn open_stream(
        &self,
        _options: &IngestOptions,
    ) -> Result<StemDirChunkReader, IngestError> {
        let probe = self.probe_session()?;
        let files = self.discover_stem_files()?;
        let mut readers = Vec::with_capacity(files.len());
        let mut total_frames = probe.metadata.num_frames;
        let mut has_unknown_length = false;

        for path in &files {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            match ext.as_deref() {
                Some("wav" | "rf64") => {
                    let r = crate::ingest::wav::WavChunkReader::open(
                        path,
                        crate::ingest::ChannelGrouping::IndividualMono,
                    )?;
                    total_frames = total_frames.max(
                        crate::ingest::stream::MultitrackChunkReader::probe(&r)
                            .metadata
                            .num_frames,
                    );
                    readers.push(StemFileReader::Wav(Box::new(r)));
                }
                Some("flac") => {
                    let r = flac::StreamingFlacReader::open(path)?;
                    if let Some(frames) = r.info().total_samples {
                        total_frames = total_frames.max(frames as usize);
                    } else {
                        has_unknown_length = true;
                    }
                    readers.push(StemFileReader::Flac(Box::new(r)));
                }
                _ => {}
            }
        }
        if readers.is_empty() {
            return Err(IngestError::EmptySession(self.dir.clone()));
        }
        Ok(StemDirChunkReader {
            probe,
            readers,
            total_frames,
            has_unknown_length,
            eof: false,
            current_frame: 0,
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
        Ok(self.probe_session()?.metadata)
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
