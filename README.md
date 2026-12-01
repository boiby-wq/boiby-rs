# The Boiby App

Yeah it's ported to Rust.

| Input | THE CONSEQUENCES |
|---|---|
| `Space` / `Enter` | make boiby meow |
| `E` | swaps between boiby images |

## Why this is better than the old version

The old version used Godot, which is way too overbuilt for something this tiny and simple.

On Windows, the old version uses a ridiculous >230 MB of RAM on average.
![Godot version using a crapton of RAM](ram-demo-1.png)

This new Rust version uses, on average, uses just 2.7 MB of RAM, less than 1.2% of the Godot version, or 85 times less.
![Yay only 2.7MB of RAM](image.png)

## Run from source
    cargo run --release

## Building from source

| Platform | Output | Build command |
|---|---|---|
| Windows | `boiby.exe` | `cargo build --release` on Windows |
| macOS | `boiby.app` (universal) | `./packaging/make-macos-app.sh` on a Mac |
| Linux | `boiby` binary (and `.desktop`, icon) in a tar.gz | `cargo build --release` |

Linux build deps: `libasound2-dev libx11-dev libxkbcommon-dev libwayland-dev`.
Linux runtime: ALSA (`libasound.so.2`), plus X11 or Wayland (what else are you going to use?)

### Notes
- Windows binary is unsigned, so SmartScreen may warn you.
- Same with Mac, you'll probably have to allow it through Gatekeeper
- The macOS version won't run on anything below macOS High Sierra (10.13).