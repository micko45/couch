#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-0.1.0}"
VERSION="${VERSION#v}"
ARCH="${2:-amd64}"
OUT_DIR="${3:-dist}"

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_PATH="$ROOT_DIR/target/release/couch"

if [[ ! -x "$BIN_PATH" ]]; then
  echo "Release binary not found at $BIN_PATH. Run 'cargo build --release --bin couch' first." >&2
  exit 1
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

PKG_ROOT="$STAGE/couch_${VERSION}_${ARCH}"
mkdir -p \
  "$PKG_ROOT/DEBIAN" \
  "$PKG_ROOT/usr/bin" \
  "$PKG_ROOT/usr/share/applications" \
  "$PKG_ROOT/usr/share/icons/hicolor/scalable/apps" \
  "$PKG_ROOT/usr/share/doc/couch"

install -Dm755 "$BIN_PATH" "$PKG_ROOT/usr/bin/couch"
install -Dm644 "$ROOT_DIR/packaging/io.github.couch_iptv.Couch.desktop" \
  "$PKG_ROOT/usr/share/applications/io.github.couch_iptv.Couch.desktop"
install -Dm644 "$ROOT_DIR/packaging/icons/hicolor/scalable/apps/io.github.couch_iptv.Couch.svg" \
  "$PKG_ROOT/usr/share/icons/hicolor/scalable/apps/io.github.couch_iptv.Couch.svg"
install -Dm644 "$ROOT_DIR/LICENSE" "$PKG_ROOT/usr/share/doc/couch/copyright"
install -Dm644 "$ROOT_DIR/README.md" "$PKG_ROOT/usr/share/doc/couch/README.md"

cat > "$PKG_ROOT/DEBIAN/control" <<EOF
Package: couch
Version: ${VERSION}
Section: video
Priority: optional
Architecture: ${ARCH}
Maintainer: Couch Contributors <noreply@github.com>
Depends: libgtk-4-1, libadwaita-1-0, libmpv2, libepoxy0, ffmpeg
Homepage: https://github.com/micko45/couch
Description: Native Linux IPTV player and DVR for desktop and TV use
 Couch is a fast, native single-user IPTV player for Ubuntu LTS built with
 Rust, GTK4, libadwaita, libmpv, SQLite, and ffmpeg. Supports M3U/M3U8,
 Xtream Codes, XMLTV EPG, HTTP proxy routing, and stream-copy DVR recording.
EOF

mkdir -p "$ROOT_DIR/$OUT_DIR"
DEB_FILE="$ROOT_DIR/$OUT_DIR/couch_${VERSION}_${ARCH}.deb"
dpkg-deb --build --root-owner-group "$PKG_ROOT" "$DEB_FILE"

TAR_STAGE="$STAGE/couch-${VERSION}-linux-x86_64"
mkdir -p "$TAR_STAGE"
cp "$BIN_PATH" "$TAR_STAGE/couch"
cp "$ROOT_DIR/packaging/io.github.couch_iptv.Couch.desktop" "$TAR_STAGE/"
cp "$ROOT_DIR/packaging/icons/hicolor/scalable/apps/io.github.couch_iptv.Couch.svg" "$TAR_STAGE/"
cp "$ROOT_DIR/README.md" "$ROOT_DIR/LICENSE" "$TAR_STAGE/"
TAR_FILE="$ROOT_DIR/$OUT_DIR/couch-${VERSION}-linux-x86_64.tar.gz"
tar -C "$STAGE" -czf "$TAR_FILE" "couch-${VERSION}-linux-x86_64"

(cd "$ROOT_DIR/$OUT_DIR" && sha256sum "$(basename "$DEB_FILE")" "$(basename "$TAR_FILE")" > SHA256SUMS.txt)

echo "Built:"
ls -lh "$DEB_FILE" "$TAR_FILE" "$ROOT_DIR/$OUT_DIR/SHA256SUMS.txt"
