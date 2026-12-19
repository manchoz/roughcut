//! In-memory WAV / RF64 decoder and channel-to-stem grouping (`docs/SPECS.md` §2).

use crate::ingest::riff::{self, RiffMetadata, WavHeaderInfo};
use crate::ingest::{
    derive_session_name, probe_tracks_for_channel_count, ChannelGrouping, IngestError,
    IngestOptions, MultitrackSession, MultitrackSource, SessionMetadata, SessionProbe, SourceKind,
    StemChannels, StemTrack, MAX_PREALLOC_FRAMES,
};
use hound::{SampleFormat, WavReader};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Single interleaved WAV / RF64 file source.
#[derive(Debug, Clone)]
pub struct WavSource {
    path: PathBuf,
}

impl WavSource {
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub(crate) fn probe_session(
        &self,
        options: &IngestOptions,
    ) -> Result<SessionProbe, IngestError> {
        let file = File::open(&self.path).map_err(|source| IngestError::Io {
            path: self.path.clone(),
            source,
        })?;
        let mut reader = BufReader::new(file);
        let (hdr, meta) = riff::parse_wav_stream(&mut reader)?;
        let tracks =
            probe_tracks_for_channel_count(usize::from(hdr.num_channels), options.channel_grouping);
        Ok(SessionProbe {
            source_path: self.path.clone(),
            source_kind: SourceKind::WavFile,
            name: derive_session_name(&self.path),
            metadata: session_metadata_from_wav(&hdr, meta, None),
            tracks,
        })
    }

    pub(crate) fn open_stream(
        &self,
        options: &IngestOptions,
    ) -> Result<WavChunkReader, IngestError> {
        WavChunkReader::open(&self.path, options.channel_grouping)
    }
}

/// Random-access streaming reader for interleaved WAV / RF64 files.
pub struct WavChunkReader {
    path: PathBuf,
    reader: BufReader<File>,
    hdr: WavHeaderInfo,
    grouping: ChannelGrouping,
    probe: SessionProbe,
    frame_bytes: usize,
    current_frame: usize,
    raw_buf: Vec<u8>,
}

impl WavChunkReader {
    pub fn open(path: &Path, grouping: ChannelGrouping) -> Result<Self, IngestError> {
        let file = File::open(path).map_err(|source| IngestError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let mut reader = BufReader::new(file);
        let (hdr, meta) = riff::parse_wav_stream(&mut reader)?;
        let num_ch = usize::from(hdr.num_channels).max(1);
        let bytes_per_sample = usize::from(hdr.bit_depth / 8);
        let frame_bytes = num_ch.saturating_mul(bytes_per_sample);
        if frame_bytes == 0 {
            return Err(IngestError::InvalidRiff("zero frame byte size".to_owned()));
        }
        let tracks = probe_tracks_for_channel_count(num_ch, grouping);
        let probe = SessionProbe {
            source_path: path.to_path_buf(),
            source_kind: SourceKind::WavFile,
            name: derive_session_name(path),
            metadata: session_metadata_from_wav(&hdr, meta, None),
            tracks,
        };
        reader
            .seek(SeekFrom::Start(hdr.data_offset))
            .map_err(|e| IngestError::InvalidRiff(format!("seek to WAV data failed: {e}")))?;
        Ok(Self {
            path: path.to_path_buf(),
            reader,
            hdr,
            grouping,
            probe,
            frame_bytes,
            current_frame: 0,
            raw_buf: Vec::new(),
        })
    }
}

impl crate::ingest::stream::MultitrackChunkReader for WavChunkReader {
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
        if max_frames == 0 || self.current_frame >= self.hdr.num_frames {
            return Ok(None);
        }
        let remaining_frames = self.hdr.num_frames - self.current_frame;
        let frames_to_read = max_frames.min(remaining_frames);
        let bytes_to_read = frames_to_read.saturating_mul(self.frame_bytes);
        if self.raw_buf.len() < bytes_to_read {
            self.raw_buf.resize(bytes_to_read, 0);
        }
        let mut filled = 0usize;
        while filled < bytes_to_read {
            match self.reader.read(&mut self.raw_buf[filled..bytes_to_read]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(source) => {
                    return Err(IngestError::Io {
                        path: self.path.clone(),
                        source,
                    });
                }
            }
        }
        let complete_frames = filled / self.frame_bytes;
        if complete_frames == 0 {
            self.current_frame = self.hdr.num_frames;
            return Ok(None);
        }
        let num_ch = usize::from(self.hdr.num_channels).max(1);
        let mut channels: Vec<Vec<f32>> = (0..num_ch)
            .map(|_| Vec::with_capacity(complete_frames))
            .collect();
        deinterleave_pcm_bytes(
            &self.raw_buf[..complete_frames * self.frame_bytes],
            num_ch,
            self.hdr.bit_depth,
            self.hdr.is_float,
            &mut channels,
        )?;
        let start_frame = self.current_frame;
        self.current_frame += complete_frames;
        let tracks = crate::ingest::stream::group_chunk_channels(channels, self.grouping);
        Ok(Some(crate::ingest::stream::AudioChunk {
            start_frame,
            num_frames: complete_frames,
            tracks,
        }))
    }

    fn seek_frame(&mut self, target_frame: usize) -> Result<(), IngestError> {
        let clamped = target_frame.min(self.hdr.num_frames);
        let byte_offset = self
            .hdr
            .data_offset
            .saturating_add((clamped as u64).saturating_mul(self.frame_bytes as u64));
        self.reader
            .seek(SeekFrom::Start(byte_offset))
            .map_err(|source| IngestError::Io {
                path: self.path.clone(),
                source,
            })?;
        self.current_frame = clamped;
        Ok(())
    }
}

impl MultitrackSource for WavSource {
    fn kind(&self) -> SourceKind {
        SourceKind::WavFile
    }

    fn probe(&self) -> Result<SessionMetadata, IngestError> {
        Ok(self.probe_session(&IngestOptions::default())?.metadata)
    }

    fn load(&self, options: &IngestOptions) -> Result<MultitrackSession, IngestError> {
        let (hdr, meta, channels) = decode_wav_file(&self.path)?;
        let session_meta = session_metadata_from_wav(&hdr, meta, None);
        let tracks = group_channels_into_stems(channels, options);
        if tracks.is_empty() {
            return Err(IngestError::EmptySession(self.path.clone()));
        }
        Ok(MultitrackSession {
            source_path: self.path.clone(),
            source_kind: SourceKind::WavFile,
            name: derive_session_name(&self.path),
            metadata: session_meta,
            tracks,
        })
    }
}

/// Converts parsed WAV header and RIFF metadata into `SessionMetadata`.
#[must_use]
pub fn session_metadata_from_wav(
    hdr: &WavHeaderInfo,
    meta: RiffMetadata,
    bpm_detected: Option<f32>,
) -> SessionMetadata {
    SessionMetadata {
        sample_rate: hdr.sample_rate,
        bit_depth: hdr.bit_depth,
        num_frames: hdr.num_frames,
        bpm_acid: meta.bpm_acid,
        bpm_detected,
        bwf: meta.bwf,
        cue_markers: meta.cue_markers,
        raw_riff_chunks: meta.raw_riff_chunks,
    }
}

/// Decodes a WAV or RF64 file on disk directly into planar `Vec<Vec<f32>>` channels.
pub fn decode_wav_file(
    path: &Path,
) -> Result<(WavHeaderInfo, RiffMetadata, Vec<Vec<f32>>), IngestError> {
    let file = File::open(path).map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    decode_wav_reader(BufReader::new(file))
}

/// Decodes any seekable WAV or RF64 byte stream into header, RIFF metadata, and planar `f32` channels.
pub fn decode_wav_reader<R: Read + Seek>(
    mut reader: R,
) -> Result<(WavHeaderInfo, RiffMetadata, Vec<Vec<f32>>), IngestError> {
    let (hdr, meta) = riff::parse_wav_stream(&mut reader)?;

    if !hdr.is_rf64
        && hdr.audio_format != riff::WAVE_FORMAT_EXTENSIBLE
        && hdr.bit_depth <= 32
        && (hdr.is_float && hdr.bit_depth == 32
            || !hdr.is_float && matches!(hdr.bit_depth, 8 | 16 | 24 | 32))
    {
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|e| IngestError::InvalidRiff(e.to_string()))?;
        if let Ok(channels) = decode_via_hound(&mut reader, &hdr) {
            return Ok((hdr, meta, channels));
        }
    }

    let channels = decode_raw_pcm_section(&mut reader, &hdr)?;
    Ok((hdr, meta, channels))
}

fn decode_via_hound<R: Read>(
    reader: &mut R,
    hdr: &WavHeaderInfo,
) -> Result<Vec<Vec<f32>>, IngestError> {
    let wav = WavReader::new(reader).map_err(|e| IngestError::InvalidRiff(e.to_string()))?;
    let spec = wav.spec();
    let num_ch = usize::from(spec.channels).max(1);
    let est_frames = hdr.num_frames.min(MAX_PREALLOC_FRAMES);
    let mut channels: Vec<Vec<f32>> = (0..num_ch)
        .map(|_| Vec::with_capacity(est_frames))
        .collect();

    match (spec.sample_format, spec.bits_per_sample) {
        (SampleFormat::Float, 32) => {
            for (idx, sample) in wav.into_samples::<f32>().enumerate() {
                let val = sample.map_err(|e| IngestError::InvalidRiff(e.to_string()))?;
                channels[idx % num_ch].push(if val.is_finite() { val } else { 0.0 });
            }
        }
        (SampleFormat::Int, bits @ (8 | 16)) => {
            let scale = if bits == 16 {
                1.0_f32 / 32768.0_f32
            } else {
                1.0_f32 / 128.0_f32
            };
            for (idx, sample) in wav.into_samples::<i16>().enumerate() {
                let val = sample.map_err(|e| IngestError::InvalidRiff(e.to_string()))?;
                channels[idx % num_ch].push(f32::from(val) * scale);
            }
        }
        (SampleFormat::Int, bits @ (24 | 32)) => {
            let denom = if bits == 24 {
                8_388_608.0_f64
            } else {
                2_147_483_648.0_f64
            };
            for (idx, sample) in wav.into_samples::<i32>().enumerate() {
                let val = sample.map_err(|e| IngestError::InvalidRiff(e.to_string()))?;
                channels[idx % num_ch].push((f64::from(val) / denom) as f32);
            }
        }
        _ => {
            return Err(IngestError::InvalidRiff(format!(
                "unsupported hound sample format {:?}/{}",
                spec.sample_format, spec.bits_per_sample
            )));
        }
    }
    for ch in &mut channels {
        ch.shrink_to_fit();
    }
    Ok(channels)
}

fn decode_raw_pcm_section<R: Read + Seek>(
    reader: &mut R,
    hdr: &WavHeaderInfo,
) -> Result<Vec<Vec<f32>>, IngestError> {
    let num_ch = usize::from(hdr.num_channels);
    let block_align = usize::from(hdr.block_align);
    let bytes_per_sample = usize::from(hdr.bit_depth / 8);
    if num_ch == 0 || bytes_per_sample == 0 || block_align != num_ch * bytes_per_sample {
        return Err(IngestError::InvalidRiff(
            "invalid WAV frame geometry".to_owned(),
        ));
    }

    reader
        .seek(SeekFrom::Start(hdr.data_offset))
        .map_err(|e| IngestError::InvalidRiff(e.to_string()))?;

    let total_data_bytes = hdr
        .data_size
        .min(hdr.file_size.saturating_sub(hdr.data_offset));
    decode_pcm_stream(
        reader,
        num_ch,
        hdr.bit_depth,
        hdr.is_float,
        hdr.num_frames,
        Some(total_data_bytes),
        |e| IngestError::InvalidRiff(e.to_string()),
    )
}

/// Streams raw interleaved little-endian PCM or IEEE float bytes from `reader` into planar `f32` channels.
pub(crate) fn decode_pcm_stream<R: Read>(
    reader: &mut R,
    num_channels: usize,
    bit_depth: u16,
    is_float: bool,
    est_frames: usize,
    max_bytes: Option<u64>,
    mut map_read_err: impl FnMut(std::io::Error) -> IngestError,
) -> Result<Vec<Vec<f32>>, IngestError> {
    let bytes_per_sample = usize::from(bit_depth / 8);
    if num_channels == 0 || bytes_per_sample == 0 {
        return Err(IngestError::InvalidRiff(
            "invalid PCM stream channel count or bit depth".to_owned(),
        ));
    }
    let frame_bytes = num_channels * bytes_per_sample;
    let prealloc = est_frames.min(MAX_PREALLOC_FRAMES);
    let mut channels: Vec<Vec<f32>> = (0..num_channels)
        .map(|_| Vec::with_capacity(prealloc))
        .collect();

    let buf_len = ((256 * 1024) / frame_bytes).max(1) * frame_bytes;
    let mut buf = vec![0u8; buf_len];
    let mut remaining = max_bytes.unwrap_or(u64::MAX);
    let mut leftover = 0usize;

    while remaining > 0 {
        let cap_avail = buf.len() - leftover;
        let want = if max_bytes.is_some() {
            remaining.min(cap_avail as u64) as usize
        } else {
            cap_avail
        };
        let n = match reader.read(&mut buf[leftover..leftover + want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(map_read_err(e)),
        };
        if max_bytes.is_some() {
            remaining -= n as u64;
        }
        let total = leftover + n;
        let complete_bytes = (total / frame_bytes) * frame_bytes;
        if complete_bytes > 0 {
            deinterleave_pcm_bytes(
                &buf[..complete_bytes],
                num_channels,
                bit_depth,
                is_float,
                &mut channels,
            )?;
        }
        leftover = total - complete_bytes;
        if leftover > 0 {
            buf.copy_within(complete_bytes..total, 0);
        }
    }

    for ch in &mut channels {
        ch.shrink_to_fit();
    }

    Ok(channels)
}

/// De-interleaves raw little-endian PCM or IEEE float bytes directly into planar `f32` channel buffers.
///
/// `raw.len()` is truncated to complete frames (`num_channels * (bit_depth / 8)`).
pub fn deinterleave_pcm_bytes(
    raw: &[u8],
    num_channels: usize,
    bit_depth: u16,
    is_float: bool,
    channels_out: &mut [Vec<f32>],
) -> Result<usize, IngestError> {
    if num_channels == 0 || channels_out.len() != num_channels {
        return Err(IngestError::InvalidRiff(
            "channel output buffer mismatch during de-interleave".to_owned(),
        ));
    }
    let bytes_per_sample = usize::from(bit_depth / 8);
    if bytes_per_sample == 0 {
        return Err(IngestError::InvalidRiff("zero bit depth".to_owned()));
    }
    let frame_bytes = num_channels * bytes_per_sample;
    let num_frames = raw.len() / frame_bytes;
    if num_frames == 0 {
        return Ok(0);
    }

    for ch in channels_out.iter_mut() {
        ch.reserve(num_frames);
    }

    match (is_float, bit_depth) {
        (false, 8) => {
            for frame in raw[..num_frames * frame_bytes].chunks_exact(frame_bytes) {
                for (c, &b) in frame.iter().enumerate() {
                    channels_out[c].push((f32::from(b) - 128.0) / 128.0);
                }
            }
        }
        (false, 16) => {
            const SCALE: f32 = 1.0 / 32768.0;
            for frame in raw[..num_frames * frame_bytes].chunks_exact(frame_bytes) {
                for (c, s) in frame.as_chunks::<2>().0.iter().enumerate() {
                    let v = i16::from_le_bytes(*s);
                    channels_out[c].push(f32::from(v) * SCALE);
                }
            }
        }
        (false, 24) => {
            const SCALE: f64 = 1.0 / 8_388_608.0;
            for frame in raw[..num_frames * frame_bytes].chunks_exact(frame_bytes) {
                for (c, s) in frame.as_chunks::<3>().0.iter().enumerate() {
                    let sign = if (s[2] & 0x80) != 0 { 0xFF } else { 0x00 };
                    let v = i32::from_le_bytes([s[0], s[1], s[2], sign]);
                    channels_out[c].push((f64::from(v) * SCALE) as f32);
                }
            }
        }
        (false, 32) => {
            const SCALE: f64 = 1.0 / 2_147_483_648.0;
            for frame in raw[..num_frames * frame_bytes].chunks_exact(frame_bytes) {
                for (c, s) in frame.as_chunks::<4>().0.iter().enumerate() {
                    let v = i32::from_le_bytes(*s);
                    channels_out[c].push((f64::from(v) * SCALE) as f32);
                }
            }
        }
        (true, 32) => {
            for frame in raw[..num_frames * frame_bytes].chunks_exact(frame_bytes) {
                for (c, s) in frame.as_chunks::<4>().0.iter().enumerate() {
                    let v = f32::from_le_bytes(*s);
                    channels_out[c].push(if v.is_finite() { v } else { 0.0 });
                }
            }
        }
        (true, 64) => {
            for frame in raw[..num_frames * frame_bytes].chunks_exact(frame_bytes) {
                for (c, s) in frame.as_chunks::<8>().0.iter().enumerate() {
                    let v = f64::from_le_bytes(*s);
                    channels_out[c].push(if v.is_finite() { v as f32 } else { 0.0 });
                }
            }
        }
        _ => {
            return Err(IngestError::InvalidRiff(format!(
                "unsupported PCM/float configuration: bit_depth={bit_depth}, is_float={is_float}"
            )));
        }
    }

    Ok(num_frames)
}

/// Groups decoded planar channel buffers into `StemTrack` entries (`StereoPairs` or `IndividualMono`).
#[must_use]
pub fn group_channels_into_stems(
    channels: Vec<Vec<f32>>,
    options: &IngestOptions,
) -> Vec<StemTrack> {
    if channels.is_empty() {
        return Vec::new();
    }

    let mut tracks = Vec::new();
    match options.channel_grouping {
        ChannelGrouping::StereoPairs => {
            let mut iter = channels.into_iter().enumerate();
            let mut track_index = 1usize;
            while let Some((l_idx, left)) = iter.next() {
                if let Some((r_idx, right)) = iter.next() {
                    let audio = StemChannels::Stereo([left, right]);
                    let is_silent = audio.peak_dbfs() <= options.silence_threshold_dbfs;
                    tracks.push(StemTrack {
                        track_index,
                        source_channels: (l_idx + 1, r_idx + 1),
                        name: format!("TRK {:02} (Ch {}-{})", track_index, l_idx + 1, r_idx + 1),
                        audio,
                        is_silent,
                    });
                } else {
                    let audio = StemChannels::Mono(left);
                    let is_silent = audio.peak_dbfs() <= options.silence_threshold_dbfs;
                    tracks.push(StemTrack {
                        track_index,
                        source_channels: (l_idx + 1, l_idx + 1),
                        name: format!("TRK {:02} (Ch {})", track_index, l_idx + 1),
                        audio,
                        is_silent,
                    });
                }
                track_index += 1;
            }
        }
        ChannelGrouping::IndividualMono => {
            for (idx, ch) in channels.into_iter().enumerate() {
                let track_index = idx + 1;
                let audio = StemChannels::Mono(ch);
                let is_silent = audio.peak_dbfs() <= options.silence_threshold_dbfs;
                tracks.push(StemTrack {
                    track_index,
                    source_channels: (track_index, track_index),
                    name: format!("TRK {track_index:02} (Ch {track_index})"),
                    audio,
                    is_silent,
                });
            }
        }
    }

    if !options.include_silent && tracks.iter().any(|t| !t.is_silent) {
        tracks.retain(|t| !t.is_silent);
    }

    tracks
}
