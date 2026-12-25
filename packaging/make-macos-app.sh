#!/usr/bin/env bash
# Builds a universal (arm64 + x86_64) Boiby.app. Run on macOS from the repo root.
set -euo pipefail
shopt -s nullglob
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release --target aarch64-apple-darwin
cargo build --release --target x86_64-apple-darwin

APP=dist/Boiby.app
rm -rf dist && mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/boiby" \
  target/aarch64-apple-darwin/release/boiby target/x86_64-apple-darwin/release/boiby
cp packaging/Info.plist "$APP/Contents/Info.plist"


# icon: assets/icon.png (736x736) -> boiby.icns
ICONSET=$(mktemp -d)/boiby.iconset && mkdir -p "$ICONSET"
for s in 16 32 64 128 256; do
  sips -z $s $s assets/icon.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) assets/icon.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/boiby.icns"

# ad-hoc sign so Apple Silicon will run it (not notarized; see README)
codesign --force --deep --sign - "$APP"
ditto -c -k --keepParent "$APP" dist/boiby-macos-universal.zip
echo "Built $APP and dist/boiby-macos-universal.zip"
