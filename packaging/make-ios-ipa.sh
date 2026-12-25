#!/usr/bin/env bash
# Builds an unsigned Boiby.ipa for sideloading (AltStore, Sideloadly, TrollStore, ...).
# Run on macOS with Xcode installed, from the repo root. The sideloading tool signs it.
set -euo pipefail

TARGET=aarch64-apple-ios
MIN_IOS=${BOIBY_MIN_IOS:-14.0}
OUT=dist-ios
APP="$OUT/Payload/Boiby.app"

if ! xcrun --sdk iphoneos --show-sdk-path >/dev/null 2>&1; then
  echo "error: the iPhoneOS SDK was not found. Install Xcode (not just the command line tools)" >&2
  echo "       and run: sudo xcode-select -s /Applications/Xcode.app" >&2
  exit 1
fi

rustup target add "$TARGET"
export IPHONEOS_DEPLOYMENT_TARGET="$MIN_IOS"
# --bin: only the app is built (the library's Android cdylib type does not exist on iOS)
cargo build --release --bin boiby --target "$TARGET"

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)

rm -rf "$OUT" && mkdir -p "$APP"
cp "target/$TARGET/release/boiby" "$APP/boiby"

# iOS 26+ SDK-linked apps must use the UIScene lifecycle, and iOS 27 aborts at launch
# ("NoSceneLifecycleAdoption") if they don't. winit 0.30 only has the old app-delegate
# lifecycle, so the executable is stamped as built with an older SDK, for which iOS keeps
# the old behaviour. (The linker adds the SDK version of the Xcode that is installed.)
SDK_STAMP=${BOIBY_IOS_SDK:-18.0}
codesign --remove-signature "$APP/boiby" 2>/dev/null || true
xcrun vtool -set-build-version ios "$MIN_IOS" "$SDK_STAMP" -replace \
  -output "$APP/boiby.stamped" "$APP/boiby"
mv "$APP/boiby.stamped" "$APP/boiby"
chmod +x "$APP/boiby"
xcrun vtool -show-build "$APP/boiby" | grep -E "platform|minos|sdk" || true
sed -e "s/@VERSION@/$VERSION/g" -e "s/@MIN_IOS@/$MIN_IOS/g" packaging/ios/Info.plist > "$APP/Info.plist"

# icons: assets/icon.png -> the sizes iPhone and iPad look for (home screen icons)
icon() { sips -z "$2" "$2" assets/icon.png --out "$APP/$1.png" >/dev/null; }
icon "AppIcon60x60@2x" 120
icon "AppIcon60x60@3x" 180
icon "AppIcon76x76@2x" 152
icon "AppIcon83.5x83.5@2x" 167

# unsigned on purpose: the sideloading tool re-signs the app with your own certificate
(cd "$OUT" && zip -qry boiby-ios-arm64.ipa Payload)
echo "Built $OUT/boiby-ios-arm64.ipa ($VERSION, iOS $MIN_IOS+)"
