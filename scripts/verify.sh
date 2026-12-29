#!/usr/bin/env bash
set -euo pipefail

# Single source of truth for Rough/Cut verification (CI, pre-commit, milestones).
# Pass --fast to run static guards and clippy without executing the test suite.

FAST=0
if [[ "${1:-}" == "--fast" ]]; then
    FAST=1
fi

echo "==> Checking workspace compilation"
cargo check --workspace --message-format=short --quiet

echo "==> Checking clippy (all targets, -D warnings)"
cargo clippy --workspace --all-targets -- -D warnings

if [[ "$FAST" -eq 0 ]]; then
    echo "==> Running workspace tests"
    cargo test --workspace -- --quiet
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

echo "==> verify.sh OK"
