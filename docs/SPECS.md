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

`roughcut-core` exposes a unified `MultitrackSource` abstraction capable of loading and demultiplexing stems directly into memory or chunked buffers **without writing intermediate interleaved `.wav` files to disk**.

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
1. **Session Scan:** Computes integrated LUFS (`ebur128`), RMS, and **Crest Factor** ($\text{dB}$) per stem and on the raw sum. Identifies the **top 3 highest-energy timestamps** for quick-jump markers in the UI.
2. **Auto-Gain Staging (`TRIM`):** Normalizes each active stem to a nominal working level (default target $-18.0\text{ dBFS}$ RMS, overridable by setup profile or user trim).
3. **Master Subsonic Filter:** Linear/transparent high-pass filter ($30\text{--}40\text{ Hz}$) prior to non-linear bus stages.
4. **Auto-Peak Tamer (`TAME` per channel):**
   * Automatically enabled when a stem's Crest Factor exceeds $16.0\text{ dB}$ (overridable via boolean `TAME` toggle per track; no manual compression knobs exposed on input channels).
   * Applies a transparent soft-knee peak tamer ($\approx 2:1$ ratio, fast-medium attack, adaptive release) acting exclusively on isolated peaks above $-6.0\text{ dBFS}$ nominal.

### Pass 2: Summing, Auto-Calibration & Mastering Flavors
Before entering the selected Master Flavor, an **Auto-Calibrate** gain stage scales the summed signal into the processor's sweet spot to yield **$2.0\text{--}4.0\text{ dB}$ of natural Gain Reduction**.

#### Built-in Flavor Engines (5 Orthogonal Historical Archetypes)
1. **`swiss-71` (`SWISS 71` — 1970s Portable 15-ips Field Tape):**
   * Processes the summed stereo bus (2-track field recorder architecture).
   * Asymmetric tape saturation, focused low-end head bump ($70\text{--}100\text{ Hz}$), natural HF roll-off ($>14\text{--}16\text{ kHz}$), and smooth tape transient compression.
2. **`tube-60` (`TUBE 60` — 1960s Vacuum Tube Console & Vari-Mu):**
   * Per-channel subtle tube harmonic tolerance prior to summing + stereo bus asymmetric even-harmonic saturation, silky top-end roll-off, and smooth variable-mu compression.
3. **`brit-70` (`BRIT 70` — 1970s UK Transformer & Diode-Bridge):**
   * Per-channel transformer coloration prior to summing + authoritative low-mid harmonic weight ($200\text{--}400\text{ Hz}$) and soft, three-dimensional diode-bridge bus compression.
4. **`us-2520` (`US 2520` — 1970s Discrete Op-Amp & Thrust Bus):**
   * Per-channel fast discrete op-amp saturation prior to summing + punchy midrange presence ($1\text{--}3\text{ kHz}$) and fast bus compression with high-pass sidechain (`Thrust`-style low-end preservation).
5. **`vca-bus` (`VCA BUS` — Modern Analog VCA & Stereo Image):**
   * Per-channel clean console summing + fast VCA bus compression ($2:1$/$4:1$, slow attack $10\text{--}30\text{ ms}$, auto release), harmonic drive stage, musical low/high shelf EQ, and M/S stereo image enhancement.

#### Master Macro Controls
* **`DRIVE` ($0.0\dots 1.0$):** Input drive into harmonic/tape/tube/transformer stages.
* **`GLUE` ($0.0\dots 1.0$):** Bus compression threshold and parallel mix intensity.
* **`TONE` ($-1.0\dots +1.0$):** Musical tilt EQ ($-1.0$ warm low-mid weight to $+1.0$ open air).
* **`WIDTH` ($0.0\dots 2.0$, default $1.0$):** Mid/Side matrix featuring **fixed Bass-Monoing below $\approx 130\text{ Hz}$** + subtle Side air shelf above $1.0$.

---

## 4. MULTI-FORMAT EXPORT & CHAT UTILITIES (`roughcut-core::export`)

Supports simultaneous multi-target rendering in a single pass (e.g., `--out wav,mp3-hq,aac`), normalized to $-14.0\text{ LUFS}$ integrated with **format-aware True-Peak ceilings**:
* **$-1.0\text{ dBTP}$** for lossless targets (`wav`, `flac`).
* **$-1.5\text{ dBTP}$** applied automatically prior to lossy encoding (`mp3`, `aac`) to prevent inter-sample clipping.

### Output Profiles
1. `wav`: 24-bit PCM (or 32-bit float) at native sample rate; preserves `bext` and `acid` (BPM) chunks.
2. `flac`: 24-bit lossless (pure-Rust `flacenc`, compression level 5) with Vorbis comments.
3. `mp3-hq`: $320\text{ kbps}$ VBR (`-V 0`, $320\text{ kbps}$ cap via LAME) for critical headphone review.
4. `mp3-chat`: $\approx 192\text{ kbps}$ VBR (`-V 2`) balanced for fast messenger sharing.
5. `mp3-light`: $\approx 128\text{ kbps}$ VBR (`-V 5`) for long marathon jams under upload caps.
6. `aac`: `.m4a` LC-AAC $256\text{ kbps}$ VBR (via native `/usr/bin/afconvert` on macOS, Media Foundation on Windows, or `ffmpeg` fallback).

### Smart Export Features
* **Filename Convention:** `<YYYY-MM-DD>_<session>_[<FLAVOR>]_-14LUFS.<ext>` written alongside source or into `./RoughCut/` subfolder (e.g., `2026-11-18_jam03_[SWISS-71]_-14LUFS.mp3`).
* **`--trim-silence`:** Trims leading/trailing silence below $-55.0\text{ dBFS}$ leaving $1.0\text{ s}$ pre-roll and $100\text{ ms}$ fade-in/out (enabled by default for lossy chat exports, disabled by default for archival `wav`).
* **`--max-size <MB>`:** Dynamically computes target bitrate for lossy outputs to stay strictly under messenger file-size limits (e.g., $95\text{ MB}$).
* **Metadata & Procedural Cover Art:** Writes ID3v2/MP4/Vorbis tags (title, artist, BPM from `acid`, date, Flavor label + DSP parameters) and embeds a generated $500\times 500\text{ px}$ PNG waveform + Flavor badge cover.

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
* **Precedence Order (lowest to highest):** Built-in defaults $\rightarrow$ `config.toml` $\rightarrow$ `setup`/`flavor` profiles $\rightarrow$ session sidecar $\rightarrow$ CLI flags / live GUI state.

---

## 6. NATIVE GUI (`roughcut-ui`) & CLI (`roughcut-cli`) CONTRACTS

### `roughcut-ui` (`egui` / `eframe` on `wgpu` + `cpal` real-time preview)
* **Aesthetic:** Dark industrial hardware chassis (`#141518` / `#1E2025`), embedded monospace font (`JetBrains Mono`), dynamic accent colors per Flavor (`SWISS 71`: warm amber `#FF5500`, `TUBE 60`: vintage gold `#F5A623`, `BRIT 70`: deep cobalt `#3B82F6`, `US 2520`: electric cyan `#06B6D4`, `VCA BUS`: violet-magenta `#A855F7`).
* **Ingest UX:**
  * Universal drag-and-drop anywhere on the window (`.tp7/`, `.wv`, `.wav`, or stem folder).
  * `[ OPEN ▾ ]` (`⌘O`/`Ctrl+O`) native file/folder picker (`rfd`) + last 5 `RECENT` sessions.
  * Positional CLI path support (`roughcut-ui <path>`), macOS AppleEvent `Opened` support, and oscilloscope-grid empty state.
* **Layout:**
  * *Left Collapsible `STEMS` Drawer:* Per-track mini level meter, `M` (Mute), `S` (Solo), **`TAME`** toggle with amber LED, `PAN` knob, `TRIM` knob + $\text{dB}$ readout.
  * *Top Bar:* `[STEMS]`, `[OPEN ▾]`, `Rough/Cut` branding, **Setup Profile** dropdown (`+` save), and 5 hardware-style **Flavor** radio buttons (`SWISS 71`, `TUBE 60`, `BRIT 70`, `US 2520`, `VCA BUS`).
  * *Center:* **Dual-layer Waveform Overview** (raw grey envelope vs processed Flavor-colored envelope) with playhead scrub, loop selection, and 3 clickable energy-peak markers.
  * *Bottom Bar:* 4 rotary knobs (`DRIVE`, `GLUE`, `TONE`, `WIDTH`), **Gain Reduction (GR) VU Meter** ($300\text{ ms}$ VU ballistics), level-matched **`A/B BYPASS`**, quick format toggle chips (`[WAV]`, `[FLAC]`, `[MP3-320]`, `[MP3-CHAT]`, `[AAC]`), and one-click **`[ RENDER ]`**.
* **Export UX:** Clicking `[ RENDER ]` exports directly to the configured output directory without a Save dialog, transitioning to **`DONE — REVEAL`** (opens OS file manager with files selected) plus a one-click clipboard file copy action.

### `roughcut-cli` (`roughcut`)
* Exposes full core functionality headlessly:
  `roughcut <input_path> [--setup <name>] [--flavor <swiss-71|tube-60|brit-70|us-2520|vca-bus>] [--drive <0..1>] [--glue <0..1>] [--tone <-1..1>] [--width <0..2>] [--out <formats>] [--max-size <MB>] [--trim-silence]`
* Utility flags: `--init-config`, `--inspect` (prints metadata, `acid` BPM, active `.tp7/`/`wv` channels, LUFS, Crest Factor), `--save-session`.

---

## 7. NATIVE DESKTOP PACKAGING & OS INTEGRATION

`roughcut-ui` MUST be distributable and launchable as a first-class native desktop application on all target OSes (e.g., dragging `RoughCut.app` into `/Applications` on macOS):

1. **Master Icon & Runtime Window Icon:**
   * Master $1024\times 1024\text{ px}$ icon stored in `assets/icon/roughcut-icon.png` (anodized dark chassis, debossed `R`/`C`, $45^\circ$ glowing orange slash, rotated amber VU meter, and rotary knob).
   * Embedded at compile time via `include_bytes!` into `eframe::NativeOptions::viewport` (`egui::IconData`) so the window titlebar and taskbar icon always display cleanly, even during `cargo run`.
2. **macOS `.app` Bundle & Finder Integration:**
   * Packaged via `cargo-packager` or `cargo-bundle` (`[package.metadata.packager]` / `[package.metadata.bundle]` in `crates/roughcut-ui/Cargo.toml`) as `RoughCut.app` (`io.roughcut.app`) with generated `RoughCut.icns`.
   * `Info.plist` (`CFBundleDocumentTypes` & `UTImportedTypeDeclarations`) registers `.wv` files and `.tp7` directories (`LSTypeIsPackage = true`) so dropping a `.tp7/` bundle or `.wv` archive onto the Dock/Applications icon or double-clicking in Finder launches Rough/Cut directly.
   * `roughcut-ui` handles `winit::event::WindowEvent::DroppedFile` as well as macOS `AppleEvent` (`odoc` / `Event::Opened`) file-open hooks alongside positional `std::env::args()`.
3. **Windows & Linux Native Integration:**
   * **Windows:** Uses `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` to suppress the background console window, and embeds `roughcut.ico` into the `.exe` resource table via `winres` in `crates/roughcut-ui/build.rs`.
   * **Linux:** Ships with Freedesktop `.desktop` entry (`roughcut.desktop` with `MimeType=audio/x-wav;audio/x-wavpack;inode/directory;`) and standard `256x256`/`512x512` PNG icons.