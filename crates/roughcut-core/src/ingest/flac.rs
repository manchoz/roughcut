//! Pure-Rust FLAC decoder with 32-bit PCM wide-accumulator (`i64`) support (`docs/FEASIBILITY.md` §2.1).
//!
//! - Uses `symphonia` (`symphonia-bundle-flac`) for 8..=24-bit FLAC streams.
//! - Inspects the 42-byte `fLaC` + `STREAMINFO` header first; for 32-bit PCM FLAC streams
//!   (`flac --best`, RFC 9639 `bits_per_sample = 32`), routes to an internal `i64`/`i128`
//!   RFC 9639 subframe decoder (with in-memory `flac -d -c` pipe fallback if available).

use crate::ingest::wav::decode_pcm_stream;
use crate::ingest::{find_audio_binary, IngestError, MAX_PREALLOC_FRAMES};
use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use symphonia::core::audio::{AudioBuffer, AudioBufferRef, Signal};
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_FLAC};
use symphonia::core::conv::FromSample;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::codecs::Decoder;
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Parsed metadata from a FLAC `STREAMINFO` header block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlacStreamInfo {
    pub min_block_size: u16,
    pub max_block_size: u16,
    pub sample_rate: u32,
    pub channels: usize,
    pub bits_per_sample: u16,
    pub total_samples: Option<u64>,
}

/// Inspects the first 42+ bytes of a FLAC stream (`fLaC` magic + `STREAMINFO` block).
#[must_use]
pub fn inspect_flac_streaminfo(hdr: &[u8]) -> Option<FlacStreamInfo> {
    if hdr.len() < 26 || &hdr[0..4] != b"fLaC" {
        return None;
    }
    let block_type = hdr[4] & 0x7F;
    let block_len = ((hdr[5] as usize) << 16) | ((hdr[6] as usize) << 8) | (hdr[7] as usize);
    if block_type != 0 || block_len < 34 || hdr.len() < 42 {
        // Fallback when only 26 bytes were supplied: still parse up to bps if len >= 22
        if block_type != 0 || hdr.len() < 22 {
            return None;
        }
    }

    let min_block_size = u16::from_be_bytes([hdr[8], hdr[9]]);
    let max_block_size = u16::from_be_bytes([hdr[10], hdr[11]]);
    let sample_rate =
        ((u32::from(hdr[18])) << 12) | ((u32::from(hdr[19])) << 4) | (u32::from(hdr[20]) >> 4);
    let channels = usize::from((hdr[20] >> 1) & 0x07) + 1;
    let bits_per_sample = u16::from(((hdr[20] & 0x01) << 4) | (hdr[21] >> 4)) + 1;

    let total_samples = if hdr.len() >= 26 {
        let raw = ((u64::from(hdr[21] & 0x0F)) << 32)
            | ((u64::from(hdr[22])) << 24)
            | ((u64::from(hdr[23])) << 16)
            | ((u64::from(hdr[24])) << 8)
            | u64::from(hdr[25]);
        if raw == 0 {
            None
        } else {
            Some(raw)
        }
    } else {
        None
    };

    Some(FlacStreamInfo {
        min_block_size,
        max_block_size,
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
    })
}

/// Reads up to 42 header bytes from `path` and parses the FLAC `STREAMINFO` block.
pub fn read_flac_streaminfo_file(path: &Path) -> Result<FlacStreamInfo, IngestError> {
    let mut file = File::open(path).map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut hdr = [0u8; 42];
    let mut read_total = 0usize;
    while read_total < hdr.len() {
        match file.read(&mut hdr[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(source) => {
                return Err(IngestError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    }
    inspect_flac_streaminfo(&hdr[..read_total]).ok_or_else(|| {
        IngestError::FlacDecode(format!("invalid FLAC header in '{}'", path.display()))
    })
}

/// Decodes a FLAC file on disk directly into planar `f32` channels without writing temp files.
pub fn decode_flac_file(path: &Path) -> Result<(FlacStreamInfo, Vec<Vec<f32>>), IngestError> {
    let info = read_flac_streaminfo_file(path)?;

    if info.bits_per_sample <= 24 {
        let reopen = File::open(path).map_err(|source| IngestError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        return decode_via_symphonia(Box::new(reopen), info);
    }

    let bytes = std::fs::read(path).map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    decode_32bit_flac_bytes(&bytes, info)
}

/// Decodes an in-memory FLAC buffer directly into planar `f32` channels.
pub fn decode_flac_bytes(bytes: &[u8]) -> Result<(FlacStreamInfo, Vec<Vec<f32>>), IngestError> {
    let info = inspect_flac_streaminfo(bytes)
        .ok_or_else(|| IngestError::FlacDecode("missing or truncated FLAC STREAMINFO".to_owned()))?;
    if info.bits_per_sample <= 24 {
        let owned = bytes.to_vec();
        return decode_via_symphonia(Box::new(Cursor::new(owned)), info);
    }
    decode_32bit_flac_bytes(bytes, info)
}

/// Decodes an owned in-memory FLAC buffer directly into planar `f32` channels without cloning.
pub(crate) fn decode_flac_owned_bytes(
    bytes: Vec<u8>,
) -> Result<(FlacStreamInfo, Vec<Vec<f32>>), IngestError> {
    let info = inspect_flac_streaminfo(&bytes)
        .ok_or_else(|| IngestError::FlacDecode("missing or truncated FLAC STREAMINFO".to_owned()))?;
    if info.bits_per_sample <= 24 {
        return decode_via_symphonia(Box::new(Cursor::new(bytes)), info);
    }
    decode_32bit_flac_bytes(&bytes, info)
}

fn decode_via_symphonia(
    source: Box<dyn MediaSource>,
    info: FlacStreamInfo,
) -> Result<(FlacStreamInfo, Vec<Vec<f32>>), IngestError> {
    let mss = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    hint.with_extension("flac");

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| IngestError::FlacDecode(format!("FLAC probe failed: {e}")))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec == CODEC_TYPE_FLAC)
        .ok_or_else(|| IngestError::FlacDecode("no FLAC track found in container".to_owned()))?;
    let track_id = track.id;
    let codec_params = track.codec_params.clone();

    let mut decoder = symphonia::default::get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .map_err(|e| IngestError::FlacDecode(format!("FLAC decoder init failed: {e}")))?;

    let ch_count = codec_params
        .channels
        .map_or(info.channels, |c| c.count())
        .max(1);
    let est_frames = usize::try_from(info.total_samples.unwrap_or(0))
        .unwrap_or(usize::MAX)
        .min(MAX_PREALLOC_FRAMES);
    let mut channels: Vec<Vec<f32>> = (0..ch_count)
        .map(|_| Vec::with_capacity(est_frames))
        .collect();

    loop {
        let packet = match format.next_packet() {
            Ok(pkt) => pkt,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => {
                return Err(IngestError::FlacDecode(format!(
                    "FLAC packet read error: {err}"
                )));
            }
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(buf) => buf,
            Err(SymphoniaError::DecodeError(msg)) => {
                return Err(IngestError::FlacDecode(msg.to_owned()));
            }
            Err(err) => return Err(IngestError::FlacDecode(err.to_string())),
        };

        append_symphonia_planar(&decoded, &mut channels);
    }

    for ch in &mut channels {
        ch.shrink_to_fit();
    }

    Ok((info, channels))
}

/// Pull-based, sample-accurately seekable FLAC reader shared by `stem_dir` and `.tp7/` streaming.
///
/// Uses `symphonia` for 8..=24-bit streams; for 32-bit PCM FLAC streams, falls back to the
/// internal wide-accumulator decoder wrapped in an in-memory buffer.
pub(crate) enum StreamingFlacReader {
    Symphonia {
        info: FlacStreamInfo,
        format: Box<dyn FormatReader>,
        decoder: Box<dyn Decoder>,
        track_id: u32,
        ch_count: usize,
        pending: Vec<Vec<f32>>,
        pending_pos: usize,
        eof: bool,
        current_frame: usize,
    },
    InMemory {
        info: FlacStreamInfo,
        channels: Vec<Vec<f32>>,
        total_frames: usize,
        current_frame: usize,
    },
}

impl StreamingFlacReader {
    pub(crate) fn open(path: &Path) -> Result<Self, IngestError> {
        let info = read_flac_streaminfo_file(path)?;
        if info.bits_per_sample <= 24 {
            let file = File::open(path).map_err(|source| IngestError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            let mss = MediaSourceStream::new(Box::new(file), Default::default());
            let mut hint = Hint::new();
            hint.with_extension("flac");
            let probed = symphonia::default::get_probe()
                .format(
                    &hint,
                    mss,
                    &FormatOptions::default(),
                    &MetadataOptions::default(),
                )
                .map_err(|e| IngestError::FlacDecode(format!("FLAC probe failed: {e}")))?;

            let format = probed.format;
            let track = format
                .tracks()
                .iter()
                .find(|t| t.codec_params.codec == CODEC_TYPE_FLAC)
                .ok_or_else(|| {
                    IngestError::FlacDecode("no FLAC track found in container".to_owned())
                })?;
            let track_id = track.id;
            let codec_params = track.codec_params.clone();
            let decoder = symphonia::default::get_codecs()
                .make(&codec_params, &DecoderOptions::default())
                .map_err(|e| IngestError::FlacDecode(format!("FLAC decoder init failed: {e}")))?;
            let ch_count = codec_params
                .channels
                .map_or(info.channels, |c| c.count())
                .max(1);
            Ok(Self::Symphonia {
                info,
                format,
                decoder,
                track_id,
                ch_count,
                pending: (0..ch_count).map(|_| Vec::new()).collect(),
                pending_pos: 0,
                eof: false,
                current_frame: 0,
            })
        } else {
            let (info, channels) = decode_flac_file(path)?;
            let total_frames = channels.iter().map(Vec::len).max().unwrap_or(0);
            Ok(Self::InMemory {
                info,
                channels,
                total_frames,
                current_frame: 0,
            })
        }
    }

    pub(crate) fn info(&self) -> FlacStreamInfo {
        match self {
            Self::Symphonia { info, .. } | Self::InMemory { info, .. } => *info,
        }
    }

    pub(crate) fn channels(&self) -> usize {
        match self {
            Self::Symphonia { ch_count, .. } => *ch_count,
            Self::InMemory { channels, .. } => channels.len().max(1),
        }
    }

    /// Reads up to `max_frames` into planar `Vec<Vec<f32>>`. Returns `Ok(0)` at EOF.
    pub(crate) fn read_frames(
        &mut self,
        max_frames: usize,
        out: &mut [Vec<f32>],
    ) -> Result<usize, IngestError> {
        if max_frames == 0 {
            return Ok(0);
        }
        match self {
            Self::InMemory {
                channels,
                total_frames,
                current_frame,
                ..
            } => {
                if *current_frame >= *total_frames {
                    return Ok(0);
                }
                let start = *current_frame;
                let end = (start + max_frames).min(*total_frames);
                let len = end - start;
                for (c, dst) in out.iter_mut().enumerate() {
                    if let Some(src) = channels.get(c) {
                        if start < src.len() {
                            let ce = end.min(src.len());
                            dst.extend_from_slice(&src[start..ce]);
                            if ce - start < len {
                                dst.resize(dst.len() + (len - (ce - start)), 0.0);
                            }
                        } else {
                            dst.resize(dst.len() + len, 0.0);
                        }
                    } else {
                        dst.resize(dst.len() + len, 0.0);
                    }
                }
                *current_frame = end;
                Ok(len)
            }
            Self::Symphonia {
                format,
                decoder,
                track_id,
                pending,
                pending_pos,
                eof,
                current_frame,
                ..
            } => {
                let mut produced = 0usize;
                while produced < max_frames {
                    let avail = pending[0].len().saturating_sub(*pending_pos);
                    if avail > 0 {
                        let take = avail.min(max_frames - produced);
                        let end = *pending_pos + take;
                        for (c, dst) in out.iter_mut().enumerate() {
                            if let Some(src) = pending.get(c) {
                                dst.extend_from_slice(&src[*pending_pos..end]);
                            }
                        }
                        *pending_pos = end;
                        if *pending_pos >= pending[0].len() {
                            for p in pending.iter_mut() {
                                p.clear();
                            }
                            *pending_pos = 0;
                        }
                        produced += take;
                        continue;
                    }
                    if *eof {
                        break;
                    }
                    let packet = match format.next_packet() {
                        Ok(pkt) => pkt,
                        Err(SymphoniaError::IoError(err))
                            if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                        {
                            *eof = true;
                            break;
                        }
                        Err(SymphoniaError::ResetRequired) => {
                            decoder.reset();
                            continue;
                        }
                        Err(err) => {
                            return Err(IngestError::FlacDecode(format!(
                                "FLAC packet read error: {err}"
                            )));
                        }
                    };
                    if packet.track_id() != *track_id {
                        continue;
                    }
                    let decoded = match decoder.decode(&packet) {
                        Ok(buf) => buf,
                        Err(SymphoniaError::DecodeError(msg)) => {
                            return Err(IngestError::FlacDecode(msg.to_owned()));
                        }
                        Err(err) => return Err(IngestError::FlacDecode(err.to_string())),
                    };
                    for p in pending.iter_mut() {
                        p.clear();
                    }
                    *pending_pos = 0;
                    append_symphonia_planar(&decoded, pending);
                }
                *current_frame = current_frame.saturating_add(produced);
                Ok(produced)
            }
        }
    }

    pub(crate) fn seek_frame(&mut self, target_frame: usize) -> Result<(), IngestError> {
        match self {
            Self::InMemory {
                total_frames,
                current_frame,
                ..
            } => {
                *current_frame = target_frame.min(*total_frames);
                Ok(())
            }
            Self::Symphonia {
                format,
                decoder,
                track_id,
                pending,
                pending_pos,
                eof,
                current_frame,
                ..
            } => {
                for p in pending.iter_mut() {
                    p.clear();
                }
                *pending_pos = 0;
                *eof = false;
                let seek_res = format.seek(
                    SeekMode::Accurate,
                    SeekTo::TimeStamp {
                        ts: target_frame as u64,
                        track_id: *track_id,
                    },
                );
                decoder.reset();
                match seek_res {
                    Ok(seeked) => {
                        let actual_ts = seeked.actual_ts as usize;
                        *current_frame = actual_ts;
                        if target_frame > actual_ts {
                            let mut skip_left = target_frame - actual_ts;
                            let mut scratch: Vec<Vec<f32>> =
                                (0..pending.len()).map(|_| Vec::new()).collect();
                            while skip_left > 0 {
                                let want = skip_left.min(4_096);
                                for s in &mut scratch {
                                    s.clear();
                                }
                                let n = self.read_frames(want, &mut scratch)?;
                                if n == 0 {
                                    break;
                                }
                                skip_left -= n;
                            }
                        }
                        Ok(())
                    }
                    Err(SymphoniaError::SeekError(_)) => {
                        // Fall back to EOF if target is beyond stream length.
                        *eof = true;
                        *current_frame = target_frame;
                        Ok(())
                    }
                    Err(err) => Err(IngestError::FlacDecode(format!("FLAC seek failed: {err}"))),
                }
            }
        }
    }
}

fn append_symphonia_planar(decoded: &AudioBufferRef<'_>, channels: &mut [Vec<f32>]) {
    let frames = decoded.frames();
    if frames == 0 {
        return;
    }
    match decoded {
        AudioBufferRef::F32(buf) => copy_planes_converted(buf.as_ref(), channels, |v| v),
        AudioBufferRef::F64(buf) => copy_planes_converted(buf.as_ref(), channels, |v| v as f32),
        AudioBufferRef::S32(buf) => {
            copy_planes_converted(buf.as_ref(), channels, f32::from_sample);
        }
        AudioBufferRef::S24(buf) => {
            copy_planes_converted(buf.as_ref(), channels, f32::from_sample);
        }
        AudioBufferRef::S16(buf) => {
            copy_planes_converted(buf.as_ref(), channels, f32::from_sample);
        }
        AudioBufferRef::S8(buf) => {
            copy_planes_converted(buf.as_ref(), channels, f32::from_sample);
        }
        AudioBufferRef::U8(buf) => {
            copy_planes_converted(buf.as_ref(), channels, f32::from_sample);
        }
        AudioBufferRef::U16(buf) => {
            copy_planes_converted(buf.as_ref(), channels, f32::from_sample);
        }
        AudioBufferRef::U24(buf) => {
            copy_planes_converted(buf.as_ref(), channels, f32::from_sample);
        }
        AudioBufferRef::U32(buf) => {
            copy_planes_converted(buf.as_ref(), channels, f32::from_sample);
        }
    }
}

fn copy_planes_converted<S: symphonia::core::sample::Sample, F: Fn(S) -> f32>(
    buf: &AudioBuffer<S>,
    channels: &mut [Vec<f32>],
    convert: F,
) {
    let frames = buf.frames();
    let planes = buf.planes();
    for (dst, src) in channels.iter_mut().zip(planes.planes().iter()) {
        dst.reserve(frames);
        for &s in &src[..frames] {
            dst.push(convert(s));
        }
    }
}

fn decode_32bit_flac_bytes(
    bytes: &[u8],
    info: FlacStreamInfo,
) -> Result<(FlacStreamInfo, Vec<Vec<f32>>), IngestError> {
    match decode_flac_wide_i64(bytes) {
        Ok(res) => Ok(res),
        Err(native_err) => {
            if let Some(flac_bin) = find_audio_binary("flac") {
                if let Ok(channels) = decode_via_flac_pipe(&flac_bin, bytes, info) {
                    return Ok((info, channels));
                }
            }
            Err(native_err)
        }
    }
}

fn decode_via_flac_pipe(
    flac_bin: &Path,
    bytes: &[u8],
    info: FlacStreamInfo,
) -> Result<Vec<Vec<f32>>, IngestError> {
    let mut child = Command::new(flac_bin)
        .args([
            "-d",
            "-c",
            "--silent",
            "--force-raw-format",
            "--endian=little",
            "--sign=signed",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| IngestError::FlacDecode(format!("failed to spawn `flac`: {e}")))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| IngestError::FlacDecode("missing stdin pipe for `flac`".to_owned()))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| IngestError::FlacDecode("missing stdout pipe for `flac`".to_owned()))?;

    let est_frames = usize::try_from(info.total_samples.unwrap_or(0))
        .unwrap_or(usize::MAX)
        .min(MAX_PREALLOC_FRAMES);
    let channels = std::thread::scope(|s| -> Result<Vec<Vec<f32>>, IngestError> {
        let writer = s.spawn(move || {
            let _ = stdin.write_all(bytes);
            drop(stdin);
        });
        let res = decode_pcm_stream(
            &mut stdout,
            info.channels,
            info.bits_per_sample,
            false,
            est_frames,
            None,
            |e| IngestError::FlacDecode(format!("reading `flac` stdout failed: {e}")),
        );
        let _ = writer.join();
        res
    })?;

    let output = child
        .wait_with_output()
        .map_err(|e| IngestError::FlacDecode(format!("waiting on `flac` failed: {e}")))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(IngestError::FlacDecode(format!(
            "`flac` exited with {}: {err}",
            output.status
        )));
    }
    Ok(channels)
}

/// Pure-Rust RFC 9639 wide-accumulator (`i64` / `i128`) FLAC decoder supporting 8..=32-bit PCM.
pub fn decode_flac_wide_i64(bytes: &[u8]) -> Result<(FlacStreamInfo, Vec<Vec<f32>>), IngestError> {
    if bytes.len() < 42 || &bytes[0..4] != b"fLaC" {
        return Err(IngestError::FlacDecode(
            "not a valid FLAC stream (missing fLaC magic)".to_owned(),
        ));
    }

    let info = inspect_flac_streaminfo(bytes)
        .ok_or_else(|| IngestError::FlacDecode("missing STREAMINFO block".to_owned()))?;
    let mut pos = 4usize;
    loop {
        if pos + 4 > bytes.len() {
            return Err(IngestError::FlacDecode(
                "unexpected EOF inside FLAC metadata blocks".to_owned(),
            ));
        }
        let is_last = (bytes[pos] & 0x80) != 0;
        let len = ((bytes[pos + 1] as usize) << 16)
            | ((bytes[pos + 2] as usize) << 8)
            | (bytes[pos + 3] as usize);
        pos += 4;
        if pos + len > bytes.len() {
            return Err(IngestError::FlacDecode(
                "truncated FLAC metadata block".to_owned(),
            ));
        }
        pos += len;
        if is_last {
            break;
        }
    }

    let est_frames = usize::try_from(info.total_samples.unwrap_or(0))
        .unwrap_or(usize::MAX)
        .min(MAX_PREALLOC_FRAMES);
    let mut channels: Vec<Vec<f32>> = (0..info.channels)
        .map(|_| Vec::with_capacity(est_frames))
        .collect();
    let mut br = BitReader::new(&bytes[pos..]);
    let mut scratch: Vec<Vec<i64>> = (0..4).map(|_| Vec::new()).collect();

    while br.remaining_bits() >= 16 {
        let sync = br.read_u64(14)?;
        if sync != 0x3FFE {
            return Err(IngestError::FlacDecode(format!(
                "lost FLAC frame sync: expected 0x3FFE, got 0x{sync:04X}"
            )));
        }
        let reserved = br.read_u64(1)?;
        if reserved != 0 {
            return Err(IngestError::FlacDecode(
                "invalid non-zero FLAC frame reserved bit".to_owned(),
            ));
        }
        let _variable_block_size = br.read_u64(1)?;
        let bs_code = br.read_u64(4)? as u8;
        let sr_code = br.read_u64(4)? as u8;
        let ch_assign = br.read_u64(4)? as u8;
        let bps_code = br.read_u64(3)? as u8;
        let reserved2 = br.read_u64(1)?;
        if reserved2 != 0 {
            return Err(IngestError::FlacDecode(
                "invalid non-zero frame header trailing reserved bit".to_owned(),
            ));
        }

        let _frame_or_sample_num = read_utf8_uint(&mut br)?;

        let block_size = match bs_code {
            1 => 192,
            2..=5 => 576usize << (bs_code - 2),
            6 => (br.read_u64(8)? as usize) + 1,
            7 => (br.read_u64(16)? as usize) + 1,
            8..=15 => 256usize << (bs_code - 8),
            _ => {
                return Err(IngestError::FlacDecode(
                    "reserved FLAC block size code 0".to_owned(),
                ));
            }
        };

        let _sample_rate = match sr_code {
            0 => info.sample_rate,
            1 => 88_200,
            2 => 176_400,
            3 => 192_000,
            4 => 8_000,
            5 => 16_000,
            6 => 22_050,
            7 => 24_000,
            8 => 32_000,
            9 => 44_100,
            10 => 48_000,
            11 => 96_000,
            12 => (br.read_u64(8)? as u32) * 1000,
            13 => br.read_u64(16)? as u32,
            14 => (br.read_u64(16)? as u32) * 10,
            _ => {
                return Err(IngestError::FlacDecode(
                    "invalid FLAC sample rate code 15".to_owned(),
                ));
            }
        };

        let frame_bps = match bps_code {
            0 => info.bits_per_sample,
            1 => 8,
            2 => 12,
            4 => 16,
            5 => 20,
            6 => 24,
            7 => 32,
            _ => {
                return Err(IngestError::FlacDecode(format!(
                    "reserved FLAC sample size code {bps_code}"
                )));
            }
        };

        let _crc8 = br.read_u64(8)?;

        let frame_channels = match ch_assign {
            0..=7 => usize::from(ch_assign) + 1,
            8..=10 => 2,
            _ => {
                return Err(IngestError::FlacDecode(format!(
                    "reserved FLAC channel assignment {ch_assign}"
                )));
            }
        };
        if frame_channels > scratch.len() {
            scratch.resize_with(frame_channels, Vec::new);
        }
        for ch_buf in scratch.iter_mut().take(frame_channels) {
            ch_buf.clear();
            ch_buf.resize(block_size, 0);
        }

        for (c, ch_buf) in scratch.iter_mut().enumerate().take(frame_channels) {
            let is_side = matches!((ch_assign, c), (8 | 10, 1) | (9, 0));
            let sub_bps = frame_bps + u16::from(is_side);
            decode_subframe(&mut br, sub_bps, block_size, ch_buf)?;
        }

        br.align_to_byte();
        let _crc16 = br.read_u64(16)?;

        // Channel decorrelation in wide `i64`.
        let (first, rest) = scratch.split_at_mut(1);
        match ch_assign {
            8 => {
                let left = &first[0];
                let right = &mut rest[0];
                for i in 0..block_size {
                    right[i] = left[i] - right[i];
                }
            }
            9 => {
                let left = &mut first[0];
                let right = &rest[0];
                for i in 0..block_size {
                    left[i] += right[i];
                }
            }
            10 => {
                let left = &mut first[0];
                let right = &mut rest[0];
                for i in 0..block_size {
                    let side = right[i];
                    let mid = (left[i] << 1) | (side & 1);
                    left[i] = (mid + side) >> 1;
                    right[i] = (mid - side) >> 1;
                }
            }
            _ => {}
        }

        let scale = 1.0_f64 / ((1u64 << (frame_bps - 1)) as f64);
        for (dst, src) in channels.iter_mut().zip(scratch.iter().take(frame_channels)) {
            dst.reserve(block_size);
            for &sample in &src[..block_size] {
                dst.push((sample as f64 * scale) as f32);
            }
        }
    }

    Ok((info, channels))
}

fn decode_subframe(
    br: &mut BitReader<'_>,
    sub_bps: u16,
    block_size: usize,
    out: &mut [i64],
) -> Result<(), IngestError> {
    let pad = br.read_u64(1)?;
    if pad != 0 {
        return Err(IngestError::FlacDecode(
            "non-zero FLAC subframe padding bit".to_owned(),
        ));
    }
    let sub_type = br.read_u64(6)? as u8;
    let has_wasted = br.read_u64(1)? != 0;
    let wasted_bits = if has_wasted {
        let zeros = br.read_unary_zeros()?;
        u16::try_from(zeros + 1)
            .map_err(|_| IngestError::FlacDecode("excessive wasted bits".to_owned()))?
    } else {
        0
    };
    if wasted_bits >= sub_bps {
        return Err(IngestError::FlacDecode(
            "wasted bits exceed subframe sample bit width".to_owned(),
        ));
    }
    let eff_bps = sub_bps - wasted_bits;

    match sub_type {
        0 => {
            let val = br.read_i64(eff_bps)?;
            out[..block_size].fill(val);
        }
        1 => {
            for sample in out[..block_size].iter_mut() {
                *sample = br.read_i64(eff_bps)?;
            }
        }
        8..=12 => {
            let order = usize::from(sub_type - 8);
            if order > block_size {
                return Err(IngestError::FlacDecode(
                    "FIXED predictor order exceeds block size".to_owned(),
                ));
            }
            for sample in out[..order].iter_mut() {
                *sample = br.read_i64(eff_bps)?;
            }
            decode_residual(br, block_size, order, &mut out[..block_size])?;
            apply_fixed_predictor(order, &mut out[..block_size]);
        }
        32..=63 => {
            let order = usize::from(sub_type & 0x1F) + 1;
            if order > block_size {
                return Err(IngestError::FlacDecode(
                    "LPC predictor order exceeds block size".to_owned(),
                ));
            }
            for sample in out[..order].iter_mut() {
                *sample = br.read_i64(eff_bps)?;
            }
            let prec_raw = br.read_u64(4)? as u16;
            if prec_raw == 15 {
                return Err(IngestError::FlacDecode(
                    "invalid QLP precision 15 in LPC subframe".to_owned(),
                ));
            }
            let qlp_precision = prec_raw + 1;
            let qlp_shift = br.read_i64(5)?;
            if qlp_shift < 0 {
                return Err(IngestError::FlacDecode(
                    "negative QLP shift is invalid in FLAC".to_owned(),
                ));
            }
            let mut coeffs = [0i64; 32];
            for c in coeffs[..order].iter_mut() {
                *c = br.read_i64(qlp_precision)?;
            }
            decode_residual(br, block_size, order, &mut out[..block_size])?;
            apply_lpc_predictor(order, &coeffs[..order], qlp_shift as u32, &mut out[..block_size]);
        }
        other => {
            return Err(IngestError::FlacDecode(format!(
                "reserved FLAC subframe type {other}"
            )));
        }
    }

    if wasted_bits > 0 {
        for sample in out[..block_size].iter_mut() {
            *sample <<= wasted_bits;
        }
    }
    Ok(())
}

fn decode_residual(
    br: &mut BitReader<'_>,
    block_size: usize,
    predictor_order: usize,
    out: &mut [i64],
) -> Result<(), IngestError> {
    let method = br.read_u64(2)?;
    let param_bits = match method {
        0 => 4u16,
        1 => 5u16,
        _ => {
            return Err(IngestError::FlacDecode(format!(
                "reserved FLAC residual coding method {method}"
            )));
        }
    };
    let escape_code = (1u64 << param_bits) - 1;
    let part_order = br.read_u64(4)? as usize;
    let n_partitions = 1usize << part_order;
    if !block_size.is_multiple_of(n_partitions) {
        return Err(IngestError::FlacDecode(
            "FLAC block size not divisible by partition count".to_owned(),
        ));
    }
    let part_size = block_size / n_partitions;
    if part_size < predictor_order {
        return Err(IngestError::FlacDecode(
            "FLAC partition size smaller than predictor order".to_owned(),
        ));
    }

    let mut idx = predictor_order;
    for p in 0..n_partitions {
        let count = if p == 0 {
            part_size - predictor_order
        } else {
            part_size
        };
        let rice_param = br.read_u64(param_bits)?;
        if rice_param == escape_code {
            let raw_bps = br.read_u64(5)? as u16;
            if raw_bps == 0 {
                out[idx..idx + count].fill(0);
                idx += count;
            } else {
                for _ in 0..count {
                    out[idx] = br.read_i64(raw_bps)?;
                    idx += 1;
                }
            }
        } else {
            let rp = rice_param as u32;
            for _ in 0..count {
                let q = br.read_unary_zeros()?;
                let r = br.read_u64(rp as u16)?;
                let folded = (q << rp) | r;
                out[idx] = zigzag_decode(folded);
                idx += 1;
            }
        }
    }
    Ok(())
}

#[inline]
fn zigzag_decode(u: u64) -> i64 {
    if (u & 1) == 0 {
        (u >> 1) as i64
    } else {
        -((u >> 1) as i64) - 1
    }
}

fn apply_fixed_predictor(order: usize, out: &mut [i64]) {
    let n = out.len();
    match order {
        0 => {}
        1 => {
            for i in 1..n {
                out[i] += out[i - 1];
            }
        }
        2 => {
            for i in 2..n {
                out[i] += 2 * out[i - 1] - out[i - 2];
            }
        }
        3 => {
            for i in 3..n {
                out[i] += 3 * out[i - 1] - 3 * out[i - 2] + out[i - 3];
            }
        }
        4 => {
            for i in 4..n {
                out[i] += 4 * out[i - 1] - 6 * out[i - 2] + 4 * out[i - 3] - out[i - 4];
            }
        }
        _ => {}
    }
}

fn apply_lpc_predictor(order: usize, coeffs: &[i64], shift: u32, out: &mut [i64]) {
    for i in order..out.len() {
        let mut sum: i128 = 0;
        for j in 0..order {
            sum += i128::from(coeffs[j]) * i128::from(out[i - 1 - j]);
        }
        out[i] += (sum >> shift) as i64;
    }
}

fn read_utf8_uint(br: &mut BitReader<'_>) -> Result<u64, IngestError> {
    let first = br.read_u64(8)? as u8;
    let ones = first.leading_ones() as usize;
    if ones == 0 {
        return Ok(u64::from(first));
    }
    if ones == 1 || ones > 7 {
        return Err(IngestError::FlacDecode(
            "invalid UTF-8 coded FLAC frame/sample number".to_owned(),
        ));
    }
    let mut val = u64::from(first & (0x7F >> ones));
    for _ in 1..ones {
        let cont = br.read_u64(8)? as u8;
        if (cont & 0xC0) != 0x80 {
            return Err(IngestError::FlacDecode(
                "invalid UTF-8 continuation byte in FLAC frame header".to_owned(),
            ));
        }
        val = (val << 6) | u64::from(cont & 0x3F);
    }
    Ok(val)
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn remaining_bits(&self) -> usize {
        self.data.len().saturating_mul(8).saturating_sub(self.bit_pos)
    }

    fn align_to_byte(&mut self) {
        let rem = self.bit_pos & 7;
        if rem != 0 {
            self.bit_pos += 8 - rem;
        }
    }

    fn read_u64(&mut self, bits: u16) -> Result<u64, IngestError> {
        let n = usize::from(bits);
        if n == 0 {
            return Ok(0);
        }
        if n > 64 || n > self.remaining_bits() {
            return Err(IngestError::FlacDecode(
                "unexpected EOF reading FLAC bitstream".to_owned(),
            ));
        }
        let mut acc = 0u64;
        let mut left = n;
        while left > 0 {
            let byte_idx = self.bit_pos >> 3;
            let bit_in_byte = self.bit_pos & 7;
            let avail = 8 - bit_in_byte;
            let take = left.min(avail);
            let shift = avail - take;
            let mask = 0xFFu8 >> (8 - take);
            let chunk = u64::from((self.data[byte_idx] >> shift) & mask);
            acc = (acc << take) | chunk;
            self.bit_pos += take;
            left -= take;
        }
        Ok(acc)
    }

    fn read_i64(&mut self, bits: u16) -> Result<i64, IngestError> {
        if bits == 0 {
            return Ok(0);
        }
        let raw = self.read_u64(bits)?;
        let shift = 64 - u32::from(bits);
        Ok(((raw << shift) as i64) >> shift)
    }

    fn read_unary_zeros(&mut self) -> Result<u64, IngestError> {
        let mut zeros = 0u64;
        while self.remaining_bits() > 0 {
            let byte_idx = self.bit_pos >> 3;
            let bit_in_byte = self.bit_pos & 7;
            let bit = (self.data[byte_idx] >> (7 - bit_in_byte)) & 1;
            self.bit_pos += 1;
            if bit == 1 {
                return Ok(zeros);
            }
            zeros += 1;
        }
        Err(IngestError::FlacDecode(
            "unexpected EOF reading unary Rice quotient".to_owned(),
        ))
    }
}
