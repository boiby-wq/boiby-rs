# The Boiby App

The greatest app of all time. Now rewritten in Rust.

| Input | THE CONSEQUENCES |
|---|---|
| `Space` / `Enter` | make boiby meow |
| `E` | swaps between boiby images |

## Why this is better than the old version

The old version was made in Godot, which is way too overbuilt for something this tiny and simple.

On Windows, the old version uses a ridiculous **>230 MB of RAM** on average.

![Godot version using a crapton of RAM](ram-demo-1.png)

This new Rust version uses, on average, uses **just 2.7 MB of RAM**, less than 1.2% of the Godot version, or 85 times less.

![Yay only 2.7MB of RAM](ram-demo-2.png)

Not only that, but the app also now opens *much* faster. So fast that I can't reliably measure how long it takes, because it's too quick.

## Run from source
    cargo run --release

## Building from source

| Platform | Output | Build command |
|---|---|---|
| Windows x86_64 | `boiby.exe` | `cargo build --release` on Windows |
| macOS | `boiby.app` (universal) | `bash packaging/make-macos-app.sh` on a Mac |
| Linux x86_64 | `boiby-linux-x64.tar.gz` & `boiby-linux-x64.AppImage` | `cargo build --release`, then `bash packaging/make-linux-packages.sh` |

Linux build deps: `curl libasound2-dev libx11-dev libxkbcommon-dev libwayland-dev`.
Linux runtime: ALSA (`libasound.so.2`), plus X11 or Wayland (what else are you going to use?)

## Can my computer run the boiby app?

- **Windows** Requires **Windows 10 or later.** Current builds are for 64-bit x86 PCs. **Most PCs from around 2006 or later should be able to run the app.**
- **Linux**: Same hardware as above. You'll need a relatively modern Linux distro, with ALSA and a desktop using X11 or Wayland.
- **Mac:** Requires **macOS High Sierra (10.13) or later** and a Metal-capable GPU, so **it'll run on most Mac models from 2012 or later**. All Apple Silicon Macs can run the app. Some older Macs, particularly 2009 to 2011 models, may run macOS High Sierra but lack the required Metal support.

*ARM64 builds for Windows and Linux are coming soon.*

### Notes
- Windows binary is unsigned, so SmartScreen may warn you.
- Same with Mac, you'll probably have to allow it through Gatekeeper