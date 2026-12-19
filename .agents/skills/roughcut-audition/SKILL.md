---
name: roughcut-audition
description: >-
  Probe or inspect real multitrack audio inputs, render 24-bit
  audition WAVs or multi-format exports (--out, --max-size, --only) in release
  mode via roughcut-cli or parallel audition_flavors, and run the full Cargo
  feature/trademark verification suite. Use when auditioning real
  .wav/.wv/.mka/.tp7/stem inputs or checking a milestone.
---

# Rough/Cut CLI Audition & Verification

Always pass `--release` when auditioning real multi-minute multitrack files; unoptimized debug DSP runs ~30–60× slower.

## 1a. Fast Header-Only Probe (Zero Audio Decoding)
```bash
cargo run --release -p roughcut-cli -- "<INPUT_PATH>" --probe
```

## 1b. Inspect Session Levels (No Audio Written)
Standalone `--inspect` decodes the session and reports Pass 1. Combine it with `--preview-wav` or `--out` for Pass 2 reporting. For real recordings, check local `jams/` when available. Probe first and distinguish alternate encodings of one take from independent sessions.

```bash
cargo run --release -p roughcut-cli -- "<INPUT_PATH>" --inspect
```

## 2. Render 24-bit preview WAVs (`roughcut-cli`)

Set `input` to one source and `out` to a fresh scratch directory outside the source tree. Keep the same mixer and flavor settings for each run. Explicit preview paths receive no automatic mode suffix.

```bash
cargo run --release -p roughcut-cli -- "$input" --inspect --preview-wav "$out/flavor.wav"
cargo run --release -p roughcut-cli -- "$input" --inspect --bypass --preview-wav "$out/match.wav"
cargo run --release -p roughcut-cli -- "$input" --inspect --bypass=raw --preview-wav "$out/raw.wav"
```

Bare `--bypass` selects MATCH. RAW retains stem processing and peak protection with zero loudness normalization gain. Check final LUFS and true peak separately.

Optional flags: `--setup <NAME>`, `--mono-channels` (split >2 ch interleaved `.wav`/`.wv` into mono stems), `--include-silent`.

## 2b. Multi-Format Export & Size-Cap Audition (`roughcut-cli`)
`--out` conflicts with `--preview-wav`. Omitting `--out`, `--inspect`, `--probe`, `--preview-wav`, and `--save-session` exports using saved sidecar settings (`--save-session` without `--out` writes the sidecar only):

```bash
# Export FLAC + chat MP3 capped at 10 MB with authoritative track selection
cargo run --release -p roughcut-cli -- "<INPUT_PATH>" \
  --flavor swiss-71 --only 1,2 --out flac,mp3-chat --max-size 10 --out-dir out/audition
```

## 2c. Verify three-way bypass

```bash
cargo test --workspace bypass -- --quiet
cargo test -p roughcut-core player_raw -- --quiet
cargo test -p roughcut-ui mode_scoped_shortcuts -- --quiet
cargo test -p roughcut-ui worker_manager_drops_stale_export_events -- --quiet
```

- **Cold start and resume.** Start a fresh MASTER graph in RAW with no idle callbacks. Repeat after rebuilding at a nonzero frame. Compare with a graph initialized in PLAYER from the first sample, including the transport fade. Test paused FLAVOR ↔ RAW and RAW → MATCH with a settled reference and cleared lookahead. Check that the learned gain survives.
- **Live switching.** Compare two synchronized `PreviewDspGraph` instances with identical source samples, mixer, calibration, monitor gain and ceiling. Keep one in PLAYER. Switch the other between PLAYER and settled RAW, including a mid-fade reversal. Expect zero differing stereo frames. Include quiet and limiter-active passages at 48 and 96 kHz when available. Check the limiter reading in bypass. Report sample comparisons separately from listening or GUI checks.
- **Export isolation.** Run the [three export commands](../../../docs/USAGE.md#match-and-raw-dry-references) with `--out wav,flac` in one fresh scratch directory. Verify six files, unchanged checksums for earlier renders, matching frame counts with trimming off, and correct FLAC comments and covers. Expect the configured target on FLAVOR and MATCH and no target on RAW. Compare decoded audio for signal checks because quantization can add dither.
- **Late completion.** Start a FLAVOR export, switch to RAW and wait for completion. Check the FLAVOR notification and idle render button. Repeat with a switch back to FLAVOR before completion and expect Reveal and Copy. Also test obsolete generations after cancel or load.

## 3. Batch A/B Audition All 5 Flavors + Bypass in Parallel (`audition_flavors`)
Runs Pass 1 once in-place (`prepare_session_owned`) and renders `bypass.wav` (MATCH), `swiss71.wav`, `tube60.wav`, `brit70.wav`, `us2520.wav`, and `vcabus.wav` in parallel via `rayon`, printing live stage progress and a final LUFS / True Peak table:

```bash
# Full session (default output dir: ./audition_out)
cargo run --release -p roughcut-core --example audition_flavors -- "<INPUT_PATH>" [OUT_DIR]

# Quick slice for fast A/B checks on long jams
cargo run --release -p roughcut-core --example audition_flavors -- --max-seconds 30 "<INPUT_PATH>" [OUT_DIR]
```

## 3b. Launch the Desktop GUI in Release Mode (`roughcut-ui`)
```bash
cargo run --release -p roughcut-ui -- "<INPUT_PATH>"
```

## 3c. Package & Verify macOS `RoughCut.app` + `.dmg`
```bash
./scripts/package-macos.sh --dmg
plutil -lint dist/RoughCut.app/Contents/Info.plist
codesign --verify --deep --strict dist/RoughCut.app
```
(If `hdiutil create` fails inside the macOS sandbox with `Device not configured`, re-run `./scripts/package-macos.sh --dmg --no-build` outside the sandbox.)

## 4. Verify Workspace, Cargo Feature Matrix & Trademark Hygiene
```bash
cargo check --workspace \
  && cargo clippy --workspace --all-targets -- -D warnings \
  && cargo test --workspace \
  && cargo check -p roughcut-core --no-default-features \
  && cargo check -p roughcut-core --features native-lzma \
  && ! rg -i '\b(nagra|neve|ssl|api)\b' crates/ \
  && git status --short
```
