# AGENTS.md — Rough/Cut (`roughcut` / `RC`) Implementation Contract

## 1. Source-of-Truth Documentation

Before writing or modifying code, consult the frozen specification baseline in `docs/`:

- `docs/SPECS.md` (v0.3.0): Architecture, workspace layout, I/O, export profiles, UI layout, and OS packaging.
- `docs/FEASIBILITY.md`: Approved Rust crates, edge-case resolutions (`.tp7/` 32-bit FLAC, `.wav.xz`, RIFF offset shifts), and real-time budget.
- `docs/DSP_MATH.md`: Closed-form equations, filter coefficients, and macro mappings. Never invent arbitrary DSP constants.

## 2. Hard Architectural & Hygiene Rules

- **License Standard (`MPL-2.0`):** Set `license = "MPL-2.0"` in `[workspace.package]` in the root `Cargo.toml` and inherit `license.workspace = true` across all workspace crates (`roughcut-core`, `roughcut-cli`, `roughcut-ui`). Keep `mp3lame-encoder` behind a default-on `mp3` Cargo feature in `roughcut-core` for clean LGPL-2.0+ compliance.
- **Crate Isolation:** `roughcut-core` MUST NEVER depend on `egui`, `eframe`, `wgpu`, `cpal`, `rfd`, or any windowing/OS audio crate.
- **Trademark Hygiene:** Zero third-party commercial brand names (Nagra, Neve, API, SSL, etc.) in code identifiers, UI labels, CLI flags, preset IDs, or metadata tags. Use `swiss-71`, `tube-60`, `brit-70`, `us-2520`, `vca-bus`.
- **Precision Policy:** Audio sample buffers are `f32`; all IIR/SVF filter state registers (`s1`, `s2`), DC blockers, and envelope accumulators MUST use `f64` with subnormal flushing (`|s| < 1e-30 -> 0.0`).
- **Zero Temp Files:** Ingest (`.tp7/`, `.wv`, `.wav`) and export pipelines MUST stream/demux in memory without writing temporary `.wav` files to disk.

## 3. Critical Implementation Guardrails

1. **WavPack Build Resilience (`roughcut-core/build.rs`):**
   - Compile vendored BSD-3-Clause `libwavpack` C sources (`crates/roughcut-core/vendor/wavpack/`) via `cc` only when the directory exists or feature `bundled-wavpack` is enabled; gracefully fall back to the `wvunpack -q -r -o -` streaming pipe (`-raw` fails at runtime) so `cargo check` never fails if vendor C files are absent.
   - Stream WavPack sub-block headers and `SeekFrom::Current` past large audio sub-blocks (`0x0A`) instead of truncating reads at a fixed cap; do not gate on bit `0x20` (`ID_OPTIONAL_DATA`), since `ID_CHANNEL_INFO` (`0x0D`) omits it.
2. **`tube-60` Vari-Mu Feedback Loop (`DSP_MATH.md` §3.2):**
   - Implement the feedback sidechain detector with a strict **1-sample unit delay ($z^{-1}$)** (`y_prev`) to avoid algebraic loops, flush subnormals, and clamp maximum gain reduction to `18.0 dB`.
3. **Zero-Allocation Real-Time Audio Callback (`cpal` + `DSP_MATH.md` §5.1):**
   - Zero heap allocations (`Vec::push`, `Box`, `String`), mutexes, or syscalls inside the `cpal` callback.
   - Implement the `N_LA`-sample lookahead limiter sliding-minimum window using a **pre-allocated fixed-capacity monotonic deque** (ring-buffered arrays of capacity `N_LA + 1`) for strictly $O(1)$ per-sample execution.
4. **macOS Packaging & File-Open Hooks (`roughcut-ui`):**
   - Handle positional CLI args, `egui` `dropped_files`, and macOS `NSAppleEventManager` `'aevt'`/`'odoc'` events via a single `mpsc::Receiver<PathBuf>`.
5. **Untrusted Header & Probe Hygiene (`ingest/`):**
   - Cap `Vec::with_capacity` hints and `.tp7/` silent zero-fills against safety limits (`MAX_PREALLOC_FRAMES`, `MAX_ZERO_FILL_FRAMES`), call `shrink_to_fit()` on decoded channel `Vec<f32>` buffers after EOF to drop power-of-two doubling slack on long sessions, and clamp RF64 `ds64.sample_count` by actual `data` bytes on full-stream reads.
   - Keep `probe()` header-only (e.g., 42-byte FLAC `STREAMINFO`); never read entire audio files into memory just to inspect metadata.
6. **Live DSP Continuity, Gating & Mixer Semantics (`dsp/`):**
   - Never bypass IIR/SVF `.process()` calls at neutral gain (`0.0 dB` / `1.0`), or stale `s1`/`s2` states will click/ring on parameter changes; snap coefficients to exact unity and keep filters running.
   - Never duplicate universal pipeline stages (e.g., `WidthBassMono` `130 Hz` LR4) inside individual flavors; snap every flavor's `glue_smoother.step()` to exact `0.0` (`target_glue == 0.0 && raw_g < 1e-6`), and keep nonlinear bias/waveshaper transitions smooth (`tanh`, not discontinuous `sign` steps fed into differentiators) while preserving `1.000000` origin slope.
   - Gate live power/loudness-match trackers (e.g., `LoudnessMatchedBypass`) at `-55 dBFS` active power so gain holds steady across silence gaps instead of ramping toward `+24 dB`.
   - Compute `any_solo` strictly from `c.solo` (never `c.solo && !c.mute`) so muting the only soloed track produces silence rather than unmuting other tracks; Pass 2 (`process_prepared_session`) MUST treat empty active stems with `num_frames > 0` as silence rather than `EmptyInput`.
   - Stream full-session raw-sum analysis in `hop_frames` chunks rather than allocating full-length stereo `Vec`s, reuse Pass 1 via `prepare_session_owned` + `process_prepared_session` (in-place preconditioning) and `rayon` parallelism across independent Pass 2 renders, short-circuit idle below-knee dynamics before transcendentals (`log10`, `exp_m1`, `powf`), and keep `[profile.dev.package."*"] opt-level = 2` in root `Cargo.toml`.

## 4. Verification Loop (Mandatory Per Milestone)

Every milestone must pass before moving on:

1. `cargo check --workspace`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`
4. `cargo check -p roughcut-core --no-default-features && cargo check -p roughcut-core --features native-lzma`
5. `! rg -i '\b(nagra|neve|ssl|api)\b' crates/`

