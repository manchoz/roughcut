//! Multi-format export pipeline (`docs/SPECS.md` §4). Implemented in Milestone 4.
//!
//! Includes a temporary 24-bit WAV preview helper so Milestone 2 pipelines can be auditioned
//! from `roughcut-cli --preview-wav`.

use std::fs;
use std::io;
use std::path::Path;

/// Writes a 24-bit integer stereo PCM WAV preview directly from normalized `f32` master buffers.
pub fn write_preview_wav_24bit(
    path: &Path,
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
) -> Result<(), io::Error> {
    if left.len() != right.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "left and right stereo buffers must have equal length",
        ));
    }
    if sample_rate == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "sample rate must be greater than zero",
        ));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).map_err(hound_to_io)?;
    const SCALE_24: f64 = 8_388_607.0;

    for (&l, &r) in left.iter().zip(right.iter()) {
        let ql = (f64::from(if l.is_finite() { l.clamp(-1.0, 1.0) } else { 0.0 }) * SCALE_24)
            .round() as i32;
        let qr = (f64::from(if r.is_finite() { r.clamp(-1.0, 1.0) } else { 0.0 }) * SCALE_24)
            .round() as i32;
        writer.write_sample(ql).map_err(hound_to_io)?;
        writer.write_sample(qr).map_err(hound_to_io)?;
    }

    writer.finalize().map_err(hound_to_io)
}

fn hound_to_io(err: hound::Error) -> io::Error {
    match err {
        hound::Error::IoError(io_err) => io_err,
        other => io::Error::other(other),
    }
}

#[cfg(test)]
mod tests {
    use super::write_preview_wav_24bit;
    use crate::ingest::{load_session, IngestOptions, StemChannels};
    use std::f32::consts::PI;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static EXPORT_TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let id = EXPORT_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "roughcut_export_{prefix}_{}_{}",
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

    #[test]
    fn write_preview_wav_24bit_roundtrip_and_sanitization() {
        let dir = TempDirGuard::new("roundtrip");
        let out_path = dir.path().join("nested").join("preview.wav");
        let sr = 48_000u32;
        let frames = 1024usize;

        let mut left: Vec<f32> = (0..frames)
            .map(|i| 0.5 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        let mut right: Vec<f32> = (0..frames)
            .map(|i| 0.25 * (2.0 * PI * 880.0 * i as f32 / sr as f32).sin())
            .collect();

        // Inject over-scale, NaN, and Inf values to verify clamping + sanitization.
        left[10] = 1.75;
        right[10] = -1.75;
        left[11] = f32::NAN;
        right[11] = f32::INFINITY;

        write_preview_wav_24bit(&out_path, &left, &right, sr).expect("write 24-bit wav");

        let session = load_session(&out_path, &IngestOptions::default()).expect("reload preview wav");
        assert_eq!(session.metadata.sample_rate, sr);
        assert_eq!(session.metadata.bit_depth, 24);
        assert_eq!(session.metadata.num_frames, frames);

        let StemChannels::Stereo([dec_l, dec_r]) = &session.tracks[0].audio else {
            panic!("expected stereo track");
        };
        for i in 20..frames {
            assert!((dec_l[i] - left[i]).abs() < 1e-5, "L mismatch at {i}");
            assert!((dec_r[i] - right[i]).abs() < 1e-5, "R mismatch at {i}");
        }
        assert!((dec_l[10] - 1.0).abs() < 1e-5);
        assert!((dec_r[10] - (-1.0)).abs() < 1e-5);
        assert_eq!(dec_l[11], 0.0);
        assert_eq!(dec_r[11], 0.0);
    }

    #[test]
    fn write_preview_wav_24bit_rejects_invalid_inputs() {
        let dir = TempDirGuard::new("invalid");
        let out_path = dir.path().join("bad.wav");

        let mismatch = write_preview_wav_24bit(&out_path, &[0.0, 0.1], &[0.0], 48_000).unwrap_err();
        assert_eq!(mismatch.kind(), io::ErrorKind::InvalidInput);

        let zero_sr = write_preview_wav_24bit(&out_path, &[0.0], &[0.0], 0).unwrap_err();
        assert_eq!(zero_sr.kind(), io::ErrorKind::InvalidInput);
    }
}
