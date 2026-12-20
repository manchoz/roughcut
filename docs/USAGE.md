# Rough/Cut Usage Guide (`roughcut` CLI & `roughcut-ui` Desktop App)

Headless command-line interface (`crates/roughcut-cli`) and native GPU-accelerated desktop app (`crates/roughcut-ui`) for multitrack inspection, two-pass analog bus mastering, and simultaneous multi-format export.

---

## 1. Building & Running

Always run real audio sessions in **release mode** for full DSP and codec throughput:

```bash
# Build the release CLI binary
cargo build --release -p roughcut-cli

# Run directly
target/release/roughcut --help

# Or run via Cargo
cargo run --release -p roughcut-cli -- <INPUT_PATH> [OPTIONS]
```

> **Optional AAC Note:** Exporting `--out aac` (`.m4a`) streams raw PCM via `stdin` to `ffmpeg` (using `aac_at` on macOS or `aac` elsewhere) with zero temporary files. Install `ffmpeg` (`brew install ffmpeg` on macOS, `apt install ffmpeg` on Linux) to enable AAC export.

---

## 2. Supported Inputs

`roughcut` accepts five multitrack source types directly in memory without writing temporary `.wav` files:

* **`.tp7/` bundle** (`path/to/session.tp7` or `path/to/session.tp7/manifest.json`)
* **StlipSeven Matroska Audio archive** (`path/to/session.mka`) — pure-Rust in-memory demux of `A_FLAC` (16/24/32-bit) and PCM/float tracks with `manifest.json` attachment
* **Multitrack WavPack archive** (`path/to/session.wv`)
* **Interleaved multitrack WAV / RF64** (`path/to/session.wav`)
* **Stem directory** (`path/to/stems/` containing time-aligned `*.wav` / `*.flac` files)

By default, silent tracks are omitted and interleaved `>2`-channel `.wav`/`.wv` files are grouped into stereo pairs (`(1,2), (3,4), ...`). Pass `--include-silent` to zero-fill silent tracks or `--mono-channels` to treat every channel as an independent mono stem.

---

## 3. Practical Examples

### Inspect a Session (Header-Only `--probe` vs Full Pass-1 `--inspect`)

Use `--probe` for an instant (`< 5 ms`) header-only summary without decoding audio samples, or `--inspect` (without `--out`/`--preview-wav`) to decode stems and run Pass 1 analysis (LUFS, RMS, Crest Factor, auto-trim, `TAME`, and top-3 energy peaks) without running Pass 2 rendering or exporting files. Running `roughcut <INPUT_PATH>` with no mode flags exports using the effective configured formats (from `config.toml` or `<session>.roughcut.toml`):

```bash
# Instant header-only metadata and track layout (no audio decoding)
target/release/roughcut path/to/session.tp7 --probe

# Fast Pass 1 stem analysis (skips Pass 2 DSP & export)
target/release/roughcut path/to/session.tp7 --inspect
```

### Multi-Format Parallel Export (Lossless `-1.0 dBTP` + Lossy `-1.5 dBTP` + Cover Art)

Runs Pass 2 DSP once, normalizes to `-14.0 LUFS`, applies format-aware True-Peak ceilings, generates a 500×500 px waveform + Flavor badge PNG cover, and encodes all targets in parallel:

```bash
target/release/roughcut path/to/session.tp7 \
  --flavor swiss-71 \
  --out wav,flac,mp3-hq,mp3-chat,aac \
  --out-dir ./out/all_formats \
  --inspect
```

### Messenger File-Size Cap (`--max-size <MB>`)

Dynamically switches lossy encoders to ABR to stay strictly under a decimal megabyte cap (e.g. `12` MB or `95` MB):

```bash
target/release/roughcut path/to/marathon_jam.wv \
  --flavor tube-60 \
  --out mp3-chat,aac \
  --max-size 95
```

### Macro Shaping, 32-Bit Float Archival WAV & Forced Silence Trimming

```bash
target/release/roughcut path/to/session.wav \
  --flavor brit-70 \
  --drive 0.65 --glue 0.55 --tone 0.2 --width 1.15 \
  --out wav,flac \
  --wav-bit-depth 32-bit-float \
  --trim-silence \
  --out-dir ./out/brit70_trimmed
```

### Exclude or Solo Specific Tracks (Stereo Pairs or Mono Tracks)

Use 1-based `TRK` indices from `--inspect` to mute unwanted tracks (`--exclude` / `--mute`) or process only selected tracks (`--only` / `--solo`):

```bash
# Exclude stereo track 2 and track 4 from the mix
target/release/roughcut path/to/session.tp7 \
  --exclude 2,4 \
  --flavor swiss-71 --out wav,mp3-chat --inspect

# Process only track 1 (solo) and persist to the session sidecar
target/release/roughcut path/to/session.tp7 \
  --only 1 --save-session --out wav
```

### Save Session Sidecar (`--save-session`) & Re-Run Without Flags

Persists your flavor, macro, and export overrides into `<session>.roughcut.toml` alongside the audio source (without exporting when `--out` and `--preview-wav` are omitted):

```bash
# Save overrides into path/to/session.roughcut.toml (no export)
target/release/roughcut path/to/session.tp7 \
  --flavor us-2520 --drive 0.6 --glue 0.45 --width 1.1 \
  --save-session

# Or save export format(s) and render immediately
target/release/roughcut path/to/session.tp7 \
  --out flac --flavor tube-60 --save-session

# Future runs with no mode flags automatically load the sidecar and export its saved formats
target/release/roughcut path/to/session.tp7
```

### MATCH and RAW dry references

Use MATCH to judge the effect of mastering at comparable loudness. Use RAW to check the level of the dry mix. Both keep stem processing, trim, pan, mute, solo and true-peak limiting. RAW skips loudness matching and normalization, so its level may be higher or lower.

Run these commands with the same session and settings to compare all three versions in one directory.

```bash
target/release/roughcut path/to/session.tp7 --out wav --out-dir ./out/compare
target/release/roughcut path/to/session.tp7 --bypass=matched --out wav --out-dir ./out/compare
target/release/roughcut path/to/session.tp7 --bypass=raw --out wav --out-dir ./out/compare
```

Bare `--bypass` selects MATCH. Use the equals sign for an explicit mode. A space leaves the next argument available for the input path. Bypass applies to the current invocation and is omitted from saved sidecars.

### Single-File 24-Bit Audition Preview (`--preview-wav`)

Writes a 24-bit WAV using the selected mode and lossless peak ceiling. Choose a distinct path for each preview. This option conflicts with `--out`.

```bash
target/release/roughcut path/to/session.tp7 \
  --flavor swiss-71 \
  --preview-wav ./preview_swiss71.wav
```

### Initialize Global Configuration

Creates `~/.config/roughcut/config.toml`, `setups/`, and `flavors/` (or the directory given by `--config-dir` / `ROUGHCUT_CONFIG_DIR`):

```bash
target/release/roughcut --init-config
```

---

## 4. Export Formats & Output Naming

| Format | Extension | Encoding | True-Peak Ceiling | Default `--trim-silence` | Metadata & Cover Art |
| :--- | :--- | :--- | :---: | :---: | :--- |
| `wav` | `.wav` | 24-bit TPDF PCM (or 32-bit float), RIFF/RF64 | `-1.0 dBTP` | Off | Preserves `bext`, `acid` (BPM), `cue `, `LIST/adtl` (shifted on trim) |
| `flac` | `.flac` | 24-bit lossless (level 5) | `-1.0 dBTP` | Off | `VORBIS_COMMENT` + 500×500 PNG `PICTURE` |
| `mp3-hq` | `.mp3` | LAME `-V 0` (320 kbps cap) | `-1.5 dBTP` | On | ID3v2.4 (`TIT2`, `TPE1`, `TALB`, `TDRC`, `TBPM`, `COMM`, `APIC`) |
| `mp3-chat` | `.mp3` | LAME `-V 2` (~192 kbps VBR) | `-1.5 dBTP` | On | ID3v2.4 + 500×500 PNG `APIC` |
| `mp3-light` | `.mp3` | LAME `-V 5` (~128 kbps VBR) | `-1.5 dBTP` | On | ID3v2.4 + 500×500 PNG `APIC` |
| `aac` | `.m4a` | LC-AAC 256 kbps (`ffmpeg` pipe) | `-1.5 dBTP` | On | MP4 `ilst` (`©nam`, `©ART`, `©alb`, `©day`, `tmpo`, `©cmt`, `covr`) |

* **Default Output Directory:** `./RoughCut/` subfolder next to the source file/bundle (or inside a stem directory), overridable via `--out-dir <DIR>` or `config.toml`.
* Generated names include the date, session and signal. At the default target, example endings are `[SWISS-71]_-14LUFS.wav`, `[MATCH]_-14LUFS.wav` and `[RAW].wav`. The LUFS label gives the target. Limiting can affect the measured result. RAW omits the target from the name and cover.
* Rendering to the same name again can overwrite the previous version. Use a separate directory to keep multiple takes of the same mode. For `--preview-wav`, supply a unique path for each take.
* When exporting multiple MP3 profiles together, Rough/Cut appends `_hq`, `_chat` or `_light` before `.mp3`.

---

## 5. Complete CLI Flag Reference

| Flag | Values / Default | Description |
| :--- | :--- | :--- |
| `<INPUT_PATH>` | Path | Input audio source: `.wav`/RF64, `.wv`, `.mka`, `.tp7/`, or stem directory |
| `--config-dir <DIR>` | OS config dir | Override configuration directory (also supports `ROUGHCUT_CONFIG_DIR`) |
| `--init-config` | Flag | Initialize default `config.toml`, `setups/`, and `flavors/` |
| `--probe` | Flag | Instant header-only metadata and track layout probe without decoding audio |
| `--inspect` | Flag | Inspect session metadata and Pass 1 levels (runs Pass 1 only when `--out`/`--preview-wav` are omitted; prints summary alongside `--out`/`--preview-wav`) |
| `--flavor <NAME>` | `swiss-71` | Built-in engine (`swiss-71`, `tube-60`, `brit-70`, `us-2520`, `vca-bus`) or saved preset |
| `--setup <NAME>` | None | Hardware channel-map profile from `setups/<name>.toml` |
| `--drive <VAL>` | `0.0 .. 1.0` (`0.5`) | Harmonic/tape/tube/transformer input drive |
| `--glue <VAL>` | `0.0 .. 1.0` (`0.5`) | Bus compressor threshold and parallel mix intensity |
| `--tone <VAL>` | `-1.0 .. +1.0` (`0.0`) | Symmetric Baxandall tilt EQ (`-1.0` warm to `+1.0` air) |
| `--width <VAL>` | `0.0 .. 2.0` (`1.0`) | Stereo width with fixed 130 Hz LR4 bass-monoing |
| `--include-silent` | Flag | Zero-fill / retain silent tracks instead of omitting them |
| `--mono-channels` | Flag | Treat interleaved `>2`-channel `.wav`/`.wv` channels as individual mono tracks |
| `--exclude <TRACKS>` | Comma-separated 1-based indices | Exclude (mute) stereo pair or mono tracks by `TRK` index (alias: `--mute`) |
| `--only <TRACKS>` | Comma-separated 1-based indices | Include only (solo) specified `TRK` indices, overriding prior solos and unmuting selected tracks unless also in `--exclude` (alias: `--solo`) |
| `--no-progress` | Flag | Disable the interactive terminal throbber / progress bar on `stderr` |
| `--bypass[=MODE]` | `matched` or `raw` | Render the dry mix with loudness matching (default for bare `--bypass`) or without matching and normalization. Both retain true-peak protection. |
| `--preview-wav <OUT_WAV>` | Path | Write a 24-bit preview in the selected mode. Conflicts with `--out` |
| `--out <FORMATS>` | Comma-separated | Export targets: `wav`, `flac`, `mp3-hq`, `mp3-chat`, `mp3-light`, `aac` (omitting `--out`, `--inspect`, `--probe`, `--preview-wav`, and `--save-session` exports configured/sidecar formats) |
| `--out-dir <DIR>` | `./RoughCut/` | Custom output directory for `--out` exports |
| `--trim-silence` | Flag | Force leading/trailing silence trimming (`-55 dBFS`, `1.0 s` pre-roll, `100 ms` fades) |
| `--no-trim-silence` | Flag | Disable silence trimming across all export targets |
| `--max-size <MB>` | Float (decimal MB) | Maximum file size cap for lossy exports (e.g. `95`) |
| `--wav-bit-depth <DEPTH>` | `24-bit` \| `32-bit-float` | Bit depth for exported WAV files (default `24-bit`) |
| `--no-cover` | Flag | Disable procedural 500×500 px PNG cover art embedding |
| `--save-session` | Flag | Persist CLI overrides into `<session>.roughcut.toml` next to the source (skips default export unless `--out` or `--preview-wav` is passed) |

---

## 6. Configuration Precedence

Settings merge from lowest to highest priority:

1. **Built-in defaults**
2. **Global config** (`~/.config/roughcut/config.toml` on macOS/Linux, `%APPDATA%\roughcut\config\config.toml` on Windows)
3. **Profiles** (`setups/<name>.toml` and `flavors/<name>.toml`)
4. **Session sidecar** (`<session>.roughcut.toml` next to the source)
5. **CLI flags**

---

## 7. Desktop GUI (`roughcut-ui`)

Launch the native GPU-accelerated desktop app in release mode for smooth real-time playback and progressive waveform updates:

```bash
# Build & launch the desktop app
cargo run --release -p roughcut-ui

# Or open a session directly from the terminal
cargo run --release -p roughcut-ui -- path/to/session.tp7
```

### Opening & Inspecting Sessions
* **`OPEN SESSION` / Drag-and-Drop:** Opens any `.tp7/` bundle (including iCloud Drive bundles), `.mka` Matroska Audio archive, `.wv` WavPack archive, interleaved `.wav`/RF64 file, or stem directory via the native macOS `NSOpenPanel` (or file/folder pickers on Linux/Windows) or by dropping directly onto the window / macOS Dock icon.
* **Recent Sessions:** The empty-state **`RECENT`** list and **`OPEN`** menu display background-probed metadata (`FORMAT · SIZE · MM:SS · N TRK · SR`) plus a **`SC`** badge when a `<session>.roughcut.toml` sidecar exists.
* **Immediate Streaming Startup & `INFO` Readout:** Opening a session pre-buffers via lock-free `rtrb` streaming into a ready-to-play `Paused` state (`< 250 ms`, no autoplay) while Pass 1 analysis and progressive waveform scanning run in the background. Sessions `≤ 15 min` promote seamlessly into RAM; sessions `> 15 min` stream end-to-end (playback, auto-calibration, processed waveform, and offline export) with bounded memory. Click **`INFO`** in the bottom transport footer any time to open the full session probe & Pass 1 stem readout (`TRK`, `CH`, `NAME`, `PEAK`, `RMS`, `GAIN`, `STATE`; press `Esc` or `×` to dismiss).

### `PLAYER | MASTER` Modes
* **Top-Bar Mode Toggle:** Switch between **`PLAYER`** and **`MASTER`** any time without reloading audio or losing stem edits (`ui.mode` persists in `config.toml`, defaulting to `master`). During playback the transition takes 15 ms. PLAYER and RAW share the same dry mix. If you switch while paused, playback resumes on the selected signal.
* **`PLAYER` Mode (Compact Multitrack Mixer):** Relaxes the minimum window size to `640 × 480` in a stacked vertical layout: raw progressive waveform (with a buffer watermark on sequential `.wv` / `.wav.xz` streams), transport bar (`PLAY/PAUSE`, `LOOP`, timecode, `MON` gain), and a full-width **`STEMS`** mixer (`M`, `S`, `T` Auto-Peak Tamer, `PAN`, `TRIM`, with hover tooltips on truncated names). Routes the Pass 1 stem sum directly through the `-1.0 dBTP` safety True-Peak limiter, bypassing mastering flavors and macros.
* **`MASTER` Mode (Full Mastering Console):** Enforces a `1020 × 640` minimum window with the collapsible left `STEMS` drawer, 5 analog flavor pills, 4 macro knobs, backlit `GR` VU meter, the three-way A/B switch, and the **`RENDER`** deck (displays `Analyzing…` until background Pass 1 completes). Opening the **`AUDIO`** menu refreshes available output devices on demand (including output-only USB DACs), and switching devices resumes playback at the current playhead for both RAM-promoted and streaming sessions.

### Comparing signals in MASTER

Click or drag the switch to **MATCH**, **FLAVOR** or **RAW**. Press `B` for MATCH or `Shift+B` for RAW. Repeat the active shortcut or double-click the switch to return to FLAVOR. You can select a signal before pressing Play.

The switch also selects the signal for **RENDER**. The **RAW** outline in the waveform footer only changes the display. In MATCH and RAW the flavor gain-reduction needle rests at zero. The **LIM** light and hover reading still show when the safety limiter reduces peaks.

Changing the switch during a render leaves that job running with its original selection. If a different signal is selected when the job finishes, a notification identifies the completed version and **RENDER** becomes available again. The files remain in the output folder. **DONE — REVEAL** and **COPY** are available when the completed mode matches the selection. Changing modes afterward clears those controls.

### Waveform, Mixer & Mastering Rack
* **Progressive Oscilloscope:** Renders the processed split-stereo (`L`/`R`) waveform progressively left-to-right on a fixed **`0 dBFS`** scale (`0 dB`, `-6`, `-inf` symmetric right-axis ticks) with a Flavor-accented edge gradient and a dedicated top marker bar. Toggle **`RAW`** in the transport footer to overlay the pre-processed reference outline without rescaling (raw peaks above `0 dBFS` highlight in red at the rail), click **`PK 1`–`PK 3`** or WAV cue triangles in the top marker bar to jump directly to peaks/cues, or `Shift`+drag across the waveform to set an **`[A]`/`[B]`** loop region.
* **Master Bus & VU Meter:** Select one of the 5 flavors in the top header (`SWISS 71`, `TUBE 60`, `BRIT 70`, `US 2520`, `VCA BUS`), dial **`DRIVE`**, **`GLUE`**, **`TONE`**, and **`WIDTH`**, and watch live bus compression on the full-height backlit **`dB` / `GR`** analog VU meter (showing `300 ms` ballistics, the top-right `LIM` ceiling LED, active `CEIL` dBTP, and live peak readings labeled `OUT`, `MATCH` or `RAW`; hover for full numeric telemetry).
* **Stems Panel:** Adjust per-stem **`TRIM`**, **`PAN`**, **`TAME`**, **`M`** (Mute), and **`S`** (Solo) alongside taller horizontal stereo/mono VU meters and an inline quick-info line (`ST`/`MONO`, gated RMS, crest factor, and `AUTO` trim on wider drawers). Strict solo semantics apply—muting the only soloed stem produces silence rather than unmuting other stems.
* **Render Panel:** Toggle one or more output formats via the 5 bottom-deck pills (`WAV`, `FLAC`, `320`, `CHAT`, `AAC`) plus `MP3 Light (~128 kbps)` in the **`AUDIO`** utility menu, configure silence trimming or a lossy `--max-size` cap, and click **`RENDER`**.

### Keyboard Shortcuts

Shortcuts are suppressed while a text input has focus.

| Shortcut | Scope | Action |
| :--- | :--- | :--- |
| `Cmd+O` / `Ctrl+O` | Global | Open session |
| `Cmd+S` / `Ctrl+S` | Global | Save `<session>.roughcut.toml` sidecar |
| `Space` | Global | Play / Pause |
| `L` | Global | Toggle loop playback |
| `←` / `→` | Global | Seek backward / forward `5 s` |
| `Shift+←` / `Shift+→` | Global | Seek backward / forward `15 s` |
| `Esc` | Global | Close `SESSION INFO` overlay |
| `1` – `8` | `PLAYER` | Mute / unmute visible stem `1`–`8` |
| `Shift+1` – `Shift+8` | `PLAYER` | Solo / unsolo visible stem `1`–`8` |
| `1` – `5` | `MASTER` | Switch mastering flavor (`SWISS 71` → `VCA BUS`) |
| `B` | `MASTER` | Toggle MATCH and FLAVOR for playback and render |
| `Shift+B` | `MASTER` | Toggle RAW and FLAVOR for playback and render |

---

## 8. Native Desktop Packaging & Installation

### macOS (`RoughCut.app` & `.dmg`)

Build and ad-hoc sign the standalone macOS application bundle and compressed `.dmg` installer:

```bash
# Builds roughcut-ui in release mode, assembles & signs dist/RoughCut.app, and creates dist/RoughCut-<version>-macos-<arch>.dmg
./scripts/package-macos.sh --dmg

# Reuse an already-built target/release/roughcut-ui binary
./scripts/package-macos.sh --dmg --no-build
```

Drag `RoughCut.app` into `/Applications`. The bundle registers `CFBundleDocumentTypes` and `UTImportedTypeDeclarations` for `.tp7/` packages (`LSTypeIsPackage`), `.mka`, `.wv`, `.wav`/RF64, and folders, so double-clicking or dropping sessions onto the Dock icon opens them directly in Rough/Cut.

### Linux & Debian (`.deb` & Portable `.tar.gz`)

Release builds target `x86_64` (`amd64`) and `aarch64` (`arm64`) on `ubuntu-22.04` (glibc 2.35) for compatibility across Debian 12 (Bookworm), Debian 13 (Trixie), Raspberry Pi OS (64-bit), Ubuntu 22.04+, Fedora, and Arch.

* **Debian / Ubuntu (`.deb`):**
  ```bash
  sudo apt install ./roughcut_<version>_<amd64|arm64>.deb
  ```
* **Portable `.tar.gz` (Fedora, Arch, or user-local `~/.local`):**
  ```bash
  tar -xzf roughcut-<version>-linux-<arch>.tar.gz
  cd roughcut-<version>-linux-<arch>
  ./install.sh     # installs into ~/.local (uninstall with ./uninstall.sh)
  ```
* **Build locally:**
  ```bash
  ./scripts/package-linux.sh --all   # builds both .deb and .tar.gz (or --deb / --tarball / --no-build)
  ```

### Windows (`x86_64` & `arm64`)

Prebuilt `roughcut-<version>-windows-x86_64.zip` and `roughcut-<version>-windows-arm64.zip` archives are attached to each GitHub Release. Local release builds (`cargo build --release -p roughcut-ui -p roughcut-cli`) produce standalone `roughcut-ui.exe` (with `assets/icon/roughcut.ico` embedded via `winres` and console window suppressed) and `roughcut.exe` in `target/release/`.

### Tagging & Automated Releases

Pushing a version tag `vX.Y.Z` runs `.github/workflows/release.yml` to build and attach macOS (`.dmg` + CLI `.tar.gz`), Linux/Debian (`.deb` + portable `.tar.gz` for `amd64`/`x86_64` and `arm64`/`aarch64`), Windows (`.zip` for `x86_64` and `arm64`), and `SHA256SUMS.txt` to a GitHub Release. Update `[workspace.package] version` in the root `Cargo.toml` to `X.Y.Z` before tagging—the release workflow fails fast if the tag does not match `Cargo.toml`.
