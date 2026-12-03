//! Zero-temp-file multitrack WavPack (`.wv`) archive decoder (`AGENTS.md` §3.1, `docs/FEASIBILITY.md` §2.4).
//!
//! 1. Pure-Rust `wvpk` block header & metadata sub-block scanner (`ID_RIFF_HEADER` `0x21`,
//!    `ID_RIFF_TRAILER` `0x22`, channel count `0x0D`, custom sample rate `0x27`).
//! 2. Tier 1 (`#[cfg(has_bundled_wavpack)]`): static BSD-3-Clause `libwavpack` FFI unpacker.
//! 3. Tier 2 (`#[cfg(not(has_bundled_wavpack))]`): `wvunpack -q -r -o -` stdout streaming pipe.

use crate::ingest::riff::{self, RiffMetadata};
use crate::ingest::wav;
#[cfg(not(has_bundled_wavpack))]
use crate::ingest::find_audio_binary;
#[cfg(has_bundled_wavpack)]
use crate::ingest::MAX_PREALLOC_FRAMES;
use crate::ingest::{
    derive_session_name, probe_tracks_for_channel_count, IngestError, IngestOptions,
    MultitrackSession, MultitrackSource, SessionMetadata, SessionProbe, SourceKind,
};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
#[cfg(not(has_bundled_wavpack))]
use std::process::{Command, Stdio};

const WVPK_HEADER_LEN: usize = 32;
const MAX_SUBBLOCK_BYTES: u64 = 16 * 1024 * 1024;
const WV_SAMPLE_RATES: [u32; 15] = [
    6000, 8000, 9600, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000,
    192000,
];

const ID_CHANNEL_INFO: u8 = 0x0D;
const ID_RIFF_HEADER: u8 = 0x21;
const ID_RIFF_TRAILER: u8 = 0x22;
const ID_SAMPLE_RATE: u8 = 0x27;

/// Pure-Rust metadata extracted from `.wv` block headers and embedded RIFF sub-blocks.
#[derive(Debug, Clone)]
pub struct WavPackProbeInfo {
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub num_channels: usize,
    pub num_frames: usize,
    pub is_float: bool,
    pub riff: RiffMetadata,
}

/// Multitrack `.wv` WavPack archive source.
#[derive(Debug, Clone)]
pub struct WavPackSource {
    path: PathBuf,
}

impl WavPackSource {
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
        let info = parse_wavpack_metadata(&self.path)?;
        let tracks =
            probe_tracks_for_channel_count(info.num_channels, options.channel_grouping);
        Ok(SessionProbe {
            source_path: self.path.clone(),
            source_kind: SourceKind::WavPackArchive,
            name: derive_session_name(&self.path),
            metadata: SessionMetadata {
                sample_rate: info.sample_rate,
                bit_depth: info.bit_depth,
                num_frames: info.num_frames,
                bpm_acid: info.riff.bpm_acid,
                bpm_detected: None,
                bwf: info.riff.bwf,
                cue_markers: info.riff.cue_markers,
                raw_riff_chunks: info.riff.raw_riff_chunks,
            },
            tracks,
        })
    }
}

impl MultitrackSource for WavPackSource {
    fn kind(&self) -> SourceKind {
        SourceKind::WavPackArchive
    }

    fn probe(&self) -> Result<SessionMetadata, IngestError> {
        let info = parse_wavpack_metadata(&self.path)?;
        Ok(SessionMetadata {
            sample_rate: info.sample_rate,
            bit_depth: info.bit_depth,
            num_frames: info.num_frames,
            bpm_acid: info.riff.bpm_acid,
            bpm_detected: None,
            bwf: info.riff.bwf,
            cue_markers: info.riff.cue_markers,
            raw_riff_chunks: info.riff.raw_riff_chunks,
        })
    }

    fn load(&self, options: &IngestOptions) -> Result<MultitrackSession, IngestError> {
        let info = parse_wavpack_metadata(&self.path)?;
        let channels = decode_wavpack_samples(&self.path, &info)?;
        let num_frames = channels.first().map_or(info.num_frames, Vec::len);
        let tracks = wav::group_channels_into_stems(channels, options);
        if tracks.is_empty() {
            return Err(IngestError::EmptySession(self.path.clone()));
        }
        Ok(MultitrackSession {
            source_path: self.path.clone(),
            source_kind: SourceKind::WavPackArchive,
            name: derive_session_name(&self.path),
            metadata: SessionMetadata {
                sample_rate: info.sample_rate,
                bit_depth: info.bit_depth,
                num_frames,
                bpm_acid: info.riff.bpm_acid,
                bpm_detected: None,
                bwf: info.riff.bwf,
                cue_markers: info.riff.cue_markers,
                raw_riff_chunks: info.riff.raw_riff_chunks,
            },
            tracks,
        })
    }
}

/// Parses `.wv` `wvpk` block headers and RIFF metadata sub-blocks (`0x21`/`0x22`) in pure Rust.
pub fn parse_wavpack_metadata(path: &Path) -> Result<WavPackProbeInfo, IngestError> {
    let file = File::open(path).map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let file_len = file
        .metadata()
        .map_err(|source| IngestError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    let mut reader = BufReader::new(file);

    let mut pos = 0u64;
    let mut first_block_seen = false;
    let mut sample_rate = 48_000u32;
    let mut bit_depth = 24u16;
    let mut num_channels = 2usize;
    let mut num_frames = 0usize;
    let mut is_float = false;
    let mut riff_header_slice: Option<Vec<u8>> = None;
    let mut riff_trailer_slice: Option<Vec<u8>> = None;
    let mut last_block: Option<(u64, u64, bool)> = None;

    while pos + (WVPK_HEADER_LEN as u64) <= file_len {
        reader
            .seek(SeekFrom::Start(pos))
            .map_err(|e| IngestError::WavPackDecode(e.to_string()))?;
        let mut hdr = [0u8; WVPK_HEADER_LEN];
        if reader.read_exact(&mut hdr).is_err() {
            break;
        }
        if &hdr[0..4] != b"wvpk" {
            if !first_block_seen {
                return Err(IngestError::WavPackDecode(format!(
                    "missing 'wvpk' magic in '{}'",
                    path.display()
                )));
            }
            break;
        }

        let ck_size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        if ck_size < 24 {
            return Err(IngestError::WavPackDecode(
                "corrupt WavPack block size < 24".to_owned(),
            ));
        }
        let payload_len = u64::from(ck_size - 24);
        let total_samples_u8 = u64::from(hdr[11]);
        let total_samples_lo = u64::from(u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]));
        let total_samples = if hdr[12..16] == [0xFF, 0xFF, 0xFF, 0xFF] && total_samples_u8 == 0xFF {
            0
        } else {
            (total_samples_u8 << 32) | total_samples_lo
        };
        let block_index_u8 = u64::from(hdr[10]);
        let block_index_lo = u64::from(u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]));
        let block_index = (block_index_u8 << 32) | block_index_lo;
        let block_samples = u32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
        let flags = u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]);

        let is_mono = (flags & 0x04) != 0;

        if !first_block_seen {
            first_block_seen = true;
            let bytes_per_sample = ((flags & 0x03) + 1) as u16;
            bit_depth = bytes_per_sample * 8;
            is_float = (flags & 0x80) != 0;
            num_frames = usize::try_from(total_samples).unwrap_or(usize::MAX);

            let sr_idx = ((flags >> 23) & 0x0F) as usize;
            if sr_idx < WV_SAMPLE_RATES.len() {
                sample_rate = WV_SAMPLE_RATES[sr_idx];
            }
            num_channels = if is_mono { 1 } else { 2 };
        }

        // Scan sub-blocks on initial (`block_index == 0`), metadata-only, or final-frame blocks.
        let payload_start = pos + WVPK_HEADER_LEN as u64;
        let clamped_payload = payload_len.min(file_len.saturating_sub(payload_start));
        let is_final_frame =
            total_samples > 0 && block_index.saturating_add(u64::from(block_samples)) >= total_samples;
        let should_scan = block_index == 0 || block_samples == 0 || is_final_frame;
        if should_scan {
            scan_subblocks_from_reader(
                &mut reader,
                payload_start,
                clamped_payload,
                &mut num_channels,
                &mut sample_rate,
                &mut riff_header_slice,
                &mut riff_trailer_slice,
            )?;
        }
        last_block = Some((payload_start, clamped_payload, should_scan));

        let next_pos = pos + 8 + u64::from(ck_size);
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }

    if !first_block_seen {
        return Err(IngestError::WavPackDecode(format!(
            "no WavPack blocks found in '{}'",
            path.display()
        )));
    }

    if riff_trailer_slice.is_none() {
        if let Some((last_start, last_len, false)) = last_block {
            scan_subblocks_from_reader(
                &mut reader,
                last_start,
                last_len,
                &mut num_channels,
                &mut sample_rate,
                &mut riff_header_slice,
                &mut riff_trailer_slice,
            )?;
        }
    }

    let mut riff_meta = RiffMetadata::default();
    if let Some(hdr_bytes) = riff_header_slice {
        if let Ok((maybe_wav_hdr, hdr_meta)) = riff::parse_riff_header_slice(&hdr_bytes) {
            if let Some(wav_hdr) = maybe_wav_hdr {
                sample_rate = wav_hdr.sample_rate;
                bit_depth = wav_hdr.bit_depth;
                num_channels = usize::from(wav_hdr.num_channels);
                is_float = wav_hdr.is_float;
                if num_frames == 0 {
                    num_frames = wav_hdr.num_frames;
                }
            }
            riff::merge_riff_metadata(&mut riff_meta, hdr_meta);
        }
    }
    if let Some(trl_bytes) = riff_trailer_slice {
        let trl_meta = riff::parse_riff_trailer_slice(&trl_bytes, sample_rate);
        riff::merge_riff_metadata(&mut riff_meta, trl_meta);
    }

    Ok(WavPackProbeInfo {
        sample_rate,
        bit_depth,
        num_channels,
        num_frames,
        is_float,
        riff: riff_meta,
    })
}

fn scan_subblocks_from_reader<R: Read + Seek>(
    reader: &mut R,
    payload_start: u64,
    payload_len: u64,
    num_channels: &mut usize,
    sample_rate: &mut u32,
    riff_header: &mut Option<Vec<u8>>,
    riff_trailer: &mut Option<Vec<u8>>,
) -> Result<(), IngestError> {
    reader
        .seek(SeekFrom::Start(payload_start))
        .map_err(|e| IngestError::WavPackDecode(e.to_string()))?;

    let mut offset = 0u64;
    while offset + 2 <= payload_len {
        let mut head2 = [0u8; 2];
        if reader.read_exact(&mut head2).is_err() {
            break;
        }
        offset += 2;
        let sub_id = head2[0];
        let is_large = (sub_id & 0x80) != 0;
        let is_odd = (sub_id & 0x40) != 0;
        let base_id = sub_id & 0x3F;

        let words = if is_large {
            if offset + 2 > payload_len {
                break;
            }
            let mut size_hi = [0u8; 2];
            if reader.read_exact(&mut size_hi).is_err() {
                break;
            }
            offset += 2;
            u64::from(head2[1])
                | (u64::from(size_hi[0]) << 8)
                | (u64::from(size_hi[1]) << 16)
        } else {
            u64::from(head2[1])
        };

        let byte_len = words.saturating_mul(2);
        if offset.saturating_add(byte_len) > payload_len {
            break;
        }
        let actual_len = if is_odd && byte_len > 0 {
            byte_len - 1
        } else {
            byte_len
        };

        let want_metadata = matches!(
            base_id,
            ID_CHANNEL_INFO | ID_SAMPLE_RATE | ID_RIFF_HEADER | ID_RIFF_TRAILER
        ) && byte_len <= MAX_SUBBLOCK_BYTES;

        if want_metadata {
            let mut buf = vec![0u8; byte_len as usize];
            if byte_len > 0 && reader.read_exact(&mut buf).is_err() {
                break;
            }
            let sub_data = &buf[..actual_len as usize];
            match base_id {
                ID_CHANNEL_INFO if !sub_data.is_empty() => {
                    let ch = usize::from(sub_data[0]);
                    if ch > 0 {
                        *num_channels = ch;
                    }
                }
                ID_SAMPLE_RATE if sub_data.len() >= 3 => {
                    let sr = u32::from(sub_data[0])
                        | (u32::from(sub_data[1]) << 8)
                        | (u32::from(sub_data[2]) << 16);
                    if sr > 0 {
                        *sample_rate = sr;
                    }
                }
                ID_RIFF_HEADER if riff_header.is_none() => {
                    *riff_header = Some(sub_data.to_vec());
                }
                ID_RIFF_TRAILER => {
                    *riff_trailer = Some(sub_data.to_vec());
                }
                _ => {}
            }
        } else if byte_len > 0 {
            let Ok(skip) = i64::try_from(byte_len) else {
                break;
            };
            if reader.seek(SeekFrom::Current(skip)).is_err() {
                break;
            }
        }

        offset += byte_len;
    }
    Ok(())
}

#[cfg(has_bundled_wavpack)]
fn decode_wavpack_samples(
    path: &Path,
    info: &WavPackProbeInfo,
) -> Result<Vec<Vec<f32>>, IngestError> {
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int, c_uint};

    #[repr(C)]
    struct WavpackContext {
        _private: [u8; 0],
    }

    const OPEN_NORMALIZE: c_int = 0x08;
    const MODE_FLOAT: c_int = 0x08;

    extern "C" {
        fn WavpackOpenFileInput(
            infilename: *const c_char,
            error: *mut c_char,
            flags: c_int,
            norm_offset: c_int,
        ) -> *mut WavpackContext;
        fn WavpackCloseFile(wpc: *mut WavpackContext) -> *mut WavpackContext;
        fn WavpackGetNumChannels(wpc: *mut WavpackContext) -> c_int;
        fn WavpackGetBitsPerSample(wpc: *mut WavpackContext) -> c_int;
        fn WavpackGetMode(wpc: *mut WavpackContext) -> c_int;
        fn WavpackUnpackSamples(
            wpc: *mut WavpackContext,
            buffer: *mut i32,
            samples: c_uint,
        ) -> c_uint;
    }

    let c_path = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| IngestError::WavPackDecode("invalid NUL byte in .wv path".to_owned()))?;
    let mut err_buf = [0 as c_char; 80];

    let ctx = unsafe { WavpackOpenFileInput(c_path.as_ptr(), err_buf.as_mut_ptr(), OPEN_NORMALIZE, 0) };
    if ctx.is_null() {
        let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        return Err(IngestError::WavPackDecode(msg));
    }

    struct ContextGuard(*mut WavpackContext);
    impl Drop for ContextGuard {
        fn drop(&mut self) {
            unsafe {
                WavpackCloseFile(self.0);
            }
        }
    }
    let guard = ContextGuard(ctx);

    let num_ch = unsafe { WavpackGetNumChannels(guard.0) }.max(1) as usize;
    let bps = unsafe { WavpackGetBitsPerSample(guard.0) }.max(8) as u32;
    let is_float = (unsafe { WavpackGetMode(guard.0) } & MODE_FLOAT) != 0;

    let prealloc = info.num_frames.min(MAX_PREALLOC_FRAMES);
    let mut channels: Vec<Vec<f32>> = (0..num_ch)
        .map(|_| Vec::with_capacity(prealloc))
        .collect();
    const CHUNK_FRAMES: usize = 65_536;
    let mut interleaved = vec![0i32; CHUNK_FRAMES * num_ch];
    let int_scale = 1.0_f64 / ((1u64 << (bps - 1)) as f64);

    loop {
        let unpacked = unsafe {
            WavpackUnpackSamples(guard.0, interleaved.as_mut_ptr(), CHUNK_FRAMES as c_uint)
        } as usize;
        if unpacked == 0 {
            break;
        }
        for frame in interleaved[..unpacked * num_ch].chunks_exact(num_ch) {
            for (c, &sample) in frame.iter().enumerate() {
                let v = if is_float {
                    let f = f32::from_bits(sample as u32);
                    if f.is_finite() {
                        f
                    } else {
                        0.0
                    }
                } else {
                    (f64::from(sample) * int_scale) as f32
                };
                channels[c].push(v);
            }
        }
    }

    for ch in &mut channels {
        ch.shrink_to_fit();
    }

    Ok(channels)
}

#[cfg(not(has_bundled_wavpack))]
fn decode_wavpack_samples(
    path: &Path,
    info: &WavPackProbeInfo,
) -> Result<Vec<Vec<f32>>, IngestError> {
    let wvunpack_bin = find_audio_binary("wvunpack").ok_or(IngestError::WavPackToolMissing)?;
    let mut child = Command::new(&wvunpack_bin)
        .args(["-q", "-r", "-o", "-"])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| IngestError::WavPackDecode(format!("failed to spawn `wvunpack`: {e}")))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| IngestError::WavPackDecode("missing `wvunpack` stdout pipe".to_owned()))?;

    let num_ch = info.num_channels.max(1);
    let channels = wav::decode_pcm_stream(
        &mut stdout,
        num_ch,
        info.bit_depth,
        info.is_float,
        info.num_frames,
        None,
        |e| IngestError::WavPackDecode(format!("reading `wvunpack` stdout failed: {e}")),
    )?;

    let output = child
        .wait_with_output()
        .map_err(|e| IngestError::WavPackDecode(format!("waiting for `wvunpack` failed: {e}")))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(IngestError::WavPackDecode(format!(
            "`wvunpack` failed ({}): {err}",
            output.status
        )));
    }

    Ok(channels)
}
