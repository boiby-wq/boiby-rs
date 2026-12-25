#!/usr/bin/env bash
# Builds a signed, sideloadable Boiby APK. Run from the repo root:
#
#     bash packaging/make-android-apk.sh
#
# Needs: Rust + `rustup target add aarch64-linux-android`, the Android SDK (build-tools and
# any platform) and NDK, a JDK (for keytool/apksigner), and `zip`.
#
# Environment (all optional):
#   ANDROID_HOME / ANDROID_SDK_ROOT   SDK location (defaults: ~/Android/Sdk, ~/Library/Android/sdk)
#   ANDROID_NDK_HOME                  NDK location (default: newest under $ANDROID_HOME/ndk)
#   BOIBY_ABIS                      "arm64-v8a" (default), or e.g. "arm64-v8a x86_64" for emulators
#   BOIBY_PACKAGE                   application id (default com.boiby.app)
#   BOIBY_KEYSTORE                  signing keystore (default ~/.config/boiby/sideload.keystore)
#   BOIBY_KEY_ALIAS                 key alias in it (default boiby)
#   BOIBY_KS_PASS                   keystore password (default: read from <keystore>.pass)
#
# The keystore is created on first run. KEEP IT: Android only installs an update over an
# existing install if both APKs are signed with the same key. Never commit it.
set -euo pipefail

cd "$(dirname "$0")/.."

PACKAGE=${BOIBY_PACKAGE:-com.boiby.app}
ABIS=${BOIBY_ABIS:-arm64-v8a}
MIN_SDK=24    # Vulkan 1.0 arrives with Android 7
TARGET_SDK=34
KEYSTORE=${BOIBY_KEYSTORE:-$HOME/.config/boiby/sideload.keystore}
KEY_ALIAS=${BOIBY_KEY_ALIAS:-boiby}

die() { echo "error: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "'$1' not found. $2"; }
newest() { sort -V | tail -n 1; }

need cargo "Install Rust from https://rustup.rs"
need zip "Install zip."
need keytool "Install a JDK (17+)."

# ---- locate the SDK, NDK and build tools ----------------------------------------------------
SDK=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
if [ -z "$SDK" ]; then
  for candidate in "$HOME/Android/Sdk" "$HOME/Library/Android/sdk"; do
    [ -d "$candidate" ] && SDK=$candidate && break
  done
fi
[ -n "$SDK" ] && [ -d "$SDK" ] || die "Android SDK not found. Set ANDROID_HOME."

NDK=${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}
if [ -z "$NDK" ]; then
  NDK=$(find "$SDK/ndk" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | newest)
fi
[ -n "$NDK" ] && [ -d "$NDK" ] || die "Android NDK not found. Install it with sdkmanager or set ANDROID_NDK_HOME."

BUILD_TOOLS=$(find "$SDK/build-tools" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | newest)
[ -n "$BUILD_TOOLS" ] || die "No Android build-tools in $SDK/build-tools."
ANDROID_JAR=$(find "$SDK/platforms" -mindepth 2 -maxdepth 2 -name android.jar 2>/dev/null | newest)
[ -n "$ANDROID_JAR" ] || die "No Android platform in $SDK/platforms (sdkmanager \"platforms;android-$TARGET_SDK\")."

AAPT2="$BUILD_TOOLS/aapt2"
ZIPALIGN="$BUILD_TOOLS/zipalign"
APKSIGNER="$BUILD_TOOLS/apksigner"
for tool in "$AAPT2" "$ZIPALIGN" "$APKSIGNER"; do
  [ -x "$tool" ] || die "$tool is missing."
done

HOST_TAG=$(find "$NDK/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -n 1)
[ -n "$HOST_TAG" ] || die "NDK toolchain not found in $NDK."
TOOLCHAIN_BIN="$HOST_TAG/bin"

echo "SDK:         $SDK"
echo "NDK:         $NDK"
echo "build-tools: $BUILD_TOOLS"
echo "platform:    $ANDROID_JAR"

# ---- version --------------------------------------------------------------------------------
VERSION_NAME=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
VERSION_CODE=$(echo "$VERSION_NAME" | awk -F. '{ print $1 * 10000 + $2 * 100 + $3 }')

# ---- native libraries -----------------------------------------------------------------------
WORKDIR=$(mktemp -d)
trap 'rm -rf "$WORKDIR"' EXIT
STAGE="$WORKDIR/stage"

for abi in $ABIS; do
  case "$abi" in
    arm64-v8a) rust_target=aarch64-linux-android ;;
    x86_64)    rust_target=x86_64-linux-android ;;
    *) die "unsupported ABI '$abi' (use arm64-v8a or x86_64)" ;;
  esac
  if command -v rustup >/dev/null 2>&1; then
    installed_targets=$(rustup target list --installed)
    grep -qx "$rust_target" <<<"$installed_targets" ||
      die "Rust target missing. Run: rustup target add $rust_target"
  fi

  clang="$TOOLCHAIN_BIN/${rust_target}${MIN_SDK}-clang"
  [ -x "$clang" ] || die "$clang not found (is the NDK complete?)"
  upper=$(echo "$rust_target" | tr '[:lower:]-' '[:upper:]_')
  lower=$(echo "$rust_target" | tr '-' '_')

  export "CARGO_TARGET_${upper}_LINKER=$clang"
  export "CC_${lower}=$clang"
  export "CXX_${lower}=${clang}++"
  export "AR_${lower}=$TOOLCHAIN_BIN/llvm-ar"
  # Android 15 devices may use 16 KB memory pages: keep the segments loadable on both.
  export "CARGO_TARGET_${upper}_RUSTFLAGS=${RUSTFLAGS:--C link-arg=-Wl,-z,max-page-size=16384}"

  echo "==> cargo build ($rust_target)"
  cargo build --release --lib --target "$rust_target"

  so="target/$rust_target/release/libboiby.so"
  [ -f "$so" ] || die "$so was not produced."
  mkdir -p "$STAGE/lib/$abi"
  cp "$so" "$STAGE/lib/$abi/libboiby.so"

  # Bundle the shared C++ runtime only if the build ended up needing it.
  needed=""
  if [ -x "$TOOLCHAIN_BIN/llvm-readelf" ]; then
    needed=$("$TOOLCHAIN_BIN/llvm-readelf" -d "$so")
  fi
  if grep -q 'libc++_shared.so' <<<"$needed"; then
    cxx=$(find "$HOST_TAG/sysroot/usr/lib/$rust_target" -name libc++_shared.so | head -n 1)
    [ -n "$cxx" ] || die "libc++_shared.so is needed but was not found in the NDK."
    cp "$cxx" "$STAGE/lib/$abi/"
  fi
done

# ---- manifest + resources -> base APK -------------------------------------------------------
sed -e "s/@PACKAGE@/$PACKAGE/g" \
    -e "s/@VERSION_CODE@/$VERSION_CODE/g" \
    -e "s/@VERSION_NAME@/$VERSION_NAME/g" \
    packaging/android/AndroidManifest.xml > "$WORKDIR/AndroidManifest.xml"

echo "==> aapt2"
"$AAPT2" compile --dir packaging/android/res -o "$WORKDIR/res.zip"
"$AAPT2" link \
  -o "$WORKDIR/base.apk" \
  -I "$ANDROID_JAR" \
  --manifest "$WORKDIR/AndroidManifest.xml" \
  --min-sdk-version "$MIN_SDK" \
  --target-sdk-version "$TARGET_SDK" \
  --version-code "$VERSION_CODE" \
  --version-name "$VERSION_NAME" \
  "$WORKDIR/res.zip"

# Native libraries go in uncompressed so Android can map them straight from the APK.
(cd "$STAGE" && zip -q -0 -r "$WORKDIR/base.apk" lib)

# ---- align ----------------------------------------------------------------------------------
# (zipalign prints its usage and exits non-zero when run without arguments)
zipalign_usage=$("$ZIPALIGN" 2>&1 || true)
if grep -q -- ' -P ' <<<"$zipalign_usage"; then
  ALIGN_FLAGS=(-P 16)   # 16 KB page alignment for the .so files
else
  ALIGN_FLAGS=(-p)
fi
"$ZIPALIGN" -f "${ALIGN_FLAGS[@]}" 4 "$WORKDIR/base.apk" "$WORKDIR/aligned.apk"
"$ZIPALIGN" -c "${ALIGN_FLAGS[@]}" 4 "$WORKDIR/aligned.apk"

# ---- sign -----------------------------------------------------------------------------------
PASS_FILE="${KEYSTORE%.keystore}.pass"
if [ -z "${BOIBY_KS_PASS:-}" ] && [ -f "$PASS_FILE" ]; then
  BOIBY_KS_PASS=$(cat "$PASS_FILE")
fi
if [ ! -f "$KEYSTORE" ]; then
  echo "==> creating signing key $KEYSTORE (keep it: updates must be signed with the same key)"
  mkdir -p "$(dirname "$KEYSTORE")"
  if [ -z "${BOIBY_KS_PASS:-}" ]; then
    BOIBY_KS_PASS=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
    (umask 077 && printf '%s' "$BOIBY_KS_PASS" > "$PASS_FILE")
  fi
  keytool -genkeypair -keystore "$KEYSTORE" -alias "$KEY_ALIAS" \
    -keyalg RSA -keysize 4096 -validity 36500 \
    -storepass "$BOIBY_KS_PASS" -keypass "$BOIBY_KS_PASS" \
    -dname "CN=Boiby sideload" >/dev/null
fi
[ -n "${BOIBY_KS_PASS:-}" ] || die "No keystore password: set BOIBY_KS_PASS or create $PASS_FILE."
export BOIBY_KS_PASS

case "$ABIS" in
  "arm64-v8a") OUT=boiby-android-arm64.apk ;;
  *)           OUT=boiby-android-universal.apk ;;
esac
OUT="$PWD/$OUT"

echo "==> apksigner"
"$APKSIGNER" sign \
  --ks "$KEYSTORE" --ks-key-alias "$KEY_ALIAS" \
  --ks-pass env:BOIBY_KS_PASS --key-pass env:BOIBY_KS_PASS \
  --out "$OUT" "$WORKDIR/aligned.apk"
"$APKSIGNER" verify --verbose "$OUT" | head -n 6

echo
echo "Built $OUT ($VERSION_NAME, code $VERSION_CODE)"
echo "Install:  adb install -r \"$OUT\"   (or copy it to the phone and open it)"
