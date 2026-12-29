mod formats;
mod mka;
mod mka_session;

use super::*;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::error::Verify;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "roughcut_m2_ingest_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    dst.extend_from_slice(id);
    dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    dst.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        dst.push(0);
    }
}

fn build_bext_chunk(desc: &str, originator: &str, time_ref: u64) -> Vec<u8> {
    let mut buf = vec![0u8; 602];
    let db = desc.as_bytes();
    buf[..db.len().min(256)].copy_from_slice(&db[..db.len().min(256)]);
    let ob = originator.as_bytes();
    buf[256..256 + ob.len().min(32)].copy_from_slice(&ob[..ob.len().min(32)]);
    let date = b"2026-11-21";
    buf[320..330].copy_from_slice(date);
    let time = b"12:30:00";
    buf[330..338].copy_from_slice(time);
    buf[338..342].copy_from_slice(&(time_ref as u32).to_le_bytes());
    buf[342..346].copy_from_slice(&((time_ref >> 32) as u32).to_le_bytes());
    buf[346..348].copy_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(b"A=PCM,F=48000,W=24,M=stereo\0");
    buf
}

fn build_acid_chunk(bpm: f32) -> Vec<u8> {
    let mut buf = vec![0u8; 24];
    buf[0..4].copy_from_slice(&0x0000_001Cu32.to_le_bytes());
    buf[4..6].copy_from_slice(&60u16.to_le_bytes());
    buf[6..8].copy_from_slice(&0x8000u16.to_le_bytes());
    buf[0x10..0x12].copy_from_slice(&4u16.to_le_bytes());
    buf[0x12..0x14].copy_from_slice(&4u16.to_le_bytes());
    buf[0x14..0x18].copy_from_slice(&bpm.to_le_bytes());
    buf
}

fn build_cue_and_adtl(cues: &[(u32, u32, &str)]) -> (Vec<u8>, Vec<u8>) {
    let mut cue_buf = Vec::new();
    cue_buf.extend_from_slice(&(cues.len() as u32).to_le_bytes());
    let mut adtl_buf = Vec::new();
    adtl_buf.extend_from_slice(b"adtl");

    for &(id, offset, label) in cues {
        cue_buf.extend_from_slice(&id.to_le_bytes());
        cue_buf.extend_from_slice(&offset.to_le_bytes());
        cue_buf.extend_from_slice(b"data");
        cue_buf.extend_from_slice(&0u32.to_le_bytes());
        cue_buf.extend_from_slice(&0u32.to_le_bytes());
        cue_buf.extend_from_slice(&offset.to_le_bytes());

        let mut labl_payload = Vec::new();
        labl_payload.extend_from_slice(&id.to_le_bytes());
        labl_payload.extend_from_slice(label.as_bytes());
        labl_payload.push(0);
        push_chunk(&mut adtl_buf, b"labl", &labl_payload);
    }

    (cue_buf, adtl_buf)
}

fn encode_interleaved_samples(channels: &[Vec<f32>], bit_depth: u16, is_float: bool) -> Vec<u8> {
    let num_ch = channels.len();
    let num_frames = channels[0].len();
    let mut data = Vec::with_capacity(num_frames * num_ch * usize::from(bit_depth / 8));
    for f in 0..num_frames {
        for ch in channels {
            let s = ch[f].clamp(-1.0, 1.0);
            match (is_float, bit_depth) {
                (false, 16) => {
                    let q = (f64::from(s) * 32767.0).round() as i16;
                    data.extend_from_slice(&q.to_le_bytes());
                }
                (false, 24) => {
                    let q = (f64::from(s) * 8_388_607.0).round() as i32;
                    let b = q.to_le_bytes();
                    data.extend_from_slice(&b[0..3]);
                }
                (false, 32) => {
                    let q = (f64::from(s) * 2_147_483_647.0).round() as i32;
                    data.extend_from_slice(&q.to_le_bytes());
                }
                (true, 32) => {
                    data.extend_from_slice(&ch[f].to_le_bytes());
                }
                _ => panic!("unsupported test format"),
            }
        }
    }
    data
}

#[allow(clippy::too_many_arguments)]
fn build_wav_bytes(
    sample_rate: u32,
    bit_depth: u16,
    is_float: bool,
    channels: &[Vec<f32>],
    bext: Option<&[u8]>,
    acid: Option<&[u8]>,
    cue: Option<&[u8]>,
    list_adtl: Option<&[u8]>,
) -> Vec<u8> {
    let num_ch = channels.len() as u16;
    let block_align = num_ch * (bit_depth / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let format_tag: u16 = if is_float { 3 } else { 1 };

    let mut fmt_payload = Vec::with_capacity(16);
    fmt_payload.extend_from_slice(&format_tag.to_le_bytes());
    fmt_payload.extend_from_slice(&num_ch.to_le_bytes());
    fmt_payload.extend_from_slice(&sample_rate.to_le_bytes());
    fmt_payload.extend_from_slice(&byte_rate.to_le_bytes());
    fmt_payload.extend_from_slice(&block_align.to_le_bytes());
    fmt_payload.extend_from_slice(&bit_depth.to_le_bytes());

    let audio_bytes = encode_interleaved_samples(channels, bit_depth, is_float);

    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    if let Some(b) = bext {
        push_chunk(&mut body, b"bext", b);
    }
    if let Some(a) = acid {
        push_chunk(&mut body, b"acid", a);
    }
    push_chunk(&mut body, b"fmt ", &fmt_payload);
    push_chunk(&mut body, b"data", &audio_bytes);
    if let Some(c) = cue {
        push_chunk(&mut body, b"cue ", c);
    }
    if let Some(l) = list_adtl {
        push_chunk(&mut body, b"LIST", l);
    }

    let mut wav = Vec::with_capacity(8 + body.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(body.len() as u32).to_le_bytes());
    wav.extend_from_slice(&body);
    wav
}

fn encode_flac_via_flacenc(channels: &[Vec<f32>], sample_rate: u32, bits_per_sample: usize) -> Vec<u8> {
    let num_ch = channels.len();
    let num_frames = channels[0].len();
    let max_val = ((1i64 << (bits_per_sample - 1)) - 1) as f64;
    let mut interleaved = Vec::with_capacity(num_frames * num_ch);
    for f in 0..num_frames {
        for ch in channels {
            let s = ch[f].clamp(-1.0, 1.0);
            interleaved.push((f64::from(s) * max_val).round() as i32);
        }
    }
    let mut config = flacenc::config::Encoder::default();
    config.block_size = 1024;
    let config = config.into_verified().expect("verified flacenc config");
    let source = flacenc::source::MemSource::from_samples(
        &interleaved,
        num_ch,
        bits_per_sample,
        sample_rate as usize,
    );
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .expect("flacenc encode");
    let mut sink = ByteSink::new();
    stream.write(&mut sink).expect("write flac stream");
    sink.as_slice().to_vec()
}

fn sine_wave(freq_hz: f32, amp: f32, sample_rate: u32, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|i| {
            let t = i as f32 / sample_rate as f32;
            amp * (2.0 * std::f32::consts::PI * freq_hz * t).sin()
        })
        .collect()
}


fn build_synthetic_32bit_flac(with_vorbis_comment: bool) -> (Vec<u8>, Vec<f32>, Vec<f32>) {
    // Unconditional synthetic 32-bit Mid/Side Verbatim FLAC verifying `i64` / 33-bit side arithmetic.
    let block_size = 256usize;
    let sr = 48_000u32;
    let mut src_l = Vec::with_capacity(block_size);
    let mut src_r = Vec::with_capacity(block_size);
    let scale = (1u64 << 31) as f64;
    let mut flac = Vec::new();
    flac.extend_from_slice(b"fLaC");
    let streaminfo_type = if with_vorbis_comment { 0x00 } else { 0x80 };
    flac.extend_from_slice(&[streaminfo_type, 0x00, 0x00, 34]);
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&(block_size as u16).to_be_bytes());
    si[2..4].copy_from_slice(&(block_size as u16).to_be_bytes());
    let packed: u64 = (u64::from(sr) << 44)
        | (1u64 << 41) // 2 channels - 1
        | (31u64 << 36) // 32 bps - 1
        | (block_size as u64);
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    flac.extend_from_slice(&si);

    if with_vorbis_comment {
        // Minimal VORBIS_COMMENT metadata block (type 4) marked is_last = 1 (0x84).
        let vendor = b"roughcut-test";
        let mut vc = Vec::new();
        vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        vc.extend_from_slice(vendor);
        vc.extend_from_slice(&0u32.to_le_bytes()); // 0 user comments
        let len = vc.len() as u32;
        flac.extend_from_slice(&[
            0x84,
            ((len >> 16) & 0xFF) as u8,
            ((len >> 8) & 0xFF) as u8,
            (len & 0xFF) as u8,
        ]);
        flac.extend_from_slice(&vc);
    }

    // Frame header: sync 0xFFF8, bs=8 (256), sr=10 (48k), ch_assign=10 (MidSide), bps=7 (32), res=0
    flac.extend_from_slice(&[0xFF, 0xF8, 0x8A, 0xAE, 0x00, 0x00]);

    struct BitWriter {
        bytes: Vec<u8>,
        acc: u64,
        bits: u32,
    }
    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                acc: 0,
                bits: 0,
            }
        }
        fn write_bits(&mut self, val: u64, n: u32) {
            let masked = if n == 64 { val } else { val & ((1u64 << n) - 1) };
            for i in (0..n).rev() {
                self.acc = (self.acc << 1) | ((masked >> i) & 1);
                self.bits += 1;
                if self.bits == 8 {
                    self.bytes.push(self.acc as u8);
                    self.acc = 0;
                    self.bits = 0;
                }
            }
        }
        fn align_and_finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                self.acc <<= 8 - self.bits;
                self.bytes.push(self.acc as u8);
            }
            self.bytes
        }
    }

    let mut bw = BitWriter::new();
    let mut mid_vals = Vec::with_capacity(block_size);
    let mut side_vals = Vec::with_capacity(block_size);
    for i in 0..block_size {
        let l = (0.75 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / f64::from(sr)).sin()
            * scale) as i64;
        let r = (-0.65 * (2.0 * std::f64::consts::PI * 500.0 * i as f64 / f64::from(sr)).sin()
            * scale) as i64;
        src_l.push((l as f64 / scale) as f32);
        src_r.push((r as f64 / scale) as f32);
        mid_vals.push((l + r) >> 1);
        side_vals.push(l - r);
    }

    // Subframe 0: Mid (32-bit verbatim)
    bw.write_bits(0, 1);
    bw.write_bits(1, 6); // Verbatim
    bw.write_bits(0, 1); // no wasted
    for &v in &mid_vals {
        bw.write_bits(v as u64, 32);
    }

    // Subframe 1: Side (33-bit verbatim)
    bw.write_bits(0, 1);
    bw.write_bits(1, 6);
    bw.write_bits(0, 1);
    for &v in &side_vals {
        bw.write_bits(v as u64, 33);
    }
    let mut frame_body = bw.align_and_finish();
    frame_body.extend_from_slice(&[0x00, 0x00]); // frame CRC-16 placeholder
    flac.extend_from_slice(&frame_body);

    (flac, src_l, src_r)
}


fn collect_stream_tracks(
    reader: &mut dyn MultitrackChunkReader,
    chunk_frames: usize,
) -> Vec<StemChannels> {
    let n_tracks = reader.probe().tracks.len();
    let mut acc: Vec<StemChannels> = reader
        .probe()
        .tracks
        .iter()
        .map(|t| {
            if t.is_stereo {
                StemChannels::Stereo([Vec::new(), Vec::new()])
            } else {
                StemChannels::Mono(Vec::new())
            }
        })
        .collect();
    assert_eq!(acc.len(), n_tracks);
    while let Some(chunk) = reader.read_chunk(chunk_frames).expect("read_chunk") {
        assert_eq!(chunk.tracks.len(), n_tracks);
        for (dst, src) in acc.iter_mut().zip(chunk.tracks) {
            match (dst, src) {
                (StemChannels::Mono(d), StemChannels::Mono(s)) => d.extend_from_slice(&s),
                (StemChannels::Stereo([dl, dr]), StemChannels::Stereo([sl, sr])) => {
                    dl.extend_from_slice(&sl);
                    dr.extend_from_slice(&sr);
                }
                _ => panic!("channel layout mismatch between probe and chunk"),
            }
        }
    }
    acc
}

fn assert_tracks_bit_exact(expected: &[StemTrack], actual: &[StemChannels], label: &str) {
    assert_eq!(expected.len(), actual.len(), "{label}: track count mismatch");
    for (exp, act) in expected.iter().zip(actual.iter()) {
        match (&exp.audio, act) {
            (StemChannels::Mono(e), StemChannels::Mono(a)) => {
                assert_eq!(e.len(), a.len(), "{label}: mono len mismatch");
                for (i, (&es, &as_)) in e.iter().zip(a.iter()).enumerate() {
                    assert!(
                        (es - as_).abs() < 1e-6,
                        "{label}: mono sample {i} mismatch: {es} vs {as_}"
                    );
                }
            }
            (StemChannels::Stereo([el, er]), StemChannels::Stereo([al, ar])) => {
                assert_eq!(el.len(), al.len(), "{label}: stereo L len mismatch");
                assert_eq!(er.len(), ar.len(), "{label}: stereo R len mismatch");
                for (i, (&es, &as_)) in el.iter().zip(al.iter()).enumerate() {
                    assert!(
                        (es - as_).abs() < 1e-6,
                        "{label}: stereo L sample {i} mismatch: {es} vs {as_}"
                    );
                }
                for (i, (&es, &as_)) in er.iter().zip(ar.iter()).enumerate() {
                    assert!(
                        (es - as_).abs() < 1e-6,
                        "{label}: stereo R sample {i} mismatch: {es} vs {as_}"
                    );
                }
            }
            _ => panic!("{label}: channel kind mismatch"),
        }
    }
}

