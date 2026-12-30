#!/usr/bin/env bash
set -euo pipefail

# Single source of truth for Rough/Cut verification (CI, pre-commit, milestones).
# Pass --fast to run static guards and clippy without executing the test suite.
# Pass --unit to run unit/bin tests only (skipping GPU/window integration tests).

FAST=0
UNIT_ONLY=0
if [[ "${1:-}" == "--fast" ]]; then
    FAST=1
elif [[ "${1:-}" == "--unit" ]]; then
    UNIT_ONLY=1
fi

echo "==> Checking workspace compilation"
cargo check --workspace --message-format=short --quiet

echo "==> Checking clippy (all targets, -D warnings)"
cargo clippy --workspace --all-targets -- -D warnings

if [[ "$FAST" -eq 0 ]]; then
    if [[ "$UNIT_ONLY" -eq 1 ]]; then
        echo "==> Running workspace unit and bin tests (skipping GPU integration tests)"
        cargo test --workspace --lib --bins -- --quiet
    else
        echo "==> Running workspace tests"
        cargo test --workspace -- --quiet
    fi
fi

echo "==> Checking roughcut-core feature matrix"
RUSTFLAGS="-D warnings" cargo check -p roughcut-core --no-default-features --quiet
RUSTFLAGS="-D warnings" cargo check -p roughcut-core --features native-lzma --quiet

echo "==> Checking trademark hygiene"
if rg -i '\b(nagra|neve|ssl|api)\b' crates/; then
    echo "error: forbidden third-party brand name found in crates/" >&2
    exit 1
fi

echo "==> Checking UI frame callbacks avoid synchronous modal dialogs"
if rg -n '\b(runModal|rfd::FileDialog|pick_session_path\s*\(|pick_folder_path\s*\()' crates/roughcut-ui/src/app.rs crates/roughcut-ui/src/widgets/; then
    echo "error: route file/folder dialogs through FileOpenHub instead of calling modal APIs synchronously inside UI callbacks" >&2
    exit 1
fi

echo "==> Checking for newly added #[allow(dead_code)] / #[allow(clippy::too_many_arguments)]"
if git diff HEAD -- crates/ | rg -n '^\+.*#\[allow\((dead_code|clippy::too_many_arguments)\)\]'; then
    echo "error: avoid adding new #[allow(dead_code)] or #[allow(clippy::too_many_arguments)] suppressions; remove dead code or bundle params into a struct" >&2
    exit 1
fi

echo "==> verify.sh OK"
