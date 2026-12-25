//! Small, fast 2D circle physics: fixed timestep, uniform-grid broadphase,
//! and a sequential-impulse solver (normal + Coulomb friction + spin).

pub const GRAVITY: f32 = 1200.0;
const STEP: f32 = 1.0 / 120.0; // fixed physics step
const MAX_STEPS_PER_FRAME: u32 = 8; // never spiral: drop time instead
const ITERATIONS: usize = 10;
const MARGIN: f32 = 4.0; // speculative contact distance
const SLOP: f32 = 0.05;
const BAUMGARTE: f32 = 0.2;
const MAX_PUSH_SPEED: f32 = 300.0;
const FRICTION: f32 = 0.08;
const WALL_RESTITUTION: f32 = 0.75;
const CIRCLE_RESTITUTION: f32 = 0.35;
const BOUNCE_THRESHOLD: f32 = 80.0;

pub struct Circle {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub angular_velocity: f32,
    pub radius: f32,
    pub color: u32,
    /// Emits light instead of blocking it.
    pub emissive: bool,
}

impl Circle {
    pub fn new(x: f32, y: f32, radius: f32, color: u32) -> Self {
        Self {
            x,
            y,
            vx: 0.0,
            vy: 0.0,
            angular_velocity: 0.0,
            radius,
            color,
            emissive: false,
        }
    }

    /// A tiny light source; it is a normal physics body but glows rather than casts shadows.
    pub fn light(x: f32, y: f32, color: u32) -> Self {
        Self {
            emissive: true,
            ..Self::new(x, y, crate::light::LIGHT_RADIUS, color)
        }
    }
}

struct Contact {
    a: usize,
    b: usize, // usize::MAX = static wall
    nx: f32,  // normal, from a towards b
    ny: f32,
    target: f32, // desired normal velocity
    jn: f32,
    jt: f32,
}

#[derive(Default)]
pub struct World {
    accumulator: f32,
    contacts: Vec<Contact>,
    head: Vec<i32>,
    next: Vec<i32>,
    inv_mass: Vec<f32>,
    /// Impacts (fast contacts) seen during the last `update` call.
    pub events: usize,
}

const WALL: usize = usize::MAX;

impl World {
    /// Advance by `dt` real seconds using fixed steps.
    pub fn update(
        &mut self,
        circles: &mut [Circle],
        grabbed: Option<(usize, f32, f32)>, // (index, target x, target y)
        w: f32,
        h: f32,
        dt: f32,
    ) {
        self.events = 0;
        if circles.is_empty() {
            self.accumulator = 0.0;
            return;
        }
        self.accumulator += dt.clamp(0.0, 0.25);
        let mut steps = 0;
        while self.accumulator >= STEP {
            self.accumulator -= STEP;
            self.step(circles, grabbed, w, h);
            steps += 1;
            if steps >= MAX_STEPS_PER_FRAME {
                self.accumulator = 0.0;
                break;
            }
        }
    }

    fn step(&mut self, circles: &mut [Circle], grabbed: Option<(usize, f32, f32)>, w: f32, h: f32) {
        let grabbed_i = grabbed.map(|g| g.0);
        let damp = 0.99_f32.powf(STEP * 30.0);
        let spin_damp = 0.5_f32.powf(STEP);
        self.inv_mass.clear();
        for (i, c) in circles.iter_mut().enumerate() {
            if Some(i) == grabbed_i {
                self.inv_mass.push(0.0);
                // Kinematic: chase the cursor in small hops so contacts are
                // detected along the way instead of teleporting through things.
                let (_, tx, ty) = grabbed.unwrap();
                let (dx, dy) = (tx - c.x, ty - c.y);
                let dist = dx.hypot(dy);
                let max_move = c.radius * 0.9;
                let k = if dist > max_move {
                    max_move / dist
                } else {
                    1.0
                };
                c.vx = dx * k / STEP;
                c.vy = dy * k / STEP;
                continue;
            }
            self.inv_mass.push(1.0 / (c.radius * c.radius));
            c.vy += GRAVITY * STEP;
            c.vx *= damp;
            c.angular_velocity *= spin_damp;
        }

        self.find_contacts(circles, w, h);

        // sequential impulses
        for _ in 0..ITERATIONS {
            for k in 0..self.contacts.len() {
                self.solve(k, circles);
            }
        }

        for (i, c) in circles.iter_mut().enumerate() {
            c.x += c.vx * STEP;
            c.y += c.vy * STEP;
        }
    }

    fn find_contacts(&mut self, circles: &[Circle], w: f32, h: f32) {
        self.contacts.clear();
        let n = circles.len();
        let max_r = circles.iter().fold(0.0_f32, |m, c| m.max(c.radius));
        let cell = (max_r * 2.0 + MARGIN).max(1.0);
        let cols = (w / cell).ceil() as i32 + 1;
        let rows = (h / cell).ceil() as i32 + 1;
        self.head.clear();
        self.head.resize((cols * rows) as usize, -1);
        self.next.clear();
        self.next.resize(n, -1);
        let cell_of = |c: &Circle| {
            (
                ((c.x / cell).floor() as i32).clamp(0, cols - 1),
                ((c.y / cell).floor() as i32).clamp(0, rows - 1),
            )
        };
        for (i, c) in circles.iter().enumerate() {
            let (cx, cy) = cell_of(c);
            let idx = (cy * cols + cx) as usize;
            self.next[i] = self.head[idx];
            self.head[idx] = i as i32;
        }

        for i in 0..n {
            let c = &circles[i];
            let r = c.radius;
            // walls
            let walls = [
                (c.x - r, 1.0, 0.0), // left: gap along +x ... normal points to wall (-x)
                (w - r - c.x, -1.0, 0.0),
                (c.y - r, 0.0, 1.0),
                (h - r - c.y, 0.0, -1.0),
            ];
            for (gap, sx, sy) in walls {
                if gap < MARGIN && self.inv_mass[i] > 0.0 {
                    // normal from circle toward wall is (-sx, -sy)
                    self.push_contact(circles, i, WALL, -sx, -sy, -gap);
                }
            }
            // circle pairs: same cell (j > i) plus 4 forward neighbour cells
            let (cx, cy) = cell_of(c);
            for (ox, oy) in [(0, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (nx, ny) = (cx + ox, cy + oy);
                if nx < 0 || ny < 0 || nx >= cols || ny >= rows {
                    continue;
                }
                let mut j = self.head[(ny * cols + nx) as usize];
                while j >= 0 {
                    let ju = j as usize;
                    j = self.next[ju];
                    if ox == 0 && oy == 0 && ju <= i {
                        continue;
                    }
                    if self.inv_mass[i] == 0.0 && self.inv_mass[ju] == 0.0 {
                        continue;
                    }
                    let o = &circles[ju];
                    let (dx, dy) = (o.x - c.x, o.y - c.y);
                    let min_d = r + o.radius + MARGIN;
                    let d2 = dx * dx + dy * dy;
                    if d2 >= min_d * min_d {
                        continue;
                    }
                    let d = d2.sqrt();
                    let (nx, ny) = if d > 1e-6 {
                        (dx / d, dy / d)
                    } else {
                        (1.0, 0.0)
                    };
                    self.push_contact(circles, i, ju, nx, ny, r + o.radius - d);
                }
            }
        }
    }

    fn push_contact(&mut self, circles: &[Circle], a: usize, b: usize, nx: f32, ny: f32, pen: f32) {
        let ca = &circles[a];
        let (bvx, bvy) = if b == WALL {
            (0.0, 0.0)
        } else {
            (circles[b].vx, circles[b].vy)
        };
        let vn = (bvx - ca.vx) * nx + (bvy - ca.vy) * ny;
        let mut target = if pen > 0.0 {
            (BAUMGARTE * (pen - SLOP).max(0.0) / STEP).min(MAX_PUSH_SPEED)
        } else {
            pen / STEP // speculative: allow closing up to the gap
        };
        if vn < -BOUNCE_THRESHOLD && -vn * STEP >= -pen {
            let e = if b == WALL {
                WALL_RESTITUTION
            } else {
                CIRCLE_RESTITUTION
            };
            target = target.max(-e * vn);
            self.events += 1;
        }
        self.contacts.push(Contact {
            a,
            b,
            nx,
            ny,
            target,
            jn: 0.0,
            jt: 0.0,
        });
    }

    fn solve(&mut self, k: usize, circles: &mut [Circle]) {
        let ct = &mut self.contacts[k];
        let (a, b) = (ct.a, ct.b);
        let (nx, ny) = (ct.nx, ct.ny);
        let (tx, ty) = (-ny, nx);
        let ima = self.inv_mass[a];
        let imb = if b == WALL { 0.0 } else { self.inv_mass[b] };
        let ra = circles[a].radius;
        let iia = if ima > 0.0 {
            2.0 * ima / (ra * ra)
        } else {
            0.0
        };
        let (rb, iib) = if b == WALL || imb == 0.0 {
            (0.0, 0.0)
        } else {
            let r = circles[b].radius;
            (r, 2.0 * imb / (r * r))
        };
        let (bvx, bvy, bw) = if b == WALL {
            (0.0, 0.0, 0.0)
        } else {
            (circles[b].vx, circles[b].vy, circles[b].angular_velocity)
        };

        // normal
        let vn = (bvx - circles[a].vx) * nx + (bvy - circles[a].vy) * ny;
        let kn = ima + imb;
        if kn <= 0.0 {
            return;
        }
        let new_jn = (ct.jn + (ct.target - vn) / kn).max(0.0);
        let dj = new_jn - ct.jn;
        ct.jn = new_jn;
        apply(circles, a, b, nx, ny, dj, ima, imb);

        // friction (with spin)
        let (bvx, bvy, bw) = if b == WALL {
            (bvx, bvy, bw)
        } else {
            (circles[b].vx, circles[b].vy, circles[b].angular_velocity)
        };
        let vt = (bvx - circles[a].vx) * tx + (bvy - circles[a].vy) * ty
            - bw * rb
            - circles[a].angular_velocity * ra;
        let kt = ima + imb + ra * ra * iia + rb * rb * iib;
        let max_f = FRICTION * ct.jn;
        let new_jt = (ct.jt - vt / kt).clamp(-max_f, max_f);
        let dj = new_jt - ct.jt;
        ct.jt = new_jt;
        apply(circles, a, b, tx, ty, dj, ima, imb);
        if ima > 0.0 {
            circles[a].angular_velocity -= dj * ra * iia;
        }
        if b != WALL && imb > 0.0 {
            circles[b].angular_velocity -= dj * rb * iib;
        }
    }
}

/// Apply impulse `j` along (dx,dy) to b, and -j to a.
fn apply(circles: &mut [Circle], a: usize, b: usize, dx: f32, dy: f32, j: f32, ima: f32, imb: f32) {
    circles[a].vx -= j * dx * ima;
    circles[a].vy -= j * dy * ima;
    if b != WALL {
        circles[b].vx += j * dx * imb;
        circles[b].vy += j * dy * imb;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(circles: &mut [Circle], w: f32, h: f32, secs: f32) -> World {
        let mut world = World::default();
        for _ in 0..(secs * 60.0) as usize {
            world.update(circles, None, w, h, 1.0 / 60.0);
        }
        world
    }

    #[test]
    fn falls_and_rests_on_floor() {
        let mut c = [Circle::new(50.0, 20.0, 10.0, 0)];
        run(&mut c, 100.0, 100.0, 3.0);
        assert!((c[0].y - 90.0).abs() < 0.5, "y={}", c[0].y);
        assert!(c[0].vy.abs() < 5.0);
    }

    #[test]
    fn stack_settles_without_overlap() {
        let mut c: Vec<Circle> = (0..30)
            .map(|i| Circle::new(60.0 + (i % 3) as f32 * 2.0, 20.0 + i as f32 * 12.0, 10.0, 0))
            .collect();
        c.iter_mut().for_each(|c| c.y = c.y.min(380.0));
        run(&mut c, 120.0, 400.0, 8.0);
        for i in 0..c.len() {
            assert!(c[i].vx.hypot(c[i].vy) < 20.0, "still moving");
            for j in i + 1..c.len() {
                let d = (c[j].x - c[i].x).hypot(c[j].y - c[i].y);
                assert!(d > 18.5, "overlap {i},{j}: {d}");
            }
        }
    }

    #[test]
    fn head_on_collision_bounces_apart() {
        let mut c = [
            Circle::new(40.0, 50.0, 10.0, 0),
            Circle::new(80.0, 50.0, 10.0, 0),
        ];
        c[0].vx = 300.0;
        c[1].vx = -300.0;
        let mut world = World::default();
        world.update(&mut c, None, 200.0, 200.0, 0.1);
        assert!(c[0].vx < 0.0 && c[1].vx > 0.0);
    }

    #[test]
    fn fast_drag_pushes_instead_of_clipping() {
        let mut c = [
            Circle::new(50.0, 100.0, 15.0, 0),
            Circle::new(150.0, 100.0, 15.0, 0),
        ];
        let mut world = World::default();
        for _ in 0..30 {
            world.update(&mut c, Some((0, 400.0, 100.0)), 500.0, 200.0, 1.0 / 60.0);
            assert!(
                c[0].x < c[1].x || (c[1].x - c[0].x).hypot(c[1].y - c[0].y) > 29.0,
                "clipped through"
            );
        }
    }

    #[test]
    fn huge_frame_time_is_bounded() {
        let mut c: Vec<Circle> = (0..50)
            .map(|i| Circle::new(20.0 + i as f32 * 3.0, 50.0, 10.0, 0))
            .collect();
        let t = std::time::Instant::now();
        World::default().update(&mut c, None, 300.0, 300.0, 30.0);
        assert!(t.elapsed().as_millis() < 500);
    }
}
