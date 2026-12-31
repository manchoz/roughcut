# AGENTS.md — Rough/Cut (`roughcut` / `RC`) Implementation Contract

## 1. Operational Discipline

- **Search before reading:** Locate symbols via `rg -n` or `ast-grep -l rust -p '<pattern>'` before opening files. Read targeted line ranges for files > 250 lines.
- **Plan multi-file edits:** Output a 3-bullet action plan before multi-file changes. Never reformat untouched functions outside the target diff.
- **Fast inner loop:** Use `cargo clippy -p <crate> --all-targets --message-format=short --quiet -- -D warnings` and `cargo test -p <crate> <test_name> -- --quiet` (pipe verbose output through `| tail -n 30`). Run `./scripts/verify.sh --unit` unpiped (so failures keep a non-zero exit code) in sandboxed environments and `./scripts/verify.sh` before finishing a milestone.
- **Branch hygiene:** Start ticket/feature work on a dedicated branch (`feat/issue-<n>-<slug>`) unless the user explicitly asks to commit on `main`.
- **Retry circuit breaker:** Attempt at most **2** auto-fix retries on build/clippy/test failures; if still failing, STOP and report the exact error (max 15 lines).
- **Communication:** Be terse. Report completion with modified files, verification commands run, and pass/fail status.

---

## 2. Context Pointers (Read On Demand)

Load on trigger:

| File / Skill Path | Trigger |
|---|---|
| `CODING_STANDARDS.md` | Reviewing diffs (`/code-review` reads full file); when editing a subsystem, read only its matching `##` section (`rg -n "^## "`). |
| `GLOSSARY.md` / `docs/adr/` | Writing UI labels, pills, tooltips, shortcuts, CLI flags, naming domain concepts, or changing gain staging / calibration invariants. |
| `docs/SPECS.md` | Adding crates/modules, changing workspace boundaries, I/O profiles, UI layout, or OS packaging. |
| `docs/FEASIBILITY.md` | Touching `.tp7/` 32-bit FLAC, `.wav.xz`, RIFF offset shifts, bypass architecture, crate choices, or RT budgets. |
| `docs/DSP_MATH.md` | Implementing or tuning DSP equations, filter coefficients, or macro mappings (never invent DSP constants). |
| `docs/mka_format_spec.md` | Touching `.mka` Matroska Audio ingest, EBML parsing, `manifest.json`, or `session.json` (v1..v3) validation. |
| `.agents/skills/<domain>/SKILL.md` | Executing domain-specific workflows (e.g., `roughcut-audition`, release packaging, profiling). |

When a doc exceeds 150 lines, run `rg -n "^## "` first and read only the matching section.

---

## 3. Verification Loop (Mandatory Per Milestone)

Run `./scripts/verify.sh` (also invoked by CI and `.githooks/pre-commit --fast`). Mechanical invariants (`MPL-2.0`, `mp3` feature gating, `roughcut-core` isolation, trademark hygiene, banned glossary phrases, and `#[allow(...)]` ratchets) are enforced there.

---

## Agent skills

- **Issue tracker:** GitHub Issues in `manchoz/roughcut` via the `gh` CLI (`docs/agents/issue-tracker.md`).
- **Triage labels:** Default five-role vocabulary (`docs/agents/triage-labels.md`).
- **Domain workflow:** Single-context glossary & ADR usage (`docs/agents/domain.md`).
