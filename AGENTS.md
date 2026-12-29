# AGENTS.md — Rough/Cut (`roughcut` / `RC`) Implementation Contract

## 1. Operational Discipline

- **Search before reading:** Locate symbols via `rg -n` or `ast-grep -l rust -p '<pattern>'` (never `sg`) before opening files. Read targeted line ranges for files > 250 lines.
- **Plan multi-file edits:** Output a 3-bullet action plan before multi-file changes. Never reformat untouched functions outside the target diff.
- **Fast inner loop:** Use `cargo check --workspace --message-format=short --quiet` and `cargo test -p <crate> <test_name> -- --quiet` (pipe verbose output through `| tail -n 30`). Run the full §4 verification loop before finishing a milestone.
- **Retry circuit breaker:** Attempt at most **2** auto-fix retries on build/clippy/test failures; if still failing, STOP and report the exact error (max 15 lines).
- **Communication:** Be terse. Report completion with modified files, verification commands run, and pass/fail status.
- **Doc hygiene:** Keep `AGENTS.md` lean (< 120 lines) with navigation pointers only. Route coding/review rules to `CODING_STANDARDS.md`, domain/protocol specs to `docs/*.md`, CLI/user docs to `README.md`, and internal topology to `ARCHITECTURE.md`.

---

## 2. Context Pointers (Read On Demand)

Do NOT preload `docs/*` or skills at session start. Load a file ONLY when the task hits its trigger:

| File / Skill Path | Read ONLY when... |
|---|---|
| `CODING_STANDARDS.md` | Reviewing diffs (`/code-review`), or editing ingest, DSP, real-time audio, export codecs, `egui` UI, or OS packaging/CI. |
| `docs/SPECS.md` | Adding crates/modules, changing workspace boundaries, I/O profiles, UI layout, or OS packaging. |
| `docs/FEASIBILITY.md` | Touching `.tp7/` 32-bit FLAC, `.wav.xz`, RIFF offset shifts, bypass architecture, crate choices, or RT budgets. |
| `docs/DSP_MATH.md` | Implementing or tuning DSP equations, filter coefficients, or macro mappings (never invent DSP constants). |
| `docs/mka_format_spec.md` | Touching `.mka` Matroska Audio ingest, EBML parsing, `manifest.json`, or `session.json` (v1..v3) validation. |
| `GLOSSARY.md` / `docs/adr/` | Naming domain concepts, changing gain staging / calibration invariants, or checking prior architectural trade-offs. |
| `.agents/skills/<domain>/SKILL.md` | Executing domain-specific workflows (e.g., `roughcut-audition`, release packaging, profiling). |

When a doc exceeds 150 lines, run `rg -n "^## "` first and read only the matching section.

---

## 3. Hard Architectural Invariants

- **License (`MPL-2.0`):** Inherit `license.workspace = true` across all crates. Keep `mp3lame-encoder` and `id3` behind the default-on `mp3` Cargo feature in `roughcut-core` for LGPL-2.0+ compliance.
- **Crate isolation:** `roughcut-core` MUST NEVER depend on `egui`, `eframe`, `wgpu`, `cpal`, `rfd`, or any windowing/OS audio crate.
- **Trademark hygiene:** Zero third-party commercial brand names (`nagra`, `neve`, `ssl`, `api`, etc.) in code identifiers, UI labels, CLI flags, preset IDs, or metadata tags. Use `swiss-71`, `tube-60`, `brit-70`, `us-2520`, `vca-bus`.
- **Precision & zero temp files:** Sample buffers are `f32`; filter states (`s1`, `s2`), DC blockers, and envelopes use `f64` with subnormal flushing (`|s| < 1e-30 -> 0.0`). Ingest and export stream/demux in memory with zero temp `.wav` files.

---

## 4. Verification Loop (Mandatory Per Milestone)

1. `cargo check --workspace --message-format=short --quiet`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace -- --quiet`
4. `cargo check -p roughcut-core --no-default-features --quiet && cargo check -p roughcut-core --features native-lzma --quiet`
5. `! rg -i '\b(nagra|neve|ssl|api)\b' crates/`

---

## Agent skills

### Issue tracker

GitHub Issues in `manchoz/roughcut` via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five-role vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context (`GLOSSARY.md` + `docs/adr/` at repo root). See `docs/agents/domain.md`.
