# boiby (Rust)

Rust port of **boiby**

| Input | Action |
|---|---|
| `Space` / `Enter` / `Numpad Enter` | play a random meow (1 of 9) |
| Hold left mouse button | random meow every frame (same as the original) |
| `E` | swap between boiby.png and boiby2.png |

The app starts with `boiby2.png`, which is also used for the app icon.

## Run from source
    cargo run --release

## Distributable builds
Everything (images, sounds, icon) is embedded, so each build is one self-contained file.

| Platform | Output | How |
|---|---|---|
| Windows | `boiby.exe` (single file, no installer/DLLs) | `cargo build --release` on Windows |
| macOS | `boiby.app` (universal arm64+x86_64) | `./packaging/make-macos-app.sh` on a Mac |
| Linux | `boiby` binary (+ `.desktop`, icon) in a tar.gz | `cargo build --release` |

Push a tag like `v27.0` and GitHub Actions (`.github/workflows/release.yml`) builds all three
and attaches them to a GitHub Release. You can also run it manually from the Actions tab.

Linux build deps: `libasound2-dev libx11-dev libxkbcommon-dev libwayland-dev`.
Linux runtime: ALSA (`libasound.so.2`) and X11 or Wayland — present on virtually all desktops.

### Notes
- macOS build is ad-hoc signed, not notarized. First launch: right-click -> Open
  (or `xattr -dr com.apple.quarantine boiby.app`). Notarizing needs an Apple Developer account.
- Windows exe is unsigned, so SmartScreen may warn on first run ("More info" -> "Run anyway").
