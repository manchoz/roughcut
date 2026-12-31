# Technical Research: Shareable Audio-Reactive MP4 Clip Export (Issue #4)

> **Context:** RoughCut is licensed under **MPL-2.0** (no GPL-linked Rust dependencies in `Cargo.toml`; user-installed external CLIs like `ffmpeg` are invoked via subprocess, as in `crates/roughcut-core/src/export/aac.rs`). `roughcut-core` enforces strict isolation with **zero GPU/windowing/UI dependencies** (`eframe`, `egui`, `wgpu`, `cpal` are forbidden). Target platforms are **macOS, Windows, and Linux**, generating 15–90 s mastered clips at 24–30 fps for Instagram Reels, YouTube Shorts, WhatsApp Status, and Discord.

---

## 1. Pure-Rust CPU 2D Frame Rendering & Text (Zero GPU Deps)

### 1.1 2D Rasterizers: `tiny-skia` vs. `vello_cpu` vs. `raqote`

| Crate | Repository & License | Maturity & Deps | Suitability for 1080p @ 24–30 fps |
| :--- | :--- | :--- | :--- |
| **`tiny-skia`** *(already in `roughcut-core`)* | [`linebender/tiny-skia`](https://github.com/linebender/tiny-skia) — **BSD-3-Clause** | Mature (`0.11`), zero GPU/OS deps, SIMD-accelerated (SSE2/AVX2/NEON). Already used in `export/cover.rs`. | **Best fit.** With static-background caching + `rayon` frame parallelism (already in `roughcut-core`), drawing bars/waveforms/playheads over a pre-rendered chassis takes ~1–4 ms/frame on modern CPUs. |
| **`vello_cpu`** | [`linebender/vello`](https://github.com/linebender/vello) — **Apache-2.0 OR MIT** | Early (`0.0.x`), active Linebender successor with SIMD + multithreaded CPU path. | Promising long-term, but unstable API and adds a second 2D stack alongside `tiny-skia` with no compelling benefit for simple geometric audio visuals. |
| **`raqote`** | [`jrmuizel/raqote`](https://github.com/jrmuizel/raqote) — **BSD-3-Clause** | Older, slower rasterizer with optional font-kit/OS deps. | Superseded by `tiny-skia` for pure-Rust headless rendering; no reason to adopt. |

#### Critical `tiny-skia` Pixel-Format & Performance Notes
* **Premultiplied RGBA8888:** `tiny_skia::Pixmap` stores **premultiplied RGBA** pixels ([docs.rs/tiny-skia](https://docs.rs/tiny-skia/latest/tiny_skia/struct.Pixmap.html)), whereas FFmpeg's `-pix_fmt rgba` expects straight (non-premultiplied) RGBA. Because our video frames are composited onto an opaque chassis background (`alpha = 0xFF`), every final pixel has `a == 0xFF`, where premultiplied RGB equals straight RGB ($C_{\text{premul}} = C \cdot \frac{255}{255} = C$). Thus `pixmap.data()` can be streamed **zero-copy** as raw `rgba` (or `rgb0`) with no un-premultiplication pass.
* **Static Base-Frame Caching:** Pre-render the static industrial chassis, grid, bezel, static waveform silhouette, and title/artist/flavor text once into a base `Pixmap` (~8.3 MB for 1080×1920). Each frame clones/copies that buffer and draws only the moving playhead, audio-reactive spectrum/bars, and meter needles.
* **RGBA → YUV420p Conversion (`ffmpeg` `swscale` vs. Rust crates):**
  * **Via `ffmpeg` (`swscale`):** Zero extra Rust dependencies. Streaming raw RGBA at 1080×1920 @ 30 fps requires $1080 \times 1920 \times 4 \times 30 \approx 248.8\text{ MB/s}$ over `stdin`—well within OS pipe throughput (typically 1–4 GB/s) and easily overlapped with encoding.
  * **Via pure-Rust YUV conversion:** [`yuv` (`awxkee/yuvutils-rs`)](https://github.com/awxkee/yuvutils-rs) (**BSD-3-Clause OR Apache-2.0**) or [`dcv-color-primitives`](https://github.com/aws/dcv-color-primitives) (**MIT-0**) can convert RGBA → YUV420p (BT.709 limited range) in-process with SIMD, cutting pipe bandwidth by **62.5%** (from 4 B/px to 1.5 B/px, ~93.3 MB/s at 1080×1920 @ 30 fps). **Verdict:** Start with `ffmpeg` `swscale` for simplicity; only introduce `yuv` if profiling shows pipe I/O or `swscale` single-thread conversion bottlenecking hardware encoders.

### 1.2 Headless Text Rendering in `roughcut-core`

`export/cover.rs` currently uses a hand-rolled 5×7 bitmap font (`draw_pixel_text`), which is crisp for tiny chips on 500×500 covers but too coarse for 1080p track titles, artist names, and metadata.

| Crate | Repository & License | Footprint & Capabilities | `tiny-skia` Integration |
| :--- | :--- | :--- | :--- |
| **`fontdue`** | [`mooman219/fontdue`](https://github.com/mooman219/fontdue) — **MIT OR Apache-2.0 OR Zlib** | Very small, `no_std`+`alloc`, zero C deps, fastest pure-Rust glyph rasterizer + basic single-font line layout. No complex shaping/bidi. | Rasterize glyph coverage bitmaps (`&[u8]`) and alpha-blend into `Pixmap::pixels_mut()`. Static title/artist/flavor strings are rasterized **once** onto the base `Pixmap`. |
| **`ab_glyph`** | [`alexheretic/ab-glyph`](https://github.com/alexheretic/ab-glyph) — **Apache-2.0** | Minimalist TTF/OTF loader & rasterizer (successor to `rusttype`). No layout engine (caller handles line wrapping/kerning). | Similar alpha-coverage callback (`draw(|x, y, c| ...)`), slightly more boilerplate for multi-line layout than `fontdue`. |
| **`cosmic-text`** | [`pop-os/cosmic-text`](https://github.com/pop-os/cosmic-text) — **MIT OR Apache-2.0** | Full shaping (HarfRust), bidi, font fallback, and `swash` rasterization. Significantly larger dependency tree and compile time. | Renders via `SwashCache` pixel callbacks into `Pixmap`. Overkill unless non-Latin/RTL/CJK shaping is required in v1. |

* **Recommendation:** **`fontdue`** for v1 (minimal footprint, permissive license, fast, trivial to blend onto `tiny-skia::Pixmap`). Upgrade to `cosmic-text` only if international script shaping (Arabic/Indic/CJK fallback) becomes a hard requirement.
* **Bundled Font Licensing:** Fonts under the **SIL Open Font License 1.1 (`OFL-1.1`)** (e.g., Inter, JetBrains Mono, IBM Plex Mono) may be embedded directly into an MPL-2.0 binary (`include_bytes!`) and redistributed commercially without affecting the application's license, provided copyright/OFL notices are preserved and Reserved Font Names are not reused if the font is modified or subsetted ([SIL OFL FAQ](https://openfontlicense.org/ofl-faq/), [SPDX OFL-1.1](https://spdx.org/licenses/OFL-1.1.html)).

---

## 2. H.264 + AAC `.mp4` Encoding & Muxing Across macOS / Windows / Linux

### 2.1 Strategy A: External `ffmpeg` Subprocess *(Consistent with `aac.rs`)*

`crates/roughcut-core/src/export/aac.rs` already locates user-installed `ffmpeg` (`PATH` + standard Homebrew/Unix paths) and pipes raw PCM to `stdin`. Extending this pattern to MP4 clip export avoids shipping patent-encumbered or GPL-licensed codec libraries inside RoughCut.

#### Cross-Platform Dual-Input Strategy (Video + Audio Without Windows-Hostile FDs)
* **Why not dual pipes or `/dev/fd/N`?** Unix `/dev/fd/3` does not exist on Windows, and Windows named pipes (`\\.\pipe\...`) require platform-specific async I/O and risk deadlocks when `ffmpeg` interleaves audio/video reads.
* **Cleanest cross-platform pattern:**
  1. Write the clip's finalized `-1.5 dBTP` stereo audio slice (15–90 s) to a small RAII-guarded temporary file in `std::env::temp_dir()` (e.g. 90 s @ 48 kHz 24-bit stereo WAV is ~25.9 MB, or 16-bit/f32 ~17–34 MB; cleaned up on `Drop`).
  2. Stream raw video frames (`tiny-skia` RGBA) over **`stdin` (`pipe:0`)**—critical because 90 s of 1080×1920 @ 30 fps raw RGBA is **~22.4 GB** uncompressed and must never touch disk.
  3. Invoke a single `ffmpeg` process reading `-i pipe:0` (video) and `-i <temp_audio.wav>` (audio), encoding and muxing directly to `<output.mp4>`.

#### H.264 & AAC Encoder Fallback Chain per OS

| OS | H.264 Fallback Chain | AAC Fallback Chain | Notes (from [FFmpeg Codecs Docs](https://ffmpeg.org/ffmpeg-codecs.html)) |
| :--- | :--- | :--- | :--- |
| **macOS** | `h264_videotoolbox` → `libx264` → `libopenh264` | `aac_at` → `aac` | `h264_videotoolbox` is hardware-accelerated on Apple Silicon/Intel Macs; uses `-b:v` (not `-crf`) and `-profile:v main`. |
| **Windows** | `h264_mf` → `libx264` → `libopenh264` | `aac` | `h264_mf` wraps Windows Media Foundation (HW or SW). Official FFmpeg docs note `nv12` is safer than `yuv420p` for HW MFTs; `ffmpeg` auto-negotiates via `-pix_fmt`. |
| **Linux** | `libx264` → `libopenh264` | `aac` | `libx264` is standard in distro/static builds; `libopenh264` covers Fedora/LGPL-only builds. Avoid `h264_vaapi`/`h264_nvenc` as defaults due to driver/device variance. |

#### Required Flags for Universal Playback (Instagram, YouTube Shorts, WhatsApp, Discord, iOS, Android)
Based on [FFmpeg H.264 Wiki](https://trac.ffmpeg.org/wiki/Encode/H.264), [FFmpeg Formats Docs](https://ffmpeg.org/ffmpeg-formats.html), [YouTube Recommended Upload Settings](https://support.google.com/youtube/answer/1722171), [Meta Instagram Reels API](https://developers.facebook.com/docs/instagram-platform/instagram-graph-api/reference/ig-user/media), and [Meta WhatsApp Cloud API](https://developers.facebook.com/docs/whatsapp/cloud-api/reference/media):

```bash
ffmpeg -v error -y \
  -f rawvideo -pix_fmt rgba -video_size 1080x1920 -framerate 30 -i pipe:0 \
  -i /tmp/roughcut_clip_audio.wav \
  -map 0:v:0 -map 1:a:0 \
  -vf "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p" \
  -c:v <encoder> -profile:v main -level:v 4.1 -bf 0 -g 60 \
  -colorspace bt709 -color_primaries bt709 -color_trc bt709 \
  -fps_mode cfr \
  -c:a <aac_encoder> -ar 48000 -ac 2 -b:a 192k \
  -movflags +faststart \
  -shortest \
  output.mp4
```

* **`-pix_fmt yuv420p`:** Mandatory—raw RGBA input causes `libx264` to default to `yuv444p`/`gbrp`, which fails in QuickTime, Safari, iOS, and WhatsApp.
* **`-profile:v main -level:v 4.1 -bf 0`:** Meta's official WhatsApp Cloud API docs explicitly warn that **High profile or B-frames can cause playback failures on Android WhatsApp clients**, recommending Main profile without B-frames. YouTube and Instagram accept Main/0-B-frame cleanly (both transcode on ingest).
* **`-movflags +faststart`:** Moves the `moov` atom before `mdat`; explicitly required by Instagram Reels API, YouTube, and progressive web/Discord playback.
* **BT.709 Color Tagging + `scale=out_color_matrix=bt709:out_range=tv`:** Prevents QuickTime/Safari/iOS gamma and color-matrix shifts when converting sRGB RGBA to YUV420p.
* **`-fps_mode cfr` + closed GOP (`-g <2*fps>`):** Ensures constant frame rate and 2-second keyframe cadence (matching Meta's 2–5 s closed GOP guidance).
* **`-ar 48000 -ac 2 -b:a 192k` (or `256k`):** 48 kHz stereo AAC-LC matches YouTube and Meta recommendations.

---

### 2.2 Strategy B: In-Process / Pure-Rust or BSD C-Lib Encoding + Muxing

* **Video (`openh264` / `ralfbiedert/openh264-rs`, BSD-2-Clause):**
  * **Build:** Default `source` feature bundles Cisco OpenH264 C++ source and compiles via `cc` in `build.rs` (requires a C++ toolchain; `libloading` loads Cisco's prebuilt `.so`/`.dylib`/`.dll` dynamically) ([github.com/ralfbiedert/openh264-rs](https://github.com/ralfbiedert/openh264-rs)).
  * **Profile & Quality:** Encodes **Constrained Baseline Profile** only (no CABAC, no B-frames, designed for WebRTC) ([github.com/cisco/openh264](https://github.com/cisco/openh264)). Compression efficiency is noticeably worse than `libx264` Main/High, hurting quality under Discord/WhatsApp size caps.
  * **Patent/License Trap:** Cisco's MPEG-LA H.264 patent royalty coverage applies **only** to Cisco's official prebuilt binaries downloaded per [`BINARY_LICENSE`](https://www.openh264.org/BINARY_LICENSE.txt). Compiling from source (`source` feature) and redistributing RoughCut binaries leaves the distributor legally exposed to MPEG-LA AVC/H.264 patent royalties ([openh264.org](https://www.openh264.org/)).
* **Audio (AAC):**
  * **`symphonia`:** Strictly **decode/demux-only**; encoding is explicitly not on the roadmap ([github.com/pdeljanov/Symphonia](https://github.com/pdeljanov/Symphonia)).
  * **`fdk-aac`:** Licensed under the Fraunhofer FDK AAC License ([SPDX](https://spdx.org/licenses/FDK-AAC.html)), which explicitly **excludes patent grants** and is classified as `non-free` by FFmpeg ([ffmpeg.org/legal.html](https://ffmpeg.org/legal.html)). Redistributing binaries carries Via Licensing AAC patent exposure.
  * **Pure-Rust AAC crates (`rusty_aac`, `aacrs`, `syom`, `oxideav-aac`):** Exist on crates.io/GitHub, but are very young, lightly battle-tested compared to `aac_at` / FFmpeg `aac`, and implementing AAC in Rust does not eliminate MPEG AAC patent considerations for distributed binaries.
* **MP4 Muxing (Pure Rust):**
  * [`shiguredo_mp4`](https://github.com/shiguredo/mp4-rs) (**Apache-2.0**, zero deps, `no_std`, 0 `unsafe`, sans-I/O, supports MP4/fMP4 & faststart layout), [`mp4-atom`](https://crates.io/crates/mp4-atom) (**MIT OR Apache-2.0**), and [`mp4`](https://crates.io/crates/mp4) (**MIT**) are clean and mature.
  * **Verdict:** Container muxing is not the bottleneck—**H.264/AAC encoding quality and patent/royalty exposure** make Strategy B unsuitable as the default for an MPL-2.0 desktop/CLI app.

---

### 2.3 Strategy C: OS-Native APIs Directly

* **macOS:** `AVAssetWriter` / `VTCompressionSession` ([Apple AVAssetWriter](https://developer.apple.com/documentation/avfoundation/avassetwriter), [Apple VideoToolbox](https://developer.apple.com/documentation/videotoolbox)) — handles H.264 + AAC + MP4 natively with OS-covered patent licensing.
* **Windows:** Media Foundation `IMFSinkWriter` with `MFVideoFormat_H264` + `MFAudioFormat_AAC` ([Microsoft IMFSinkWriter](https://learn.microsoft.com/en-us/windows/win32/api/mfreadwrite/nn-mfreadwrite-imfsinkwriter), [MFVideoFormat_H264](https://learn.microsoft.com/en-us/windows/win32/medfound/video-subtype-guids)) — inbox on Windows 10/11.
* **Linux:** **No universal inbox H.264/AAC encoder API.** VA-API depends on GPU vendor drivers (with patented codecs often stripped in Fedora/openSUSE Mesa builds), and GStreamer still requires external `gst-plugins-ugly`/`bad`/`libav` packages.
* **Complexity vs. Payoff:** Maintaining 3 divergent FFI/Obj-C/COM backends (while Linux still needs `ffmpeg`), duplicating color-space, faststart, and bitrate-control logic across OSes is high engineering cost for minimal v1 gain when `aac.rs` already relies on user-installed `ffmpeg`. Strategy C can be revisited later as a zero-dependency macOS/Windows polish tier if desired.

---

## 3. MPL-2.0 Licensing & Distribution Matrix

| Component / Candidate | License | Patent / Redistribution Caveats | `roughcut-core` Isolation Impact |
| :--- | :--- | :--- | :--- |
| **`tiny-skia`** *(in workspace)* | BSD-3-Clause | None. | Clean (pure Rust CPU, already in `roughcut-core`). |
| **`vello_cpu`** | Apache-2.0 OR MIT | None. | Clean (CPU-only), but early `0.0.x` API. |
| **`fontdue`** | MIT OR Apache-2.0 OR Zlib | None. | Clean (`no_std`+`alloc`, tiny dep tree). |
| **`ab_glyph`** | Apache-2.0 | None. | Clean (pure Rust, no layout engine). |
| **`cosmic-text`** | MIT OR Apache-2.0 | None. | Clean (CPU-only), but heavier dep tree. |
| **Bundled Font (Inter / JetBrains Mono)** | SIL OFL-1.1 | Keep copyright/OFL text; don't reuse Reserved Font Name if subsetted. | Clean (`include_bytes!`, no OS font discovery needed). |
| **`yuv` (`yuvutils-rs`)** | BSD-3-Clause OR Apache-2.0 | None. | Clean (pure Rust + SIMD, optional). |
| **`dcv-color-primitives`** | MIT-0 | None. | Clean (pure Rust, optional). |
| **External `ffmpeg` subprocess** | User-installed (LGPL/GPL) | **Zero redistribution/patent exposure** for RoughCut; invoked as external process over `stdin`/CLI (same as `aac.rs`). | Clean (`std::process::Command` only). |
| **`openh264` (`source` feature)** | BSD-2-Clause | **High risk:** Cisco's MPEG-LA patent coverage excludes self-compiled binaries. | Requires C++ toolchain in `build.rs`. |
| **`openh264` (`libloading` feature)** | BSD-2-Clause + Cisco `BINARY_LICENSE` | Covered only if user/app downloads Cisco's exact prebuilt binary at runtime. | Constrained Baseline only; runtime download UX. |
| **`fdk-aac`** | Fraunhofer FDK AAC (non-free) | No patent grant; incompatible with GPL; Via Licensing exposure. | C FFI; avoid. |
| **`shiguredo_mp4` / `mp4-atom`** | Apache-2.0 / MIT OR Apache-2.0 | None (container muxing only). | Clean (pure Rust, zero GPU deps). |
| **OS-Native (AVFoundation / MF)** | System Frameworks | Patent licensing covered by OS vendor on macOS/Windows; **gap on Linux**. | Adds `objc2`/`windows` FFI to `roughcut-core` (heavy). |

---

## 4. Target Platform Specs & Performance / Size Budgets

### 4.1 Platform Specifications (Primary Sources)

| Platform | Aspect Ratio / Resolution | Max Duration | File Size Limit | Codec & Container Requirements |
| :--- | :--- | :--- | :--- | :--- |
| **Instagram Reels** ([Meta IG Media API](https://developers.facebook.com/docs/instagram-platform/instagram-graph-api/reference/ig-user/media)) | **9:16** (`1080×1920` rec.; min `540×960`) | Up to 90 s (API/standard reels; up to 15 min on some endpoints) | Up to **1 GB** (API) | MP4/MOV, **no edit lists**, **`moov` at front**, H.264/HEVC progressive, **4:2:0**, closed GOP (2–5 s), 24–60 fps CFR, AAC-LC stereo 44.1/48 kHz ≥128 kbps. |
| **YouTube Shorts** ([YouTube Help](https://support.google.com/youtube/answer/1722171)) | **9:16** (`1080×1920`) or **1:1** (`1080×1080`) | Up to **3 minutes** | Practical limit far above clip sizes | MP4, **no edit lists**, **`moov` at front**, H.264 progressive, **4:2:0**, closed GOP, 24–60 fps, AAC-LC stereo **48 kHz** (rec. 384 kbps stereo or ≥128 kbps). |
| **WhatsApp Status** ([WhatsApp Help](https://faq.whatsapp.com/511210834207764/), [Cloud API](https://developers.facebook.com/docs/whatsapp/cloud-api/reference/media)) | **9:16** (`1080×1920`) or **1:1** | **90 seconds** | **16 MB** (strict API/mobile video cap) | MP4/3GP, **H.264 Main profile without B-frames** (Android compatibility!), single **AAC** audio stream. |
| **Discord** ([Discord Support](https://support.discord.com/hc/en-us/articles/115000435108-What-are-Nitro-Nitro-Basic)) | Any (**1:1**, **9:16**, **16:9**) | Unlimited (size-bound) | **10 MB** (historical free) / **20 MB** (updated free) / 50 MB Nitro Basic | MP4 (`H.264` `yuv420p` + `AAC` + `+faststart`) for native inline embed playback on desktop, iOS, and Android. |

> **Key Takeaway:** Designing for **10 MB** (strict Discord free) and **16 MB** (WhatsApp) caps covers every sharing target.

### 4.2 Back-of-the-Envelope Performance & File Size Estimates

Audio-reactive 2D motion graphics (dark static chassis + moving bars/waveform/meters) have very high temporal coherence and compress cleanly at **1.5–3.5 Mbps** for 1080p (at 24–30 fps), plus **192 kbps** AAC stereo audio:

#### Estimated File Size (at 2.5 Mbps video + 192 kbps audio ≈ 0.336 MB/s) & Max-Size Bitrate Budget

| Clip Duration | Uncapped Size (~2.7 Mbps total) | Max Video Bitrate for **10 MB** Cap (Discord) | Max Video Bitrate for **16 MB** Cap (WhatsApp) |
| :--- | :--- | :--- | :--- |
| **15 s** | ~5.0 MB | ~5,100 kbps *(fits uncapped)* | ~8,300 kbps *(fits uncapped)* |
| **30 s** | ~10.1 MB | ~2,450 kbps *(crisp 1080p)* | ~4,050 kbps *(fits uncapped)* |
| **60 s** | ~20.2 MB | ~1,120 kbps *(clean 2D @ 24 fps)* | ~1,920 kbps *(clean 1080p)* |
| **90 s** | ~30.3 MB | ~680 kbps *(consider 720p or 24 fps)* | ~1,210 kbps *(clean 2D @ 24 fps)* |

*(Formula matches `export/mp3.rs`: $R_{\text{vid,kbps}} = \lfloor \frac{S_{\text{MB}} \cdot 10^6 \cdot 8 \cdot 0.94}{D_{\text{sec}} \cdot 1000} \rfloor - R_{\text{aud,kbps}}$, using decimal MB and a 6% mux/VBR safety margin.)*

#### Estimated Render + Encode Time (8-core modern CPU, `rayon` + `tiny-skia` + `ffmpeg`)
* **Frame count:** 30 s @ 30 fps = **900 frames**; 90 s @ 30 fps = **2,700 frames** (at 24 fps: 720 / 2,160 frames — 20% faster & smaller).
* **CPU 2D render (`tiny-skia` over cached base pixmap):** ~1.5–4 ms/frame single-threaded; with `rayon` pipelining across 4–8 cores, effective throughput is **~250–600 fps** (900 frames in **~1.5–3.5 s**; 2,700 frames in **~4.5–10 s**).
* **Encoding (`ffmpeg`):**
  * Hardware (`h264_videotoolbox` / `h264_mf`): **~150–400 fps** → 30 s clip in **~2–6 s**; 90 s clip in **~7–18 s**.
  * Software (`libx264 -preset fast` / `medium`): **~60–150 fps** → 30 s clip in **~6–15 s**; 90 s clip in **~18–45 s**.
* **Total wall-clock time** (overlapped render → pipe → encode): **~3–10 s for a 30 s clip**, **~8–30 s for a 90 s clip** on a modern laptop—well within interactive desktop export expectations. (1080×1080 has 44% fewer pixels than 1080×1920/1920×1080 and renders/encodes ~1.5–1.7× faster.)

---

## 5. Recommendation & Open Decisions for Grilling (`/grill-with-docs #4`)

### Recommended Default Architecture
1. **2D Rendering (`roughcut-core`):** Keep **`tiny-skia`** (already in workspace, BSD-3-Clause, zero GPU deps). Pre-render a static opaque base `Pixmap` (chassis, grid, waveform overview, metadata text) and composite only dynamic per-frame elements (spectrum bars, playhead, meters) in parallel batches via **`rayon`**, streaming `pixmap.data()` zero-copy to `ffmpeg`.
2. **Typography (`roughcut-core`):** Add **`fontdue`** (MIT/Apache-2.0/Zlib) + one bundled **SIL OFL-1.1** monospace/sans font (e.g., JetBrains Mono or Inter) via `include_bytes!`.
3. **Encoding & Muxing:** **Strategy A (`ffmpeg` subprocess)**, sharing `find_ffmpeg_executable()` with `export/aac.rs`. Stream raw RGBA video on `stdin` (`pipe:0`) and pass the clip's finalized audio via an RAII temp `.wav` file. Use OS-aware H.264 fallback (`h264_videotoolbox` / `h264_mf` / `libx264` / `libopenh264`) and universal flags (`yuv420p`, BT.709, Main L4.1, `-bf 0`, `+faststart`, CFR, 48 kHz AAC-LC).

### Open Decisions to Settle in `/grill-with-docs #4`
1. **Aspect Ratio & Resolution Presets:** Which presets ship in v1—Vertical `9:16` (`1080×1920`), Square `1:1` (`1080×1080`), Landscape `16:9` (`1920×1080`)—and what is the default?
2. **Frame Rate Default:** `30 fps` (smoothest meters) vs. `24 fps` (20% smaller files & faster renders, filmic look)? Should it be configurable?
3. **Clip Window Selection:** How does the user pick the 15–90 s window in CLI (`--clip-start` / `--clip-duration` or auto-highlight peak RMS window?) and in the GUI (loop brace / range selector on the waveform)?
4. **Visual Template(s):** Single cohesive "Rough/Cut Industrial Scope" layout (chassis + waveform + playhead + spectrum + LUFS/VU meters + title/artist/flavor) or multiple visual themes? Should cover art or custom background image be optional?
5. **Size-Cap Integration (`--max-size`):** Should MP4 export honor `--max-size <MB>` with automatic video bitrate calculation (and optional 720p downscale fallback for 90 s @ 10 MB), plus named presets (e.g., `discord`, `whatsapp`, `reels`)?
6. **FFmpeg Missing UX:** Same diagnostic hint as `aac.rs` in CLI, and what should the GUI show (disabled button with install hint vs. on-demand error banner)?
7. **Text Script Support:** Is Latin/ASCII-centric rendering via `fontdue` sufficient for v1, or do we need CJK/RTL/emoji fallback (`cosmic-text`)?
