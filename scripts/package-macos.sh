#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

BUILD_DMG=0
NO_BUILD=0

for arg in "$@"; do
  case "$arg" in
    --dmg) BUILD_DMG=1 ;;
    --no-build) NO_BUILD=1 ;;
    -h|--help)
      cat <<'EOF'
Usage: scripts/package-macos.sh [--dmg] [--no-build]

Options:
  --dmg       Also create dist/RoughCut-<version>-macos-<arch>.dmg via hdiutil
  --no-build  Skip `cargo build --release -p roughcut-ui`
EOF
      exit 0
      ;;
    *)
      echo "error: unknown argument '$arg'" >&2
      exit 1
      ;;
  esac
done

VERSION="$(python3 -c '
import re, pathlib
text = pathlib.Path("Cargo.toml").read_text(encoding="utf-8")
m = re.search(r"^version\s*=\s*\"([^\"]+)\"", text, re.MULTILINE)
if not m:
    raise SystemExit("failed to parse workspace version from Cargo.toml")
print(m.group(1))
')"

ARCH="$(uname -m)"

if [[ "$NO_BUILD" -eq 0 ]]; then
  echo "Building roughcut-ui release binary (v${VERSION}, ${ARCH})..."
  cargo build --release -p roughcut-ui
fi

UI_BIN="$ROOT_DIR/target/release/roughcut-ui"
ICNS_SRC="$ROOT_DIR/assets/icon/RoughCut.icns"
PLIST_SRC="$ROOT_DIR/crates/roughcut-ui/Info.plist"

if [[ ! -x "$UI_BIN" ]]; then
  echo "error: release binary not found at $UI_BIN" >&2
  exit 1
fi
if [[ ! -f "$ICNS_SRC" ]]; then
  echo "error: icon not found at $ICNS_SRC" >&2
  exit 1
fi
if [[ ! -f "$PLIST_SRC" ]]; then
  echo "error: Info.plist fragment not found at $PLIST_SRC" >&2
  exit 1
fi

DIST_DIR="$ROOT_DIR/dist"
APP_DIR="$DIST_DIR/RoughCut.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"

rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$RESOURCES_DIR"

cp "$UI_BIN" "$MACOS_DIR/roughcut-ui"
chmod +x "$MACOS_DIR/roughcut-ui"
cp "$ICNS_SRC" "$RESOURCES_DIR/RoughCut.icns"

python3 - "$PLIST_SRC" "$CONTENTS_DIR/Info.plist" "$VERSION" <<'PY'
import plistlib
import sys
from pathlib import Path

src_path = Path(sys.argv[1])
dst_path = Path(sys.argv[2])
version = sys.argv[3]

with src_path.open("rb") as f:
    merged = plistlib.load(f)

base = {
    "CFBundleName": "RoughCut",
    "CFBundleDisplayName": "Rough/Cut",
    "CFBundleIdentifier": "io.roughcut.app",
    "CFBundleExecutable": "roughcut-ui",
    "CFBundleIconFile": "RoughCut",
    "CFBundlePackageType": "APPL",
    "CFBundleInfoDictionaryVersion": "6.0",
    "CFBundleShortVersionString": version,
    "CFBundleVersion": version,
    "LSMinimumSystemVersion": "12.0",
    "LSApplicationCategoryType": "public.app-category.music",
    "NSHighResolutionCapable": True,
}

# Preserve document/UTI declarations from crates/roughcut-ui/Info.plist while setting bundle keys.
for k, v in base.items():
    merged[k] = v

with dst_path.open("wb") as f:
    plistlib.dump(merged, f, fmt=plistlib.FMT_XML, sort_keys=False)
PY

plutil -lint "$CONTENTS_DIR/Info.plist"

codesign --force --deep --sign - "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

echo "Built and signed: $APP_DIR"

if [[ "$BUILD_DMG" -eq 1 ]]; then
  DMG_STAGE="$DIST_DIR/.dmg-stage"
  DMG_PATH="$DIST_DIR/RoughCut-${VERSION}-macos-${ARCH}.dmg"
  rm -rf "$DMG_STAGE" "$DMG_PATH"
  mkdir -p "$DMG_STAGE"
  cp -R "$APP_DIR" "$DMG_STAGE/RoughCut.app"
  ln -s /Applications "$DMG_STAGE/Applications"

  hdiutil create \
    -volname "RoughCut" \
    -srcfolder "$DMG_STAGE" \
    -ov \
    -format UDZO \
    "$DMG_PATH"

  rm -rf "$DMG_STAGE"
  echo "Created DMG: $DMG_PATH"
fi
