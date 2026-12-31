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

echo "==> Checking clippy (all targets, -D warnings)"
cargo clippy --workspace --all-targets --message-format=short --quiet -- -D warnings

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
if grep -rniwE '(nagra|neve|ssl|api)' crates/; then
    echo "error: forbidden third-party brand name found in crates/" >&2
    exit 1
fi

echo "==> Checking UI frame callbacks avoid synchronous modal dialogs"
if grep -rnE '(runModal|rfd::FileDialog|pick_session_path[[:space:]]*\(|pick_folder_path[[:space:]]*\()' crates/roughcut-ui/src/app/ crates/roughcut-ui/src/widgets/; then
    echo "error: route file/folder dialogs through FileOpenHub instead of calling modal APIs synchronously inside UI callbacks" >&2
    exit 1
fi

echo "==> Checking roughcut-core isolation & MPL-2.0 / mp3 feature invariants"
if cargo tree -p roughcut-core --all-features --depth 1 | grep -qwE '(egui|eframe|wgpu|cpal|rfd)'; then
    echo "error: roughcut-core must not depend on GUI, windowing, or OS audio crates" >&2
    exit 1
fi
for manifest in crates/*/Cargo.toml; do
    if ! grep -qE '^license\.workspace = true[[:space:]]*$' "$manifest"; then
        echo "error: $manifest must inherit license.workspace = true" >&2
        exit 1
    fi
done
for dep in mp3lame-encoder id3; do
    if ! grep -qE "^${dep} = .*optional = true" crates/roughcut-core/Cargo.toml; then
        echo "error: $dep must remain optional behind the mp3 feature in crates/roughcut-core/Cargo.toml" >&2
        exit 1
    fi
done

echo "==> Checking glossary banned phrases"
if grep -rniwE '(spectrum view|eq analyzer|stem spectrum|master spectrum|ghost curve|dry curve|raw spectrum|phase invert|phase flip|low cut|bass cut|master mono|mono bus|mono export|sweet point|operating point)' crates/; then
    echo "error: avoided GLOSSARY.md phrase found in crates/; use canonical domain terms" >&2
    exit 1
fi

echo "==> Checking #[allow(dead_code)] / #[allow(clippy::too_many_arguments)] ratchet"
MAX_ALLOW_DEAD_CODE=1
MAX_ALLOW_TOO_MANY_ARGS=31
dead_code_count=$( (grep -rnE '#\[allow\(dead_code\)\]' crates/ || true) | wc -l | tr -d ' ')
too_many_args_count=$( (grep -rnE '#\[allow\(clippy::too_many_arguments\)\]' crates/ || true) | wc -l | tr -d ' ')
if [[ "$dead_code_count" -gt "$MAX_ALLOW_DEAD_CODE" ]]; then
    echo "error: #[allow(dead_code)] count ($dead_code_count) exceeds ratchet ($MAX_ALLOW_DEAD_CODE); remove dead code instead of suppressing" >&2
    exit 1
fi
if [[ "$too_many_args_count" -gt "$MAX_ALLOW_TOO_MANY_ARGS" ]]; then
    echo "error: #[allow(clippy::too_many_arguments)] count ($too_many_args_count) exceeds ratchet ($MAX_ALLOW_TOO_MANY_ARGS); bundle params into a struct instead of suppressing" >&2
    exit 1
fi

echo "==> verify.sh OK"
