# Rough/Cut (`roughcut`)

**Pure-Rust multitrack finalizer & analog bus processor.**  
Turn raw field recordings, hardware jam stems, and portable multitrack archives into loudness-calibrated, share-ready masters—via a native GPU-accelerated desktop app or a fast headless CLI.

---

## Key Features

* **Zero-Temp-File Multitrack Ingest:**
  * Stem directories (`*.wav`, `*.flac`)
  * Single interleaved multitrack `.wav` / RF64 (preserving `bext`, `acid` BPM, and `cue ` markers)
  * `.tp7/` lossless multitrack bundles (`manifest.json` v1, `.flac` & `.wav.xz` streams)
  * StlipSeven Matroska Audio (`.mka`) v1 archives demultiplexed in pure Rust (`manifest.json` attachment + `A_FLAC` 16/24/32-bit and PCM/float tracks)
  * Multitrack WavPack (`.wv`) archives demultiplexed directly in memory
* **Two-Pass Intelligent Gain Staging & Pre-Conditioning:**
  * **Pass 1 Analysis:** Computes per-stem integrated LUFS, gated RMS, Crest Factor, and detects the top 3 energy peaks for instant timeline navigation.
  * **Auto-Gain (`TRIM`) & Subsonic HPF:** Normalizes stems to -18.0 dBFS RMS with a 35 Hz 64-bit Cytomic SVF subsonic filter.
  * **Auto-Peak Tamer (`TAME`):** Engages automatically on spiky stems (Crest Factor > 16 dB) with a soft-knee 2:1 adaptive peak tamer.
  * **Auto-Calibrate:** Scales the summed bus into each processor's sweet spot for 2.0–4.0 dB of natural gain reduction.
* **5 Trademark-Clean Mastering Flavors:**
  * **`SWISS 71`** — 1970s portable 15-ips field tape (2-track bus hysteresis, 82 Hz head bump, 15.5 kHz gap-loss roll-off, HF slew limiting).
  * **`TUBE 60`** — 1960s vacuum tube console & feedback *vari-mu* compressor with progressive level-dependent ratio.
  * **`BRIT 70`** — 1970s UK frequency-dependent iron-nickel transformer saturation (250 Hz pre/de-emphasis) & wide-knee diode-bridge compression.
  * **`US 2520`** — 1970s discrete op-amp saturation, 1.8 kHz midrange punch, and fast feedforward bus compression with a pink-tilt (`Thrust`-style) sidechain.
  * **`VCA BUS`** — Modern precision VCA bus compression with dual-RC auto-release, harmonic drive, and console shelving EQ.
* **Tactile Master Macros:**
  * **`DRIVE`**, **`GLUE`**, **`TONE`** (symmetric Baxandall tilt EQ), and **`WIDTH`** (Mid/Side matrix with phase-coherent 130 Hz 4th-order Linkwitz-Riley bass-monoing).
* **Simultaneous Multi-Format Export:**
  * Renders `wav` (24-bit PCM + RIFF chunks), `flac` (24-bit lossless), `mp3-hq` (320 kbps VBR), `mp3-chat` (~192 kbps VBR), `mp3-light` (~128 kbps VBR), and `aac` (256 kbps `.m4a`) in a single pass.
  * FLAVOR and MATCH default to **-14.0 LUFS integrated**. All modes support format-aware ITU-R BS.1770-4 True-Peak ceilings (**-1.0 dBTP** lossless, **-1.5 dBTP** lossy), `--trim-silence`, `--max-size <MB>`, metadata tags, and procedural 500×500 px waveform cover art.
* **Native Desktop GUI & Headless CLI:**
  * Zero web runtimes—100% pure Rust (`eframe`/`wgpu` + lock-free `cpal` real-time preview with **`PLAYER | MASTER`** dual modes, immediate `< 250 ms` `rtrb` streaming startup, click-free `15 ms` mode crossfading, automatic `≤ 15 min` RAM promotion, bounded-RAM `> 15 min` streaming export, three-way `MATCH | FLAVOR | RAW` switch, GPU-rendered incandescent `GR` VU meter, progressive oscilloscope with toggleable `RAW` reference outline, and live `INFO` session readout).

---

## Workspace Architecture

```text
roughcut/
├── .github/workflows/          # Cross-platform CI (`ci.yml`) & tag-triggered release builds (`release.yml`)
├── Cargo.toml                  # Workspace root (MPL-2.0)
├── LICENSE                     # Mozilla Public License 2.0
├── AGENTS.md                   # Implementation contract & real-time safety guardrails
├── scripts/
│   ├── package-linux.sh        # Builds `.deb` & portable `.tar.gz` (`amd64` / `arm64`)
│   └── package-macos.sh        # Builds, ad-hoc signs, and packages `RoughCut.app` & `.dmg`
├── assets/
│   ├── icon/                   # Master 1024x1024 icon, `.icns`, `.ico`, and 256/512 PNGs
│   └── linux/                  # Freedesktop `roughcut.desktop` launcher entry
├── docs/
│   ├── USAGE.md                # CLI & Desktop GUI usage guide, recipes & flag reference
│   ├── SPECS.md                # Frozen architectural & behavioral contract (v0.3.0)
│   ├── FEASIBILITY.md          # Crate audit, codec pipeline & real-time CPU budget
│   ├── DSP_MATH.md             # Closed-form DSP equations & calibration formulas
│   ├── mka_format_spec.md      # StlipSeven .mka container & manifest v1 specification
│   └── DISCOVERY_FLAVORS.md    # Topology research notes
└── crates/
    ├── roughcut-core/          # Pure-Rust library: ingest, 2-pass analysis, DSP, export, config
    ├── roughcut-cli/           # Headless CLI binary (`roughcut`)
    └── roughcut-ui/            # Native GPU-accelerated desktop app (`roughcut-ui`)
```

---

## Quick Start

### Build & Test

```bash
# Check and run the full test suite
cargo test --workspace

# Build release binaries
cargo build --release --workspace
```

### CLI Usage (`roughcut`)

```bash
# Inspect session metadata, detected/acid BPM, active tracks, and Crest Factor
roughcut path/to/session.tp7 --inspect

# Render multiple share-ready formats simultaneously with the SWISS 71 tape flavor
roughcut path/to/session.tp7 \
  --flavor swiss-71 \
  --drive 0.55 --glue 0.50 --tone 0.0 --width 1.0 \
  --out wav,mp3-chat \
  --trim-silence

# Enforce a strict messenger upload cap (e.g., < 95 MB)
roughcut path/to/marathon_jam.wv --flavor vca-bus --out mp3-chat --max-size 95
```

### Compare the master with the dry mix

Choose the signal before pressing Play or Render. All three modes keep stem edits and true-peak protection.

| Signal | MASTER control | CLI option | What you hear |
| --- | --- | --- | --- |
| FLAVOR | Double-click the switch | Omit `--bypass` | The selected mastering flavor and macros |
| MATCH | `B` | `--bypass` or `--bypass=matched` | The dry mix matched to the processed level for comparison |
| RAW | `Shift+B` | `--bypass=raw` | The dry mix without loudness compensation or export normalization |

RAW can be louder than MATCH. Start with a comfortable monitor level. Generated filenames distinguish the three versions, so you can [save all three in one folder](docs/USAGE.md#match-and-raw-dry-references).

See [`docs/USAGE.md`](docs/USAGE.md) for the complete CLI flag reference, multi-format recipes, sidecar workflow, and output naming details.

### Desktop GUI (`roughcut-ui`)

```bash
# Launch the GPU-accelerated desktop app (optionally opening a session directly)
cargo run --release -p roughcut-ui
cargo run --release -p roughcut-ui -- path/to/session.tp7
```

* **Open & Stream Immediately:** Click **`OPEN SESSION`** (native macOS `NSOpenPanel` supporting `.tp7/` bundles including iCloud Drive, `.mka`, `.wv`, `.wav`/RF64, and stem folders), pick from **`RECENT`** cards (with live format/size/duration/sidecar metadata), or drag-and-drop onto the window or Dock icon. Sessions open into a ready-to-play `Paused` state in `< 250 ms` via lock-free `rtrb` streaming while Pass 1 analysis and progressive waveform scanning run in the background (`≤ 15 min` sessions promote seamlessly to RAM; `> 15 min` sessions stream end-to-end). Click **`INFO`** in the transport footer any time to open the full session probe & Pass 1 stem readout.
* **Dual Modes (`PLAYER | MASTER`) & Shaping:** Toggle between the compact **`PLAYER`** multitrack mixer (`640 × 480` min window; `1`–`8` mute, `Shift+1`–`8` solo, direct Pass 1 → `-1.0 dBTP` safety limiter) and the full **`MASTER`** console (`1020 × 640` min window) with a click-free `15 ms` crossfade. In `MASTER`, switch between the 5 mastering flavors in real time, dial **`DRIVE` / `GLUE` / `TONE` / `WIDTH`**, monitor the full-height backlit **`dB` / `GR`** VU meter (with live `CEIL`, `OUT`, `LIM`, and `300 ms` markings), tweak per-stem **`TRIM` / `PAN` / `TAME` / `M` / `S`** with inline Pass 1 telemetry, and toggle the fixed-scale **`RAW`** waveform outline overlay.
* In **MASTER**, click or drag the switch to change what you hear and what the next render exports. Press the active shortcut again to return to FLAVOR. The separate **RAW** waveform outline only changes the display.
* **Export:** Select one or more output formats via the 5 bottom-deck pills (`WAV`, `FLAC`, `320`, `CHAT`, `AAC`) plus `MP3 Light` in the **`AUDIO`** utility menu, optionally configure silence trimming or a size cap, and click **`RENDER`** (shows `Analyzing…` until background Pass 1 completes; streams directly from disk for `> 15 min` sessions).

See [`docs/USAGE.md`](docs/USAGE.md) for full CLI and Desktop GUI documentation.

### Native Desktop Packaging & Installation

* **macOS (`RoughCut.app` & `.dmg`):** Run `./scripts/package-macos.sh --dmg` (pass `--no-build` to reuse an existing release build) to build `roughcut-ui`, ad-hoc sign `dist/RoughCut.app`, and create `dist/RoughCut-<version>-macos-<arch>.dmg` with Finder/Dock document registration for `.tp7/` bundles, `.mka`, `.wv`, `.wav`/RF64, and stem folders. Drag `RoughCut.app` into `/Applications`.
* **Linux / Debian (`.deb` & Portable `.tar.gz`):** On Debian 12+, Debian 13, Raspberry Pi OS (64-bit), or Ubuntu 22.04+, install the release `.deb` (`sudo apt install ./roughcut_<version>_<amd64|arm64>.deb`), or extract `roughcut-<version>-linux-<arch>.tar.gz` and run `./install.sh`. To build locally, run `./scripts/package-linux.sh --all`.
* **Windows (`x86_64` & `arm64`):** Release builds (`cargo build --release -p roughcut-ui`) embed `assets/icon/roughcut.ico` into `roughcut-ui.exe` and suppress the background console window. Prebuilt `roughcut-<version>-windows-<x86_64|arm64>.zip` archives are published on each GitHub Release.
* **Automated Releases:** Pushing a `vX.Y.Z` tag (matching `[workspace.package] version` in `Cargo.toml`) triggers `.github/workflows/release.yml` to publish macOS (`.dmg` + CLI `.tar.gz`), Linux/Debian (`.deb` + portable `.tar.gz` for `amd64`/`x86_64` and `arm64`/`aarch64`), Windows (`.zip` for `x86_64` and `arm64`), and `SHA256SUMS.txt`.

---

## Documentation

* [`docs/USAGE.md`](docs/USAGE.md) — Complete CLI & Desktop GUI usage guide, export recipes, and flag reference.
* [`AGENTS.md`](AGENTS.md) — Agent implementation contract, `roughcut-core`/`roughcut-ui` guardrails, and mandatory verification loop.
* [`docs/SPECS.md`](docs/SPECS.md) — Complete system, DSP, export, UI, and native packaging specification.
* [`docs/DSP_MATH.md`](docs/DSP_MATH.md) — Closed-form mathematical definitions, filter coefficients, and calibration formulas.
* [`docs/FEASIBILITY.md`](docs/FEASIBILITY.md) — Cross-platform dependency verification and real-time latency/CPU budgets.

---

## License

Licensed under the [Mozilla Public License 2.0](LICENSE) (`MPL-2.0`).
