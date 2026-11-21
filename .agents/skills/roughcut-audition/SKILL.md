---
name: roughcut-audition
description: >-
  Inspect real multitrack audio inputs, render calibrated 24-bit audition WAV
  previews via roughcut-cli, and run the full Cargo feature/trademark verification
  suite. Use when auditioning real .wav/.wv/.tp7/stem inputs or checking a milestone.
---

# Rough/Cut CLI Audition & Verification

## 1. Inspect Session Levels & Calibration (No Audio Written)
Run Pass 1 stem analysis and Pass 2 Auto-Calibrate reporting on any supported source (`.wav`, `.rf64`, `.wv`, `.tp7/`, or stem directory):

```bash
cargo run -p roughcut-cli -- "<INPUT_PATH>" --inspect
```

## 2. Render a 24-bit Calibrated Preview WAV
Write a normalized (`-14.0 LUFS` / `-1.0 dBTP`) 24-bit stereo WAV to audition processing or loudness-matched A/B bypass:

```bash
# Processed preview with optional macro/flavor/grouping overrides
cargo run -p roughcut-cli -- "<INPUT_PATH>" --inspect \
  --flavor swiss-71 --tone 0.0 --width 1.0 \
  --preview-wav /tmp/roughcut_preview.wav

# Loudness-matched dry A/B bypass reference
cargo run -p roughcut-cli -- "<INPUT_PATH>" --bypass \
  --preview-wav /tmp/roughcut_bypass.wav
```

Optional flags: `--setup <NAME>`, `--mono-channels` (split >2 ch interleaved `.wav`/`.wv` into mono stems), `--include-silent`.

## 3. Verify Workspace, Cargo Feature Matrix & Trademark Hygiene
```bash
cargo check --workspace \
  && cargo clippy --workspace --all-targets -- -D warnings \
  && cargo test --workspace \
  && cargo check -p roughcut-core --no-default-features \
  && cargo check -p roughcut-core --features native-lzma \
  && ! rg -i '\b(nagra|neve|ssl|api)\b' crates/
```
