//! Slow CPU implementation of the renderer, used only by the tests.
//!
//! It is the original software renderer (circle rasteriser + ray-traced
//! lighting) and acts as an oracle: the GPU shader must produce the same
//! pixels.

use crate::light::*;
use crate::physics::Circle;

/// Render a whole frame (background, circles, lighting, light bodies) on the CPU.
pub fn render(
    background: &[u32],
    w: usize,
    h: usize,
    circles: &[Circle],
    ambient: f32,
) -> Vec<u32> {
    let mut frame = background.to_vec();
    for c in circles.iter().filter(|c| !c.emissive) {
        draw_circle(&mut frame, w, h, c);
    }
    light(&mut frame, w, h, circles, ambient);
    for c in circles.iter().filter(|c| c.emissive) {
        draw_circle(&mut frame, w, h, c);
    }
    frame
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn decode(c: u32, shift: u32) -> f32 {
    srgb_to_linear((c >> shift & 0xFF) as f32 / 255.0)
}

fn encode(v: f32) -> u32 {
    (linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0 + 0.5) as u32
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

struct Occluder {
    x: f32,
    y: f32,
    r: f32,
}

fn light(frame: &mut [u32], w: usize, h: usize, circles: &[Circle], ambient: f32) {
    let lights: Vec<&Circle> = circles.iter().filter(|c| c.emissive).collect();
    if lights.is_empty() && ambient >= 1.0 {
        return;
    }
    let blockers: Vec<Occluder> = circles
        .iter()
        .filter(|c| !c.emissive)
        .map(|c| Occluder {
            x: c.x,
            y: c.y,
            r: c.radius,
        })
        .collect();
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut e = [0.0f32; 3];
            let mut g = [0.0f32; 3];
            for l in &lights {
                if let Some((ee, gg)) = trace(l.x, l.y, &blockers, px, py) {
                    let rgb = [decode(l.color, 16), decode(l.color, 8), decode(l.color, 0)];
                    for i in 0..3 {
                        e[i] += rgb[i] * ee;
                        g[i] += rgb[i] * gg;
                    }
                }
            }
            let p = &mut frame[y * w + x];
            let albedo = [decode(*p, 16), decode(*p, 8), decode(*p, 0)];
            let mut c = [0.0f32; 3];
            for i in 0..3 {
                c[i] = albedo[i] * (ambient + e[i]) + g[i];
            }
            let m = c[0].max(c[1]).max(c[2]);
            if m > 1.0 {
                let inv = 1.0 / m;
                let t = 0.75 * (1.0 - inv);
                for v in &mut c {
                    let n = *v * inv;
                    *v = n + (1.0 - n) * t;
                }
            }
            *p = encode(c[0]) << 16 | encode(c[1]) << 8 | encode(c[2]);
        }
    }
}

/// Trace one shadow ray from pixel centre to the light at (`lx`,`ly`).
/// Returns (surface irradiance, glow), already multiplied by visibility.
fn trace(lx: f32, ly: f32, blockers: &[Occluder], px: f32, py: f32) -> Option<(f32, f32)> {
    let dx = lx - px;
    let dy = ly - py;
    let d2 = dx * dx + dy * dy;
    let range2 = RANGE * RANGE;
    if d2 >= range2 {
        return None;
    }
    let d = d2.sqrt();
    let (ux, uy) = if d > 1e-4 {
        (dx / d, dy / d)
    } else {
        (0.0, 0.0)
    };

    let mut visibility = 1.0f32;
    let mut dome: Option<(f32, f32)> = None;
    for o in blockers {
        let cx = o.x - px;
        let cy = o.y - py;
        if cx * cx + cy * cy < o.r * o.r {
            dome = Some((-cx / o.r, -cy / o.r));
            continue;
        }
        let t = cx * ux + cy * uy;
        if t <= 0.0 {
            continue;
        }
        let tc = t.min(d);
        let qx = cx - ux * tc;
        let qy = cy - uy * tc;
        let dist2 = qx * qx + qy * qy;
        let reach = o.r + SOFT_RADIUS + AA_RADIUS;
        if dist2 >= reach * reach {
            continue;
        }
        let soft = (SOFT_RADIUS * tc / d).hypot(AA_RADIUS);
        visibility *= smoothstep(o.r - soft, o.r + soft, dist2.sqrt());
        if visibility < 1e-3 {
            return None;
        }
    }

    let inv_d3 = 1.0 / (d2 + HEIGHT * HEIGHT).sqrt();
    let cos = match dome {
        None => HEIGHT * inv_d3,
        Some((nx, ny)) => {
            let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
            ((nx * dx + ny * dy + nz * HEIGHT) * inv_d3).max(0.0)
        }
    };
    let a = d2 / range2;
    let window = (1.0 - a * a).max(0.0).powi(2);
    let e = INTENSITY * cos * inv_d3 * inv_d3 * window * visibility;
    let facing = if dome.is_some() { cos } else { 1.0 };
    let g = GLOW_STRENGTH / (1.0 + d2 / (GLOW_RADIUS * GLOW_RADIUS)) * window * visibility * facing;
    Some((e, g))
}

fn draw_circle(frame: &mut [u32], w: usize, h: usize, circle: &Circle) {
    if w == 0 || h == 0 {
        return;
    }
    let radius = circle.radius;
    let outer_radius = radius + 0.5;
    let inner_radius = (radius - 0.5).max(0.0);
    let y0 = ((circle.y - outer_radius - 0.5).ceil() as isize).max(0);
    let y1 = ((circle.y + outer_radius - 0.5).floor() as isize).min(h as isize - 1);
    if y0 > y1 {
        return;
    }

    for y in y0..=y1 {
        let dy = y as f32 + 0.5 - circle.y;
        if dy.abs() > outer_radius {
            continue;
        }
        let outer_half_width = (outer_radius * outer_radius - dy * dy).sqrt();
        let outer_left = ((circle.x - outer_half_width - 0.5).ceil() as isize).max(0);
        let outer_right =
            ((circle.x + outer_half_width - 0.5).floor() as isize).min(w as isize - 1);
        if outer_left > outer_right {
            continue;
        }

        let row_start = y as usize * w;
        if dy.abs() <= inner_radius {
            let inner_half_width = (inner_radius * inner_radius - dy * dy).sqrt();
            let inner_left = ((circle.x - inner_half_width - 0.5).ceil() as isize).max(outer_left);
            let inner_right =
                ((circle.x + inner_half_width - 0.5).floor() as isize).min(outer_right);
            if inner_left <= inner_right {
                frame[row_start + inner_left as usize..=row_start + inner_right as usize]
                    .fill(circle.color);
                draw_circle_edge(frame, w, circle, y, outer_left, inner_left - 1);
                draw_circle_edge(frame, w, circle, y, inner_right + 1, outer_right);
                continue;
            }
        }
        draw_circle_edge(frame, w, circle, y, outer_left, outer_right);
    }
}

fn draw_circle_edge(frame: &mut [u32], w: usize, circle: &Circle, y: isize, x0: isize, x1: isize) {
    for x in x0..=x1 {
        let dx = x as f32 + 0.5 - circle.x;
        let dy = y as f32 + 0.5 - circle.y;
        let distance = (dx * dx + dy * dy).sqrt();
        let coverage = (circle.radius + 0.5 - distance).clamp(0.0, 1.0);
        if coverage > 0.0 {
            let pixel = &mut frame[y as usize * w + x as usize];
            *pixel = blend_pixel(*pixel, circle.color, coverage);
        }
    }
}

fn blend_pixel(background: u32, foreground: u32, coverage: f32) -> u32 {
    let blend_channel = |shift| {
        let background = ((background >> shift) & 0xFFu32) as f32;
        let foreground = ((foreground >> shift) & 0xFFu32) as f32;
        (background + (foreground - background) * coverage).round() as u32
    };
    (blend_channel(16) << 16) | (blend_channel(8) << 8) | blend_channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::testing::render_offscreen;
    use crate::gpu::FrameInput;

    const GREY: u32 = 0x808080;
    const AMBIENT: f32 = 0.16;

    fn lum(p: u32) -> u32 {
        (p >> 16 & 0xFF) + (p >> 8 & 0xFF) + (p & 0xFF)
    }

    fn light_at(x: f32, y: f32) -> Circle {
        Circle::light(x, y, 0xFFFFFF)
    }

    /// Render on the GPU over a flat grey background; `None` if there is no GPU here.
    fn gpu(w: usize, h: usize, circles: &[Circle], ambient: f32) -> Option<Vec<u32>> {
        render_offscreen(
            w,
            h,
            &vec![GREY; w * h],
            &FrameInput {
                circles,
                ambient,
                overlay: None,
                scale_factor: 1.0,
            },
        )
    }

    #[test]
    fn drawing_a_circle_paints_pixels() {
        let mut frame = vec![0; 25];
        let circle = Circle {
            x: 2.5,
            y: 2.5,
            vx: 0.0,
            vy: 0.0,
            angular_velocity: 0.0,
            radius: 1.0,
            color: 0x123456,
            emissive: false,
        };
        draw_circle(&mut frame, 5, 5, &circle);
        assert_eq!(frame[2 * 5 + 2], 0x123456);
        assert_eq!(frame[2 * 5 + 3], 0x091A2B);
        assert_eq!(frame[0], 0);
    }

    /// The GPU shader must reproduce the reference renderer.
    #[test]
    fn gpu_matches_the_cpu_reference() {
        let (w, h) = (320usize, 240usize);
        let circles = [
            Circle::new(90.0, 190.0, 24.0, 0xE05050),
            Circle::new(150.0, 200.0, 18.0, 0x50A0E0),
            Circle::new(240.0, 170.0, 30.0, 0xE0D050),
            Circle::new(180.0, 90.0, 22.0, 0x50E0A0),
            Circle::light(40.0, 160.0, 0xFF3060),
            Circle::light(200.0, 150.0, 0x40FFB0),
            Circle::light(160.0, 40.0, 0xFFC040),
        ];
        let background: Vec<u32> = (0..w * h)
            .map(|i| 0x203040 + ((i % w) as u32 * 0x000300))
            .collect();
        let expected = render(&background, w, h, &circles, AMBIENT);
        let Some(actual) = render_offscreen(
            w,
            h,
            &background,
            &FrameInput {
                circles: &circles,
                ambient: AMBIENT,
                overlay: None,
                scale_factor: 1.0,
            },
        ) else {
            return;
        };
        let mut worst = 0;
        let mut total = 0u64;
        for (a, e) in actual.iter().zip(&expected) {
            for shift in [16, 8, 0] {
                let d = ((a >> shift & 0xFF) as i32 - (e >> shift & 0xFF) as i32).unsigned_abs();
                worst = worst.max(d);
                total += d as u64;
            }
        }

        let mean = total as f64 / (w * h * 3) as f64;
        eprintln!("gpu vs cpu: worst channel difference {worst}, mean {mean:.4}");
        assert!(worst <= 8, "worst channel difference {worst}");
        assert!(mean < 0.25, "mean channel difference {mean}");
    }

    #[test]
    fn gpu_scales_logical_circle_coordinates_for_high_dpi() {
        let circle = Circle::new(50.0, 50.0, 10.0, 0xFF0000);
        let Some(frame) = render_offscreen(
            200,
            200,
            &vec![GREY; 200 * 200],
            &FrameInput {
                circles: &[circle],
                ambient: 1.0,
                overlay: None,
                scale_factor: 2.0,
            },
        ) else {
            return;
        };

        assert_eq!(frame[100 * 200 + 100], 0xFF0000);
        assert_eq!(frame[50 * 200 + 50], GREY);
    }

    #[test]
    fn no_lights_and_full_ambient_leaves_the_scene_untouched() {
        let circles = [Circle::new(30.0, 30.0, 8.0, 0xFF0000)];
        let Some(frame) = gpu(64, 64, &circles, 1.0) else {
            return;
        };
        assert_eq!(frame[0], GREY);
        assert_eq!(frame[30 * 64 + 30], 0xFF0000);
    }

    #[test]
    fn light_fades_with_distance() {
        let Some(frame) = gpu(400, 40, &[light_at(10.0, 20.0)], AMBIENT) else {
            return;
        };
        let at = |x: usize| lum(frame[20 * 400 + x]);
        assert!(at(30) > at(100) && at(100) > at(200) && at(200) >= at(300));
        assert_eq!(
            frame[20 * 400 + 399],
            lum_grey_ambient(),
            "out of range: ambient only"
        );
    }

    fn lum_grey_ambient() -> u32 {
        let v = encode(srgb_to_linear(0.5) * AMBIENT);
        v << 16 | v << 8 | v
    }

    #[test]
    fn circle_casts_a_shadow() {
        let circles = [
            light_at(100.0, 100.0),
            Circle::new(150.0, 100.0, 15.0, 0x808080),
        ];
        let Some(frame) = gpu(300, 200, &circles, AMBIENT) else {
            return;
        };
        let behind = frame[100 * 300 + 199]; // d = 99.5, behind the blocker
        let mirror = frame[100 * 300]; // d = 99.5, unobstructed
        assert!(
            lum(mirror) > lum(behind) + 60,
            "mirror {mirror:06x} behind {behind:06x}"
        );
        assert_eq!(
            behind,
            lum_grey_ambient(),
            "umbra should show only ambient light"
        );
    }

    #[test]
    fn shadow_edges_are_smooth_not_hard() {
        let circles = [
            light_at(100.0, 100.0),
            Circle::new(150.0, 100.0, 15.0, 0x808080),
        ];
        let Some(frame) = gpu(300, 200, &circles, AMBIENT) else {
            return;
        };
        let column: Vec<i32> = (20..=100)
            .map(|y| lum(frame[y * 300 + 230]) as i32)
            .collect();
        let contrast = column[0] - column[column.len() - 1];
        let max_step = column
            .windows(2)
            .map(|p| (p[0] - p[1]).abs())
            .max()
            .unwrap();
        assert!(contrast > 50, "contrast {contrast}");
        assert!(
            max_step * 10 < contrast * 6,
            "edge is too hard: step {max_step} of {contrast}"
        );
    }

    #[test]
    fn lights_do_not_block_each_other() {
        let Some(a) = gpu(300, 40, &[light_at(20.0, 20.0)], AMBIENT) else {
            return;
        };
        let Some(b) = gpu(
            300,
            40,
            &[light_at(20.0, 20.0), light_at(100.0, 20.0)],
            AMBIENT,
        ) else {
            return;
        };
        assert!(lum(b[20 * 300 + 150]) >= lum(a[20 * 300 + 150]));
    }

    #[test]
    fn circle_is_lit_on_the_side_facing_the_light() {
        let circles = [
            light_at(100.0, 100.0),
            Circle::new(160.0, 100.0, 25.0, 0x808080),
        ];
        let Some(frame) = gpu(300, 200, &circles, AMBIENT) else {
            return;
        };
        let near = lum(frame[100 * 300 + 140]); // facing the light
        let far = lum(frame[100 * 300 + 180]); // facing away
        assert!(near > far + 40, "near {near} far {far}");
    }

    #[test]
    fn colour_of_the_light_tints_the_scene() {
        let Some(frame) = gpu(120, 40, &[Circle::light(30.0, 20.0, 0xFF0000)], AMBIENT) else {
            return;
        };
        let p = frame[20 * 120 + 60];
        assert!((p >> 16 & 0xFF) > (p >> 8 & 0xFF) + 20 && (p >> 16 & 0xFF) > (p & 0xFF) + 20);
    }

    #[test]
    fn light_bodies_are_drawn_in_their_own_colour() {
        let Some(frame) = gpu(60, 60, &[Circle::light(30.5, 30.5, 0x40FFB0)], AMBIENT) else {
            return;
        };
        assert_eq!(frame[30 * 60 + 30], 0x40FFB0);
    }

    #[test]
    fn many_circles_grow_the_buffers() {
        let circles: Vec<Circle> = (0..700)
            .map(|i| {
                Circle::new(
                    10.0 + (i % 70) as f32 * 4.0,
                    10.0 + (i / 70) as f32 * 4.0,
                    1.5,
                    0xFFFFFF,
                )
            })
            .chain([light_at(150.0, 50.0)])
            .collect();
        let Some(frame) = gpu(300, 100, &circles, AMBIENT) else {
            return;
        };
        assert_eq!(frame.len(), 300 * 100);
    }

    #[test]
    fn fps_panel_is_composited() {
        let (w, h) = (100usize, 60usize);
        let mut pixels = vec![0u32; 80 * 20];
        for p in &mut pixels {
            *p = 0x1F4D0F;
        }
        let overlay = crate::gpu::Overlay {
            pixels: &pixels,
            stride: 80,
            rect: (8, 8, 40, 10),
            dest: (8, 8),
        };
        let Some(frame) = render_offscreen(
            w,
            h,
            &vec![GREY; w * h],
            &FrameInput {
                circles: &[],
                ambient: 1.0,
                overlay: Some(overlay),
                scale_factor: 1.0,
            },
        ) else {
            return;
        };
        assert_eq!(frame[10 * w + 10], 0x1F4D0F);
        assert_eq!(frame[5 * w + 5], GREY);
        assert_eq!(frame[30 * w + 60], GREY);
    }
}
