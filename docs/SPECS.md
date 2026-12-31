# SPECS.md — Rough/Cut (`roughcut` / `RC`)

**Version:** 0.3.0-frozen (Baseline Specification)  
**Target Platforms:** macOS (Apple Silicon / Intel), Linux (x86_64 / ARM64), Windows (x86_64 / ARM64)  
**Methodology:** Strict Analysis & Synthesis (Contract-first, Test-first, Zero Web Runtime, Trademark-clean)

---

## 1. SYSTEM ARCHITECTURE & WORKSPACE LAYOUT

The project is organized as a single Cargo Workspace with strict separation between pure DSP/I/O logic and frontends:

```text
roughcut/
├── Cargo.toml                  # Workspace root
├── assets/
│   └── icon/
│       └── roughcut-icon.png   # Master 1024x1024 hardware module icon
├── docs/
│   ├── SPECS.md                # Frozen architectural & behavioral contract (this file)
│   ├── DISCOVERY_FLAVORS.md    # DSP topology research & parameter tuning notes
│   ├── FEASIBILITY.md          # Crate, codec, packaging & performance verification notes
│   └── DSP_MATH.md             # Closed-form DSP equations & calibration formulas
└── crates/
    ├── roughcut-core/          # Pure-Rust library: ingest, 2-pass analysis, DSP, export, config
    ├── roughcut-cli/           # Headless CLI binary `roughcut` (`clap`)
    └── roughcut-ui/            # Native GPU-accelerated GUI `roughcut-ui` (`eframe`/`wgpu` + `cpal`)
```

### Core Crate Constraints

* `roughcut-core` MUST NOT depend on any GUI, windowing, or OS audio-driver crate.
* All audio processing buffers internally operate in `f32` (or `f64` where required by IIR filter numerical stability).
* Offline rendering MUST parallelize track decoding and independent channel pre-conditioning via `rayon`.
* **Trademark Hygiene:** No third-party commercial brand names (e.g., Nagra, Neve, API, SSL) may appear in UI labels, CLI flags, preset IDs, or embedded metadata tags.

---

## 2. MULTITRACK INGEST (`roughcut-core::ingest`)

`roughcut-core` exposes a unified `MultitrackSource` abstraction capable of loading and demultiplexing stems directly into memory or via a **chunked streaming reader** **without writing intermediate interleaved `.wav` files to disk**.

* **Chunked Streaming & Seek Semantics:** `roughcut-core::ingest` exposes pure-Rust chunked decoding iterators/readers for progressive `rtrb` playback and `> 15 min` offline export. `.wav`/RF64 and `.flac` support direct frame seeking during streaming; sequential formats (`.wav.xz` inside `.tp7/` and Tier 2 `.wv` via `wvunpack -q -r -o -` pipe) watermark-clamp scrubbing until RAM promotion (`≤ 15 min`) and restart-and-skip the stream on backward seeks/loops for `> 15 min` streaming-only sessions.

### Supported Input Sources

1. **Stem Directory (`*.wav`, `*.flac`):** Time-aligned mono or stereo audio files.
2. **Single Interleaved Multitrack WAV (`.wav` / RF64):** Extracts individual channels and parses RIFF metadata chunks (`bext`, `acid` for BPM, `cue `).
3. **`.tp7/` Bundle (`stlipseven/backup.py`, `BACKUP_FORMAT_VERSION = 1`):**
   * Parses `manifest.json` for original channel count, bit depth, sample rate, stereo pair activity/levels, and preserved RIFF metadata (`bext`, `acid`, `cue `).
   * Decodes active stereo pairs directly from bundle payloads:
     * `.flac` (16/24-bit PCM from `afconvert` or 32-bit PCM from `flac` CLI).
     * `.wav.xz` (LZMA fallback for 32-bit IEEE float or systems without FLAC encoders).
   * Maps active pairs back to original 1-based track indices (`TRK 01..N`), omitting silent tracks by default (with option to zero-fill).
4. **Multitrack WavPack Archive (`.wv`):**
   * Decodes lossless multitrack `.wv` files (created via `wavpack -y -q -h -x1`) directly into per-channel `f32` buffers.

---

## 3. TWO-PASS DSP PIPELINE (`roughcut-core::dsp`)

### Pass 1: Offline Analysis & Deterministic Pre-Conditioning

1. **Session Scan:** Computes integrated LUFS (`ebur128`), RMS, and **Crest Factor** (dB) per stem and on the raw sum. Identifies the **top 3 highest-energy timestamps** for quick-jump markers in the UI.
2. **Auto-Gain Staging (`TRIM`):** Aligns active stems to a nominal working level (default target -18.0 dBFS RMS) using `auto_trim_mode` (`linked` default anchors all stems to the loudest non-silent stem to preserve recorded balance; `independent` levels each stem separately; `off` disables automatic trim), overridable by setup profile, sidecar, CLI `--auto-trim`, GUI `STEMS` drawer selector, or manual `User Trim`.
3. **Master Subsonic Filter:** Linear/transparent high-pass filter (30–40 Hz) prior to non-linear bus stages.
4. **Auto-Peak Tamer (`TAME` per channel):**
   * Automatically enabled when a stem's Crest Factor exceeds 16.0 dB **and** its post-auto-trim peak exceeds `-9.0 dBFS` (the soft-knee entry; overridable via boolean `TAME` toggle per track; no manual compression knobs exposed on input channels).
   * Applies a transparent soft-knee peak tamer (~2:1 ratio, fast-medium attack, adaptive release) acting exclusively on isolated peaks above -6.0 dBFS nominal.

### Pass 2: Summing, Auto-Calibration & Mastering Flavors

Before entering the selected Master Flavor, an **Auto-Calibrate** gain stage (`[-24.0, +15.0]` dB, measured on the pre-conditioned stereo sum **before** per-stem Flavor stages for live/offline parity) scales the summed signal into the processor's sweet spot to yield **2.0–4.0 dB of natural Gain Reduction**. Live Preview freezes calibration while `Solo` is active; Offline Export recalibrates on soloed stems.

#### Built-in Flavor Engines (5 Orthogonal Historical Archetypes)

1. **`swiss-71` (`SWISS 71` — 1970s Portable 15-ips Field Tape):**
   * Processes the summed stereo bus (2-track field recorder architecture).
   * Asymmetric tape saturation, focused low-end head bump (70–100 Hz), natural HF roll-off (> 14–16 kHz), and smooth tape transient compression.
2. **`tube-60` (`TUBE 60` — 1960s Vacuum Tube Console & Vari-Mu):**
   * Per-channel subtle tube harmonic tolerance prior to summing + stereo bus asymmetric even-harmonic saturation, silky top-end roll-off, and smooth variable-mu compression.
3. **`brit-70` (`BRIT 70` — 1970s UK Transformer & Diode-Bridge):**
   * Per-channel transformer coloration prior to summing + authoritative low-mid harmonic weight (200–400 Hz) and soft, three-dimensional diode-bridge bus compression.
4. **`us-2520` (`US 2520` — 1970s Discrete Op-Amp & Thrust Bus):**
   * Per-channel fast discrete op-amp saturation prior to summing + punchy midrange presence (1–3 kHz) and fast bus compression with high-pass sidechain (`Thrust`-style low-end preservation).
5. **`vca-bus` (`VCA BUS` — Modern Analog VCA & Stereo Image):**
   * Per-channel clean console summing + fast VCA bus compression (2:1 / 4:1, slow attack 10–30 ms, auto release), harmonic drive stage, musical low/high shelf EQ, and M/S stereo image enhancement.

#### Master Macro Controls

* **`DRIVE` (0.0..1.0):** Input drive into harmonic/tape/tube/transformer stages.
* **`GLUE` (0.0..1.0):** Bus compression threshold and parallel mix intensity.
* **`TONE` (-1.0..+1.0):** Musical tilt EQ (-1.0 warm low-mid weight to +1.0 open air).
* **`WIDTH` (0.0..2.0, default 1.0):** Mid/Side matrix featuring **fixed Bass-Monoing below ~130 Hz** + subtle Side air shelf above 1.0.

---

## 4. MULTI-FORMAT EXPORT & CHAT UTILITIES (`roughcut-core::export`)

Supports simultaneous multi-target rendering in a single pass (e.g., `--out wav,mp3-hq,aac`), with **format-aware True-Peak ceilings** in all modes. FLAVOR and MATCH default to -14.0 LUFS integrated. RAW skips normalization.

* **-1.0 dBTP** for lossless targets (`wav`, `flac`).
* **-1.5 dBTP** applied automatically prior to lossy encoding (`mp3`, `aac`, `mp4`) to prevent inter-sample clipping.

### Output Profiles

1. `wav`: 24-bit PCM (or 32-bit float) at native sample rate; preserves `bext` and `acid` (BPM) chunks.
2. `flac`: 24-bit lossless (pure-Rust `flacenc`, compression level 5) with Vorbis comments.
3. `mp3-hq`: 320 kbps VBR (`-V 0`, 320 kbps cap via LAME) for critical headphone review.
4. `mp3-chat`: ~192 kbps VBR (`-V 2`) balanced for fast messenger sharing.
5. `mp3-light`: ~128 kbps VBR (`-V 5`) for long marathon jams under upload caps.
6. `aac`: `.m4a` LC-AAC 256 kbps VBR (via native `/usr/bin/afconvert` on macOS, Media Foundation on Windows, or `ffmpeg` fallback).
7. `mp4`: `.mp4` audio-reactive H.264 + LC-AAC video clip (`yuv420p`, BT.709, Main L4.1, `-bf 0`, `+faststart`, 48 kHz AAC-LC) rendered in pure Rust (`tiny-skia` + `ab_glyph`) and muxed via external `ffmpeg` with OS-aware H.264 fallback (`h264_videotoolbox` / `h264_mf` → `libx264` → `libopenh264`). Enforces a default **90 s** clip-duration guardrail (`allow_long_video` / `--allow-long-video` override). See [ADR-0003](adr/0003-mp4-video-export-architecture.md).

### Smart Export Features

* **Signal and filename:** Use one `ExportLabel` for filenames, generated comments and covers. FLAVOR retains the engine tag. MATCH uses `[MATCH]` and the configured LUFS target. RAW uses `[RAW]` with no target. Preserve the date, session name and any MP3 profile suffix. `--preview-wav` uses an explicit path and conflicts with `--out`.
* **`--trim-silence`:** Trims leading/trailing silence below -55.0 dBFS leaving 1.0 s pre-roll and 100 ms fade-in/out (enabled by default for lossy chat exports, disabled by default for archival `wav`).
* **`--max-size <MB>`:** Dynamically computes target bitrate for lossy outputs to stay strictly under messenger file-size limits (e.g., 95 MB).
* **Metadata and cover art:** Preserve the user comment prefix. Append the flavor and macro settings for FLAVOR or the mode label alone for MATCH and RAW. Generate the 500 × 500 PNG from the finalized first non-WAV master. Omit the LUFS badge for RAW.
* **Long-Session (`> 15 min`) Streaming Export:** When exporting streaming-only sessions without full multitrack RAM residency, `roughcut-core::export` streams multitrack stems chunk-by-chunk through Pass 1 and Pass 2 while buffering only the rendered stereo `f32` master in RAM (~11.5 MB/min at 48 kHz), preserving mode-specific loudness handling, `--trim-silence`, format-aware True-Peak limiting, cover art, and multi-target encoding.

---

## 5. CONFIGURATION & PROFILE PERSISTENCE (`roughcut-core::config`)

Managed via `directories` in OS-standard config paths (`~/.config/roughcut/` on macOS/Linux, `%APPDATA%\roughcut\config\` on Windows; overridable via `--config-dir` or `ROUGHCUT_CONFIG_DIR`):

```text
~/.config/roughcut/
├── config.toml                 # Global defaults, export presets, metadata, UI state
├── setups/<name>.toml          # Hardware channel maps (auto-gain target, per-track trim/pan/tame)
└── flavors/<name>.toml         # User-saved DSP flavor presets (engine: swiss-71 | tube-60 | brit-70 | us-2520 | vca-bus)
```

* **Session Sidecar (`<session>.roughcut.toml`):** Optional file saved next to the audio source storing session-specific overrides (track mutes/solos, trim tweaks, chosen flavor).
* **UI Mode Persistence:** `config.toml` persists `ui.mode` (`UiMode { Player, Master }`, defaulting to `Master` on fresh install; no CLI override flags required).
* **Video Export Defaults (`[export.video]`):** `config.toml` persists `[export.video]` defaults for `ExportFormat::Mp4`: `aspect` (`"9:16" | "1:1" | "16:9"`, default `"9:16"`), `style` (`"auto" | "ribbon" | "crt" | "terrain" | "goniometer" | "mirror"`, default `"auto"`), `fps` (`30 | 24`, default `30`), and `allow_long_video` (default `false`). Session sidecars may override individual fields via `[export.video]`.
* **Precedence Order (lowest to highest):** Built-in defaults → `config.toml` → `setup`/`flavor` profiles → session sidecar → CLI flags / live GUI state. Explicit per-track `trim_db` or `tame` overrides loaded from a Setup Profile or session sidecar mark that track `user_touched = true` so asynchronous Pass 1 reconciliation never overwrites them.

---

## 6. NATIVE GUI (`roughcut-ui`) & CLI (`roughcut-cli`) CONTRACTS

### `roughcut-ui` (`egui` / `eframe` on `wgpu` + `cpal` real-time preview)

* **Aesthetic:** Dark industrial hardware chassis (`#141518` / `#1E2025`), embedded monospace font (`JetBrains Mono`), dynamic accent colors per Flavor (`SWISS 71`: warm amber `#FF5500`, `TUBE 60`: vintage gold `#F5A623`, `BRIT 70`: deep cobalt `#3B82F6`, `US 2520`: electric cyan `#06B6D4`, `VCA BUS`: violet-magenta `#A855F7`).
* **Ingest UX:**
  * Universal drag-and-drop anywhere on the window (`.tp7/`, `.mka`, `.wv`, `.wav`/RF64, or stem folder).
  * `[ OPEN ▾ ]` (`⌘O`/`Ctrl+O`) native file/folder picker (`rfd`) + last 5 `RECENT` sessions.
  * Positional CLI path support (`roughcut-ui <path>`), macOS AppleEvent `Opened` support, and oscilloscope-grid empty state.
* **Dual UI Modes (`PLAYER | MASTER`) & Immediate Streaming Startup:**
  * On session open, `roughcut-ui` pre-buffers the first `~0.5–1.0 s` via `rtrb` into a ready-to-play **`Paused`** state (`< 250 ms`, no autoplay) while Pass 1 analysis and progressive waveform generation run on an independent background reader (`.mka` archives share their single pre-decoded session directly without double decoding). Sessions `≤ 15 min` promote seamlessly to RAM in the background; sessions `> 15 min` stream end-to-end (playback, `compute_live_calibration_from_reader` auto-calibration, processed waveform, `export_stream_with_analysis` offline export, and seamless output-device switching).
  * **Provisional → Final `TRIM`/`TAME` Reconciliation:** `.tp7/` bundles seed provisional `TRIM` (`-18.0 dBFS` target, `-70.0 dBFS` silence guard) and auto-`TAME` (`Crest Factor > 16.0 dB`) from `manifest.json` (`rms_dbfs`, `peak_dbfs`) before the first Play; other formats start at `0.0 dB` / `TAME = off` (`35 Hz` Subsonic SVF active). When Pass 1 completes, non-`user_touched` tracks reconcile immediately if paused or via a `~300 ms` gain ramp while playing.
  * **`PLAYER` View (Compact Multitrack Player):**
    * *Top Bar:* `[OPEN ▾]` (`RECENT` last 5 sessions), `PLAYER | MASTER` toggle, Setup Profile dropdown.
    * *Stacked Body:* Progressively populated waveform overview (playhead scrub, loop selection, streaming buffer watermark for sequential formats, top-3 energy-peak markers once Pass 1 completes) + transport bar (`Play/Pause`, `Loop`, timecode, **Master Monitor Gain**) on top, with an always-visible full-width **`STEMS`** panel below (mini meter, `M`, `S`, `TAME` LED/toggle, `PAN`, `TRIM`, dB readout).
    * *Hidden & Bypassed:* 5-Flavor bar, 4 Macros (`DRIVE`, `GLUE`, `TONE`, `WIDTH`), GR VU Meter, `A/B BYPASS`, export format chips, and `[ RENDER ]`. Signal path routes Pass 1 sum directly to **Safety True-Peak Limiter (`-1.0 dBTP`, `1.5 ms`) → `monitor_gain_db` (`-48.0..+12.0 dB`)**.
    * *Window Sizing:* Relaxes minimum window size to `640 × 480` in `PLAYER` mode; toggling `PLAYER` ↔ `MASTER` never auto-resizes the window except clamping up to `MASTER`'s `1020 × 640` minimum if entering `MASTER` while smaller.
  * **`MASTER` View (Full Mastering Console):**
    * *Left Collapsible `STEMS` Drawer:* Per-track mini level meter, `M` (Mute), `S` (Solo), **`TAME`** toggle with amber LED, `PAN` knob, `TRIM` knob + dB readout.
    * *Top Bar:* `[STEMS]`, `[OPEN ▾]`, `[SPECTRUM]` (with 5-bar icon, `MASTER` session loaded), `Rough/Cut` branding, `PLAYER | MASTER` toggle, **Setup Profile** dropdown (`+` save), and 5 hardware-style **Flavor** radio buttons (`SWISS 71`, `TUBE 60`, `BRIT 70`, `US 2520`, `VCA BUS`).
    * *Center:* **Dual-layer Waveform Overview** (raw grey envelope vs processed Flavor-colored envelope) with playhead scrub, loop selection, and 3 clickable energy-peak markers; optional collapsible 31-band ISO 1/3-octave **Master RTA** split pane (`110..=180 px`, collapsed by default, persisted in `GlobalConfig.ui.rta_open`) tapping post-limiter, post-**Mono Check**, pre-`Monitor Gain` stereo power-averaged audio via an `AtomicBool`-gated `rtrb` ring buffer with optional loudness-matched **Match Reference** overlay when `FLAVOR` is active.
    * *Bottom Bar:* 4 rotary knobs (`DRIVE`, `GLUE`, `TONE`, `WIDTH`), **Gain Reduction (GR) VU Meter** (300 ms VU ballistics), **`MATCH | FLAVOR | RAW`** switch with live limiter telemetry in all positions, quick format toggle chips (`[WAV]`, `[FLAC]`, `[320]`, `[CHAT]`, `[AAC]`, `[MP4]`; right-click `[MP4]` or click its gear icon when active to configure and persist `Aspect`, `Style`, and `FPS` to `[export.video]`, with actionable diagnostics when `ffmpeg` is missing or the active scope exceeds `90 s`), `FULL | LOOP | CUTS (N)` scope bank, and one-click **`[ RENDER ]`** (disabled with `Analyzing…` status until Pass 1 completes).
    * During playback, `ModeCrossfader` transitions between PLAYER and MASTER over 15 ms. PLAYER and settled RAW share one dry signal. At a silent start or resume, select the requested path before the first sample. See `FEASIBILITY.md` §4 for overlapping transitions and filter state. Entering MASTER before Pass 1 completes starts with neutral Auto-Calibrate and ramps over approximately 300 ms once analysis finishes.
    * In MATCH and RAW, display zero flavor gain reduction. The limiter follows the switch, so its LED and numeric reading remain live. The waveform RAW outline is a separate display setting.
* **Mode-Scoped Keyboard Shortcuts (suppressed when text input has focus):**
  * *Global:* `Space` (Play/Pause), `L` (Loop), `←`/`→` (`5 s` seek), `Shift+←`/`→` (`15 s` seek), `⌘O`/`Ctrl+O` (Open), `⌘S`/`Ctrl+S` (Save Session).
  * *`PLAYER` only:* `1..8` (Mute track), `Shift+1..8` (Solo track).
  * *`MASTER` only:* `1..5` (Select Flavor), `B` (MATCH / FLAVOR), `Shift+B` (RAW / FLAVOR), `A` (Toggle Master RTA).
* **Export completion:** Capture the selected bypass mode at render start. Changing it clears completed, failed and solo-confirmation states while leaving an active render running. Discard events from obsolete export generations. For a current completion, compare the captured mode with the selection at completion. A match permits the normal success or error state, including after switching away and back. A mismatch returns the control to idle and reports the original mode and outcome in a notification. Keep the files and withhold Reveal and Copy for the other mode.

### `roughcut-cli` (`roughcut`)

* Exposes full core functionality headlessly:
  `roughcut <input_path> [--setup <name>] [--flavor <swiss-71|tube-60|brit-70|us-2520|vca-bus>] [--auto-trim <linked|independent|off>] [--drive <0..1>] [--glue <0..1>] [--tone <-1..1>] [--width <0..2>] [--bypass[=matched|raw]] [--out <formats>] [--max-size <MB>] [--trim-silence] [--video-aspect <9:16|1:1|16:9>] [--video-style <auto|ribbon|crt|terrain|goniometer|mirror>] [--video-fps <30|24>] [--allow-long-video]`
* Omission selects FLAVOR. Bare `--bypass` selects MATCH without consuming the positional input. Explicit values require `=`. See [dry reference examples](USAGE.md#match-and-raw-dry-references).
* Utility flags: `--init-config`, `--inspect` (prints metadata, `acid` BPM, active `.tp7/`/`wv` channels, LUFS, Crest Factor), `--save-session`.

---

## 7. NATIVE DESKTOP PACKAGING & OS INTEGRATION

`roughcut-ui` MUST be distributable and launchable as a first-class native desktop application on all target OSes (e.g., dragging `RoughCut.app` into `/Applications` on macOS):

1. **Master Icon & Runtime Window Icon:**
   * Master 1024×1024 px icon stored in `assets/icon/roughcut-icon.png` (anodized dark chassis, debossed `R`/`C`, 45° glowing orange slash, rotated amber VU meter, and rotary knob).
   * Embedded at compile time via `include_bytes!` into `eframe::NativeOptions::viewport` (`egui::IconData`) so the window titlebar and taskbar icon always display cleanly, even during `cargo run`.
2. **macOS `.app` Bundle & Finder Integration:**
   * Packaged via `cargo-packager` or `cargo-bundle` (`[package.metadata.packager]` / `[package.metadata.bundle]` in `crates/roughcut-ui/Cargo.toml`) as `RoughCut.app` (`io.roughcut.app`) with generated `RoughCut.icns`.
   * `Info.plist` (`CFBundleDocumentTypes` & `UTImportedTypeDeclarations`) registers `.wv` files and `.tp7` directories (`LSTypeIsPackage = true`) so dropping a `.tp7/` bundle or `.wv` archive onto the Dock/Applications icon or double-clicking in Finder launches Rough/Cut directly.
   * `roughcut-ui` handles `winit::event::WindowEvent::DroppedFile` as well as macOS `AppleEvent` (`odoc` / `Event::Opened`) file-open hooks alongside positional `std::env::args()`.
3. **Windows & Linux Native Integration:**
   * **Windows:** Uses `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` to suppress the background console window, and embeds `roughcut.ico` into the `.exe` resource table via `winres` in `crates/roughcut-ui/build.rs`.
   * **Linux:** Ships with Freedesktop `.desktop` entry (`roughcut.desktop` with `MimeType=audio/x-wav;audio/x-wavpack;inode/directory;`) and standard `256x256`/`512x512` PNG icons.
