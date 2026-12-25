//! Boiby
//!
//! The app lives in this library so the same code runs as a desktop binary (`main.rs`)
//! and as an Android `cdylib` (`android_main` below). iOS runs the desktop binary: winit
//! starts `UIApplicationMain` itself.

mod audio;
mod gpu;
mod light;
mod physics;
#[cfg(test)]
mod reference;
mod render;

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
#[cfg(not(target_os = "ios"))]
use sysinfo::System;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, MouseButton, Touch, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Icon, Window, WindowId};

use audio::Meows;
use gpu::{FrameInput, Gpu, Overlay, OVERLAY_H, OVERLAY_W};
use light::{Lighting, LIGHT_RADIUS, MAX_LIGHTS};
use physics::{Circle, World};
use render::{
    bar_height, bar_layout, menu_layout, ui_scale, FpsMetadata, MenuRect, MenuView, Scene,
    DEFAULT_SIZE,
};

const MAX_THROW_SPEED: f32 = 1600.0;
/// Menu size relative to the 720px design size. It follows the window size only; the
/// render scale never affects the menu.
fn menu_ui_scale(scene_side: usize) -> f32 {
    ui_scale(scene_side)
}

/// Where the scene and the controls bar sit in the window (physical pixels).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SceneLayout {
    /// Side of the square scene.
    side: usize,
    /// Top-left corner of the scene.
    origin: (usize, usize),
}

/// Height of the window that holds a scene of `side` px (plus the bar, when shown).
fn window_for_side(side: usize, controls: bool) -> (usize, usize) {
    (side, side + if controls { bar_height(side) } else { 0 })
}

/// Largest scene side whose scene + bar fits in a window `height` px tall.
fn side_for_height(height: usize, controls: bool) -> usize {
    if !controls {
        return height;
    }
    let mut side = (height as f32 / (1.0 + 136.0 / DEFAULT_SIZE as f32)) as usize;
    while side > 1 && window_for_side(side, true).1 > height {
        side -= 1;
    }
    while window_for_side(side + 1, true).1 <= height {
        side += 1;
    }
    side
}

fn scene_layout(window: (usize, usize), controls: bool) -> SceneLayout {
    let side = window.0.min(side_for_height(window.1, controls)).max(1);
    // On a tall iPhone screen the scene + bar block is centred vertically, which keeps the
    // scene clear of the Dynamic Island / notch. Everywhere else it sits at the top.
    let top = if cfg!(target_os = "ios") {
        window.1.saturating_sub(window_for_side(side, controls).1) / 2
    } else {
        0
    };
    SceneLayout {
        side,
        origin: ((window.0 - side) / 2, top),
    }
}

/// Which controls-bar button was pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarAction {
    Circle,
    Light,
    ToggleNine,
    Clear,
    Menu,
}

impl BarAction {
    const ALL: [Self; 5] = [
        Self::Circle,
        Self::Light,
        Self::ToggleNine,
        Self::Clear,
        Self::Menu,
    ];
}

/// What the uploaded controls bar currently shows (to avoid re-uploading every frame).
#[derive(Clone, Copy, PartialEq)]
struct BarKey {
    panel: MenuRect,
    pressed: Option<usize>,
    nine: bool,
}

/// How long a tapped bar button stays highlighted at least.
const BAR_LIT: Duration = Duration::from_millis(120);

/// Frame time while the window is unfocused (30 FPS).
const UNFOCUSED_FRAME: Duration = Duration::from_millis(33);

/// Input collected from window events since the last frame.
#[derive(Default)]
struct Input {
    pressed: Vec<KeyCode>,
    mouse_down: bool,
    /// The left button went down since the last frame.
    click: bool,
    shift: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuState {
    Closed,
    Main { selected: usize },
    Controls,
    Options { selected: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderScale {
    Half,
    ThreeQuarters,
    Full,
}

impl RenderScale {
    const OPTIONS: [Self; 3] = [Self::Half, Self::ThreeQuarters, Self::Full];

    fn percent(self) -> u32 {
        match self {
            Self::Half => 50,
            Self::ThreeQuarters => 75,
            Self::Full => 100,
        }
    }

    fn dimensions(self, (width, height): (usize, usize)) -> (usize, usize) {
        let percent = self.percent() as f64 / 100.0;
        (
            ((width as f64 * percent).round() as usize).max(1),
            ((height as f64 * percent).round() as usize).max(1),
        )
    }

    fn factor(self) -> f32 {
        self.percent() as f32 / 100.0
    }

    fn from_index(index: usize) -> Self {
        Self::OPTIONS[index.min(Self::OPTIONS.len() - 1)]
    }

    fn from_config(value: &str) -> Option<Self> {
        match value.trim().trim_end_matches('%') {
            "50" => Some(Self::Half),
            "75" => Some(Self::ThreeQuarters),
            "100" => Some(Self::Full),
            _ => None,
        }
    }
}

struct App {
    scene: Scene,
    meows: Option<Meows>,
    lighting: Lighting,
    window: Option<Arc<Window>>,
    gpu: Option<Gpu>,
    fps_metadata: Option<FpsMetadata>,
    scale_factor: f32,
    render_scale: RenderScale,
    ambient: f32,
    /// Scene size in physical pixels (a square).
    size: (usize, usize),
    /// Whole window in physical pixels (scene + controls bar).
    window_size: (usize, usize),
    scene_origin: (usize, usize),
    render_size: (usize, usize),
    controls_visible: bool,
    /// Finger currently driving the pointer (the first one down; others are ignored).
    touch_id: Option<u64>,
    /// Controls bar button under the pointer while it is held down.
    bar_pressed: Option<usize>,
    /// The pressed button stays lit until this moment, so a quick tap is still visible.
    bar_lit_until: Instant,
    /// "x9" toggle: spawn nine at a time, like holding Shift.
    nine: bool,
    bar_pixels: Vec<u32>,
    bar_shown: Option<BarKey>,
    focused: bool,
    input: Input,
    mouse_pos: Option<(f32, f32)>,

    circles: Vec<Circle>,
    world: World,
    grabbed: Option<usize>,
    grab_offset: (f32, f32),
    previous_mouse: Option<(f32, f32)>,
    show_fps: bool,
    menu_state: MenuState,
    last_frame: Instant,
    overlay_pixels: Vec<u32>,
    movement_history: VecDeque<(Instant, usize)>,
    movements_last_second: usize,
}

/// Desktop / iOS entry point, called from `main.rs`.
#[cfg(not(target_os = "android"))]
pub fn run() {
    #[cfg(target_os = "ios")]
    install_panic_log();
    let event_loop = EventLoop::new().expect("failed to create event loop");
    run_app(event_loop);
}

/// Android entry point: the activity loads this library and calls `android_main`.
#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    use winit::platform::android::EventLoopBuilderExtAndroid;

    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("boiby"),
    );
    // panic = "abort" would otherwise die without a trace in logcat
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
    if let Some(dir) = app.internal_data_path() {
        let _ = ANDROID_DATA_DIR.set(dir);
    }
    let event_loop = EventLoop::builder()
        .with_android_app(app)
        .build()
        .expect("failed to create event loop");
    run_app(event_loop);
}

fn run_app(event_loop: EventLoop<()>) {
    event_loop.set_control_flow(ControlFlow::Poll);
    let render_scale = load_render_scale();
    let mut app = App {
        scene: Scene::new(),
        // iOS: the audio engine is started in `resumed`, once UIKit is up
        meows: if cfg!(target_os = "ios") {
            None
        } else {
            Meows::load()
        },
        lighting: Lighting::new(),
        window: None,
        gpu: None,
        fps_metadata: None,
        scale_factor: 1.0,
        render_scale,
        ambient: 1.0,
        size: (DEFAULT_SIZE, DEFAULT_SIZE),
        window_size: (DEFAULT_SIZE, DEFAULT_SIZE),
        scene_origin: (0, 0),
        render_size: render_scale.dimensions((DEFAULT_SIZE, DEFAULT_SIZE)),
        controls_visible: cfg!(any(target_os = "android", target_os = "ios")),
        touch_id: None,
        bar_pressed: None,
        bar_lit_until: Instant::now(),
        nine: false,
        bar_pixels: Vec::new(),
        bar_shown: None,
        focused: true,
        input: Input::default(),
        mouse_pos: None,
        circles: Vec::new(),
        world: World::default(),
        grabbed: None,
        grab_offset: (0.0, 0.0),
        previous_mouse: None,
        show_fps: false,
        menu_state: MenuState::Closed,
        last_frame: Instant::now(),
        overlay_pixels: Vec::new(),
        movement_history: VecDeque::new(),
        movements_last_second: 0,
    };
    event_loop.run_app(&mut app).expect("event loop failed");
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title("Boiby")
            .with_window_icon(Some(window_icon()));
        // iOS windows are full-screen. Requesting the desktop design size (720 logical
        // points) makes winit create a 720pt view, which is 2160px on a 3x iPhone and
        // larger than the device's actual display area. Let UIKit size the iOS view.
        #[cfg(not(target_os = "ios"))]
        let attributes = attributes.with_inner_size(LogicalSize::new(
            DEFAULT_SIZE as f64,
            DEFAULT_SIZE as f64,
        ));
        #[cfg(target_os = "ios")]
        let attributes = {
            use winit::platform::ios::{ScreenEdge, WindowAttributesExtIOS};
            attributes
                .with_prefers_status_bar_hidden(true)
                .with_prefers_home_indicator_hidden(true)
                // swipes from the edges must not steal the first touch of a throw
                .with_preferred_screen_edges_deferring_system_gestures(ScreenEdge::ALL)
        };
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .expect("failed to create window"),
        );
        self.scale_factor = window.scale_factor() as f32;
        let inner = gpu::window_pixels(&window);
        self.window_size = (inner.width as usize, inner.height as usize);
        let layout = scene_layout(self.window_size, self.controls_visible);
        self.size = (layout.side, layout.side);
        self.scene_origin = layout.origin;
        self.render_size = self.render_scale.dimensions(self.size);
        let background = self.scene.render(self.render_size.0, self.render_size.1);
        #[cfg(target_os = "ios")]
        if self.meows.is_none() {
            self.meows = Meows::load();
        }
        if startup_begin() {
            gpu::disable_hdr();
        }
        let gpu = Gpu::new(
            window.clone(),
            event_loop.owned_display_handle(),
            &background,
            (self.render_size.0 as u32, self.render_size.1 as u32),
        )
        .unwrap_or_else(|e| panic!("failed to start the GPU renderer: {e}"));
        self.fps_metadata = Some(collect_fps_metadata(gpu.adapter_name()));
        self.gpu = Some(gpu);
        // a fresh GPU has no controls bar uploaded yet
        self.bar_shown = None;
        // don't count the time spent in the background as one huge physics step
        self.last_frame = Instant::now();
        window.request_redraw();
        self.window = Some(window);
    }

    /// Android destroys the native window whenever the app goes to the background, and the
    /// GPU surface must not outlive it. Everything that lives on the GPU is dropped here and
    /// rebuilt by `resumed`; the circles, lights and menu state stay in `App`, so the scene
    /// comes back as it was left. (On desktop this is never called.)
    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        // the surface first, then the window it was created from
        self.gpu = None;
        self.window = None;
        self.bar_shown = None;
        // a finger lifted while we were away would never be reported
        self.touch_id = None;
        self.bar_pressed = None;
        self.input = Input::default();
        self.grabbed = None;
        self.previous_mouse = None;
        event_loop.set_control_flow(ControlFlow::Wait);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::Focused(focused) => self.focused = focused,
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse_pos = Some((position.x as f32, position.y as f32));
            }
            WindowEvent::CursorLeft { .. } => {
                // keep tracking while dragging; the button grabs the pointer
                if !self.input.mouse_down {
                    self.mouse_pos = None;
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let down = state == ElementState::Pressed;
                if down && !self.input.mouse_down {
                    self.input.click = true;
                }
                self.input.mouse_down = down;
            }
            WindowEvent::Touch(touch) => self.handle_touch(touch),
            WindowEvent::ModifiersChanged(modifiers) => {
                self.input.shift = modifiers.state().shift_key()
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed && !event.repeat {
                    if let PhysicalKey::Code(code) = event.physical_key {
                        // the Android Back button acts like Escape (menu / back out of it)
                        let code = if code == KeyCode::BrowserBack {
                            KeyCode::Escape
                        } else {
                            code
                        };
                        self.input.pressed.push(code);
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = &self.window else {
            // no window (suspended): sleep until the system wakes us
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        };
        if self.focused {
            event_loop.set_control_flow(ControlFlow::Poll);
            window.request_redraw();
        } else {
            let now = Instant::now();
            let mut next = self.last_frame + UNFOCUSED_FRAME;
            if now >= next {
                window.request_redraw();
                next = now + UNFOCUSED_FRAME;
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(next));
        }
    }
}

impl App {
    /// Touch drives the same state as the mouse: the first finger down is the pointer, so
    /// taps, drags and throws, the controls bar and the menu all work unchanged.
    fn handle_touch(&mut self, touch: Touch) {
        let position = (touch.location.x as f32, touch.location.y as f32);
        match touch.phase {
            TouchPhase::Started => {
                if self.touch_id.is_none() {
                    self.touch_id = Some(touch.id);
                    self.mouse_pos = Some(position);
                    if !self.input.mouse_down {
                        self.input.click = true;
                    }
                    self.input.mouse_down = true;
                }
            }
            TouchPhase::Moved => {
                if self.touch_id == Some(touch.id) {
                    self.mouse_pos = Some(position);
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self.touch_id == Some(touch.id) {
                    if touch.phase == TouchPhase::Ended {
                        self.mouse_pos = Some(position);
                    }
                    self.touch_id = None;
                    self.input.mouse_down = false;
                }
            }
        }
    }

    fn update_render_size(&mut self, output_size_changed: bool) {
        let render_size = self.render_scale.dimensions(self.size);
        if !output_size_changed && render_size == self.render_size {
            return;
        }
        self.render_size = render_size;
        let background = self.scene.render(render_size.0, render_size.1);
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.resize(
                self.window_size.0 as u32,
                self.window_size.1 as u32,
                render_size.0 as u32,
                render_size.1 as u32,
                &background,
            );
        }
    }

    fn redraw(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let frame_start = Instant::now();
        let frame_time = frame_start.duration_since(self.last_frame);
        self.last_frame = frame_start;

        // fix the scene layout whenever the window is resized
        let inner = gpu::window_pixels(&window);
        let (nw, nh) = (inner.width as usize, inner.height as usize);
        if nw == 0 || nh == 0 {
            self.input.pressed.clear();
            self.input.click = false;
            return; // minimised
        }
        // Keep the window shaped like scene + controls bar (a square plus the bar).
        // Android and iOS decide the window size themselves, so it is only laid out there.
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let controls = self.controls_visible;
            let side = square_resize_side(
                (nw, side_for_height(nh, controls)),
                (
                    self.window_size.0,
                    side_for_height(self.window_size.1, controls),
                ),
            );
            let wanted = window_for_side(side, controls);
            if (nw, nh) != wanted {
                let _ =
                    window.request_inner_size(PhysicalSize::new(wanted.0 as u32, wanted.1 as u32));
                window.request_redraw();
                return;
            }
        }
        let layout = scene_layout((nw, nh), self.controls_visible);
        let size_changed = (nw, nh) != self.window_size || layout.side != self.size.0;
        self.window_size = (nw, nh);
        self.size = (layout.side, layout.side);
        self.scene_origin = layout.origin;
        self.scale_factor = window.scale_factor() as f32;
        let side = layout.side;
        let (w, h) = (
            (side as f32 / self.scale_factor).round() as usize,
            (side as f32 / self.scale_factor).round() as usize,
        );

        // pointer in physical scene pixels, and in logical scene pixels for the game
        let (ox, oy) = (layout.origin.0 as f32, layout.origin.1 as f32);
        let scene_mouse_phys = self.mouse_pos.map(|(x, y)| (x - ox, y - oy));
        let in_scene = scene_mouse_phys
            .is_some_and(|(x, y)| x >= 0.0 && y >= 0.0 && x < side as f32 && y < side as f32);
        let mouse_pos =
            scene_mouse_phys.map(|(x, y)| (x / self.scale_factor, y / self.scale_factor));
        let mut pressed = std::mem::take(&mut self.input.pressed);
        let mut click = std::mem::take(&mut self.input.click);

        if pressed.contains(&KeyCode::KeyM) {
            self.controls_visible = !self.controls_visible;
            self.bar_pressed = None;
        }

        // on-screen controls bar under the scene
        let mut bar_spawn = false;
        if !self.input.mouse_down && frame_start >= self.bar_lit_until {
            self.bar_pressed = None;
        }
        if self.controls_visible {
            let bar = bar_layout(nw, layout.origin.1 + side, side);
            if let (true, Some((x, y))) = (click, self.mouse_pos) {
                if let Some(index) = bar.buttons.iter().position(|&r| point_in_rect(x, y, r)) {
                    click = false;
                    self.bar_pressed = Some(index);
                    self.bar_lit_until = frame_start + BAR_LIT;
                    let menu_open = self.menu_state != MenuState::Closed;
                    match BarAction::ALL[index] {
                        BarAction::Menu => pressed.push(KeyCode::Escape),
                        // while the menu is open only its own buttons work
                        _ if menu_open => {}
                        BarAction::Circle => {
                            pressed.push(KeyCode::KeyC);
                            bar_spawn = true;
                        }
                        BarAction::Light => {
                            pressed.push(KeyCode::KeyR);
                            bar_spawn = true;
                        }
                        BarAction::ToggleNine => self.nine = !self.nine,
                        BarAction::Clear => pressed.push(KeyCode::KeyP),
                    }
                } else if point_in_rect(x, y, bar.panel) {
                    click = false; // a click on the bar background does nothing
                }
            }
        }
        self.sync_gpu_layout();

        // the menu works in physical scene pixels, scaled by the scene size
        if self.handle_menu_input(&pressed, click, scene_mouse_phys, side, side) {
            self.update_render_size(size_changed);
            self.draw_menu_frame(side, side);
            return;
        }
        // clicks outside the scene (empty space beside or below it) do nothing
        let click = click && in_scene;
        self.update_render_size(size_changed);
        let was_pressed = |key: KeyCode| pressed.contains(&key);
        let mouse_down = self.input.mouse_down;
        let shift = self.input.shift || self.nine;
        // buttons drop new circles at the top centre rather than at the pointer
        let spawn_mouse = if bar_spawn { None } else { mouse_pos };

        if was_pressed(KeyCode::KeyF) {
            self.show_fps = !self.show_fps;
        }
        let key = was_pressed(KeyCode::Space)
            || was_pressed(KeyCode::Enter)
            || was_pressed(KeyCode::NumpadEnter);
        if was_pressed(KeyCode::KeyP) {
            self.circles.clear();
            self.grabbed = None;
            self.previous_mouse = None;
        }
        let click_on_image = click
            && mouse_pos.is_some_and(|(mx, my)| click_should_meow(&self.circles, mx, my, w, h));
        if key || click_on_image {
            if let Some(s) = self.meows.as_mut() {
                s.play_random();
            }
        }

        if was_pressed(KeyCode::KeyC) {
            let count = if shift { 9 } else { 1 };
            spawn_circles(
                &mut self.circles,
                spawn_mouse,
                w as f32,
                h as f32,
                count,
                false,
            );
        }
        if was_pressed(KeyCode::KeyR) {
            let alive = self.circles.iter().filter(|c| c.emissive).count();
            let count = (if shift { 9 } else { 1 }).min(MAX_LIGHTS - alive);
            if count > 0 {
                spawn_circles(
                    &mut self.circles,
                    spawn_mouse,
                    w as f32,
                    h as f32,
                    count,
                    true,
                );
            }
        }

        if click {
            if let Some((mx, my)) = mouse_pos {
                self.grabbed = circle_at(&self.circles, mx, my);
                if let Some(i) = self.grabbed {
                    let circle = &self.circles[i];
                    self.grab_offset = (circle.x - mx, circle.y - my);
                    self.previous_mouse = Some((mx, my));
                }
            }
        }

        let dt = frame_time.as_secs_f32();
        let mut drag: Option<(usize, f32, f32)> = None;
        let mut throw_velocity = (0.0, 0.0);
        if mouse_down {
            if let (Some(i), Some((mx, my))) = (self.grabbed, mouse_pos) {
                let target = (mx + self.grab_offset.0, my + self.grab_offset.1);
                let velocity = self.previous_mouse.map_or((0.0, 0.0), |(px, py)| {
                    (
                        ((mx - px) / dt.max(1.0 / 240.0)).clamp(-MAX_THROW_SPEED, MAX_THROW_SPEED),
                        ((my - py) / dt.max(1.0 / 240.0)).clamp(-MAX_THROW_SPEED, MAX_THROW_SPEED),
                    )
                });
                let r = self.circles[i].radius;
                drag = Some((
                    i,
                    target.0.clamp(r, (w as f32 - r).max(r)),
                    target.1.clamp(r, (h as f32 - r).max(r)),
                ));
                throw_velocity = velocity;
                self.previous_mouse = Some((mx, my));
            }
        } else {
            self.grabbed = None;
            self.previous_mouse = None;
        }

        let previous_positions: Vec<_> = self.circles.iter().map(|c| (c.x, c.y)).collect();
        self.world
            .update(&mut self.circles, drag, w as f32, h as f32, dt);
        let moved = self
            .circles
            .iter()
            .zip(previous_positions)
            .filter(|(circle, (x, y))| circle.x != *x || circle.y != *y)
            .count();
        record_movements(
            &mut self.movement_history,
            &mut self.movements_last_second,
            frame_start,
            moved,
        );
        // the held circle carries the mouse velocity so releasing throws it
        if let Some((i, _, _)) = drag {
            self.circles[i].vx = throw_velocity.0;
            self.circles[i].vy = throw_velocity.1;
        }

        let lights = self.circles.iter().filter(|c| c.emissive).count();
        self.ambient = self.lighting.update(lights > 0, dt);

        // FPS panel: drawn on the CPU into a small scratch image, composited on the GPU
        let mut panel = None;
        if self.show_fps {
            if let Some(metadata) = self.fps_metadata.as_ref() {
                let (sw, sh) = (side.min(OVERLAY_W), side.min(OVERLAY_H));
                self.overlay_pixels.resize(sw * sh, 0);
                let frame_time_ms = frame_time.as_secs_f64() * 1000.0;
                let fps = 1.0 / frame_time.as_secs_f64().max(0.000_001);
                panel = self
                    .scene
                    .draw_fps(
                        &mut self.overlay_pixels,
                        sw,
                        sh,
                        fps,
                        frame_time_ms,
                        self.circles.len() - lights,
                        lights,
                        self.movements_last_second,
                        self.size,
                        self.render_size,
                        self.render_scale.percent(),
                        metadata,
                        self.scale_factor,
                    )
                    .map(|rect| (sw, rect));
            }
        }
        let overlay = panel.map(|(stride, rect)| Overlay {
            pixels: &self.overlay_pixels,
            stride,
            rect,
            dest: (rect.0 + ox as usize, rect.1 + oy as usize),
        });

        if let Some(gpu) = self.gpu.as_mut() {
            gpu.render(&FrameInput {
                circles: &self.circles,
                ambient: self.ambient,
                overlay,
                scale_factor: self.scale_factor * self.render_scale.factor(),
            });
            startup_finished();
        }
    }

    /// Tell the GPU where the scene is and what the controls bar looks like.
    fn sync_gpu_layout(&mut self) {
        let controls = self.controls_visible;
        let (side, origin, window) = (self.size.0, self.scene_origin, self.window_size);
        let Some(gpu) = self.gpu.as_mut() else { return };
        gpu.set_scene_rect(Some((
            origin.0 as u32,
            origin.1 as u32,
            side as u32,
            side as u32,
        )));
        if !controls {
            if self.bar_shown.take().is_some() {
                gpu.clear_bar();
            }
            return;
        }
        let layout = bar_layout(window.0, origin.1 + side, side);
        let key = BarKey {
            panel: layout.panel,
            pressed: self.bar_pressed,
            nine: self.nine,
        };
        if self.bar_shown == Some(key) {
            return;
        }
        let (width, height) = (layout.panel.2, layout.panel.3);
        self.bar_pixels.resize(width * height, 0);
        let (pressed, nine) = (self.bar_pressed, self.nine);
        self.scene.draw_bar(
            &mut self.bar_pixels,
            &layout,
            |index| {
                pressed == Some(index) || (nine && BarAction::ALL[index] == BarAction::ToggleNine)
            },
            ui_scale(side),
        );
        gpu.set_bar(
            &self.bar_pixels,
            (width, height),
            (layout.panel.0, layout.panel.1),
        );
        self.bar_shown = Some(key);
    }

    fn handle_menu_input(
        &mut self,
        pressed: &[KeyCode],
        click: bool,
        mouse_pos: Option<(f32, f32)>,
        w: usize,
        h: usize,
    ) -> bool {
        let escape = pressed.contains(&KeyCode::Escape);
        let ui = menu_ui_scale(w);
        let was_open = self.menu_state != MenuState::Closed;
        if !was_open && !escape {
            return false;
        }

        if escape {
            self.menu_state = match self.menu_state {
                MenuState::Closed => MenuState::Main { selected: 0 },
                MenuState::Main { .. } => MenuState::Closed,
                MenuState::Controls => MenuState::Main { selected: 1 },
                MenuState::Options { .. } => MenuState::Main { selected: 2 },
            };
        }

        if let MenuState::Main { mut selected } = self.menu_state {
            let layout = menu_layout(w, h, MenuView::Main, ui);
            if pressed.contains(&KeyCode::ArrowUp) {
                selected = (selected + layout.buttons.len() - 1) % layout.buttons.len();
            }
            if pressed.contains(&KeyCode::ArrowDown) {
                selected = (selected + 1) % layout.buttons.len();
            }
            if let Some((x, y)) = mouse_pos {
                if let Some(index) = layout
                    .buttons
                    .iter()
                    .position(|&rect| point_in_rect(x, y, rect))
                {
                    selected = index;
                }
            }
            let clicked = click.then(|| {
                mouse_pos.and_then(|(x, y)| {
                    layout
                        .buttons
                        .iter()
                        .position(|&rect| point_in_rect(x, y, rect))
                })
            });
            let activate = clicked.flatten().or_else(|| {
                (pressed.contains(&KeyCode::Enter) || pressed.contains(&KeyCode::NumpadEnter))
                    .then_some(selected)
            });
            self.menu_state = match activate {
                Some(0) => MenuState::Closed,
                Some(1) => MenuState::Controls,
                Some(2) => MenuState::Options {
                    selected: render_scale_index(self.render_scale),
                },
                _ => MenuState::Main { selected },
            };
        } else if self.menu_state == MenuState::Controls {
            let layout = menu_layout(w, h, MenuView::Controls, ui);
            let clicked_back =
                click && mouse_pos.is_some_and(|(x, y)| point_in_rect(x, y, layout.buttons[0]));
            if clicked_back
                || pressed.contains(&KeyCode::Enter)
                || pressed.contains(&KeyCode::NumpadEnter)
            {
                self.menu_state = MenuState::Main { selected: 1 };
            }
        } else if let MenuState::Options { mut selected } = self.menu_state {
            let layout = menu_layout(w, h, MenuView::Options, ui);
            if pressed.contains(&KeyCode::ArrowUp) {
                selected = (selected + layout.buttons.len() - 1) % layout.buttons.len();
            }
            if pressed.contains(&KeyCode::ArrowDown) {
                selected = (selected + 1) % layout.buttons.len();
            }
            if let Some((x, y)) = mouse_pos {
                if let Some(index) = layout
                    .buttons
                    .iter()
                    .position(|&rect| point_in_rect(x, y, rect))
                {
                    selected = index;
                }
            }
            let clicked = click.then(|| {
                mouse_pos.and_then(|(x, y)| {
                    layout
                        .buttons
                        .iter()
                        .position(|&rect| point_in_rect(x, y, rect))
                })
            });
            let activate = clicked.flatten().or_else(|| {
                (pressed.contains(&KeyCode::Enter) || pressed.contains(&KeyCode::NumpadEnter))
                    .then_some(selected)
            });
            match activate {
                Some(index @ 0..=2) => {
                    let scale = RenderScale::from_index(index);
                    if self.render_scale != scale {
                        self.render_scale = scale;
                        if let Err(error) = save_render_scale(scale) {
                            eprintln!("failed to save render scale: {error}");
                        }
                    }
                    self.menu_state = MenuState::Options { selected: index };
                }
                Some(3) => self.menu_state = MenuState::Main { selected: 2 },
                _ => self.menu_state = MenuState::Options { selected },
            }
        }

        self.grabbed = None;
        self.previous_mouse = None;
        true
    }

    fn draw_menu_frame(&mut self, w: usize, h: usize) {
        let overlay_spec = match self.menu_state {
            MenuState::Closed => None,
            MenuState::Main { selected } => Some((MenuView::Main, selected)),
            MenuState::Controls => Some((MenuView::Controls, 0)),
            MenuState::Options { selected } => Some((MenuView::Options, selected)),
        };
        let scene_origin = self.scene_origin;
        let overlay = overlay_spec.map(|(view, selected)| {
            let ui = menu_ui_scale(w);
            // the buffer holds just the panel; the GPU places it on the output
            let panel = menu_layout(w, h, view, ui).panel;
            let (pw, ph) = (panel.2, panel.3);
            self.overlay_pixels.resize(pw * ph, 0);
            let layout = self.scene.draw_menu(
                &mut self.overlay_pixels,
                pw,
                ph,
                view,
                selected,
                self.size,
                self.render_scale.percent(),
                (w, h),
                ui,
            );
            Overlay {
                pixels: &self.overlay_pixels,
                stride: pw,
                rect: (0, 0, pw, ph),
                dest: (
                    layout.panel.0 + scene_origin.0,
                    layout.panel.1 + scene_origin.1,
                ),
            }
        });
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.render(&FrameInput {
                circles: &self.circles,
                ambient: self.ambient,
                overlay,
                scale_factor: self.scale_factor * self.render_scale.factor(),
            });
            startup_finished();
        }
    }
}

/// (operating system with version, total memory in bytes or 0 if unknown)
#[cfg(not(target_os = "ios"))]
fn system_info() -> (String, u64) {
    let mut system = System::new();
    system.refresh_memory();

    let os_name = normalize_os_name(
        System::name().unwrap_or_else(|| match std::env::consts::OS {
            "macos" => "macOS".to_owned(),
            "windows" => "Windows".to_owned(),
            other => other.to_owned(),
        }),
    );
    let operating_system = match System::os_version().filter(|version| !version.is_empty()) {
        Some(version) => format!("{os_name} {version}"),
        None => os_name,
    };
    (operating_system, system.total_memory())
}

/// iOS: sysinfo doesn't build here, and the panel only needs a label.
#[cfg(target_os = "ios")]
fn system_info() -> (String, u64) {
    ("iOS".to_owned(), 0)
}

fn collect_fps_metadata(gpu_name: &str) -> FpsMetadata {
    let (operating_system, total_memory) = system_info();
    let architecture = match std::env::consts::ARCH {
        "aarch64" => "ARM64",
        "x86_64" => "x86_64",
        "x86" => "x86",
        "arm" => "ARM",
        other => other,
    };
    let total_memory_mb =
        (total_memory > 0).then(|| total_memory.saturating_add(512 * 1024) / (1024 * 1024));

    FpsMetadata {
        operating_system: format!("{operating_system} {architecture}"),
        gpu: if gpu_name.is_empty() {
            "Unknown GPU".to_owned()
        } else {
            gpu_name.to_owned()
        },
        total_memory_mb,
    }
}

fn window_icon() -> Icon {
    let image = image::load_from_memory_with_format(
        include_bytes!("../assets/icon.png"),
        image::ImageFormat::Png,
    )
    .expect("embedded app icon must decode")
    .to_rgba8();
    let image = image::imageops::resize(&image, 64, 64, image::imageops::FilterType::Lanczos3);
    Icon::from_rgba(image.into_raw(), 64, 64).expect("embedded app icon must be valid")
}

/// App-private data directory, set once by `android_main` (the executable's own folder
/// is read-only on Android).
#[cfg(target_os = "android")]
static ANDROID_DATA_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(target_os = "android")]
fn config_file_path() -> io::Result<PathBuf> {
    ANDROID_DATA_DIR
        .get()
        .map(|directory| directory.join("boiby.conf"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no app data directory"))
}

/// iOS: the app bundle is read-only, so the config lives in the app's Documents folder.
#[cfg(target_os = "ios")]
fn config_file_path() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no HOME directory"))?;
    Ok(PathBuf::from(home).join("Documents").join("boiby.conf"))
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn config_file_path() -> io::Result<PathBuf> {
    let executable = std::env::current_exe()?;
    let executable_directory = executable
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "executable has no parent"))?;
    #[cfg(target_os = "macos")]
    let directory = executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .and_then(|app_bundle| app_bundle.parent())
        .unwrap_or(executable_directory);
    #[cfg(not(target_os = "macos"))]
    let directory = executable_directory;
    Ok(directory.join("boiby.conf"))
}

/// Marker file next to the config file (iOS: the app's Documents folder).
#[cfg(target_os = "ios")]
fn ios_state_file(name: &str) -> Option<PathBuf> {
    let mut path = config_file_path().ok()?;
    path.set_file_name(name);
    Some(path)
}

/// Writes any panic to `Documents/boiby-crash.log` (readable in the Files app), since a
/// release build aborts on panic and iOS shows nothing.
#[cfg(target_os = "ios")]
fn install_panic_log() {
    std::panic::set_hook(Box::new(|info| {
        let message = format!("{info}\n");
        eprintln!("panic: {message}");
        if let Some(path) = ios_state_file("boiby-crash.log") {
            let _ = fs::write(path, message);
        }
    }));
}

/// Called right before the GPU is set up. If the previous start never got as far as drawing
/// a frame, it crashed, so HDR (the riskiest part of the start-up) is switched off for good
/// by creating `Documents/boiby-no-hdr`; delete that file to try HDR again.
/// Returns whether HDR must stay off.
#[cfg(target_os = "ios")]
fn startup_begin() -> bool {
    let (Some(starting), Some(no_hdr)) = (
        ios_state_file("boiby-starting"),
        ios_state_file("boiby-no-hdr"),
    ) else {
        return false;
    };
    if starting.exists() {
        let _ = fs::write(&no_hdr, "the last start crashed, so HDR is off; delete this file to retry\n");
    }
    let _ = fs::write(&starting, "1");
    no_hdr.exists()
}

/// Called after a frame was drawn: the start-up worked.
#[cfg(target_os = "ios")]
fn startup_finished() {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
        if let Some(starting) = ios_state_file("boiby-starting") {
            let _ = fs::remove_file(starting);
        }
    }
}

#[cfg(not(target_os = "ios"))]
fn startup_begin() -> bool {
    false
}

#[cfg(not(target_os = "ios"))]
fn startup_finished() {}

fn load_render_scale() -> RenderScale {
    let path = match config_file_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("failed to locate render scale config: {error}");
            return RenderScale::Full;
        }
    };
    match fs::read_to_string(&path) {
        Ok(contents) => match RenderScale::from_config(&contents) {
            Some(scale) => scale,
            None => {
                eprintln!("invalid render scale in {}: using 100%", path.display());
                RenderScale::Full
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => RenderScale::Full,
        Err(error) => {
            eprintln!(
                "failed to read render scale config {}: {error}",
                path.display()
            );
            RenderScale::Full
        }
    }
}

fn save_render_scale(scale: RenderScale) -> io::Result<()> {
    fs::write(config_file_path()?, format!("{}%\n", scale.percent()))
}

fn render_scale_index(scale: RenderScale) -> usize {
    match scale {
        RenderScale::Half => 0,
        RenderScale::ThreeQuarters => 1,
        RenderScale::Full => 2,
    }
}

#[cfg_attr(target_os = "ios", allow(dead_code))]
fn normalize_os_name(os_name: String) -> String {
    if os_name == "Darwin" {
        "macOS/Darwin".to_owned()
    } else {
        os_name
    }
}

fn point_in_rect(x: f32, y: f32, rect: (usize, usize, usize, usize)) -> bool {
    x >= rect.0 as f32
        && y >= rect.1 as f32
        && x < rect.0.saturating_add(rect.2) as f32
        && y < rect.1.saturating_add(rect.3) as f32
}

#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn square_resize_side(current: (usize, usize), previous: (usize, usize)) -> usize {
    if current.0.abs_diff(previous.0) >= current.1.abs_diff(previous.1) {
        current.0
    } else {
        current.1
    }
}

fn record_movements(
    history: &mut VecDeque<(Instant, usize)>,
    total: &mut usize,
    now: Instant,
    count: usize,
) {
    if count > 0 {
        history.push_back((now, count));
        *total = total.saturating_add(count);
    }
    while history
        .front()
        .is_some_and(|(at, _)| now.duration_since(*at) > Duration::from_secs(1))
    {
        if let Some((_, expired_count)) = history.pop_front() {
            *total = total.saturating_sub(expired_count);
        }
    }
}

fn circle_at(circles: &[Circle], x: f32, y: f32) -> Option<usize> {
    circles.iter().enumerate().rev().find_map(|(i, circle)| {
        let dx = x - circle.x;
        let dy = y - circle.y;
        // tiny lights get a more forgiving grab area
        let hit_radius = circle.radius + 0.5 + if circle.emissive { 6.0 } else { 0.0 };
        (dx * dx + dy * dy <= hit_radius * hit_radius).then_some(i)
    })
}

fn image_contains(x: f32, y: f32, w: usize, h: usize) -> bool {
    let side = w.min(h) as f32;
    let x0 = (w as f32 - side) / 2.0;
    let y0 = (h as f32 - side) / 2.0;
    x >= x0 && x < x0 + side && y >= y0 && y < y0 + side
}

fn click_should_meow(circles: &[Circle], x: f32, y: f32, w: usize, h: usize) -> bool {
    image_contains(x, y, w, h) && circle_at(circles, x, y).is_none()
}

fn spawn_position(
    mouse_pos: Option<(f32, f32)>,
    circles: &[Circle],
    w: f32,
    h: f32,
    radius: f32,
) -> (f32, f32) {
    let (x, y) = mouse_pos.unwrap_or((w / 2.0, radius));
    let y = circle_at(circles, x, y).map_or(y, |i| {
        let circle = &circles[i];
        let spacing = circle.radius + radius;
        if circle.y < h / 2.0 {
            circle.y + spacing
        } else {
            circle.y - spacing
        }
    });
    (
        x.clamp(radius, (w - radius).max(radius)),
        y.clamp(radius, (h - radius).max(radius)),
    )
}

fn spawn_circles(
    circles: &mut Vec<Circle>,
    mouse_pos: Option<(f32, f32)>,
    w: f32,
    h: f32,
    count: usize,
    lights: bool,
) {
    let anchor_y = mouse_pos
        .and_then(|(x, y)| circle_at(circles, x, y).map(|i| circles[i].y))
        .or_else(|| mouse_pos.map(|(_, y)| y))
        .unwrap_or(0.0);
    let direction = if anchor_y < h / 2.0 { 1.0 } else { -1.0 };
    let mut previous = None;

    for _ in 0..count {
        let radius = if lights {
            LIGHT_RADIUS
        } else {
            fastrand::f32() * 14.0 + 18.0
        };
        let (x, y) = previous.map_or_else(
            || spawn_position(mouse_pos, circles, w, h, radius),
            |(previous_x, previous_y, previous_radius): (f32, f32, f32)| {
                (
                    previous_x.clamp(radius, (w - radius).max(radius)),
                    (previous_y + direction * (previous_radius + radius))
                        .clamp(radius, (h - radius).max(radius)),
                )
            },
        );
        circles.push(if lights {
            Circle::light(x, y, light::random_light_color())
        } else {
            let color = ((fastrand::u8(64..=255) as u32) << 16)
                | ((fastrand::u8(64..=255) as u32) << 8)
                | fastrand::u8(64..=255) as u32;
            Circle::new(x, y, radius, color)
        });
        previous = Some((x, y, radius));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app() -> App {
        App {
            scene: Scene::new(),
            meows: None,
            lighting: Lighting::new(),
            window: None,
            gpu: None,
            fps_metadata: None,
            scale_factor: 1.0,
            render_scale: RenderScale::Full,
            ambient: 1.0,
            size: (720, 720),
            window_size: (720, 720),
            scene_origin: (0, 0),
            render_size: (720, 720),
            controls_visible: false,
            touch_id: None,
            bar_pressed: None,
            bar_lit_until: Instant::now(),
            nine: false,
            bar_pixels: Vec::new(),
            bar_shown: None,
            focused: true,
            input: Input::default(),
            mouse_pos: None,
            circles: Vec::new(),
            world: World::default(),
            grabbed: None,
            grab_offset: (0.0, 0.0),
            previous_mouse: None,
            show_fps: false,
            menu_state: MenuState::Closed,
            last_frame: Instant::now(),
            overlay_pixels: Vec::new(),
            movement_history: VecDeque::new(),
            movements_last_second: 0,
        }
    }

    #[test]
    fn darwin_is_labeled_as_macos() {
        assert_eq!(normalize_os_name("Darwin".to_owned()), "macOS/Darwin");
        assert_eq!(normalize_os_name("Linux".to_owned()), "Linux");
    }

    #[test]
    fn escape_menu_opens_controls_and_returns_to_the_app() {
        let mut app = test_app();
        assert!(app.handle_menu_input(&[KeyCode::Escape], false, None, 720, 720));
        assert_eq!(app.menu_state, MenuState::Main { selected: 0 });

        assert!(app.handle_menu_input(&[KeyCode::ArrowDown], false, None, 720, 720));
        assert_eq!(app.menu_state, MenuState::Main { selected: 1 });
        assert!(app.handle_menu_input(&[KeyCode::Enter], false, None, 720, 720));
        assert_eq!(app.menu_state, MenuState::Controls);

        assert!(app.handle_menu_input(&[KeyCode::Escape], false, None, 720, 720));
        assert_eq!(app.menu_state, MenuState::Main { selected: 1 });
        assert!(app.handle_menu_input(&[KeyCode::Escape], false, None, 720, 720));
        assert_eq!(app.menu_state, MenuState::Closed);
    }

    #[test]
    fn window_resize_keeps_the_axis_the_user_changed() {
        assert_eq!(square_resize_side((800, 720), (720, 720)), 800);
        assert_eq!(square_resize_side((720, 800), (720, 720)), 800);
        assert_eq!(square_resize_side((680, 720), (720, 720)), 680);
    }

    #[test]
    fn movement_count_expires_samples_older_than_one_second() {
        let now = Instant::now();
        let mut history = VecDeque::new();
        let mut count = 0;
        record_movements(&mut history, &mut count, now - Duration::from_secs(2), 3);
        record_movements(&mut history, &mut count, now, 2);
        assert_eq!(count, 2);

        record_movements(&mut history, &mut count, now + Duration::from_secs(2), 1);
        assert_eq!(count, 1);
    }

    #[test]
    fn spawning_avoids_circles_on_the_side_toward_the_window_center() {
        let circles = [
            Circle::new(50.0, 20.0, 10.0, 0),
            Circle::new(50.0, 80.0, 10.0, 0),
        ];
        assert_eq!(
            spawn_position(Some((50.0, 20.0)), &circles, 100.0, 100.0, 5.0),
            (50.0, 35.0)
        );
        assert_eq!(
            spawn_position(Some((50.0, 80.0)), &circles, 100.0, 100.0, 5.0),
            (50.0, 65.0)
        );
    }

    #[test]
    fn spawning_nine_circles_places_them_without_initial_overlap() {
        let mut circles = Vec::new();
        spawn_circles(&mut circles, Some((250.0, 30.0)), 500.0, 800.0, 9, false);

        assert_eq!(circles.len(), 9);
        for i in 0..circles.len() {
            for j in i + 1..circles.len() {
                let dx = circles[j].x - circles[i].x;
                let dy = circles[j].y - circles[i].y;
                let min_distance = circles[i].radius + circles[j].radius;
                assert!(
                    dx * dx + dy * dy >= (min_distance - 0.01).powi(2),
                    "circles {i} and {j} overlap"
                );
            }
        }
    }

    #[test]
    fn spawning_lights_makes_tiny_emissive_circles() {
        let mut circles = Vec::new();
        spawn_circles(&mut circles, Some((250.0, 30.0)), 500.0, 800.0, 9, true);
        assert_eq!(circles.len(), 9);
        assert!(circles
            .iter()
            .all(|c| c.emissive && c.radius == LIGHT_RADIUS));
    }

    #[test]
    fn meow_click_requires_uncovered_image() {
        let circles = [Circle::new(50.0, 50.0, 10.0, 0)];
        assert!(click_should_meow(&[], 50.0, 50.0, 100, 100));
        assert!(!click_should_meow(&circles, 50.0, 50.0, 100, 100));
        assert!(!click_should_meow(&circles, 60.4, 50.0, 100, 100));
        assert!(!click_should_meow(&[], 5.0, 50.0, 100, 50));
    }
}
