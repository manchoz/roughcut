# AGENTS.md — Rough/Cut (`roughcut` / `RC`) Implementation Contract

## 1. Operational & Token-Efficiency Rules

### Scope & File Reading Discipline
- **Search before reading:** Locate symbols/patterns first via `rg -n` or `ast-grep -l rust -p '<pattern>'` (never `sg`) before opening files.
- **Targeted & line-range reads:** Read ONLY files explicitly referenced in the prompt, compiler error, or matching module. For files > 250 lines, inspect targeted line ranges around target symbols instead of dumping the full file.
- **Plan before editing:** For multi-file changes, output a 3-bullet action plan first. Never reformat or rewrite untouched functions outside the target diff.

### Lazy-Loaded Context & Skills (Progressive Disclosure)
Do NOT preload `docs/*` or `.agents/skills/*/SKILL.md` at session start. Load a file ONLY when the task touches its trigger:

| File / Skill Path | Load Trigger (Read ONLY when...) |
|---|---|
| `docs/SPECS.md` | Adding crates/modules, changing workspace boundaries, I/O profiles, UI layout, or OS packaging. |
| `docs/FEASIBILITY.md` | Touching `.tp7/` 32-bit FLAC, `.wav.xz`, RIFF offset shifts, crate choices, or real-time budgets. |
| `docs/DSP_MATH.md` | Implementing or tuning DSP equations, filter coefficients, or macro mappings (never invent DSP constants). |
| `docs/mka_format_spec.md` | Touching `.mka` Matroska Audio ingest, EBML parsing, or `manifest.json` attachment validation. |
| `.agents/skills/<domain>/SKILL.md` | Executing domain-specific workflows (e.g., release packaging, icon generation, profiling). |

- **Section-level reads:** When a spec exceeds 150 lines, run `rg -n "^## "` first and read only the matching section.

### Silent Build, Test & Verification Discipline
Use quiet/short commands during inner edit loops; run the full verification loop only before finishing a milestone:
- **Fast Check:** `cargo check --workspace --message-format=short --quiet`
- **Targeted Test:** `cargo test -p <crate> <test_name> -- --quiet`
- **Log truncation:** Pipe verbose outputs through `| tail -n 30` so compiler warnings or long backtraces do not flood the context window.

### Loop & Retry Circuit Breaker
- **Max 2 auto-fix retries:** If `cargo check`, `clippy`, or `cargo test` fails after applying a fix, attempt at most **2** corrective iterations.
- **Stop & report:** If the error persists after the 2nd attempt, STOP immediately, output the exact error (max 15 lines), and ask for guidance.

### Communication Style
- Be terse. Skip filler and recaps; report completion with modified files, verification commands run, and pass/fail status.

### Post-Implementation `/learn` & Documentation Hygiene
When executing `/learn` or updating docs at task completion, obey strict token-budget routing:
- **Keep `AGENTS.md` under 180 lines (budget cap):** Only add cross-cutting invariants or recurring failure traps. Compress or merge with existing bullets instead of appending indefinitely.
- **Route deep details out of `AGENTS.md`:**
  - Byte layouts, protocol specs, DSP math, or platform quirks -> `.agents/skills/<domain>/SKILL.md` or `docs/*.md` (add at most a 1-line trigger row in `AGENTS.md` if a new doc/skill is created).
  - User-facing CLI flags, workflows, and prerequisites -> `README.md` (never internal widget names, pixel sizes, or test workarounds).
  - Module topology and internal UI/architecture details -> `ARCHITECTURE.md`.
- **Delta-only updates:** Inspect `git diff --stat` first and update only the sections affected by the current implementation. Never rewrite unrelated docs.

---

## 2. Hard Architectural & Hygiene Rules

- **License Standard (`MPL-2.0`):** Set `license = "MPL-2.0"` in `[workspace.package]` in root `Cargo.toml` and inherit `license.workspace = true` across all workspace crates (`roughcut-core`, `roughcut-cli`, `roughcut-ui`). Keep `mp3lame-encoder` and `id3` behind the default-on `mp3` Cargo feature in `roughcut-core` (`#[cfg(feature = "mp3")]` on MP3/ID3 tests too) for LGPL-2.0+ compliance.
- **Crate Isolation:** `roughcut-core` MUST NEVER depend on `egui`, `eframe`, `wgpu`, `cpal`, `rfd`, or any windowing/OS audio crate.
- **Trademark Hygiene:** Zero third-party commercial brand names (Nagra, Neve, API, SSL, etc.) in code identifiers, UI labels, CLI flags, preset IDs, or metadata tags. Use `swiss-71`, `tube-60`, `brit-70`, `us-2520`, `vca-bus`.
- **Precision Policy:** Audio sample buffers are `f32`; all IIR/SVF filter state registers (`s1`, `s2`), DC blockers, and envelope accumulators MUST use `f64` with subnormal flushing (`|s| < 1e-30 -> 0.0`).
- **Zero Temp Files:** Ingest (`.tp7/`, `.mka`, `.wv`, `.wav`) and export pipelines MUST stream/demux in memory without writing temporary `.wav` files to disk.

---

## 3. Critical Implementation Guardrails

1. **WavPack Build Resilience (`roughcut-core/build.rs`):**
   - Compile vendored BSD-3-Clause `libwavpack` C sources (`crates/roughcut-core/vendor/wavpack/`) via `cc` only when the directory exists or feature `bundled-wavpack` is enabled; gracefully fall back to `wvunpack -q -r -o -` streaming pipe (`-raw` fails at runtime) so `cargo check` never fails if vendor C files are absent.
   - Stream WavPack sub-block headers and `SeekFrom::Current` past large audio sub-blocks (`0x0A`) instead of truncating reads at a fixed cap; do not gate on bit `0x20` (`ID_OPTIONAL_DATA`), since `ID_CHANNEL_INFO` (`0x0D`) omits it.
2. **`tube-60` Vari-Mu Feedback Loop (`DSP_MATH.md` §3.2):**
   - Implement the feedback sidechain detector with a strict **1-sample unit delay ($z^{-1}$)** (`y_prev`) to avoid algebraic loops, flush subnormals, and clamp maximum gain reduction to `18.0 dB`.
3. **Zero-Allocation Real-Time Audio Callback (`cpal` + `DSP_MATH.md` §5.1):**
   - Zero heap allocations (`Vec::push`, `Box`, `String`), mutexes, or syscalls inside the `cpal` callback.
   - Implement the `N_LA`-sample lookahead limiter sliding-minimum window using a **pre-allocated fixed-capacity monotonic deque** (ring-buffered arrays of capacity `N_LA + 1`) for strictly $O(1)$ per-sample execution.
   - For `rtrb` streaming startup (`PlaybackAudioSource::{Streaming, Ram}`), return retired slots and `StreamingAudioSource` via `retired_tx` (`RetiredAudioResource`) so `Drop`/`free` never runs on the `cpal` callback thread, implement `Drop` on `StreamingAudioSource` to store `seek_ctrl.shutdown = true`, always run background Pass 1 / progressive-waveform / `<= 15 min` RAM promotion on an independent reader (never teeing from the playback ring thread, reusing `predecoded_session()` directly for `.mka`), and keep `LiveChannelStrip`'s `auto_trim_smoother` separate from the `10 ms` manual `trim_smoother`.
   - Keep `cpal >= 0.18` (avoiding `0.15.x`'s macOS CoreAudio bug that drops output-only USB DACs), identify/reopen output devices by stable `DeviceId` (`host.device_by_id`) + `DeviceDescription::name()` rather than display-name strings, and keep all 8 output sample formats (`F32 > I32 > I24 > F64 > U32 > U24 > I16 > U16`) enabled so 24/32-bit DACs never fail or downgrade to 16-bit.
4. **Desktop Packaging, File-Open Hooks & Release CI (`roughcut-ui`, `scripts/`, `.github/`):**
   - Handle positional CLI args, `egui` `dropped_files`, and macOS `NSAppleEventManager` `'aevt'`/`'odoc'` events via a single `mpsc::Receiver<PathBuf>`, re-asserting `'odoc'` handler registration after `winit`/`eframe` init (`set_repaint_context`).
   - Invoke native `NSOpenPanel` via `objc2::class!(NSOpenPanel)` + `msg_send!` + `#[link(name = "AppKit", kind = "framework")]` (avoid `objc2-app-kit` extra features that pull unvendored crates), enable `showsHiddenFiles = YES` so iCloud `UF_HIDDEN` `.tp7` bundles stay selectable, reject dotfiles explicitly in `is_selectable_session_path`, and keep `.rf64` and `.mka` alongside `.wav` in `has_audio_ext`, file pickers, and `Info.plist`.
   - Keep `assets/icon/roughcut-icon.png` on the Apple macOS HIG grid (`824 × 824 px` centered squircle on a `1024 × 1024 px` transparent canvas with soft bottom drop shadow) and regenerate `RoughCut.icns` and `roughcut.ico` from it. In the macOS sandbox (no Python `PIL`, and `iconutil -c icns` fails with XPC `Invalid Iconset`), composite PNGs via `osascript -l JavaScript` (`AppKit` `NSBitmapImageRep` with explicit `pixelsWide/pixelsHigh` + `setSize`) and pack `.icns`/`.ico` from `sips`-resized PNGs with Python 3 stdlib `struct`.
   - Keep `ViewportBuilder::with_app_id("roughcut-ui")` in `crates/roughcut-ui/src/main.rs` aligned with `StartupWMClass=roughcut-ui` in `assets/linux/roughcut.desktop`, and omit `version` from `[package.metadata.bundle]` so it inherits `version.workspace = true`. Keep `scripts/package-macos.sh` scoped to `roughcut-ui` (retry `--dmg --no-build` outside the macOS sandbox if `hdiutil` returns `Device not configured`), validate `v*` git tags against root `Cargo.toml` in `.github/workflows/release.yml`, stage `.tar.gz`/`.zip` release archives inside a versioned top-level directory (never tarbombs), and install only `libasound2-dev pkg-config` (plus `ripgrep` in `ci.yml`) on Linux runners (`rfd 0.15` uses pure-Rust `ashpd`, not GTK3).
   - **Cross-platform CI & packaging hygiene:** Build Linux/Debian releases on `ubuntu-22.04` / `ubuntu-22.04-arm` (glibc 2.35, not `ubuntu-latest`) with `Depends: libasound2 | libasound2t64` and `dpkg-deb --root-owner-group --build` in `scripts/package-linux.sh` for Debian 12/13 & Ubuntu compatibility, and run native `windows-11-arm` alongside `windows-latest` in both `ci.yml` and `release.yml`. Keep `ConfigError` / `ExportError` variants below Windows MSVC's 128-byte `clippy::result_large_err` limit (box large external errors like `Box<toml::de::Error>`), gate Windows `%APPDATA%\roughcut\config` assertions separately from Unix `roughcut`, and always use `RoughCutApp::new_for_test` / `AudioEngine::new_headless()` in headless UI tests so parallel `cpal` WASAPI/COM init never crashes Windows CI (`0xc0000005`).
5. **Untrusted Header & Probe Hygiene (`ingest/`):**
   - Cap `Vec::with_capacity` hints and `.tp7/` silent zero-fills against safety limits (`MAX_PREALLOC_FRAMES`, `MAX_ZERO_FILL_FRAMES`), call `shrink_to_fit()` on decoded channel `Vec<f32>` buffers after EOF to drop power-of-two doubling slack on long sessions, and clamp RF64 `ds64.sample_count` by actual `data` bytes on full-stream reads.
   - Keep `probe()` header-only (e.g., 42-byte FLAC `STREAMINFO`); never read entire audio files into memory just to inspect metadata. Delegate `probe()` to `probe_session()` and share channel-cursor (`next_ch_cursor`) and `.tp7/` manifest/pair/probe helpers (`is_present_pair`, `probe_manifest_tracks`, sanitized `manifest_session_name`) with `load()` and `.mka` so probe metadata cannot drift from full loads.
   - Keep `.mka` ingest pure-Rust and zero-temp-file (no `mkvmerge`/`mkvextract` runtime dependency): require `DocType == "matroska"`, a valid `manifest.json` attachment (≤ 16 MiB), unique non-zero `TrackNumber`s, and 1:1 ascending `pair_index` mapping (ignoring track `Name`); validate `A_FLAC` bit depth via `CodecPrivate` `STREAMINFO` when `Audio.BitDepth` is omitted, and stop `probe_session()` before reading `Cluster` audio data.
   - Harden EBML demuxing against untrusted/truncated inputs: cap block allocations (`MAX_BLOCK_BYTES`) and bound reads/skips against `Cluster`/`Segment`/`file_len` (POSIX `lseek` succeeds past EOF), reject malformed/truncated EBML children, empty fixed-size lacing (`chunks_exact(0)`), misaligned PCM frames, missing clusters, and 0-frame present tracks in `load()` instead of zero-padding, reuse the open reader/`file_len` from header parsing, and call `shrink_to_fit()` on demuxed `A_FLAC` `Vec<u8>` buffers before parallel `rayon` decode.
   - Support both RAM-promoted (`<= 15 min`) and streaming-only (`> 15 min`) sessions across auto-calibration (`compute_live_calibration_from_reader`), flavored waveform rendering (`compute_processed_waveform_overview_from_reader_streaming`), and offline export (`export_stream_with_analysis`), backfilling `num_frames` / raw waveform bins when a probe omits `total_samples` (e.g. FLAC/WavPack) and piping `wvunpack` `stderr` to `Stdio::null()` with `child.wait()?.success()` + zero-leftover verification at EOF.
6. **Live DSP Continuity, Gating & Mixer Semantics (`dsp/`):**
   - Never bypass IIR/SVF `.process()` calls at neutral gain (`0.0 dB` / `1.0`), or stale `s1`/`s2` states will click/ring on parameter changes; snap coefficients to exact unity and keep filters running.
   - Never duplicate universal pipeline stages (e.g., `WidthBassMono` `130 Hz` LR4) inside individual flavors; snap every flavor's `glue_smoother.step()` to exact `0.0` (`target_glue == 0.0 && raw_g < 1e-6`), and keep nonlinear bias/waveshaper transitions smooth (`tanh`, not discontinuous `sign` steps fed into differentiators) while preserving `1.000000` origin slope.
   - **Three-way bypass:** Keep MATCH gain tracking warm in RAW and hold gain below the `-55 dBFS` gate. PLAYER and settled RAW share one dry signal. Test cold start and paused changes separately from live reversals. At silent restart, settle the selected path before the first sample and clear stale limiter lookahead on path changes. See `docs/FEASIBILITY.md` §4 and `roughcut-audition` §2c.
   - Compute `any_solo` strictly from `c.solo` (never `c.solo && !c.mute`) so muting the only soloed track produces silence rather than unmuting other tracks; Pass 2 (`process_prepared_session`) MUST treat empty active stems with `num_frames > 0` as silence rather than `EmptyInput`.
   - Stream full-session raw-sum analysis in `hop_frames` chunks rather than allocating full-length stereo `Vec`s, reuse Pass 1 via `prepare_session_owned` + `process_prepared_session` (in-place preconditioning) and `rayon` parallelism across independent Pass 2 renders, short-circuit idle below-knee dynamics before transcendentals (`log10`, `exp_m1`, `powf`), and keep `[profile.dev.package."*"] opt-level = 2` in root `Cargo.toml`.
7. **Export Codecs, Memory & CLI Session Semantics (`export/`, `roughcut-cli/`):**
   - **MP3 framing:** Serialize `id3::Tag` once in memory before `compute_max_size_bitrate_kbps`, write `id3_bytes` ahead of audio when `encoder.id3v2_tag_size() == 0`, and overwrite LAME's placeholder Xing/Info frame (`&mp3_bytes[skip_end..]`) rather than duplicating it. When parsing Xing `stream_bytes`, check `flags & 0x01` (`FRAMES_FLAG`) before reading `BYTES_FLAG (0x02)`.
   - **AAC `--max-size` enforcement:** Include MP4 `moov`/`stsz` overhead (`(duration_sec * 256.0).ceil()`) in `estimated_meta_bytes`, bypass macOS `aac_at` (`&["aac"]`) when `max_size_mb.is_some()` and `bitrate_kbps < 80`, verify post-encode `cap_bytes` with one `0.88x` retry on `&["aac"]`, and delete oversized MP3/AAC files before returning `ExportError::MaxSizeTooSmall`.
   - **Peak-RAM & cover art ordering:** Use `export_session_owned` (CLI) or `export_session_with_analysis` (GUI, reusing cached `SessionAnalysis` + chunked streaming preconditioning without cloning `AudioSession`), fence GUI export events with `export_generation`, `drop(prepared)` immediately after `render_master_bus_with_progress`, stream 24-bit WAV (`quantize_stereo_24bit_tpdf_bytes`) and MP3 sanitization in `16_384`-frame chunks, and render cover art from the finalized (trimmed as configured, normalized unless RAW, TP-limited) master.
   - **Export identity:** Carry `BypassMode` through rendering, filenames, tags, covers and completion. Only RAW skips LUFS normalization. Keep limiter telemetry live in all modes. Check both `export_generation` and the completed mode before offering Reveal/Copy. Test a switch during rendering through completion.
   - **CLI session & progress hygiene:** Keep `--only` authoritative over persisted sidecar/setup solos (clearing prior `solo` entries, pruning all-`None` overrides, and clearing `mute` on `--only` tracks unless also in `--exclude`), keep `--preview-wav` conflicting with `--out`, and use `thread::park_timeout`/`unpark` + `println_stderr` so warnings never stop the spinner.
8. **`egui` Custom Painting, Metering, Clipping & Layout (`roughcut-ui/`):**
   - Always intersect custom `with_clip_rect(...)` calls with `painter.clip_rect()` (`painter.clip_rect().intersect(...)`) so widgets inside `ScrollArea`s never paint over adjacent panels or the footer.
   - For multi-column readouts/tables, never rely on `ui.allocate_ui_with_layout` inside `ui.horizontal` (it shrinks cells to text width and staggers columns) or single-string `.truncate()` (wide glyphs/scrollbar gutters clip trailing columns). Allocate one exact-size row rect (`allocate_exact_size`) and paint columns at deterministic x-coordinates, applying `TextWrapping::truncate_at_width` + `galley.elided` hover tooltips only to flexing columns (`NAME`).
   - Render smooth gradients (waveforms, VU meter backlights, glass glares) with GPU vertex-colored `egui::Mesh` (`epaint::WHITE_UV`) rather than stacked `rect_filled` layers or stepped 1-px shadow lines.
   - **Instrument stability & truthfulness:** Lock right-aligned live monospace telemetry (e.g., VU `OUT {db:+5.1} dB` / `OUT  -inf dB`) to fixed character widths and snap `|db| < 0.05 -> 0.0` so labels never jump or flicker `-0.0`/`+0.0`; plot linear bipolar waveforms against a fixed `0 dBFS` scale with exact symmetric grid labels (`0 dB` at `±1.0`, `-6` at `±0.5`, `-inf` at `0.0`), sharing one `stereo_lane_rects`/`compute_scope_rects` helper across grid, fills, outlines, and empty states so waveforms never drift off their ticks or draw duplicate centerlines; never rescale on `RAW`/`A/B BYPASS` (highlight raw overs at `0 dBFS` in `CLIP_RED`, and delete dead cached peak fields when removing auto-scale); place marker/ruler bands strictly above `plot_rect`/`axis_rect` and draw background `PK`/`CUE` markers before `[A]`/`[B]` loop handles.
   - **Faceplate typography & visual alignment:** On dark anodized panels, style non-button faceplate labels with raised embossing (`paint_embossed_text` / single-pass `paint_embossed_galley` via `Painter::galley_with_override_text_color` on one `Arc<Galley>`) rather than recessed/debossed text or repeated 3× `LayoutJob` shaping, leaving buttons and glass/screen readouts un-embossed. Center adjacent hardware columns by visual widget bounds (accounting for knob dial insets) and verify layout invariants with headless `egui::Context` shape-bounds tests.
   - **Deferred silent-track hiding & headless tests:** Because header-only probes cannot detect silent channels on `.wav`/`.wv`/stem dirs, hide `track.is_silent` rows in both `MASTER` (`STEMS` drawer) and `PLAYER` (`STEMS` mixer + `1..8` shortcuts) whenever `!include_silent_tracks` and any non-silent track exists (keeping raw indices aligned with telemetry/audio). In headless `egui` tests, recurse through `Shape::Vec` when asserting text, set `RawInput::modifiers` alongside `Event::Key::modifiers`, and run 2 frames after viewport resize for `TopBottomPanel` layout settling.
   - **Lazy menu refresh on open (`BarState::bar_menu`):** Do not refresh popup data on `response.clicked()` (runs after popup paint and misses hover-switch) or gate open state on `menu.inner.is_none()` (`egui 0.29` `BarState::bar_menu` can return `None` on the first open frame while still invoking the closure); track a local `rendered` flag inside the popup closure (`was_open = rendered`) and refresh once before painting rows when `!was_open`.

---

## 4. Verification Loop (Mandatory Per Milestone)

Every milestone must pass before moving on:

1. `cargo check --workspace --message-format=short --quiet`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace -- --quiet`
4. `cargo check -p roughcut-core --no-default-features --quiet && cargo check -p roughcut-core --features native-lzma --quiet`
5. `! rg -i '\b(nagra|neve|ssl|api)\b' crates/`