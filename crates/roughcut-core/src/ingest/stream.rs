//! Chunked multitrack streaming ingest interface (`docs/PLAN_PLAYER_MODE.md` §1.3).
//!
//! Enables immediate `rtrb` playback startup (`< 250 ms`), progressive waveform scanning,
//! and bounded-RAM `> 15 min` streaming exports without writing temporary files to disk.

use crate::ingest::{
    open_source, AudioSource, IngestError, IngestOptions, MultitrackSession, SessionProbe,
    StemChannels,
};
use std::path::Path;

/// One time-aligned block of decoded multitrack audio frames.
#[derive(Debug, Clone)]
pub struct AudioChunk {
    /// Zero-based session frame index of the first sample in this chunk.
    pub start_frame: usize,
    /// Number of valid frames in this chunk (every track slice is padded/aligned to `num_frames`).
    pub num_frames: usize,
    /// Parallel to [`SessionProbe::tracks`] (active tracks only when `include_silent == false`).
    pub tracks: Vec<StemChannels>,
}

/// Pull-based multitrack chunk reader supporting streaming decode and seeking.
pub trait MultitrackChunkReader: Send {
    /// Header-only session probe matching the tracks returned by [`read_chunk`](Self::read_chunk).
    fn probe(&self) -> &SessionProbe;
    /// Returns `true` for random-access formats (`.wav`/RF64, `.flac`), `false` for sequential pipes (`.wav.xz`, Tier 2 `.wv`).
    fn supports_direct_seek(&self) -> bool;
    /// Zero-based frame index that the next [`read_chunk`](Self::read_chunk) call will start from.
    fn current_frame(&self) -> usize;
    /// Reads up to `max_frames` frames; returns `Ok(None)` at EOF.
    fn read_chunk(&mut self, max_frames: usize) -> Result<Option<AudioChunk>, IngestError>;
    /// Moves the reader to `target_frame` (direct seek or restart-and-skip for sequential formats).
    fn seek_frame(&mut self, target_frame: usize) -> Result<(), IngestError>;
    /// Returns a shared handle when the underlying container was already decoded into memory.
    fn predecoded_session(&self) -> Option<std::sync::Arc<MultitrackSession>> {
        None
    }
}

/// Opens a chunked streaming reader for any supported multitrack source without writing temp files.
pub fn open_stream(
    path: impl AsRef<Path>,
    options: &IngestOptions,
) -> Result<Box<dyn MultitrackChunkReader>, IngestError> {
    let path = path.as_ref();
    match open_source(path)? {
        AudioSource::WavFile(src) => Ok(Box::new(src.open_stream(options)?)),
        AudioSource::StemDirectory(src) => Ok(Box::new(src.open_stream(options)?)),
        AudioSource::Tp7Bundle(src) => Ok(Box::new(src.open_stream(options)?)),
        AudioSource::WavPackArchive(src) => Ok(Box::new(src.open_stream(options)?)),
        AudioSource::MkaArchive(src) => Ok(Box::new(src.open_stream(options)?)),
    }
}

/// Adapter serving an already-decoded [`MultitrackSession`] as a seekable [`MultitrackChunkReader`].
///
/// Used for `.mka` archives so EBML hardening and zero-temp-file decoding stay in a single path.
pub(crate) struct InMemoryChunkReader {
    probe: SessionProbe,
    session: std::sync::Arc<MultitrackSession>,
    total_frames: usize,
    pos: usize,
}

impl InMemoryChunkReader {
    pub(crate) fn from_arc_session(session: std::sync::Arc<MultitrackSession>) -> Self {
        let total_frames = session
            .tracks
            .iter()
            .map(|t| t.audio.len())
            .max()
            .unwrap_or(session.metadata.num_frames);
        let probe_tracks = session
            .tracks
            .iter()
            .map(|t| crate::ingest::TrackProbe {
                track_index: t.track_index,
                source_channels: t.source_channels,
                name: t.name.clone(),
                is_stereo: matches!(t.audio, StemChannels::Stereo(_)),
                is_silent: Some(t.is_silent),
                peak_dbfs: None,
                rms_dbfs: None,
            })
            .collect();
        let probe = SessionProbe {
            source_path: session.source_path.clone(),
            source_kind: session.source_kind,
            name: session.name.clone(),
            metadata: session.metadata.clone(),
            tracks: probe_tracks,
        };
        Self {
            probe,
            session,
            total_frames,
            pos: 0,
        }
    }
}

impl MultitrackChunkReader for InMemoryChunkReader {
    fn probe(&self) -> &SessionProbe {
        &self.probe
    }

    fn supports_direct_seek(&self) -> bool {
        true
    }

    fn current_frame(&self) -> usize {
        self.pos
    }

    fn predecoded_session(&self) -> Option<std::sync::Arc<MultitrackSession>> {
        Some(std::sync::Arc::clone(&self.session))
    }

    fn read_chunk(&mut self, max_frames: usize) -> Result<Option<AudioChunk>, IngestError> {
        if max_frames == 0 || self.pos >= self.total_frames {
            return Ok(None);
        }
        let start = self.pos;
        let end = (start + max_frames).min(self.total_frames);
        let len = end - start;
        let mut out_tracks = Vec::with_capacity(self.session.tracks.len());
        for track in &self.session.tracks {
            match &track.audio {
                StemChannels::Mono(ch) => {
                    let mut buf = vec![0.0_f32; len];
                    if start < ch.len() {
                        let copy_end = end.min(ch.len());
                        let copy_len = copy_end - start;
                        buf[..copy_len].copy_from_slice(&ch[start..copy_end]);
                    }
                    out_tracks.push(StemChannels::Mono(buf));
                }
                StemChannels::Stereo([l, r]) => {
                    let mut bl = vec![0.0_f32; len];
                    let mut br = vec![0.0_f32; len];
                    if start < l.len() {
                        let copy_end = end.min(l.len());
                        let copy_len = copy_end - start;
                        bl[..copy_len].copy_from_slice(&l[start..copy_end]);
                    }
                    if start < r.len() {
                        let copy_end = end.min(r.len());
                        let copy_len = copy_end - start;
                        br[..copy_len].copy_from_slice(&r[start..copy_end]);
                    }
                    out_tracks.push(StemChannels::Stereo([bl, br]));
                }
            }
        }
        self.pos = end;
        Ok(Some(AudioChunk {
            start_frame: start,
            num_frames: len,
            tracks: out_tracks,
        }))
    }

    fn seek_frame(&mut self, target_frame: usize) -> Result<(), IngestError> {
        self.pos = target_frame.min(self.total_frames);
        Ok(())
    }
}

/// Groups planar chunk buffers into `StemChannels` matching `grouping`.
pub(crate) fn group_chunk_channels(
    channels: Vec<Vec<f32>>,
    grouping: crate::ingest::ChannelGrouping,
) -> Vec<StemChannels> {
    let mut out = Vec::new();
    let mut iter = channels.into_iter();
    match grouping {
        crate::ingest::ChannelGrouping::IndividualMono => {
            for ch in iter {
                out.push(StemChannels::Mono(ch));
            }
        }
        crate::ingest::ChannelGrouping::StereoPairs => {
            while let Some(left) = iter.next() {
                if let Some(right) = iter.next() {
                    out.push(StemChannels::Stereo([left, right]));
                } else {
                    out.push(StemChannels::Mono(left));
                }
            }
        }
    }
    out
}

/// Skips `bytes_to_skip` bytes from a non-seekable reader in 64 KB chunks.
pub(crate) fn skip_bytes_streaming<R: std::io::Read>(
    reader: &mut R,
    mut bytes_to_skip: u64,
    mut map_err: impl FnMut(std::io::Error) -> IngestError,
) -> Result<(), IngestError> {
    const SKIP_BUF_LEN: usize = 64 * 1024;
    if bytes_to_skip == 0 {
        return Ok(());
    }
    let mut scratch = [0u8; SKIP_BUF_LEN];
    while bytes_to_skip > 0 {
        let want = (bytes_to_skip as usize).min(SKIP_BUF_LEN);
        match reader.read(&mut scratch[..want]) {
            Ok(0) => break,
            Ok(n) => bytes_to_skip -= n as u64,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(map_err(e)),
        }
    }
    Ok(())
}
