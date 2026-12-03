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
