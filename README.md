# Boiby App

A tiny single-window app that makes boiby meow and does other things

| Input | What it does |
|---|---|
| `Space` / `Enter` / left click | MAKE BOIBY MEOW |
| `C` | Add one falling coloured circle |
| `Shift` + `C` | Add 9 falling coloured circles |
| `R` | Add one tiny light (a full-brightness random colour) |
| `Shift` + `R` | Add 9 tiny lights (up to 32 alive at once) |
| Drag a circle | Pick it up and throw it |
| `F` | Toggle FPS, frametime, movement count, system info, and render size |
| `P` | Clear all circles and lights |
| `Escape` | Pause and open the menu |
| `M` | Show or hide the on-screen controls bar |
| Touch | Tap to make boiby meow, drag to throw a circle or light; the controls bar has the buttons (Android Back = `Escape`) |

## Lights

Lights are small physics circles that you can drag and throw like any other. Each one is
ray traced per pixel against every normal circle.

## Run from source

    cargo run --release

## Building

| Platform | Output | Build command |
|---|---|---|
| Windows | `boiby.exe` | `cargo build --release` on Windows |
| macOS | `Boiby.app` (universal) | `bash packaging/make-macos-app.sh` on a Mac |
| Linux | `boiby-linux-x64.tar.gz` & `boiby-linux-x64.AppImage` | `cargo build --release`, then `bash packaging/make-linux-packages.sh` |

| Android | `boiby-android-arm64.apk` | `bash packaging/make-android-apk.sh` (see below) |
| iOS | `boiby-ios-arm64.ipa` (unsigned) | `bash packaging/make-ios-ipa.sh` on a Mac with Xcode (see below) |

Linux build deps: `curl libasound2-dev libx11-dev libxkbcommon-dev libwayland-dev`.
Linux runtime: ALSA (`libasound.so.2`), plus X11 or Wayland.

### Android (sideloaded APK)

One-time setup: install the Android SDK (build-tools + a platform), the NDK, a JDK, then
`rustup target add aarch64-linux-android`. Set `ANDROID_HOME` if the SDK isn't in
`~/Android/Sdk` (or `~/Library/Android/sdk` on macOS), then:

    bash packaging/make-android-apk.sh
    adb install -r boiby-android-arm64.apk

Use `BOIBY_ABIS="arm64-v8a x86_64"` for an APK that also runs on an emulator. Android 7.0 Nougat or later is required

### iOS (sideloaded IPA)

One-time setup on a Mac: install Xcode (the iPhoneOS SDK is needed, the command line tools
alone are not enough) and Rust. Then:

    bash packaging/make-ios-ipa.sh

This writes `dist-ios/boiby-ios-arm64.ipa` (iOS 14+, override with `BOIBY_MIN_IOS`). The IPA is
**unsigned on purpose**: install it with a sideloader.

### HDR

On displays with HDR headroom the scene is presented as extended-range HDR. This feature is not on Windows yet

### Notes
- Windows binary and macOS app are unsigned, so SmartScreen or Gatekeeper may warn on first launch.
- Uses a bundled Comic Relief font (SIL Open Font License, see `assets/ComicRelief-OFL.txt`).
