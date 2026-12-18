#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

BUILD_DEB=0
BUILD_TARBALL=0
NO_BUILD=0

for arg in "$@"; do
  case "$arg" in
    --deb) BUILD_DEB=1 ;;
    --tarball) BUILD_TARBALL=1 ;;
    --all)
      BUILD_DEB=1
      BUILD_TARBALL=1
      ;;
    --no-build) NO_BUILD=1 ;;
    -h|--help)
      cat <<'EOF'
Usage: scripts/package-linux.sh [--deb] [--tarball] [--all] [--no-build]

Options:
  --deb       Build dist/roughcut_<version>_<deb_arch>.deb via dpkg-deb
  --tarball   Build dist/roughcut-<version>-linux-<arch>.tar.gz with install.sh
  --all       Build both .deb and portable .tar.gz (default if neither is passed)
  --no-build  Skip `cargo build --release -p roughcut-ui -p roughcut-cli`
EOF
      exit 0
      ;;
    *)
      echo "error: unknown argument '$arg'" >&2
      exit 1
      ;;
  esac
done

if [[ "$BUILD_DEB" -eq 0 && "$BUILD_TARBALL" -eq 0 ]]; then
  BUILD_DEB=1
  BUILD_TARBALL=1
fi

VERSION="$(python3 -c '
import re, pathlib
text = pathlib.Path("Cargo.toml").read_text(encoding="utf-8")
m = re.search(r"^version\s*=\s*\"([^\"]+)\"", text, re.MULTILINE)
if not m:
    raise SystemExit("failed to parse workspace version from Cargo.toml")
print(m.group(1))
')"

ARCH="$(uname -m)"
if command -v dpkg >/dev/null 2>&1; then
  DEB_ARCH="$(dpkg --print-architecture)"
else
  case "$ARCH" in
    x86_64) DEB_ARCH="amd64" ;;
    aarch64|arm64) DEB_ARCH="arm64" ;;
    *) DEB_ARCH="$ARCH" ;;
  esac
fi

if [[ "$NO_BUILD" -eq 0 ]]; then
  echo "Building Linux release binaries (v${VERSION}, ${ARCH})..."
  cargo build --release -p roughcut-ui -p roughcut-cli
fi

UI_BIN="$ROOT_DIR/target/release/roughcut-ui"
CLI_BIN="$ROOT_DIR/target/release/roughcut"
DESKTOP_SRC="$ROOT_DIR/assets/linux/roughcut.desktop"
ICON_256="$ROOT_DIR/assets/icon/roughcut-256.png"
ICON_512="$ROOT_DIR/assets/icon/roughcut-512.png"
LICENSE_SRC="$ROOT_DIR/LICENSE"

for req in "$UI_BIN" "$CLI_BIN"; do
  if [[ ! -x "$req" ]]; then
    echo "error: release binary not found or not executable: $req" >&2
    exit 1
  fi
done
for req in "$DESKTOP_SRC" "$ICON_256" "$ICON_512" "$LICENSE_SRC"; do
  if [[ ! -f "$req" ]]; then
    echo "error: required packaging asset missing: $req" >&2
    exit 1
  fi
done

DIST_DIR="$ROOT_DIR/dist"
mkdir -p "$DIST_DIR"

if [[ "$BUILD_DEB" -eq 1 ]]; then
  if ! command -v dpkg-deb >/dev/null 2>&1; then
    echo "error: dpkg-deb not found on PATH (required for --deb)" >&2
    exit 1
  fi

  DEB_STAGE="$DIST_DIR/.deb-stage-${DEB_ARCH}"
  DEB_PATH="$DIST_DIR/roughcut_${VERSION}_${DEB_ARCH}.deb"
  rm -rf "$DEB_STAGE" "$DEB_PATH"

  mkdir -p \
    "$DEB_STAGE/DEBIAN" \
    "$DEB_STAGE/usr/bin" \
    "$DEB_STAGE/usr/share/applications" \
    "$DEB_STAGE/usr/share/icons/hicolor/256x256/apps" \
    "$DEB_STAGE/usr/share/icons/hicolor/512x512/apps" \
    "$DEB_STAGE/usr/share/doc/roughcut"

  install -m 0755 "$UI_BIN" "$DEB_STAGE/usr/bin/roughcut-ui"
  install -m 0755 "$CLI_BIN" "$DEB_STAGE/usr/bin/roughcut"
  install -m 0644 "$DESKTOP_SRC" "$DEB_STAGE/usr/share/applications/roughcut.desktop"
  install -m 0644 "$ICON_256" "$DEB_STAGE/usr/share/icons/hicolor/256x256/apps/roughcut.png"
  install -m 0644 "$ICON_512" "$DEB_STAGE/usr/share/icons/hicolor/512x512/apps/roughcut.png"
  install -m 0644 "$LICENSE_SRC" "$DEB_STAGE/usr/share/doc/roughcut/copyright"

  INSTALLED_KB="$(du -sk "$DEB_STAGE/usr" | awk '{print $1}')"

  cat > "$DEB_STAGE/DEBIAN/control" <<EOF
Package: roughcut
Version: ${VERSION}
Section: sound
Priority: optional
Architecture: ${DEB_ARCH}
Maintainer: Rough/Cut Contributors <https://github.com/manchoz/roughcut>
Homepage: https://github.com/manchoz/roughcut
Depends: libasound2 | libasound2t64
Recommends: libvulkan1, xdg-desktop-portal, ffmpeg, wavpack
Installed-Size: ${INSTALLED_KB}
Description: Pure-Rust multitrack finalizer & analog bus processor
 Turn raw field recordings, hardware jam stems, and portable multitrack
 archives (.tp7, .mka, .wv, .wav/RF64, stem folders) into loudness-calibrated,
 share-ready masters via a native desktop GUI (roughcut-ui) or headless CLI
 (roughcut).
EOF

  cat > "$DEB_STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
EOF

  cat > "$DEB_STAGE/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
EOF

  chmod 0644 "$DEB_STAGE/DEBIAN/control"
  chmod 0755 "$DEB_STAGE/DEBIAN/postinst" "$DEB_STAGE/DEBIAN/postrm"

  dpkg-deb --root-owner-group --build "$DEB_STAGE" "$DEB_PATH"
  dpkg-deb --info "$DEB_PATH"
  dpkg-deb --contents "$DEB_PATH"

  rm -rf "$DEB_STAGE"
  echo "Created DEB: $DEB_PATH"
fi

if [[ "$BUILD_TARBALL" -eq 1 ]]; then
  STAGE_NAME="roughcut-${VERSION}-linux-${ARCH}"
  STAGE_DIR="$DIST_DIR/$STAGE_NAME"
  TAR_PATH="$DIST_DIR/${STAGE_NAME}.tar.gz"
  rm -rf "$STAGE_DIR" "$TAR_PATH"
  mkdir -p "$STAGE_DIR"

  install -m 0755 "$UI_BIN" "$STAGE_DIR/roughcut-ui"
  install -m 0755 "$CLI_BIN" "$STAGE_DIR/roughcut"
  install -m 0644 "$DESKTOP_SRC" "$STAGE_DIR/roughcut.desktop"
  install -m 0644 "$ICON_256" "$STAGE_DIR/roughcut-256.png"
  install -m 0644 "$ICON_512" "$STAGE_DIR/roughcut-512.png"
  install -m 0644 "$LICENSE_SRC" "$STAGE_DIR/LICENSE"

  cat > "$STAGE_DIR/install.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"

install -Dm755 "$SCRIPT_DIR/roughcut-ui" "$PREFIX/bin/roughcut-ui"
install -Dm755 "$SCRIPT_DIR/roughcut" "$PREFIX/bin/roughcut"
install -Dm644 "$SCRIPT_DIR/roughcut.desktop" "$PREFIX/share/applications/roughcut.desktop"
install -Dm644 "$SCRIPT_DIR/roughcut-256.png" "$PREFIX/share/icons/hicolor/256x256/apps/roughcut.png"
install -Dm644 "$SCRIPT_DIR/roughcut-512.png" "$PREFIX/share/icons/hicolor/512x512/apps/roughcut.png"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q "$PREFIX/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f "$PREFIX/share/icons/hicolor" || true
fi

echo "Installed Rough/Cut into $PREFIX (ensure $PREFIX/bin is on PATH)."
EOF

  cat > "$STAGE_DIR/uninstall.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

PREFIX="${PREFIX:-$HOME/.local}"

rm -f \
  "$PREFIX/bin/roughcut-ui" \
  "$PREFIX/bin/roughcut" \
  "$PREFIX/share/applications/roughcut.desktop" \
  "$PREFIX/share/icons/hicolor/256x256/apps/roughcut.png" \
  "$PREFIX/share/icons/hicolor/512x512/apps/roughcut.png"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q "$PREFIX/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f "$PREFIX/share/icons/hicolor" || true
fi

echo "Uninstalled Rough/Cut from $PREFIX."
EOF

  chmod 0755 "$STAGE_DIR/install.sh" "$STAGE_DIR/uninstall.sh"

  tar -czf "$TAR_PATH" -C "$DIST_DIR" "$STAGE_NAME"
  rm -rf "$STAGE_DIR"
  echo "Created tarball: $TAR_PATH"
fi
