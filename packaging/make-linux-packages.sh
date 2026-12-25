#!/usr/bin/env bash
# Run from the repo root after `cargo build --release`.
set -euo pipefail
shopt -s nullglob

WORKDIR=$(mktemp -d)
trap 'rm -rf "$WORKDIR"' EXIT

TARBALL_DIR="$WORKDIR/boiby-linux-x64"
APPDIR="$WORKDIR/boiby.AppDir"
mkdir -p "$TARBALL_DIR" "$APPDIR/usr/bin"

cp target/release/boiby packaging/boiby.desktop "$TARBALL_DIR/"
cp assets/icon.png "$TARBALL_DIR/boiby.png"
tar -C "$WORKDIR" -czf boiby-linux-x64.tar.gz boiby-linux-x64

cp target/release/boiby "$APPDIR/usr/bin/boiby"
cp packaging/boiby.desktop "$APPDIR/boiby.desktop"
cp assets/icon.png "$APPDIR/boiby.png"
cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
exec "$APPDIR/usr/bin/boiby" "$@"
EOF
chmod +x "$APPDIR/AppRun"

APPIMAGETOOL="$WORKDIR/appimagetool-x86_64.AppImage"
curl --fail --location --retry 3 \
  --output "$APPIMAGETOOL" \
  https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
chmod +x "$APPIMAGETOOL"
ARCH=x86_64 "$APPIMAGETOOL" --appimage-extract-and-run \
  "$APPDIR" "$PWD/boiby-linux-x64.AppImage"
