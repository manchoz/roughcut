//! PROTOTYPE — THROWAWAY (issue #20). Not production code: no tests, minimal error handling.
//!
//! Question: what should generative, per-Stem MP4 clips look like?
//! Renders three radically different variants from a real session slice, each as an MP4
//! (with the finalized audio) plus an `index.html` switcher (←/→ cycles, S toggles safe zones).
//!
//! `cargo run --release -p roughcut-core --example prototype_clip_looks -- <INPUT>
//!    [--start SEC] [--dur SEC] [--flavor swiss-71|tube-60|brit-70|us-2520|vca-bus|match]
//!    [--variant A|B|C|all] [--title TEXT] [--half] [--out DIR]`

use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
use rayon::prelude::*;
use roughcut_core::config::FlavorEngine;
use roughcut_core::dsp::{
    prepare_session_owned, process_prepared_session, BypassMode, MasteringFlavor,
    PassthroughFlavor, PipelineOptions,
};
use roughcut_core::export::write_preview_wav_24bit;
use roughcut_core::flavors::create_flavor;
use roughcut_core::ingest::{load_session, IngestOptions, StemChannels};
use std::f32::consts::{PI, TAU};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const MONO: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.otf");
const SANS: &[u8] = include_bytes!("../../../assets/fonts/InterVariable.ttf");
const NB: usize = 16;
const FFT: usize = 2048;

// ---------------------------------------------------------------- args

struct Args {
    input: PathBuf,
    start: f64,
    dur: f64,
    flavor: String,
    variants: Vec<char>,
    title: Option<String>,
    half: bool,
    out: PathBuf,
}

fn parse_args() -> Args {
    let mut a = Args {
        input: PathBuf::new(),
        start: 120.0,
        dur: 20.0,
        flavor: "swiss-71".into(),
        variants: vec!['A', 'B', 'C', 'D', 'E', 'F'],
        title: None,
        half: false,
        out: PathBuf::from("/tmp/rc_proto"),
    };
    let mut it = std::env::args().skip(1);
    while let Some(s) = it.next() {
        match s.as_str() {
            "--start" => a.start = it.next().unwrap().parse().unwrap(),
            "--dur" => a.dur = it.next().unwrap().parse().unwrap(),
            "--flavor" => a.flavor = it.next().unwrap(),
            "--title" => a.title = it.next(),
            "--half" => a.half = true,
            "--out" => a.out = it.next().unwrap().into(),
            "--variant" => {
                let v = it.next().unwrap().to_uppercase();
                if v != "ALL" {
                    a.variants = v.chars().filter(|c| c.is_ascii_alphabetic()).collect();
                }
            }
            _ => a.input = s.into(),
        }
    }
    a
}

// ---------------------------------------------------------------- analysis

#[derive(Clone, Copy, PartialEq, Debug)]
enum Character {
    Low,
    Pulse,
    Body,
    Lead,
    Air,
}

impl Character {
    fn label(self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::Pulse => "PULSE",
            Self::Body => "BODY",
            Self::Lead => "LEAD",
            Self::Air => "AIR",
        }
    }
    fn idx(self) -> usize {
        self as usize
    }
}

struct Feat {
    level: Vec<f32>,
    hit: Vec<f32>,
    bands: Vec<[f32; NB]>,
    events: Vec<(usize, f32)>,
    ref_db: f32,
    low_share: f32,
    centroid: f32,
    width: f32,
    spread: f32,
    event_rate: f32,
}

struct Stem {
    ch: Character,
    dup: usize,
    color: [f32; 3],
    f: Feat,
}

fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -TAU / len as f32;
        for i in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (s, c) = (ang * k as f32).sin_cos();
                let (a, b) = (i + k, i + k + len / 2);
                let tr = re[b] * c - im[b] * s;
                let ti = re[b] * s + im[b] * c;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

fn pct(v: &[f32], q: f32) -> f32 {
    let mut s: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
    if s.is_empty() {
        return -120.0;
    }
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[((s.len() - 1) as f32 * q) as usize]
}

fn analyze(l: &[f32], r: &[f32], sr: u32, fps: u32, nf: usize) -> Feat {
    let n = l.len().min(r.len());
    let hop = (sr / fps) as usize;
    let win: Vec<f32> = (0..FFT).map(|k| 0.5 - 0.5 * (TAU * k as f32 / FFT as f32).cos()).collect();
    let edges: Vec<f32> = (0..=NB).map(|k| 40.0 * 400f32.powf(k as f32 / NB as f32)).collect();
    let bin_hz = sr as f32 / FFT as f32;
    let (mut low, mut tot, mut cen, mut mid, mut side) = (0f64, 0f64, 0f64, 0f64, 0f64);
    let mut level_db = vec![0f32; nf];
    let mut bands_db = vec![[0f32; NB]; nf];
    let (mut re, mut im) = (vec![0f32; FFT], vec![0f32; FFT]);
    for fi in 0..nf {
        let a = (fi * hop).min(n);
        let b = (a + hop).min(n);
        let mut ms = 0f64;
        for i in a..b {
            let (m, s) = ((l[i] + r[i]) * 0.5, (l[i] - r[i]) * 0.5);
            ms += f64::from(l[i] * l[i] + r[i] * r[i]) * 0.5;
            mid += f64::from(m * m);
            side += f64::from(s * s);
        }
        level_db[fi] = 10.0 * ((ms / (b - a).max(1) as f64) as f32 + 1e-12).log10();
        let c = a + hop / 2;
        for k in 0..FFT {
            let i = c as isize + k as isize - (FFT / 2) as isize;
            re[k] = if i >= 0 && (i as usize) < n {
                win[k] * (l[i as usize] + r[i as usize]) * 0.5
            } else {
                0.0
            };
            im[k] = 0.0;
        }
        fft(&mut re, &mut im);
        let mut acc = [0f32; NB];
        let mut cnt = [0u32; NB];
        let mut bi = 0;
        for bin in 1..FFT / 2 {
            let f = bin as f32 * bin_hz;
            let p = re[bin] * re[bin] + im[bin] * im[bin];
            tot += f64::from(p);
            cen += f64::from(p * f);
            if f < 180.0 {
                low += f64::from(p);
            }
            while bi < NB && f >= edges[bi + 1] {
                bi += 1;
            }
            if bi < NB && f >= edges[0] {
                acc[bi] += p;
                cnt[bi] += 1;
            }
        }
        for k in 0..NB {
            bands_db[fi][k] = 10.0 * (acc[k] / cnt[k].max(1) as f32 + 1e-14).log10();
        }
    }
    let ref_db = pct(&level_db, 0.95);
    let gmax = bands_db.iter().flat_map(|b| b.iter()).fold(-200f32, |m, &x| m.max(x));
    let mut level = vec![0f32; nf];
    let mut bands = vec![[0f32; NB]; nf];
    let mut flux = vec![0f32; nf];
    let (mut sl, mut sb, mut prev_raw) = (0f32, [0f32; NB], [0f32; NB]);
    for fi in 0..nf {
        let x = ((level_db[fi] - (ref_db - 30.0)) / 30.0).clamp(0.0, 1.0);
        sl += (x - sl) * if x > sl { 0.7 } else { 0.15 };
        level[fi] = sl;
        let mut fl = 0.0;
        for k in 0..NB {
            let bn = ((bands_db[fi][k] - (gmax - 50.0)) / 50.0).clamp(0.0, 1.0);
            if fi > 0 {
                fl += (bn - prev_raw[k]).max(0.0);
            }
            prev_raw[k] = bn;
            sb[k] += (bn - sb[k]) * if bn > sb[k] { 0.6 } else { 0.18 };
            bands[fi][k] = sb[k];
        }
        flux[fi] = fl;
    }
    let norm = pct(&flux, 0.98).max(1e-6);
    let raw: Vec<f32> = flux.iter().map(|f| (f / norm).clamp(0.0, 1.0)).collect();
    let mut hit = vec![0f32; nf];
    let mut events = Vec::new();
    let mut last = -10isize;
    let mut h = 0f32;
    for fi in 0..nf {
        h = raw[fi].max(h * 0.82);
        hit[fi] = h;
        let pk = raw[fi] > 0.55
            && (fi == 0 || raw[fi] >= raw[fi - 1])
            && (fi + 1 >= nf || raw[fi] >= raw[fi + 1]);
        if pk && fi as isize - last >= 4 {
            events.push((fi, raw[fi]));
            last = fi as isize;
        }
    }
    let dur = nf as f32 / fps as f32;
    Feat {
        level,
        hit,
        bands,
        ref_db,
        low_share: (low / tot.max(1e-20)) as f32,
        centroid: (cen / tot.max(1e-20)) as f32,
        width: (side / (mid + side).max(1e-20)) as f32,
        spread: pct(&level_db, 0.9) - pct(&level_db, 0.3),
        event_rate: events.len() as f32 / dur.max(1e-3),
        events,
    }
}

fn classify(f: &Feat) -> Character {
    if f.low_share > 0.45 {
        Character::Low
    } else if f.event_rate > 1.2 && f.spread > 8.0 {
        Character::Pulse
    } else if f.width > 0.25 {
        Character::Air
    } else if f.centroid > 2500.0 {
        Character::Lead
    } else {
        Character::Body
    }
}

// ---------------------------------------------------------------- palette

struct Palette {
    c: [[f32; 3]; 5],
    bg: [f32; 3],
    accent: [f32; 3],
    badge: &'static str,
}

fn palette(flavor: &str) -> Palette {
    let (c, bg, badge) = match flavor {
        "tube-60" => (
            [[0.55, 0.95, 0.15], [1.0, 0.7, 0.1], [0.3, 0.9, 0.5], [0.9, 1.0, 0.6], [0.2, 0.8, 0.8]],
            [0.012, 0.02, 0.01],
            "TUBE 60",
        ),
        "brit-70" => (
            [[0.2, 0.4, 1.0], [0.65, 0.3, 1.0], [0.3, 0.75, 1.0], [0.85, 0.92, 1.0], [0.5, 0.4, 0.9]],
            [0.008, 0.012, 0.03],
            "BRIT 70",
        ),
        "us-2520" => (
            [[0.0, 0.7, 0.85], [1.0, 0.45, 0.15], [0.1, 0.9, 0.75], [0.9, 1.0, 1.0], [0.4, 0.6, 1.0]],
            [0.006, 0.018, 0.022],
            "US 2520",
        ),
        "vca-bus" => (
            [[0.6, 0.25, 1.0], [1.0, 0.25, 0.7], [0.3, 0.5, 1.0], [0.2, 0.95, 1.0], [0.9, 0.6, 1.0]],
            [0.018, 0.008, 0.03],
            "VCA BUS",
        ),
        "match" => (
            [[0.95, 0.6, 0.3], [1.0, 1.0, 1.0], [0.7, 0.75, 0.82], [1.0, 0.82, 0.55], [0.55, 0.65, 0.8]],
            [0.014, 0.014, 0.016],
            "MATCH",
        ),
        _ => (
            [[1.0, 0.22, 0.45], [1.0, 0.55, 0.2], [0.95, 0.35, 0.8], [1.0, 0.85, 0.65], [0.6, 0.4, 1.0]],
            [0.024, 0.008, 0.018],
            "SWISS 71",
        ),
    };
    Palette { accent: c[0], c, bg, badge }
}

// ---------------------------------------------------------------- framebuffer

struct Fb {
    w: usize,
    h: usize,
    p: Vec<[f32; 3]>,
}

impl Fb {
    fn new(w: usize, h: usize) -> Self {
        Self { w, h, p: vec![[0.0; 3]; w * h] }
    }
    fn add(&mut self, x: f32, y: f32, c: [f32; 3]) {
        if !(x >= 0.0 && y >= 0.0) {
            return;
        }
        let (x0, y0) = (x as usize, y as usize);
        if x0 + 1 >= self.w || y0 + 1 >= self.h {
            return;
        }
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        for (dx, dy, wt) in [
            (0, 0, (1.0 - fx) * (1.0 - fy)),
            (1, 0, fx * (1.0 - fy)),
            (0, 1, (1.0 - fx) * fy),
            (1, 1, fx * fy),
        ] {
            let p = &mut self.p[(y0 + dy) * self.w + x0 + dx];
            p[0] += c[0] * wt;
            p[1] += c[1] * wt;
            p[2] += c[2] * wt;
        }
    }
    fn line(&mut self, a: (f32, f32), b: (f32, f32), c: [f32; 3]) {
        let d = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        let n = d.ceil().max(1.0) as usize;
        if n > 4000 {
            return;
        }
        for i in 0..n {
            let t = i as f32 / n as f32;
            self.add(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, c);
        }
    }
    fn bloom(&mut self, strength: f32, passes: usize) {
        let d = 4;
        let (bw, bh) = (self.w / d, self.h / d);
        let mut s = vec![[0f32; 3]; bw * bh];
        for y in 0..bh {
            for x in 0..bw {
                let mut acc = [0f32; 3];
                for yy in 0..d {
                    for xx in 0..d {
                        let p = self.p[(y * d + yy) * self.w + x * d + xx];
                        for k in 0..3 {
                            acc[k] += p[k];
                        }
                    }
                }
                s[y * bw + x] = acc.map(|v| v / (d * d) as f32);
            }
        }
        let r = 5isize;
        let mut tmp = s.clone();
        for _ in 0..passes {
            for y in 0..bh {
                for x in 0..bw {
                    let mut acc = [0f32; 3];
                    for o in -r..=r {
                        let xx = (x as isize + o).clamp(0, bw as isize - 1) as usize;
                        let p = s[y * bw + xx];
                        for k in 0..3 {
                            acc[k] += p[k];
                        }
                    }
                    tmp[y * bw + x] = acc.map(|v| v / (2 * r + 1) as f32);
                }
            }
            for y in 0..bh {
                for x in 0..bw {
                    let mut acc = [0f32; 3];
                    for o in -r..=r {
                        let yy = (y as isize + o).clamp(0, bh as isize - 1) as usize;
                        let p = tmp[yy * bw + x];
                        for k in 0..3 {
                            acc[k] += p[k];
                        }
                    }
                    s[y * bw + x] = acc.map(|v| v / (2 * r + 1) as f32);
                }
            }
        }
        for y in 0..self.h {
            let sy = (y as f32 / d as f32 - 0.5).clamp(0.0, (bh - 1) as f32);
            let (y0, fy) = (sy as usize, sy.fract());
            let y1 = (y0 + 1).min(bh - 1);
            for x in 0..self.w {
                let sx = (x as f32 / d as f32 - 0.5).clamp(0.0, (bw - 1) as f32);
                let (x0, fx) = (sx as usize, sx.fract());
                let x1 = (x0 + 1).min(bw - 1);
                let p = &mut self.p[y * self.w + x];
                for k in 0..3 {
                    let v = (s[y0 * bw + x0][k] * (1.0 - fx) + s[y0 * bw + x1][k] * fx) * (1.0 - fy)
                        + (s[y1 * bw + x0][k] * (1.0 - fx) + s[y1 * bw + x1][k] * fx) * fy;
                    p[k] += v * strength;
                }
            }
        }
    }
}

fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}
fn h01(x: u32) -> f32 {
    hash(x) as f32 / u32::MAX as f32
}
fn gauss(seed: u32) -> f32 {
    let u1 = h01(seed).max(1e-7);
    let u2 = h01(seed ^ 0x9e37_79b9);
    (-2.0 * u1.ln()).sqrt() * (TAU * u2).cos()
}
fn lattice(i: i32, j: i32, k: i32) -> f32 {
    h01((i as u32).wrapping_mul(73_856_093) ^ (j as u32).wrapping_mul(19_349_663) ^ (k as u32).wrapping_mul(83_492_791)) * 2.0 - 1.0
}
fn vnoise(x: f32, y: f32, z: f32) -> f32 {
    let (xi, yi, zi) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
    let s = |t: f32| t * t * (3.0 - 2.0 * t);
    let (fx, fy, fz) = (s(x - xi as f32), s(y - yi as f32), s(z - zi as f32));
    let l = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let c = |dx, dy, dz| lattice(xi + dx, yi + dy, zi + dz);
    l(
        l(l(c(0, 0, 0), c(1, 0, 0), fx), l(c(0, 1, 0), c(1, 1, 0), fx), fy),
        l(l(c(0, 0, 1), c(1, 0, 1), fx), l(c(0, 1, 1), c(1, 1, 1), fx), fy),
        fz,
    )
}
fn fbm(x: f32, y: f32, z: f32) -> f32 {
    vnoise(x, y, z) * 0.6 + vnoise(x * 2.1, y * 2.1, z * 2.1) * 0.3 + vnoise(x * 4.3, y * 4.3, z * 4.3) * 0.1
}

#[derive(Clone, Copy)]
struct Cam {
    yaw: f32,
    pitch: f32,
    dist: f32,
    f: f32,
    cx: f32,
    cy: f32,
}

impl Cam {
    fn proj(&self, p: [f32; 3]) -> Option<(f32, f32, f32)> {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let x = p[0] * cy - p[2] * sy;
        let z = p[0] * sy + p[2] * cy;
        let y = p[1] * cp - z * sp;
        let z = p[1] * sp + z * cp + self.dist;
        (z > 0.2).then_some((self.cx + self.f * x / z, self.cy - self.f * y / z, z))
    }
}

fn rot(p: [f32; 3], ax: f32, ay: f32) -> [f32; 3] {
    let (sa, ca) = ax.sin_cos();
    let (sb, cb) = ay.sin_cos();
    let y = p[1] * ca - p[2] * sa;
    let z = p[1] * sa + p[2] * ca;
    [p[0] * cb + z * sb, y, -p[0] * sb + z * cb]
}

fn scale3(c: [f32; 3], s: f32) -> [f32; 3] {
    [c[0] * s, c[1] * s, c[2] * s]
}

// ---------------------------------------------------------------- context

struct Ctx {
    w: usize,
    h: usize,
    s: f32,
    fps: u32,
    nf: usize,
    stems: Vec<Stem>,
    master: Feat,
    pal: Palette,
    title: String,
    info: String,
    targets: Vec<Vec<[f32; 3]>>,
    mono: FontRef<'static>,
    sans: FontRef<'static>,
    traj: Vec<Vec<[f32; 3]>>,
    heads: Vec<Vec<f32>>,
}

// ---------------------------------------------------------------- variant A: latent surface

fn render_a(c: &Ctx, fi: usize) -> Fb {
    let t = fi as f32 / c.fps as f32;
    let mut fb = Fb::new(c.w, c.h);
    let cam = Cam {
        yaw: 0.6 + t * 0.07,
        pitch: 0.6,
        dist: 2.35,
        f: 0.95 * c.w as f32,
        cx: c.w as f32 * 0.5,
        cy: c.h as f32 * 0.40,
    };
    let n = c.stems.len();
    let centers: Vec<(f32, f32)> = (0..n)
        .map(|i| {
            if n == 1 {
                (0.0, 0.0)
            } else {
                let a = TAU * i as f32 / n as f32;
                (0.55 * a.cos(), 0.55 * a.sin())
            }
        })
        .collect();
    let rings: Vec<Vec<(f32, f32)>> = c
        .stems
        .iter()
        .map(|s| {
            s.f.events
                .iter()
                .filter(|(e, _)| *e <= fi && fi - *e < 60)
                .map(|(e, amp)| ((fi - e) as f32 / c.fps as f32, *amp))
                .collect()
        })
        .collect();
    let g = if c.w >= 1000 { 200 } else { 120 };
    let base = scale3(c.pal.c[2], 0.16);
    for gi in 0..g {
        for gj in 0..g {
            let x = -1.25 + 2.5 * gi as f32 / (g - 1) as f32;
            let z = -1.25 + 2.5 * gj as f32 / (g - 1) as f32;
            let (mut hs, mut col, mut ws) = (0f32, [0f32; 3], 0f32);
            for (si, s) in c.stems.iter().enumerate() {
                let lv = s.f.level[fi];
                let (dx, dz) = (x - centers[si].0, z - centers[si].1);
                let d2 = dx * dx + dz * dz;
                let d = d2.sqrt();
                let ph = si as f32 * 1.7;
                let v = match s.ch {
                    Character::Low => lv * 0.34 * (-d2 / 0.16).exp() * (1.0 + 0.25 * s.f.hit[fi]),
                    Character::Pulse => rings[si]
                        .iter()
                        .map(|(age, amp)| {
                            let r = age * 1.3;
                            amp * 0.16 * (-(d - r).powi(2) / 0.003).exp() * (-age * 1.6).exp()
                        })
                        .sum::<f32>()
                        + lv * 0.05 * (-d2 / 0.02).exp(),
                    Character::Body => {
                        lv * 0.13 * (6.0 * x + t * 1.3 + ph).sin() * (6.0 * z - t * 0.9 + ph).cos() * (-d2 / 0.35).exp()
                    }
                    Character::Lead => {
                        let k = (14.0 + s.f.centroid / 250.0).min(40.0);
                        lv * 0.07 * (k * d - t * 9.0).sin() * (-d2 / 0.1).exp()
                    }
                    Character::Air => lv * (0.1 + 0.3 * s.f.width) * fbm(x * 2.5 + t * 0.25, z * 2.5, t * 0.35 + ph) * (-d2 / 0.6).exp(),
                };
                let v = v * 2.2;
                hs += v;
                let a = v.abs();
                for k in 0..3 {
                    col[k] += s.color[k] * a;
                }
                ws += a;
            }
            let col = if ws > 1e-5 { col.map(|v| v / ws) } else { [1.0; 3] };
            let inten = (5.0 * ws).min(3.0);
            let edge = (1.0 - (x * x + z * z).sqrt() / 1.75).clamp(0.0, 1.0);
            if let Some((sx, sy, dz)) = cam.proj([x, hs, z]) {
                let fade = ((4.4 - dz) / 2.2).clamp(0.12, 1.0) * edge;
                let cc = [
                    base[0] + col[0] * inten * 0.5,
                    base[1] + col[1] * inten * 0.5,
                    base[2] + col[2] * inten * 0.5,
                ];
                fb.add(sx, sy, scale3(cc, fade * 2.2));
            }
        }
    }
    fb.bloom(1.1, 3);
    fb
}

// ---------------------------------------------------------------- variant B: neon knots

fn render_b(c: &Ctx, fi: usize) -> Fb {
    let t = fi as f32 / c.fps as f32;
    let (w, h) = (c.w as f32, c.h as f32);
    let mut fb = Fb::new(c.w, c.h);
    // synthwave floor
    let fcam = Cam { yaw: 0.0, pitch: 0.18, dist: 0.0, f: 0.9 * w, cx: w * 0.5, cy: h * 0.5 };
    let mh = c.master.hit[fi];
    let fcol = scale3(c.pal.c[1], 0.05 + 0.12 * mh);
    let scroll = (t * 1.6) % 1.0;
    for k in 0..40 {
        let z = 1.0 + k as f32 - scroll;
        if let (Some(a), Some(b)) = (fcam.proj([-14.0, -1.4, z]), fcam.proj([14.0, -1.4, z])) {
            fb.line((a.0, a.1), (b.0, b.1), scale3(fcol, (6.0 / z).min(1.0)));
        }
    }
    for k in -14..=14 {
        let x = k as f32;
        if let (Some(a), Some(b)) = (fcam.proj([x, -1.4, 0.6]), fcam.proj([x, -1.4, 40.0])) {
            fb.line((a.0, a.1), (b.0, b.1), scale3(fcol, 0.6));
        }
    }
    let cam = Cam { yaw: 0.0, pitch: 0.0, dist: 3.4, f: 0.95 * w, cx: w * 0.5, cy: h * 0.42 };
    let n = c.stems.len();
    let m = if c.w >= 1000 { 900 } else { 600 };
    for (i, s) in c.stems.iter().enumerate() {
        let rr = 0.38 + 0.6 * (i + 1) as f32 / n as f32;
        let sp = 0.25 + 0.1 * i as f32;
        for (trail, tf) in [(0usize, 1.0f32), (2, 0.4), (5, 0.15)] {
            let ff = fi.saturating_sub(trail);
            let tt = ff as f32 / c.fps as f32;
            let lv = s.f.level[ff];
            let hit = s.f.hit[ff];
            let bands = &s.f.bands[ff];
            let (ax, ay) = (tt * sp + i as f32, tt * sp * 0.7 + 2.0 * i as f32);
            let (p, q, tube) = match s.ch {
                Character::Low => (1.0, 0.0, 0.0),
                Character::Pulse => (1.0, 14.0, 0.04 + 0.28 * hit),
                Character::Body => (2.0, 3.0, 0.32 * (0.6 + 0.5 * lv)),
                Character::Lead => (3.0, 7.0, 0.22),
                Character::Air => (5.0, 4.0, 0.2),
            };
            let scale = rr * if s.ch == Character::Low { 1.0 + 0.15 * lv } else { 1.0 } * (1.0 + 0.12 * s.dup as f32);
            let col = scale3(s.color, (0.15 + 1.1 * lv) * tf);
            let mut prev: Option<(f32, f32)> = None;
            for j in 0..=m {
                let th = TAU * j as f32 / m as f32;
                let bk = ((j * NB * 2 / m) % (NB * 2)).min(NB * 2 - 1);
                let band = bands[if bk < NB { bk } else { NB * 2 - 1 - bk }];
                let r_def = 1.0 + 0.14 * band;
                let rad = (1.0 + tube * (q * th).cos()) * r_def;
                let mut pt = [rad * (p * th).cos(), rad * (p * th).sin(), tube * (q * th).sin()];
                if s.ch == Character::Air {
                    let jn = 0.08 * lv * (0.5 + s.f.width);
                    pt = [pt[0] + jn * gauss(j as u32 * 3 + ff as u32 * 7919), pt[1] + jn * gauss(j as u32 * 5 + 11 + ff as u32 * 104_729), pt[2]];
                }
                let pt = rot(scale3(pt, scale * 0.68), ax, ay);
                if let Some((sx, sy, dz)) = cam.proj(pt) {
                    let depth = ((5.0 - dz) / 2.5).clamp(0.2, 1.2);
                    let cc = scale3(col, depth * 0.55);
                    if s.ch == Character::Air {
                        fb.add(sx, sy, scale3(cc, 2.0));
                    } else if let Some(pp) = prev {
                        fb.line(pp, (sx, sy), cc);
                    }
                    prev = Some((sx, sy));
                } else {
                    prev = None;
                }
            }
        }
    }
    fb.bloom(1.5, 3);
    fb
}

// ---------------------------------------------------------------- variant C: denoise

fn shape(ch: Character, k: usize, n: usize, seed: u32) -> [f32; 3] {
    let u = k as f32 / n as f32;
    match ch {
        Character::Low => {
            let y = 1.0 - 2.0 * (k as f32 + 0.5) / n as f32;
            let r = (1.0 - y * y).sqrt();
            let a = k as f32 * 2.399_963;
            [r * a.cos() * 0.4, y * 0.4, r * a.sin() * 0.4]
        }
        Character::Pulse => {
            let e = k % 12;
            let v = h01(seed + k as u32) * 2.0 - 1.0;
            let (a, b) = (if e & 1 == 0 { -1.0 } else { 1.0 }, if e & 2 == 0 { -1.0 } else { 1.0 });
            let p = match e / 4 {
                0 => [v, a, b],
                1 => [a, v, b],
                _ => [a, b, v],
            };
            scale3(p, 0.5)
        }
        Character::Body => {
            let a = TAU * u * 61.0;
            let b = TAU * u;
            let rr = 1.0 + 0.16 * a.cos();
            scale3([rr * b.cos(), 0.16 * a.sin(), rr * b.sin()], 0.85)
        }
        Character::Lead => {
            let strand = (k % 2) as f32;
            let a = TAU * u * 3.0 + strand * PI;
            [0.5 * a.cos(), -0.95 + 1.9 * u, 0.5 * a.sin()]
        }
        Character::Air => {
            let arm = (k % 3) as f32;
            let r = h01(seed + k as u32 * 7).sqrt() * 1.2;
            let a = arm * TAU / 3.0 + r * 3.5 + 0.25 * gauss(seed + k as u32 * 13) / (r + 0.3);
            [r * a.cos(), 0.04 * gauss(seed + k as u32 * 17), r * a.sin()]
        }
    }
}

fn render_c(c: &Ctx, fi: usize) -> Fb {
    let t = fi as f32 / c.fps as f32;
    let mut fb = Fb::new(c.w, c.h);
    let cam = Cam {
        yaw: t * 0.12,
        pitch: 0.35 + 0.1 * (t * 0.2).sin(),
        dist: 3.1,
        f: 0.95 * c.w as f32,
        cx: c.w as f32 * 0.5,
        cy: c.h as f32 * 0.42,
    };
    let bright = if c.w >= 1000 { 1.0 } else { 0.6 };
    for (si, s) in c.stems.iter().enumerate() {
        let lv = s.f.level[fi];
        let clar = ((lv - 0.08) / 0.7).clamp(0.0, 1.0);
        let clar = clar * clar * (3.0 - 2.0 * clar);
        let hit = s.f.hit[fi];
        let dscale = 1.0 + 0.2 * s.dup as f32;
        let seed = si as u32 * 1_000_003;
        for (k, tg) in c.targets[si].iter().enumerate() {
            let ks = seed + k as u32 * 3;
            let drift = t * 0.05;
            let nz = rot([gauss(ks) * 0.85, gauss(ks + 1) * 0.85, gauss(ks + 2) * 0.85], drift, drift * 1.3);
            let jit = 0.035 * (1.0 - clar);
            let fs = fi as u32 * 7919;
            let tgp = if s.dup % 2 == 1 { rot(*tg, FRAC_PI_2_F, 0.0) } else { *tg };
            let mut p = [0f32; 3];
            for a in 0..3 {
                p[a] = nz[a] + (tgp[a] * dscale - nz[a]) * clar + jit * gauss(ks + a as u32 + fs);
            }
            let p = scale3(p, 0.72 * (1.0 + 0.12 * hit));
            if let Some((sx, sy, dz)) = cam.proj(p) {
                let depth = ((4.6 - dz) / 2.4).clamp(0.2, 1.2);
                fb.add(sx, sy, scale3(s.color, (0.18 + 0.75 * clar) * depth * bright));
            }
        }
    }
    fb.bloom(0.9, 3);
    fb
}
const FRAC_PI_2_F: f32 = PI / 2.0;


// ---------------------------------------------------------------- shared splat

impl Fb {
    fn dot(&mut self, x: f32, y: f32, r: f32, c: [f32; 3]) {
        if r <= 0.8 {
            self.add(x, y, c);
            return;
        }
        let ri = (r * 2.0).ceil() as i32;
        let (xi, yi) = (x as i32, y as i32);
        for dy in -ri..=ri {
            for dx in -ri..=ri {
                let (px, py) = (xi + dx, yi + dy);
                if px < 0 || py < 0 || px as usize >= self.w || py as usize >= self.h {
                    continue;
                }
                let d2 = ((px as f32 - x).powi(2) + (py as f32 - y).powi(2)) / (r * r);
                let wt = (-d2 * 1.5).exp();
                let p = &mut self.p[py as usize * self.w + px as usize];
                for k in 0..3 {
                    p[k] += c[k] * wt;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- variant D: strange attractors

fn deriv(ch: Character, p: [f32; 3], dup: usize) -> [f32; 3] {
    let [x, y, z] = p;
    let j = dup as f32 * 0.04;
    match ch {
        Character::Pulse => [10.0 * (y - x), x * (28.0 + 2.0 * j * 25.0 - z) - y, x * y - 8.0 / 3.0 * z],
        Character::Low => [-y - z, x + 0.2 * y, 0.2 + z * (x - 5.7 - j * 10.0)],
        Character::Body => {
            let (a, b, c, d, e, f) = (0.95, 0.7, 0.6, 3.5, 0.25, 0.1 + j);
            [(z - b) * x - d * y, d * x + (z - b) * y, c + a * z - z * z * z / 3.0 - (x * x + y * y) * (1.0 + e * z) + f * z * x * x * x]
        }
        Character::Lead => {
            let a = 1.89 + j;
            [-a * x - 4.0 * y - 4.0 * z - y * y, -a * y - 4.0 * z - 4.0 * x - z * z, -a * z - 4.0 * x - 4.0 * y - x * x]
        }
        Character::Air => {
            let b = 0.208_186 - j * 0.2;
            [y.sin() - b * x, z.sin() - b * y, x.sin() - b * z]
        }
    }
}

fn attractor_dt(ch: Character) -> f32 {
    match ch {
        Character::Pulse => 0.004,
        Character::Low => 0.02,
        Character::Body => 0.008,
        Character::Lead => 0.004,
        Character::Air => 0.05,
    }
}

const TAIL: usize = 1800;

fn build_trajectory(ch: Character, dup: usize, len: usize) -> Vec<[f32; 3]> {
    let dt = attractor_dt(ch);
    let mut p = match ch {
        Character::Body => [0.1, 0.0, 0.0],
        Character::Lead => [-1.48, -1.51, 2.04],
        Character::Air => [1.1, 1.1, -0.01],
        _ => [0.1, 0.0, 0.0],
    };
    for _ in 0..3000 {
        let k = deriv(ch, p, dup);
        let m = [p[0] + k[0] * dt * 0.5, p[1] + k[1] * dt * 0.5, p[2] + k[2] * dt * 0.5];
        let k2 = deriv(ch, m, dup);
        p = [p[0] + k2[0] * dt, p[1] + k2[1] * dt, p[2] + k2[2] * dt];
    }
    let mut v = Vec::with_capacity(len);
    for _ in 0..len {
        let k = deriv(ch, p, dup);
        let m = [p[0] + k[0] * dt * 0.5, p[1] + k[1] * dt * 0.5, p[2] + k[2] * dt * 0.5];
        let k2 = deriv(ch, m, dup);
        p = [p[0] + k2[0] * dt, p[1] + k2[1] * dt, p[2] + k2[2] * dt];
        v.push(p);
    }
    let n = v.len() as f32;
    let c = [0, 1, 2].map(|a| v.iter().map(|q| q[a]).sum::<f32>() / n);
    let r = v.iter().map(|q| ((q[0] - c[0]).powi(2) + (q[1] - c[1]).powi(2) + (q[2] - c[2]).powi(2)).sqrt()).fold(0f32, f32::max).max(1e-6);
    v.iter().map(|q| [(q[0] - c[0]) / r, (q[1] - c[1]) / r, (q[2] - c[2]) / r]).collect()
}

fn render_d(c: &Ctx, fi: usize) -> Fb {
    let t = fi as f32 / c.fps as f32;
    let mut fb = Fb::new(c.w, c.h);
    let cam = Cam { yaw: t * 0.1, pitch: 0.25, dist: 3.0, f: 0.95 * c.w as f32, cx: c.w as f32 * 0.5, cy: c.h as f32 * 0.415 };
    let n = c.stems.len();
    let bright = if c.w >= 1000 { 1.0 } else { 0.7 };
    for (si, s) in c.stems.iter().enumerate() {
        let tr = &c.traj[si];
        let head = c.heads[si][fi] as usize + TAIL;
        let lv = s.f.level[fi];
        let hit = s.f.hit[fi];
        let sc = 0.62 + 0.38 * (si + 1) as f32 / n as f32;
        let (ax, ay) = (si as f32 * 1.3 + t * 0.03, si as f32 * 2.1);
        let mut prev: Option<(f32, f32)> = None;
        for k in 0..TAIL {
            let q = tr[(head - k).min(tr.len() - 1)];
            let pt = rot(scale3(q, sc), ax, ay);
            let fade = (1.0 - k as f32 / TAIL as f32).powf(1.6);
            if let Some((sx, sy, dz)) = cam.proj(pt) {
                let depth = ((4.6 - dz) / 2.4).clamp(0.25, 1.2);
                let col = scale3(s.color, (0.12 + 0.9 * lv) * fade * depth * 0.5 * bright);
                if let Some(pp) = prev {
                    fb.line(pp, (sx, sy), col);
                }
                if k == 0 {
                    fb.dot(sx, sy, (4.0 + 10.0 * hit) * c.s, scale3(s.color, 1.2 + 2.0 * hit));
                }
                prev = Some((sx, sy));
            } else {
                prev = None;
            }
        }
    }
    fb.bloom(1.3, 3);
    fb
}

// ---------------------------------------------------------------- variant E: spectral skyline

fn render_e(c: &Ctx, fi: usize) -> Fb {
    let t = fi as f32 / c.fps as f32;
    let (w, h) = (c.w as f32, c.h as f32);
    let mut fb = Fb::new(c.w, c.h);
    // data rain
    let ml = c.master.level[fi];
    for k in 0..70u32 {
        let x = h01(k * 7 + 1) * w;
        let sp = 0.25 + 0.6 * h01(k * 7 + 2);
        let len = (60.0 + 260.0 * h01(k * 7 + 3)) * c.s;
        let y = ((h01(k * 7 + 4) + t * sp) % 1.3) * h * 0.62 - len;
        let col = scale3(c.pal.c[3], 0.03 + 0.05 * ml);
        for j in 0..(len / (9.0 * c.s)) as usize {
            let yy = y + j as f32 * 9.0 * c.s;
            let a = j as f32 / (len / (9.0 * c.s));
            fb.dot(x, yy, 1.2 * c.s, scale3(col, a * a * 3.0));
        }
    }
    let cam = Cam { yaw: 0.06 * (t * 0.3).sin(), pitch: -0.2, dist: 0.0, f: 0.85 * w, cx: w * 0.5, cy: h * 0.43 };
    let cam_h = 1.7;
    let n = c.stems.len();
    let per = 4usize;
    let cols = n * per;
    let gap = 0.62;
    let x0 = -(cols as f32 - 1.0) * gap * 0.5 - (n as f32 - 1.0) * 0.2;
    let lag = 3usize;
    let rows = 26usize;
    let frac = (fi % lag) as f32 / lag as f32;
    let base_row = fi / lag;
    // floor grid
    for k in 0..rows {
        let z = 2.4 + (k as f32 + 1.0 - frac) * 0.75;
        if let (Some(a), Some(b)) = (cam.proj([x0 - 2.0, -cam_h, z]), cam.proj([-x0 + 2.0, -cam_h, z])) {
            fb.line((a.0, a.1), (b.0, b.1), scale3(c.pal.c[1], 0.06 * (-z / 14.0).exp()));
        }
    }
    let bw = 0.2;
    for (si, s) in c.stems.iter().enumerate() {
        for k in (0..rows).rev() {
            let Some(r) = base_row.checked_sub(k) else { continue };
            let sf = (r * lag).min(c.nf - 1);
            let z = 2.4 + (k as f32 + 1.0 - frac) * 0.75;
            if z < 1.0 {
                continue;
            }
            let fog = (-z / 11.0).exp();
            let lv = s.f.level[sf];
            let hit = s.f.hit[sf];
            for g in 0..per {
                let band = (0..NB / per).map(|b| s.f.bands[sf][g * NB / per + b]).sum::<f32>() / (NB / per) as f32;
                let hgt = 0.1 + 4.2 * band.powf(1.8) * (0.35 + 0.65 * lv);
                let x = x0 + (si * per + g) as f32 * gap + si as f32 * 0.4;
                let y0 = -cam_h;
                let y1 = y0 + hgt;
                let corners = [[x - bw, z - bw], [x + bw, z - bw], [x + bw, z + bw], [x - bw, z + bw]];
                let pb: Vec<_> = corners.iter().map(|q| cam.proj([q[0], y0, q[1]])).collect();
                let pt: Vec<_> = corners.iter().map(|q| cam.proj([q[0], y1, q[1]])).collect();
                let side = scale3(s.color, 0.22 * fog * (0.4 + lv));
                let top = scale3(s.color, (0.5 + 2.5 * hit * if s.ch == Character::Pulse { 1.0 } else { 0.3 }) * fog * (0.4 + lv));
                for i in 0..4 {
                    if let (Some(a), Some(b)) = (pb[i], pt[i]) {
                        fb.line((a.0, a.1), (b.0, b.1), side);
                    }
                    if let (Some(a), Some(b)) = (pt[i], pt[(i + 1) % 4]) {
                        fb.line((a.0, a.1), (b.0, b.1), top);
                    }
                }
            }
        }
    }
    fb.bloom(1.4, 3);
    fb
}

// ---------------------------------------------------------------- variant F: attention graph

fn bez(a: [f32; 3], b: [f32; 3], c: [f32; 3], t: f32) -> [f32; 3] {
    let u = 1.0 - t;
    [0, 1, 2].map(|k| u * u * a[k] + 2.0 * u * t * b[k] + t * t * c[k])
}

fn render_f(c: &Ctx, fi: usize) -> Fb {
    let t = fi as f32 / c.fps as f32;
    let mut fb = Fb::new(c.w, c.h);
    let cam = Cam { yaw: t * 0.09, pitch: 0.42, dist: 3.0, f: 0.95 * c.w as f32, cx: c.w as f32 * 0.5, cy: c.h as f32 * 0.42 };
    let n = c.stems.len();
    let s_ = c.s;
    let core = [0.0, 0.0, 0.0];
    let rr = 1.0;
    let anchors: Vec<([f32; 3], [f32; 3])> = (0..n)
        .map(|i| {
            let a = TAU * i as f32 / n as f32;
            let d = [a.cos(), 0.0, a.sin()];
            ([d[0] * rr, 0.0, d[2] * rr], d)
        })
        .collect();
    let node = |i: usize, k: usize| -> [f32; 3] {
        let (an, d) = anchors[i];
        let ph = TAU * k as f32 / NB as f32;
        let r = 0.3;
        [an[0] + d[0] * r * ph.cos(), an[1] + r * ph.sin(), an[2] + d[2] * r * ph.cos()]
    };
    let ml = c.master.level[fi];
    // core
    for k in 0..500 {
        let y = 1.0 - 2.0 * (k as f32 + 0.5) / 500.0;
        let r = (1.0 - y * y).sqrt();
        let a = k as f32 * 2.399_963 + t * 0.5;
        let rad = 0.16 * (1.0 + 0.5 * ml + 0.3 * c.master.hit[fi]);
        if let Some((sx, sy, _)) = cam.proj([r * a.cos() * rad, y * rad, r * a.sin() * rad]) {
            fb.add(sx, sy, scale3(c.pal.c[3], 0.35 + 0.6 * ml));
        }
    }
    // attention arcs between stems
    for i in 0..n {
        for j in i + 1..n {
            let (a, b) = (&c.stems[i].f, &c.stems[j].f);
            let (ba, bb) = (&a.bands[fi], &b.bands[fi]);
            let dot: f32 = (0..NB).map(|k| ba[k] * bb[k]).sum();
            let na: f32 = ba.iter().map(|x| x * x).sum::<f32>().sqrt();
            let nb: f32 = bb.iter().map(|x| x * x).sum::<f32>().sqrt();
            let cs = dot / (na * nb).max(1e-6);
            let att = (a.level[fi] * b.level[fi]).sqrt() * cs.powi(4);
            if att < 0.04 {
                continue;
            }
            let (pa, pb) = (anchors[i].0, anchors[j].0);
            let ctrl = [(pa[0] + pb[0]) * 0.25, 0.9, (pa[2] + pb[2]) * 0.25];
            let col = [0, 1, 2].map(|k| (c.stems[i].color[k] + c.stems[j].color[k]) * 0.5);
            let steps = 160;
            for q in 0..steps {
                let tt = q as f32 / steps as f32;
                let flow = ((tt * 12.0 - t * 2.0).fract() < 0.35) as i32 as f32;
                if let Some((sx, sy, _)) = cam.proj(bez(pa, ctrl, pb, tt)) {
                    fb.dot(sx, sy, 1.3 * s_, scale3(col, att * (0.3 + 0.9 * flow)));
                }
            }
        }
    }
    for (i, s) in c.stems.iter().enumerate() {
        let lv = s.f.level[fi];
        let bands = &s.f.bands[fi];
        // ring + spokes to core
        for (k, &bk) in bands.iter().enumerate() {
            let p = node(i, k);
            let q = node(i, (k + 1) % NB);
            if let (Some(a), Some(b)) = (cam.proj(p), cam.proj(q)) {
                fb.line((a.0, a.1), (b.0, b.1), scale3(s.color, 0.12 + 0.3 * lv));
            }
            if let (Some(a), Some(b)) = (cam.proj(p), cam.proj(core)) {
                fb.line((a.0, a.1), (b.0, b.1), scale3(s.color, 0.03 + 0.25 * bk * bk * lv));
            }
            if let Some((sx, sy, _)) = cam.proj(p) {
                fb.dot(sx, sy, (2.0 + 7.0 * bk * (0.3 + lv)) * s_, scale3(s.color, 0.4 + 1.2 * bk * lv));
            }
        }
        // packets on hits
        for &(e, amp) in &s.f.events {
            if e > fi || fi - e >= 24 {
                continue;
            }
            let tt = (fi - e) as f32 / 24.0;
            let a = anchors[i].0;
            let p = [a[0] * (1.0 - tt), 0.0, a[2] * (1.0 - tt)];
            if let Some((sx, sy, _)) = cam.proj(p) {
                fb.dot(sx, sy, (5.0 + 6.0 * amp) * s_, scale3(s.color, 2.5 * amp * (1.0 - tt)));
            }
            for (j, &(b, _)) in anchors.iter().enumerate() {
                if j == i {
                    continue;
                }
                let ctrl = [(a[0] + b[0]) * 0.25, 0.9, (a[2] + b[2]) * 0.25];
                if let Some((sx, sy, _)) = cam.proj(bez(a, ctrl, b, tt)) {
                    fb.dot(sx, sy, (3.0 + 4.0 * amp) * s_, scale3(s.color, 1.5 * amp * (1.0 - tt)));
                }
            }
        }
    }
    fb.bloom(1.2, 3);
    fb
}

// ---------------------------------------------------------------- finalize + HUD

fn finalize(c: &Ctx, fb: &Fb, fi: usize, variant: char) -> Vec<u8> {
    let (w, h) = (c.w, c.h);
    let mut out = vec![0u8; w * h * 4];
    let mh = c.master.hit[fi];
    let ca = if variant == 'B' { ((1.5 + 9.0 * mh) * c.s) as isize } else { 0 };
    let bg = c.pal.bg;
    for y in 0..h {
        let scan = if (variant == 'B' || variant == 'E') && y % 3 == 0 { 0.8 } else { 1.0 };
        for x in 0..w {
            let i = y * w + x;
            let xr = (x as isize + ca).clamp(0, w as isize - 1) as usize;
            let xb = (x as isize - ca).clamp(0, w as isize - 1) as usize;
            let src = [fb.p[y * w + xr][0], fb.p[i][1], fb.p[y * w + xb][2]];
            let (nx, ny) = (x as f32 / w as f32 - 0.5, y as f32 / h as f32 - 0.43);
            let vig = (1.0 - 0.9 * (nx * nx + ny * ny * 0.6)).clamp(0.0, 1.0);
            let d = (h01(i as u32 ^ (fi as u32).wrapping_mul(2_654_435_761)) - 0.5) * 2.0 / 255.0;
            for k in 0..3 {
                let v = (1.0 - (-src[k] * 1.1).exp()).powf(0.85);
                let o = (bg[k] * vig + v * (1.0 - bg[k])) * scan + d;
                out[i * 4 + k] = (o.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
            out[i * 4 + 3] = 255;
        }
    }
    if variant == 'B' && mh > 0.7 {
        let bands = 3 + hash(fi as u32) % 4;
        for b in 0..bands {
            let y0 = (h01(fi as u32 * 31 + b) * h as f32 * 0.7) as usize;
            let bh = ((8.0 + 40.0 * h01(fi as u32 * 17 + b)) * c.s) as usize;
            let dx = ((h01(fi as u32 * 13 + b) - 0.5) * 80.0 * c.s) as isize;
            for y in y0..(y0 + bh).min(h) {
                let row: Vec<u8> = out[y * w * 4..(y + 1) * w * 4].to_vec();
                for x in 0..w {
                    let sx = (x as isize - dx).rem_euclid(w as isize) as usize;
                    out[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&row[sx * 4..sx * 4 + 3]);
                }
            }
        }
    }
    hud(c, &mut out, fi);
    out
}

fn to8(c: [f32; 3]) -> [u8; 3] {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0) as u8)
}

fn blend(buf: &mut [u8], w: usize, h: usize, x: i32, y: i32, col: [u8; 3], a: f32) {
    if x < 0 || y < 0 || x as usize >= w || y as usize >= h || a <= 0.0 {
        return;
    }
    let i = (y as usize * w + x as usize) * 4;
    for k in 0..3 {
        buf[i + k] = (f32::from(buf[i + k]) * (1.0 - a) + f32::from(col[k]) * a) as u8;
    }
}

fn text_w(font: &FontRef, s: &str, px: f32, track: f32) -> f32 {
    let sf = font.as_scaled(PxScale::from(px));
    s.chars().map(|ch| sf.h_advance(sf.glyph_id(ch)) + track).sum::<f32>() - track
}

#[derive(Clone, Copy)]
struct Ink {
    px: f32,
    track: f32,
    col: [u8; 3],
    alpha: f32,
}

fn ink(px: f32, track: f32, col: [u8; 3], alpha: f32) -> Ink {
    Ink { px, track, col, alpha }
}

fn text(buf: &mut [u8], w: usize, h: usize, font: &FontRef, s: &str, (x, y): (f32, f32), k: &Ink) -> f32 {
    let Ink { px, track, col, alpha } = *k;
    let sf = font.as_scaled(PxScale::from(px));
    let mut pen = x;
    for ch in s.chars() {
        let gid = sf.glyph_id(ch);
        let g = gid.with_scale_and_position(PxScale::from(px), point(pen, y));
        if let Some(o) = font.outline_glyph(g) {
            let bb = o.px_bounds();
            o.draw(|gx, gy, cv| blend(buf, w, h, bb.min.x as i32 + gx as i32, bb.min.y as i32 + gy as i32, col, cv * alpha));
        }
        pen += sf.h_advance(gid) + track;
    }
    pen - x
}

fn disc(buf: &mut [u8], w: usize, h: usize, (cx, cy, r): (f32, f32, f32), col: [u8; 3], a: f32) {
    let ri = r.ceil() as i32 + 1;
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            let cov = (r + 0.5 - d).clamp(0.0, 1.0);
            blend(buf, w, h, cx as i32 + dx, cy as i32 + dy, col, cov * a);
        }
    }
}

fn hud(c: &Ctx, buf: &mut [u8], fi: usize) {
    let (w, h, s) = (c.w, c.h, c.s);
    let (wf, hf) = (w as f32, h as f32);
    let x0 = wf * 0.07;
    let white = [240, 242, 246];
    let acc = to8(c.pal.accent);
    // top block (below the Reels/Shorts top bar)
    let y = hf * 0.155;
    let adv = text(buf, w, h, &c.mono, "ROUGH/CUT", (x0, y), &ink(28.0 * s, 4.0 * s, white, 0.75));
    text(buf, w, h, &c.mono, &format!("  //  {}", c.pal.badge), (x0 + adv, y), &ink(28.0 * s, 4.0 * s, acc, 1.0));
    let mut tpx = 76.0 * s;
    while text_w(&c.sans, &c.title, tpx, 0.0) > wf * 0.8 && tpx > 40.0 * s {
        tpx -= 2.0 * s;
    }
    text(buf, w, h, &c.sans, &c.title, (x0, hf * 0.155 + 92.0 * s), &ink(tpx, 0.0, white, 1.0));
    text(buf, w, h, &c.mono, &c.info, (x0, hf * 0.155 + 146.0 * s), &ink(30.0 * s, 1.0 * s, white, 0.6));
    // stem legend (above the caption zone)
    let mut lx = x0;
    let mut ly = hf * 0.60;
    let px = 30.0 * s;
    for (i, st) in c.stems.iter().enumerate() {
        let lv = st.f.level[fi];
        let label = format!("{:02} {}", i + 1, st.ch.label());
        let cw = 34.0 * s + text_w(&c.mono, &label, px, 1.0 * s) + 38.0 * s;
        if lx + cw > wf * 0.88 {
            lx = x0;
            ly += 50.0 * s;
        }
        disc(buf, w, h, (lx + 11.0 * s, ly - 10.0 * s, (6.0 + 6.0 * lv) * s), to8(st.color), 0.5 + 0.5 * lv);
        text(buf, w, h, &c.mono, &label, (lx + 34.0 * s, ly), &ink(px, 1.0 * s, white, 0.45 + 0.5 * lv));
        lx += cw;
    }
    // progress
    let py = (ly + 40.0 * s) as i32;
    let (pa, pb) = (x0, wf * 0.88);
    let prog = fi as f32 / (c.nf.max(2) - 1) as f32;
    for x in pa as i32..pb as i32 {
        let on = (x as f32) < pa + (pb - pa) * prog;
        for dy in 0..(4.0 * s).max(2.0) as i32 {
            blend(buf, w, h, x, py + dy, if on { acc } else { white }, if on { 0.95 } else { 0.18 });
        }
    }
}

// ---------------------------------------------------------------- main

fn title_from(name: &str) -> String {
    // 2026-10-15_230357_000 -> "15 Oct 2026 · 23:03"
    let b = name.as_bytes();
    if b.len() >= 17 && b[4] == b'-' && b[7] == b'-' && b[10] == b'_' {
        let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let m: usize = name[5..7].parse().unwrap_or(1);
        return format!("{} {} {} · {}:{}", &name[8..10], months[(m - 1).min(11)], &name[0..4], &name[11..13], &name[13..15]);
    }
    name.to_owned()
}

fn main() {
    let a = parse_args();
    let (w, h) = if a.half { (540, 960) } else { (1080, 1920) };
    let fps = 30u32;
    std::fs::create_dir_all(&a.out).unwrap();
    eprintln!("[load] {}", a.input.display());
    let mut session = load_session(&a.input, &IngestOptions::default()).expect("load");
    let sr = session.metadata.sample_rate;
    let s0 = (a.start * f64::from(sr)) as usize;
    let s1 = s0 + (a.dur * f64::from(sr)) as usize;
    let cut = |v: &mut Vec<f32>| {
        let b = s1.min(v.len());
        *v = v[s0.min(b)..b].to_vec();
    };
    for t in &mut session.tracks {
        match &mut t.audio {
            StemChannels::Mono(c) => cut(c),
            StemChannels::Stereo([l, r]) => {
                cut(l);
                cut(r);
            }
        }
    }
    session.metadata.num_frames = s1.min(session.metadata.num_frames) - s0;
    let names: std::collections::HashMap<usize, String> = session.tracks.iter().map(|t| (t.track_index, t.name.clone())).collect();
    let bpm = session.metadata.bpm_acid.or(session.metadata.bpm_detected);
    let title = a.title.clone().unwrap_or_else(|| title_from(&session.name));
    let is_match = a.flavor == "match";
    let opts = PipelineOptions { bypass: if is_match { BypassMode::Matched } else { BypassMode::default() }, ..PipelineOptions::default() };
    let prepared = prepare_session_owned(session, &opts).expect("pass1");
    let mut flavor: Box<dyn MasteringFlavor> = match a.flavor.as_str() {
        "match" => Box::new(PassthroughFlavor::transparent()),
        "tube-60" => create_flavor(FlavorEngine::Tube60),
        "brit-70" => create_flavor(FlavorEngine::Brit70),
        "us-2520" => create_flavor(FlavorEngine::Us2520),
        "vca-bus" => create_flavor(FlavorEngine::VcaBus),
        _ => create_flavor(FlavorEngine::Swiss71),
    };
    let out = process_prepared_session(&prepared, flavor.as_mut(), &opts).expect("pass2");
    let wav = a.out.join("audio.wav");
    write_preview_wav_24bit(&wav, &out.left, &out.right, sr).expect("wav");
    let nf = ((out.left.len() as f64 / f64::from(sr)) * f64::from(fps)).floor() as usize;

    let pal = palette(&a.flavor);
    let feats: Vec<(usize, Feat)> = prepared
        .stems
        .par_iter()
        .map(|st| {
            let f = match &st.audio {
                StemChannels::Mono(m) => analyze(m, m, sr, fps, nf),
                StemChannels::Stereo([l, r]) => analyze(l, r, sr, fps, nf),
            };
            (st.track_index, f)
        })
        .collect();
    let loudest = feats.iter().map(|(_, f)| f.ref_db).fold(-200f32, f32::max);
    let mut stems: Vec<Stem> = Vec::new();
    let mut seen = [0usize; 5];
    eprintln!("\n TRK  NAME                  ref dB  low%  centroid  width  spread  ev/s   CHARACTER");
    for (idx, f) in feats {
        let name = names.get(&idx).cloned().unwrap_or_default();
        let ch = classify(&f);
        let skip = f.ref_db < loudest - 40.0 || f.ref_db < -70.0;
        eprintln!(
            " {:02}   {:<20} {:7.1} {:5.0} {:9.0} {:6.2} {:7.1} {:5.2}   {}",
            idx, name, f.ref_db, f.low_share * 100.0, f.centroid, f.width, f.spread, f.event_rate,
            if skip { "(silent, skipped)" } else { ch.label() }
        );
        if skip {
            continue;
        }
        let dup = seen[ch.idx()];
        seen[ch.idx()] += 1;
        let base = pal.c[ch.idx()];
        let alt = [base[1], base[2], base[0]];
        let m = 0.3 * dup as f32;
        let color = [0, 1, 2].map(|k| base[k] * (1.0 - m) + alt[k] * m);
        stems.push(Stem { ch, dup, color, f });
    }
    let master = analyze(&out.left, &out.right, sr, fps, nf);
    let mut info = format!("{} STEMS", stems.len());
    if let Some(b) = bpm {
        info += &format!("  ·  {b:.0} BPM");
    }
    info += &format!("  ·  {:.1} LUFS", out.finalizer.final_lufs);
    let per = (60_000 / stems.len().max(1)).clamp(4_000, 14_000) / if a.half { 2 } else { 1 };
    let targets = stems
        .iter()
        .enumerate()
        .map(|(si, s)| (0..per).map(|k| shape(s.ch, k, per, si as u32 * 77_777)).collect())
        .collect();
    let heads: Vec<Vec<f32>> = stems
        .iter()
        .map(|s| {
            let mut acc = 0f32;
            (0..nf)
                .map(|fi| {
                    let v = acc;
                    acc += 3.0 + 16.0 * s.f.level[fi] + 30.0 * s.f.hit[fi];
                    v
                })
                .collect()
        })
        .collect();
    let traj = stems
        .iter()
        .zip(&heads)
        .map(|(s, hd)| build_trajectory(s.ch, s.dup, hd.last().copied().unwrap_or(0.0) as usize + TAIL + 64))
        .collect();
    let ctx = Ctx {
        traj,
        heads,
        w,
        h,
        s: w as f32 / 1080.0,
        fps,
        nf,
        stems,
        master,
        pal,
        title,
        info,
        targets,
        mono: FontRef::try_from_slice(MONO).unwrap(),
        sans: FontRef::try_from_slice(SANS).unwrap(),
    };

    for v in &a.variants {
        let t0 = std::time::Instant::now();
        let path = a.out.join(format!("variant_{v}.mp4"));
        let mut ff = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-video_size", &format!("{w}x{h}"), "-framerate", &fps.to_string(), "-i", "pipe:0"])
            .arg("-i")
            .arg(&wav)
            .args(["-map", "0:v:0", "-map", "1:a:0", "-c:v", "h264_videotoolbox", "-b:v", "8M", "-profile:v", "main", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "192k", "-shortest", "-movflags", "+faststart"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .expect("ffmpeg");
        let mut stdin = ff.stdin.take().unwrap();
        for chunk in (0..nf).collect::<Vec<_>>().chunks(24) {
            let frames: Vec<Vec<u8>> = chunk
                .par_iter()
                .map(|&fi| {
                    let fb = match v {
                        'A' => render_a(&ctx, fi),
                        'B' => render_b(&ctx, fi),
                        'C' => render_c(&ctx, fi),
                        'D' => render_d(&ctx, fi),
                        'E' => render_e(&ctx, fi),
                        _ => render_f(&ctx, fi),
                    };
                    finalize(&ctx, &fb, fi, *v)
                })
                .collect();
            for f in frames {
                stdin.write_all(&f).unwrap();
            }
        }
        drop(stdin);
        ff.wait().unwrap();
        eprintln!("[{v}] {} frames in {:.1}s -> {}", nf, t0.elapsed().as_secs_f32(), path.display());
    }
    std::fs::write(a.out.join("index.html"), HTML).unwrap();
    eprintln!("open {}", a.out.join("index.html").display());
}

const HTML: &str = r#"<!doctype html><meta charset=utf-8><title>PROTOTYPE #20 clip looks</title>
<style>body{margin:0;background:#050507;display:grid;place-items:center;height:100vh;font:14px ui-monospace,monospace;color:#ddd}
#wrap{position:relative;height:92vh;aspect-ratio:9/16}video{height:100%;width:100%}
.z{position:absolute;left:0;right:0;background:rgba(255,0,0,.28);pointer-events:none;display:none}
#bar{position:fixed;bottom:16px;left:50%;transform:translateX(-50%);background:#fff;color:#000;border-radius:99px;padding:6px 14px;display:flex;gap:14px;align-items:center;box-shadow:0 4px 20px #0008}
#bar button{border:0;background:none;font-size:18px;cursor:pointer}</style>
<div id=wrap><video id=v controls loop playsinline></video>
<div class=z style="top:0;height:14%"></div><div class=z style="bottom:0;height:35%"></div>
<div class=z style="top:0;bottom:0;left:auto;width:6%"></div></div>
<div id=bar><button id=p>&larr;</button><span id=l></span><button id=n>&rarr;</button><span style="opacity:.5">S: safe zones</span></div>
<script>
const V=[['A','Latent Surface'],['B','Neon Knots'],['C','Denoise'],['D','Strange Attractors'],['E','Spectral Skyline'],['F','Attention Graph']];
let q=new URLSearchParams(location.search),i=Math.max(0,V.findIndex(x=>x[0]==(q.get('variant')||'A')));
const v=document.getElementById('v');
function show(){const t=v.currentTime||0;v.src='variant_'+V[i][0]+'.mp4';v.currentTime=t;v.play().catch(()=>{});
document.getElementById('l').textContent=V[i][0]+' ('+V[i][1]+')';history.replaceState(null,'','?variant='+V[i][0]);}
function go(d){i=(i+d+V.length)%V.length;show();}
document.getElementById('p').onclick=()=>go(-1);document.getElementById('n').onclick=()=>go(1);
addEventListener('keydown',e=>{if(e.key=='ArrowLeft')go(-1);if(e.key=='ArrowRight')go(1);
if(e.key=='s'||e.key=='S')document.querySelectorAll('.z').forEach(z=>z.style.display=z.style.display=='block'?'none':'block');});
show();
</script>"#;
