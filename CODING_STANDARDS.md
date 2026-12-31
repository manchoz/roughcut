# CODING_STANDARDS.md — Rough/Cut Review & Implementation Standards

Read during `/code-review` (Standards axis) and whenever modifying the corresponding subsystem.

---

## 1. General Rust & Diff Hygiene

- **Avoid new `#[allow(...)]` suppressions:** Enforced mechanically by `scripts/verify.sh` on `git diff HEAD -- crates/` for `dead_code` and `clippy::too_many_arguments`. Remove dead code or bundle repeated parameter clumps into a small context struct instead of suppressing warnings.
- **Branch-per-issue hygiene:** Work on a dedicated feature branch (e.g. `feat/issue-<n>-<slug>`) rather than accumulating unrelated edits (`TODO.md`, steering docs) in the same diff as a ticket.
- **Closed domain sets:** Model closed string enumerations (e.g. alignment strategies, codecs, bypass modes) as Rust `enum`s rather than raw `String`s compared with `==`.
- **Precision policy:** Audio sample buffers are `f32`; all IIR/SVF filter state registers (`s1`, `s2`), DC blockers, and envelope accumulators MUST use `f64` with subnormal flushing (`|s| < 1e-30 -> 0.0`).
- **Zero temp files:** Ingest (`.tp7/`, `.mka`, `.wv`, `.wav`) and audio export pipelines MUST stream/demux in memory without writing temporary `.wav` files to disk. Exception: offline **MP4** clip export (`export/mp4.rs`) passes its finalized stereo clip slice via an RAII-guarded temp `.wav` alongside `pipe:0` raw RGBA video per [ADR-0003](docs/adr/0003-mp4-video-export-architecture.md).
- **Error size on Windows MSVC:** Keep `ConfigError` / `ExportError` variants below MSVC's 128-byte `clippy::result_large_err` limit (box large external errors like `Box<toml::de::Error>`).

---

## 2. Ingest & Container Guardrails (`crates/roughcut-core/src/ingest/`)

- **Untrusted header & OOM hygiene:** Cap `Vec::with_capacity` hints (`MAX_PREALLOC_FRAMES`) and `.tp7/` silent zero-fills (`MAX_ZERO_FILL_FRAMES`), call `shrink_to_fit()` on decoded channel `Vec<f32>` buffers after EOF, and clamp RF64 `ds64.sample_count` by actual `data` bytes on full-stream reads.
- **Header-only `probe()`:** Never read entire audio files into memory just to inspect metadata (e.g., 42-byte FLAC `STREAMINFO`). Delegate `probe()` to `probe_session()` and share channel-cursor (`next_ch_cursor`) and manifest/pair/probe helpers (`is_present_pair`, `probe_manifest_tracks`, sanitized session names) between `probe_session()` and `load()`.
- **`.mka` pure-Rust & EBML hardening (`docs/mka_format_spec.md`):**
  - Zero external CLI binaries (`mkvmerge`/`mkvextract`), zero temp files. Require `DocType == "matroska"`, unique non-zero `TrackNumber`s, and content-based attachment dispatch (`manifest.json` vs `session.json`; fail closed on both, duplicates, or neither).
  - Cap block allocations (`MAX_BLOCK_BYTES`) and bound reads/skips against `Cluster`/`Segment`/`file_len` (POSIX `lseek` succeeds past EOF); reject malformed/truncated EBML children, empty fixed-size lacing (`chunks_exact(0)`), misaligned PCM frames, missing clusters, and 0-frame present tracks in `load()`. Reuse the open reader/`file_len` from header parsing, and call `shrink_to_fit()` on demuxed `A_FLAC` `Vec<u8>` buffers before parallel `rayon` decode.
- **WavPack (`build.rs`, `wavpack.rs`):** Compile vendored BSD-3-Clause `libwavpack` C sources via `cc` only when the vendor directory exists or `bundled-wavpack` is enabled; fall back to `wvunpack -q -r -o -` (`stderr` piped to `Stdio::null()`, verify `child.wait()?.success()` + zero leftover bytes at EOF). Stream sub-block headers and `SeekFrom::Current` past large audio sub-blocks (`0x0A`); do not gate on bit `0x20` (`ID_OPTIONAL_DATA`), since `ID_CHANNEL_INFO` (`0x0D`) omits it.
- **RAM vs streaming parity:** Support both RAM-promoted (`<= 15 min`) and streaming-only (`> 15 min`) sessions across auto-calibration (`compute_live_calibration_from_reader`), flavored waveform rendering (`compute_processed_waveform_overview_from_reader_streaming`), and offline export (`export_stream_with_analysis`), backfilling `num_frames`/raw bins when a probe omits `total_samples`.

---

## 3. DSP, Real-Time Audio & Mixer Semantics (`crates/roughcut-core/src/dsp/`, `roughcut-ui/src/audio/`)

- **Zero-allocation RT callback:** Zero heap allocations (`Vec::push`, `Box`, `String`), mutexes, or syscalls inside the `cpal` callback. Return retired slots and `StreamingAudioSource` via `retired_tx` (`RetiredAudioResource`) so `Drop`/`free` never runs on the audio thread; implement `Drop` on `StreamingAudioSource` to store `seek_ctrl.shutdown = true`.
- **Lookahead limiter:** Use a pre-allocated fixed-capacity monotonic deque (ring-buffered arrays of capacity `N_LA + 1`) for $O(1)$ per-sample execution.
- **`tube-60` Vari-Mu feedback loop (`docs/DSP_MATH.md` §3.2):** Use a strict 1-sample unit delay ($z^{-1}$, `y_prev`) to avoid algebraic loops, flush subnormals, and clamp gain reduction to `18.0 dB`.
- **Filter continuity & transitions:** Never bypass IIR/SVF `.process()` at neutral gain (`0.0 dB` / `1.0`) — snap coefficients to exact unity and keep filters running. Never duplicate universal pipeline stages (e.g. `WidthBassMono` `130 Hz` LR4) inside flavors; snap `glue_smoother.step()` to exact `0.0` (`target_glue == 0.0 && raw_g < 1e-6`), and keep nonlinear transitions smooth (`tanh`, not discontinuous `sign` steps fed into differentiators) while preserving `1.000000` origin slope.
- **Three-way bypass (`docs/FEASIBILITY.md` §4):** Keep MATCH gain tracking warm in RAW and hold gain below the `-55 dBFS` gate. PLAYER and settled RAW share one dry signal. At silent restart, settle the selected path before the first sample and clear stale limiter lookahead on path changes. Test cold start and paused changes separately from live reversals.
- **Solo/mute & Pass 2:** Compute `any_solo` strictly from `c.solo` (never `c.solo && !c.mute`). Pass 2 (`process_prepared_session`) MUST treat empty active stems with `num_frames > 0` as silence rather than `EmptyInput`.
- **Background streaming & `cpal`:** Run background Pass 1 / progressive-waveform / `<= 15 min` RAM promotion on an independent reader (never teeing from the playback ring thread; reuse `predecoded_session()` for `.mka`). Keep `LiveChannelStrip`'s `auto_trim_smoother` separate from the `10 ms` manual `trim_smoother`. Keep `cpal >= 0.18`, identify output devices by stable `DeviceId` (`host.device_by_id`) + `DeviceDescription::name()`, and keep all 8 output sample formats (`F32 > I32 > I24 > F64 > U32 > U24 > I16 > U16`) enabled.
- **Performance:** Stream full-session raw-sum analysis in `hop_frames` chunks, reuse Pass 1 via `prepare_session_owned` + `process_prepared_session` (in-place preconditioning) with `rayon` across independent Pass 2 renders, short-circuit idle below-knee dynamics before transcendentals (`log10`, `exp_m1`, `powf`), and keep `[profile.dev.package."*"] opt-level = 2` in root `Cargo.toml`.

---

## 4. Export Codecs & CLI (`crates/roughcut-core/src/export/`, `crates/roughcut-cli/`)

- **MP3 framing (`mp3` feature):** Keep `mp3lame-encoder` and `id3` behind default-on `mp3` feature (`#[cfg(feature = "mp3")]` on tests too). Serialize `id3::Tag` once in memory before `compute_max_size_bitrate_kbps`, write `id3_bytes` ahead of audio when `encoder.id3v2_tag_size() == 0`, overwrite LAME's placeholder Xing/Info frame (`&mp3_bytes[skip_end..]`), and check `flags & 0x01` (`FRAMES_FLAG`) before reading `BYTES_FLAG (0x02)`.
- **AAC `--max-size`:** Include MP4 `moov`/`stsz` overhead (`(duration_sec * 256.0).ceil()`) in `estimated_meta_bytes`, bypass macOS `aac_at` (`&["aac"]`) when `max_size_mb.is_some()` and `bitrate_kbps < 80`, verify post-encode `cap_bytes` with one `0.88x` retry on `&["aac"]`, and delete oversized MP3/AAC files before returning `ExportError::MaxSizeTooSmall`.
- **Peak RAM, cover art & export identity:** Use `export_session_owned` (CLI) or `export_session_with_analysis` (GUI), fence GUI export events with `export_generation` + completed `BypassMode`, `drop(prepared)` immediately after `render_master_bus_with_progress`, stream 24-bit WAV and MP3 sanitization in `16_384`-frame chunks, and render cover art from the finalized master. Only RAW skips LUFS normalization; keep limiter telemetry live in all modes.
- **CLI semantics:** Keep `--only` authoritative over persisted sidecar/setup solos (clearing prior `solo` entries, pruning all-`None` overrides, clearing `mute` on `--only` tracks unless also in `--exclude`), keep `--preview-wav` conflicting with `--out`, and use `thread::park_timeout`/`unpark` + `println_stderr` so warnings never stop the spinner.

---

## 5. Desktop UI, Packaging & Cross-Platform CI (`crates/roughcut-ui/`, `scripts/`, `.github/`)

- **`egui` clipping, tables & gradients:** Always intersect custom `with_clip_rect(...)` calls with `painter.clip_rect()`. Paint multi-column readouts at deterministic x-coordinates inside `allocate_exact_size` (apply `TextWrapping::truncate_at_width` + `galley.elided` hover tooltips only to flexing columns). Render smooth gradients with GPU vertex-colored `egui::Mesh` (`epaint::WHITE_UV`).
- **Instrument stability & faceplate typography:**
  - Lock right-aligned live monospace telemetry to fixed widths (`|db| < 0.05 -> 0.0`).
  - Plot linear bipolar waveforms on a fixed `0 dBFS` scale (`0 dB` at `±1.0`, `-6` at `±0.5`, `-inf` at `0.0`); never rescale on `RAW`/`A/B BYPASS` (highlight overs in `CLIP_RED`).
  - Share `waveform::scope_horizontal_bounds` and `waveform::AXIS_LABEL_RIGHT_PAD` across stacked center-well meters (waveform oscilloscope and Master RTA) so horizontal edges and right-edge dB ticks share one datum.
  - Route all transport seeks (including waveform scrubs and peak-jump pills) through `RoughCutApp::seek_clamped` so clamping and RTA buffer flushing run consistently.
  - Match user-facing UI tokens (pills, tooltips, shortcuts, headers) to `GLOSSARY.md` parenthesized tokens (`MATCH REF`, `MONO`, `HPF`, `Ø`).
  - Draw `PK`/`CUE` markers before `[A]`/`[B]` handles strictly above `plot_rect`/`axis_rect`.
  - Emboss non-button dark faceplate labels with single-pass `paint_embossed_galley` / `embossed_label`; leave buttons and glass readouts un-embossed.
  - Reuse `draw_format_micro_pill` (`4.0` spacing, top LED, 22 px height) for toggle micro-pills and `ui.allocate_ui_with_layout(..., Layout::left_to_right(Align::Center))` when mixing labels with fixed-height controls.
  - Set `.wrap_mode(egui::TextWrapMode::Extend)` on compact `egui::show_tooltip_at_pointer` readouts (or paint directly with `layout_no_wrap`) so short labels never narrow-wrap.
  - In mixed `left_to_right` + `right_to_left` headers, draw the right-aligned utility cluster first so centered middle groups bind to exact same-frame bounds without resize overlap.
  - For repeated bar/LED banks, use an integer stride (`bar_w + gap`) from a rounded centered `origin_x` rather than rounding fractional slot centers independently (prevents 1 px gap beat patterns).
- **UI state, menus & headless tests:** Hide `track.is_silent` rows in `MASTER` and `PLAYER` whenever `!include_silent_tracks` and any non-silent track exists (keeping raw indices aligned). Keep `ProcessedWaveform` gated on active `Calibration` inside `WorkerManager` (unless `solo_active` freezes calibration; guarded by `first_flavor_switch_during_streaming_load_never_restarts_waveform_progress`). For `egui 0.29` `BarState::bar_menu`, track a local `rendered` flag inside the popup closure to refresh once on open. Always use `RoughCutApp::new_for_test` / `AudioEngine::new_headless()` in unit tests and `RoughCutApp::new_headless` in integration tests (`tests/*.rs`) to avoid Windows WASAPI/COM `0xc0000005` crashes; recurse `Shape::Vec` when asserting text, set `RawInput::modifiers` alongside `Event::Key::modifiers`, and run 2 frames after viewport resize. For macOS main-thread `AppKit`/`winit` integration tests, use `harness = false` gated by `CGSessionCopyCurrentDictionary` (note: `-[NSSavePanel runModal]` runs in `NSModalPanelRunLoopMode`, needs an `NSEventTypeApplicationDefined` wakeup or `abortModal` to unblock, and `objc2 0.6` debug checks reject `*mut c_void` where typed Objective-C pointer encodings like `^{__CGEvent=}` are expected).
- **OS integration & packaging:** Route CLI args, `dropped_files`, and macOS `'aevt'`/`'odoc'` through one `mpsc::Receiver<PathBuf>` (re-asserting `'odoc'` after `winit`/`eframe` init). Use `objc2::class!(NSOpenPanel)` + `msg_send!` with `showsHiddenFiles = YES` (rejecting dotfiles in `is_selectable_session_path`), and keep `.rf64` and `.mka` alongside `.wav` in `has_audio_ext`, pickers, and `Info.plist`. Keep `ViewportBuilder::with_app_id("roughcut-ui")` aligned with `StartupWMClass=roughcut-ui`, omit `version` from `[package.metadata.bundle]`, build Linux `.deb` on `ubuntu-22.04` / `ubuntu-22.04-arm` (`Depends: libasound2 | libasound2t64`, `dpkg-deb --root-owner-group --build`), stage release archives in a versioned top-level directory, and gate Windows `%APPDATA%\roughcut\config` assertions separately from Unix.
