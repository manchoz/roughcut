---
name: roughcut-audition
description: >-
  Probe or inspect real multitrack audio inputs, render calibrated 24-bit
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

## 1b. Inspect Session Levels & Calibration (No Audio Written)
Run Pass 1 stem analysis and Pass 2 Auto-Calibrate reporting on any supported source (`.wav`, `.rf64`, `.wv`, `.mka`, `.tp7/`, or stem directory):

```bash
cargo run --release -p roughcut-cli -- "<INPUT_PATH>" --inspect
```

## 2. Render a Single 24-bit Calibrated Preview WAV (`roughcut-cli`)
Write a normalized (`-14.0 LUFS` / `-1.0 dBTP`) 24-bit stereo WAV to audition processing or loudness-matched A/B bypass:

```bash
# Processed preview with optional macro/flavor/grouping overrides
cargo run --release -p roughcut-cli -- "<INPUT_PATH>" --inspect \
  --flavor swiss-71 --tone 0.0 --width 1.0 \
  --preview-wav /tmp/roughcut_preview.wav

# Loudness-matched dry A/B bypass reference
cargo run --release -p roughcut-cli -- "<INPUT_PATH>" --bypass \
  --preview-wav /tmp/roughcut_bypass.wav
```

Optional flags: `--setup <NAME>`, `--mono-channels` (split >2 ch interleaved `.wav`/`.wv` into mono stems), `--include-silent`.

## 2b. Multi-Format Export & Size-Cap Audition (`roughcut-cli`)
`--out` conflicts with `--preview-wav`. Omitting `--out`, `--inspect`, `--probe`, `--preview-wav`, and `--save-session` exports using saved sidecar settings (`--save-session` without `--out` writes the sidecar only):

```bash
# Export FLAC + chat MP3 capped at 10 MB with authoritative track selection
cargo run --release -p roughcut-cli -- "<INPUT_PATH>" \
  --flavor swiss-71 --only 1,2 --out flac,mp3-chat --max-size 10 --out-dir out/audition
```

## 3. Batch A/B Audition All 5 Flavors + Bypass in Parallel (`audition_flavors`)
Runs Pass 1 once in-place (`prepare_session_owned`) and renders `bypass.wav`, `swiss71.wav`, `tube60.wav`, `brit70.wav`, `us2520.wav`, and `vcabus.wav` in parallel via `rayon`, printing live stage progress and a final LUFS / True Peak table:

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
