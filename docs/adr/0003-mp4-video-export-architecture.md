# Audio-Reactive MP4 Video Export Architecture

Offline **MP4** clip export (`ExportFormat::Mp4`) renders audio-reactive 2D frames in pure Rust inside `roughcut-core` using **`tiny-skia`** (already in workspace, BSD-3-Clause) and **`ab_glyph`** (Apache-2.0, bundled `assets/fonts/IBMPlexMono-Regular.otf` SIL OFL-1.1), and encodes/muxes H.264 + LC-AAC `.mp4` via an external **`ffmpeg` subprocess** (matching [export/aac.rs](../../crates/roughcut-core/src/export/aac.rs)). Raw RGBA frames stream over `stdin` (`pipe:0`) while the clip's finalized `-1.5 dBTP` stereo audio is passed via a small RAII temporary `.wav` file, with OS-aware H.264 fallback (`h264_videotoolbox` / `h264_mf` → `libx264` → `libopenh264`) and universal social-platform flags (`yuv420p`, BT.709, Main L4.1, `-bf 0`, `+faststart`, CFR, 48 kHz AAC-LC). A default **90 s** clip-duration guardrail prevents accidental multi-hour video renders unless overridden.

## Considered Options

- **In-process OpenH264 + pure-Rust MP4 muxer + AAC encoder**: Building `openh264` from source forfeits Cisco's MPEG-LA patent grant and limits output to Constrained Baseline; no MPL-2.0-compatible production pure-Rust AAC encoder exists (`fdk-aac` is non-free without a patent grant; `symphonia` is decode-only).
- **Direct OS-native media APIs (AVFoundation / Media Foundation / GStreamer)**: Triples platform-specific FFI maintenance, still leaves a Linux codec/packaging gap, and offers no advantage over `ffmpeg`'s existing `h264_videotoolbox` / `h264_mf` hardware paths.
- **GPU shader rendering (`wgpu`) for offline video frames**: Violates `roughcut-core`'s zero-GPU/windowing isolation invariant, breaks headless CLI / CI environments without a GPU, and adds driver variance across platforms.

## Consequences

- `roughcut-core` stays 100% MPL-2.0-compatible and free of GPU, windowing, or GPL-linked dependencies, running identically in headless CLI and desktop GUI.
- Users without `ffmpeg` installed receive the same actionable install hint already used by `.m4a` (`aac`) export; users with `ffmpeg` automatically get hardware-accelerated H.264 on macOS and Windows with software fallback everywhere.
- Enforcing Main Profile L4.1 with zero B-frames (`-bf 0`), `yuv420p`, BT.709 color signaling, and `+faststart` guarantees instant playback across Instagram Reels, YouTube Shorts, WhatsApp Status (including Android), and Discord.
