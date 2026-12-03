//! Deterministic 24-bit TPDF dither & quantization (`docs/FEASIBILITY.md` §3.2).

const SEED_ROUGHCUT: u64 = 0x524F_5547_4843_5554;
const SCALE_24: f64 = 8_388_607.0;
const MIN_I24: i32 = -8_388_608;
const MAX_I24: i32 = 8_388_607;

/// Deterministic SplitMix64 PRNG for bit-reproducible TPDF dithering.
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl Default for SplitMix64 {
    fn default() -> Self {
        Self::new(SEED_ROUGHCUT)
    }
}

impl SplitMix64 {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Returns a uniform float in `[-0.5, 0.5)`.
    #[inline]
    fn next_uniform_bipolar(&mut self) -> f64 {
        // Use top 53 bits for exact IEEE 754 mantissa precision in [0, 1).
        let u = ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64));
        u - 0.5
    }

    /// Returns a triangular PDF dither sample in `[-1.0, 1.0)` LSB.
    #[inline]
    pub fn next_tpdf(&mut self) -> f64 {
        self.next_uniform_bipolar() + self.next_uniform_bipolar()
    }
}

/// Sanitizes non-finite samples to `0.0` and clamps to `[-1.0, 1.0]`.
#[inline]
#[must_use]
pub fn sanitize_unit_sample(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Quantizes stereo `f32` channels to interleaved 24-bit signed integers (`[-2^23, 2^23 - 1]`)
/// with deterministic ±1 LSB TPDF dither (-144.5 dBFS).
#[must_use]
pub fn quantize_stereo_24bit_tpdf(left: &[f32], right: &[f32]) -> Vec<i32> {
    let n = left.len().min(right.len());
    let mut out = Vec::with_capacity(n * 2);
    let mut rng = SplitMix64::default();

    for (&l, &r) in left[..n].iter().zip(&right[..n]) {
        let dl = (f64::from(sanitize_unit_sample(l)) * SCALE_24 + rng.next_tpdf()).round() as i32;
        let dr = (f64::from(sanitize_unit_sample(r)) * SCALE_24 + rng.next_tpdf()).round() as i32;
        out.push(dl.clamp(MIN_I24, MAX_I24));
        out.push(dr.clamp(MIN_I24, MAX_I24));
    }

    out
}

/// Quantizes stereo `f32` channels and appends packed 24-bit little-endian signed integers
/// (`L` then `R`, 3 bytes per sample) to `out_le24` using the provided `SplitMix64` state.
pub fn quantize_stereo_24bit_tpdf_bytes(
    left: &[f32],
    right: &[f32],
    rng: &mut SplitMix64,
    out_le24: &mut Vec<u8>,
) {
    let n = left.len().min(right.len());
    out_le24.reserve(n * 6);

    for (&l, &r) in left[..n].iter().zip(&right[..n]) {
        let dl = ((f64::from(sanitize_unit_sample(l)) * SCALE_24 + rng.next_tpdf()).round()
            as i32)
            .clamp(MIN_I24, MAX_I24);
        let dr = ((f64::from(sanitize_unit_sample(r)) * SCALE_24 + rng.next_tpdf()).round()
            as i32)
            .clamp(MIN_I24, MAX_I24);
        out_le24.extend_from_slice(&dl.to_le_bytes()[..3]);
        out_le24.extend_from_slice(&dr.to_le_bytes()[..3]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn chunked_24bit_bytes_matches_full_slice_quantizer() {
        let frames = 16_384 * 2 + 317;
        let mut left = Vec::with_capacity(frames);
        let mut right = Vec::with_capacity(frames);
        for i in 0..frames {
            let t = i as f32 / 48_000.0;
            left.push(0.75 * (2.0 * PI * 220.0 * t).sin());
            right.push(0.75 * (2.0 * PI * 330.0 * t).sin());
        }
        // Exercise boundary / non-finite sample sanitization across chunk boundaries.
        left[0] = -1.0;
        right[0] = 1.0;
        left[16_383] = f32::NAN;
        right[16_384] = f32::INFINITY;
        left[frames - 1] = -1.5;
        right[frames - 1] = 1.5;

        let expected_i32 = quantize_stereo_24bit_tpdf(&left, &right);
        let mut expected_bytes = Vec::with_capacity(expected_i32.len() * 3);
        for s in expected_i32 {
            expected_bytes.extend_from_slice(&s.to_le_bytes()[..3]);
        }

        let mut rng = SplitMix64::default();
        let mut scratch = Vec::with_capacity(16_384 * 6);
        let mut streamed_bytes = Vec::with_capacity(frames * 6);
        for (cl, cr) in left.chunks(16_384).zip(right.chunks(16_384)) {
            scratch.clear();
            quantize_stereo_24bit_tpdf_bytes(cl, cr, &mut rng, &mut scratch);
            streamed_bytes.extend_from_slice(&scratch);
        }

        assert_eq!(streamed_bytes, expected_bytes);
    }
}
