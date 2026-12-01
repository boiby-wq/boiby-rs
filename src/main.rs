// No console window on Windows release builds (the Godot export shipped the console separately).
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

//! boiby app
//!
//! Behaviour (matches the original scene + scripts):
//!   * 350x350 window titled "boiby", 30 FPS cap, stretched (aspect ignored) when resized
//!   * a sprite (boiby2.png) centred at (175.5, 175.5), scale 0.8775, on Godot's default
//!     clear colour
//!   * SPACE / ENTER / NUMPAD-ENTER (ui_accept), or the left mouse button being held:
//!     play a random meow (re-triggered every frame while the mouse is held, like the original)
//!   * E (physical key): toggle between boiby.png and boiby2.png
//!   * startup console diagnostics (OS, thread count, initial window size)

use std::io::Cursor;
use std::process::Command;

use image::GenericImageView;
use minifb::{Key, KeyRepeat, MouseButton, Scale, ScaleMode, Window, WindowOptions};
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink};

// ---- project.godot: [display] ----
const VIEWPORT_W: usize = 350;
const VIEWPORT_H: usize = 350;
const MAX_FPS: usize = 30;

// ---- node_2d.tscn: Boiby (Sprite2D) transform ----
const SPRITE_POS: (f32, f32) = (175.5, 175.5);
const SPRITE_SCALE: f32 = 0.8775;

// Godot's default 2D clear colour is Color(0.3, 0.3, 0.3) -> 8-bit 77.
const CLEAR: u32 = 0x004D_4D4D;

// ---- audio_stream_player_2d.gd: sounds[] (same order) ----
static SOUNDS: [&[u8]; 9] = [
    include_bytes!("../assets/meow.mp3"),
    include_bytes!("../assets/meow2.mp3"),
    include_bytes!("../assets/meow3.mp3"),
    include_bytes!("../assets/meow4.mp3"),
    include_bytes!("../assets/meow5.mp3"),
    include_bytes!("../assets/meow6.mp3"),
    include_bytes!("../assets/meow7.mp3"),
    include_bytes!("../assets/meow8.mp3"),
    include_bytes!("../assets/meow9.mp3"),
];

// ---- boiby.gd: image_1 / image_2 ----
static IMAGE_1: &[u8] = include_bytes!("../assets/boiby.png");
static IMAGE_2: &[u8] = include_bytes!("../assets/boiby2.png");

/// Straight-alpha RGBA8 texture, sampled with bilinear filtering + clamp-to-edge
/// (Godot's default Sprite2D texture filter/repeat).
struct Texture {
    w: u32,
    h: u32,
    px: Vec<[u8; 4]>,
}

impl Texture {
    fn from_png(bytes: &[u8]) -> Self {
        let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
            .expect("embedded PNG must decode");
        let (w, h) = img.dimensions();
        let px = img.to_rgba8().pixels().map(|p| p.0).collect();
        Texture { w, h, px }
    }

    #[inline]
    fn texel(&self, x: i64, y: i64) -> [f32; 4] {
        let x = x.clamp(0, self.w as i64 - 1) as usize;
        let y = y.clamp(0, self.h as i64 - 1) as usize;
        let p = self.px[y * self.w as usize + x];
        [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]
    }

    /// Bilinear sample at continuous texel-space coordinates (u, v), where texel centres
    /// sit at +0.5.
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let fx = u - 0.5;
        let fy = v - 0.5;
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = fx - x0;
        let ty = fy - y0;
        let (x0, y0) = (x0 as i64, y0 as i64);
        let a = self.texel(x0, y0);
        let b = self.texel(x0 + 1, y0);
        let c = self.texel(x0, y0 + 1);
        let d = self.texel(x0 + 1, y0 + 1);
        let mut out = [0.0f32; 4];
        for i in 0..4 {
            let top = a[i] + (b[i] - a[i]) * tx;
            let bot = c[i] + (d[i] - c[i]) * tx;
            out[i] = top + (bot - top) * ty;
        }
        out
    }
}

/// Render the sprite (position/scale from the scene) over the clear colour into a
/// VIEWPORT_W x VIEWPORT_H 0x00RRGGBB framebuffer.
fn render_frame(tex: &Texture) -> Vec<u32> {
    let mut fb = vec![CLEAR; VIEWPORT_W * VIEWPORT_H];
    let (tw, th) = (tex.w as f32, tex.h as f32);
    let (half_w, half_h) = (tw * SPRITE_SCALE * 0.5, th * SPRITE_SCALE * 0.5);
    let clear = [
        ((CLEAR >> 16) & 0xFF) as f32,
        ((CLEAR >> 8) & 0xFF) as f32,
        (CLEAR & 0xFF) as f32,
    ];

    for y in 0..VIEWPORT_H {
        for x in 0..VIEWPORT_W {
            // pixel centre -> sprite-local (centred) -> texel space
            let dx = x as f32 + 0.5 - SPRITE_POS.0;
            let dy = y as f32 + 0.5 - SPRITE_POS.1;
            if dx < -half_w || dx > half_w || dy < -half_h || dy > half_h {
                continue; // outside the sprite quad
            }
            let u = dx / SPRITE_SCALE + tw * 0.5;
            let v = dy / SPRITE_SCALE + th * 0.5;
            let s = tex.sample(u, v);
            let a = s[3] / 255.0;
            let r = s[0] * a + clear[0] * (1.0 - a);
            let g = s[1] * a + clear[1] * (1.0 - a);
            let b = s[2] * a + clear[2] * (1.0 - a);
            fb[y * VIEWPORT_W + x] = ((r.round() as u32) << 16)
                | ((g.round() as u32) << 8)
                | (b.round() as u32);
        }
    }
    fb
}

/// Equivalent of the AudioStreamPlayer2D node: `stream = ...; play()` restarts playback.
struct MeowPlayer {
    _stream: OutputStream, // must stay alive for audio to keep working
    handle: OutputStreamHandle,
    current: Option<Sink>,
}

impl MeowPlayer {
    fn new() -> Option<Self> {
        match OutputStream::try_default() {
            Ok((stream, handle)) => {
                println!("Audio files found"); // audio_stream_player_2d.gd::_ready
                Some(MeowPlayer { _stream: stream, handle, current: None })
            }
            Err(e) => {
                eprintln!("AudioStreamPlayer2D is not valid! ({e})");
                None
            }
        }
    }

    fn play(&mut self, index: usize) {
        // play() on an already-playing player restarts it, so stop the old sink first.
        if let Some(old) = self.current.take() {
            old.stop();
        }
        let source = match Decoder::new(Cursor::new(SOUNDS[index])) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("failed to decode meow {index}: {e}");
                return;
            }
        };
        match Sink::try_new(&self.handle) {
            Ok(sink) => {
                sink.append(source);
                self.current = Some(sink);
            }
            Err(e) => eprintln!("failed to create audio sink: {e}"),
        }
    }
}

/// Parses `cmd /C ver` output ("Microsoft Windows [Version 10.0.22631.4460]") into the
/// 3-part NT version Godot's OS.get_version() reports ("10.0.22631").
fn parse_windows_ver(s: &str) -> Option<String> {
    let start = s.find("Version ")? + "Version ".len();
    let rest = &s[start..];
    let end = rest.find(']').unwrap_or(rest.len());
    let parts: Vec<&str> = rest[..end].trim().split('.').take(3).collect();
    if parts.is_empty() || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    Some(parts.join("."))
}

/// node_2d.gd::_ready - startup diagnostics.
fn print_startup_info() {
    if std::env::consts::OS == "windows" {
        // OS.get_version() on Windows is the NT version, e.g. "10.0.22631".
        let version = Command::new("cmd")
            .args(["/C", "ver"])
            .output()
            .ok()
            .and_then(|o| parse_windows_ver(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_else(|| "unknown".to_string());
        println!("OS: Windows");
        println!("Windows version: {version}");
    } else {
        println!("mama");
    }
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    println!("Threads: {threads}");
    println!("Initial window size: ({VIEWPORT_W}, {VIEWPORT_H})");
}

fn main() {
    print_startup_info();

    // boiby.gd::_ready: both frames pre-rendered once; texture = image_1.
    let frames = [
        render_frame(&Texture::from_png(IMAGE_1)),
        render_frame(&Texture::from_png(IMAGE_2)),
    ];
    let mut is_image_1 = false;

    let mut player = MeowPlayer::new();

    let mut window = Window::new(
        "boiby",
        VIEWPORT_W,
        VIEWPORT_H,
        WindowOptions {
            resize: true,
            scale: Scale::X1,
            // stretch mode "viewport" + aspect "ignore": fill the window, ignore aspect ratio
            scale_mode: ScaleMode::Stretch,
            ..WindowOptions::default()
        },
    )
    .expect("failed to create window");
    window.set_target_fps(MAX_FPS);

    while window.is_open() {
        // boiby.gd::_process — action "Switch" = physical key E
        if window.is_key_pressed(Key::E, KeyRepeat::No) {
            is_image_1 = !is_image_1;
            println!("Switched boiby");
        }

        // audio_stream_player_2d.gd::_process — ui_accept just pressed, or LMB held
        let accept = window.is_key_pressed(Key::Space, KeyRepeat::No)
            || window.is_key_pressed(Key::Enter, KeyRepeat::No)
            || window.is_key_pressed(Key::NumPadEnter, KeyRepeat::No);
        let mouse = window.get_mouse_down(MouseButton::Left);
        if accept || mouse {
            let index = fastrand::usize(0..SOUNDS.len()); // randi_range(0, size-1)
            if let Some(p) = player.as_mut() {
                p.play(index);
            }
            println!("Meow sound played");
        }

        let fb = if is_image_1 { &frames[0] } else { &frames[1] };
        window
            .update_with_buffer(fb, VIEWPORT_W, VIEWPORT_H)
            .expect("failed to present frame");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_meows_decode_and_are_nonempty() {
        for (i, bytes) in SOUNDS.iter().enumerate() {
            let dec = Decoder::new(Cursor::new(*bytes)).unwrap_or_else(|e| panic!("meow {i}: {e}"));
            let n = dec.count();
            assert!(n > 1000, "meow {i} decoded only {n} samples");
        }
    }

    #[test]
    fn textures_are_400x400_and_frames_fill_viewport() {
        for bytes in [IMAGE_1, IMAGE_2] {
            let t = Texture::from_png(bytes);
            assert_eq!((t.w, t.h), (400, 400));
            let fb = render_frame(&t);
            assert_eq!(fb.len(), VIEWPORT_W * VIEWPORT_H);
            assert!(fb.iter().all(|&p| p <= 0x00FF_FFFF));
        }
    }

    #[test]
    fn windows_version_parsing() {
        assert_eq!(
            parse_windows_ver("\r\nMicrosoft Windows [Version 10.0.22631.4460]\r\n").as_deref(),
            Some("10.0.22631")
        );
        assert_eq!(parse_windows_ver("window"), None);
        assert_eq!(parse_windows_ver("[Version x.y]"), None);
    }

    #[test]
    fn frames_differ() {
        let a = render_frame(&Texture::from_png(IMAGE_1));
        let b = render_frame(&Texture::from_png(IMAGE_2));
        assert_ne!(a, b);
    }
}
