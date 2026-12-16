fn isqrt_i64(n: i64) -> i64 {
    if n <= 0 {
        return 0;
    }
    let mut r = (n as f64).sqrt() as i64;
    while r * r > n {
        r -= 1;
    }
    while (r + 1) * (r + 1) <= n {
        r += 1;
    }
    r
}

pub const NUM_SPHERES: usize = 6;
const FRAME_MS: u64 = 16;
pub const MAX_CATCH_UP_MS: u64 = 4 * FRAME_MS;
const MAX_SPEED_MULTIPLIER: i64 = 4;
// Match the fastest launch in make_spheres (red and blue) at the 400% setting.
// Limit the vector length so diagonal kicks get the same ceiling as axial ones.
const MAX_IMPEL_SPEED: i128 = {
    let scale = (MAX_SPEED_MULTIPLIER as i128) << 10;
    ((300 * scale).pow(2) + (250 * scale).pow(2)).isqrt()
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sphere {
    pub x: i64,   // fixed-point ×1024
    pub y: i64,
    pub vx: i64,  // pixels per second ×1024
    pub vy: i64,
    pub radius: i32,
    pub mass: i64, // proportional to radius² for 2D collision
    pub color: (u8, u8, u8),
}

impl Sphere {
    fn new(x: i32, y: i32, vx: i32, vy: i32, radius: i32, color: (u8, u8, u8)) -> Self {
        Self {
            x: (x as i64) << 10,
            y: (y as i64) << 10,
            vx: (vx as i64) << 10,
            vy: (vy as i64) << 10,
            radius,
            mass: (radius as i64) * (radius as i64),
            color,
        }
    }

    pub fn px(&self) -> i32 { (self.x >> 10) as i32 }
    pub fn py(&self) -> i32 { (self.y >> 10) as i32 }

    fn step(&mut self, substeps: i64) {
        self.x += self.vx * FRAME_MS as i64 / (substeps * 1000);
        self.y += self.vy * FRAME_MS as i64 / (substeps * 1000);
    }

    fn bounce_walls(&mut self, w: i32, h: i32) {
        let px = self.px();
        let py = self.py();
        let r = self.radius;
        if px - r < 0 {
            self.x = (r as i64) << 10;
            self.vx = self.vx.abs();
        }
        if px + r >= w {
            self.x = ((w - r - 1) as i64) << 10;
            self.vx = -(self.vx.abs());
        }
        if py - r < 0 {
            self.y = (r as i64) << 10;
            self.vy = self.vy.abs();
        }
        if py + r >= h {
            self.y = ((h - r - 1) as i64) << 10;
            self.vy = -(self.vy.abs());
        }
    }

    /// Check if a point (in pixel coords) is inside this sphere.
    pub fn hit_test(&self, px: i32, py: i32) -> bool {
        let dx = px - self.px();
        let dy = py - self.py();
        dx * dx + dy * dy <= self.radius * self.radius
    }

    /// Boost speed by up to 50% in the current direction of travel.
    /// If nearly stationary, give a random-ish kick based on position.
    pub fn impel(&mut self) {
        // Even two i64::MIN components have a sum of squares that fits in u128.
        let speed_sq =
            u128::from(self.vx.unsigned_abs()).pow(2) + u128::from(self.vy.unsigned_abs()).pow(2);
        if speed_sq <= (50 << 10) {
            let kick = 300i64 << 10;
            let hash = (self.x ^ self.y) >> 10;
            self.vx = if hash & 1 == 0 { kick } else { -kick };
            self.vy = if hash & 2 == 0 { kick } else { -kick };
            return;
        }

        // Round the divisor up so truncating both components stays inside the cap.
        let speed = (speed_sq - 1).isqrt() as i128 + 1;
        // A collision or the speed control can already have taken us past the cap.
        if speed >= MAX_IMPEL_SPEED {
            return;
        }
        if speed * 3 > MAX_IMPEL_SPEED * 2 {
            self.vx = (i128::from(self.vx) * MAX_IMPEL_SPEED / speed) as i64;
            self.vy = (i128::from(self.vy) * MAX_IMPEL_SPEED / speed) as i64;
        } else {
            self.vx = self.vx * 3 / 2;
            self.vy = self.vy * 3 / 2;
        }
    }
}

/// Elastic collision between two spheres. Modifies velocities in-place.
/// Uses 2D elastic collision formula with mass (proportional to r²).
fn collide_spheres(a: &mut Sphere, b: &mut Sphere) {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let dist_sq = dx * dx + dy * dy;

    let min_dist = ((a.radius + b.radius) as i64) << 10;
    let min_dist_sq = min_dist * min_dist;

    if dist_sq >= min_dist_sq || dist_sq == 0 {
        return;
    }

    // Relative velocity
    let dvx = a.vx - b.vx;
    let dvy = a.vy - b.vy;

    // Dot product of relative velocity and displacement
    let dot = dvx * dx + dvy * dy;

    // Only collide if spheres are approaching each other
    if dot <= 0 {
        return;
    }

    // Dividing before projecting onto each axis systematically dissipates
    // energy. Keep the full product and round the signed component once.
    let denominator = i128::from(a.mass + b.mass) * i128::from(dist_sq);
    let impulse = |mass: i64, axis: i64| {
        let n = 2 * i128::from(mass) * i128::from(dot) * i128::from(axis);
        ((n + n.signum() * (denominator / 2)) / denominator) as i64
    };
    a.vx -= impulse(b.mass, dx);
    a.vy -= impulse(b.mass, dy);
    b.vx += impulse(a.mass, dx);
    b.vy += impulse(a.mass, dy);

    // Separate overlapping spheres
    let dist = isqrt_i64(dist_sq);
    if dist > 0 {
        let overlap = min_dist - dist;
        if overlap > 0 {
            let sep_x = overlap * dx / dist / 2;
            let sep_y = overlap * dy / dist / 2;
            a.x -= sep_x;
            a.y -= sep_y;
            b.x += sep_x;
            b.y += sep_y;
        }
    }
}

fn make_spheres(w: i32, h: i32) -> [Sphere; NUM_SPHERES] {
    // Spread spheres across the area, scaling radii to fit
    let scale_x = w as f32 / 400.0;
    let scale_y = h as f32 / 300.0;
    let scale = if scale_x < scale_y { scale_x } else { scale_y };
    let r = |base: i32| -> i32 { ((base as f32 * scale) as i32).max(10) };

    [
        Sphere::new((50.0 * scale_x) as i32,  (40.0 * scale_y) as i32,   300,  250, r(30), (220, 50, 50)),   // Red
        Sphere::new((200.0 * scale_x) as i32, (120.0 * scale_y) as i32, -280,  200, r(25), (50, 200, 50)),   // Green
        Sphere::new((100.0 * scale_x) as i32, (200.0 * scale_y) as i32,  250, -300, r(35), (60, 80, 255)),   // Blue
        Sphere::new((300.0 * scale_x) as i32, (80.0 * scale_y) as i32,  -220, -250, r(20), (240, 220, 50)),  // Yellow
        Sphere::new((150.0 * scale_x) as i32, (250.0 * scale_y) as i32,  280,  180, r(28), (220, 60, 220)),  // Magenta
        Sphere::new((320.0 * scale_x) as i32, (180.0 * scale_y) as i32, -200,  270, r(22), (50, 220, 220)),  // Cyan
    ]
}

/// Run one physics frame: substep movement, wall bounce, sphere-sphere collision.
fn physics_step(spheres: &mut [Sphere; NUM_SPHERES], w: i32, h: i32) {
    const SUBSTEPS: i64 = 8;
    for _ in 0..SUBSTEPS {
        for s in spheres.iter_mut() {
            s.step(SUBSTEPS);
        }
        for s in spheres.iter_mut() {
            s.bounce_walls(w, h);
        }
        // Sphere-sphere collisions
        for i in 0..NUM_SPHERES {
            for j in (i + 1)..NUM_SPHERES {
                let (left, right) = spheres.split_at_mut(j);
                collide_spheres(&mut left[i], &mut right[0]);
            }
        }
        for s in spheres.iter_mut() { s.bounce_walls(w, h); }
    }
}

pub struct Simulation {
    pub spheres: [Sphere; NUM_SPHERES],
    width: i32,
    height: i32,
    speed: i64,
    remainder_ms: u64,
    bounded: bool,
    epochs: u64,
}

impl Simulation {
    pub fn new(width: i32, height: i32) -> Self {
        Self { spheres: make_spheres(width, height), width, height, speed: 10_000, remainder_ms: 0, bounded: true, epochs: 0 }
    }
    pub fn speed_pct(&self) -> i32 { (self.speed / 100) as i32 }
    pub fn change_speed(&mut self, faster: bool) {
        let next = if faster {
            (self.speed * 23 / 20).min(MAX_SPEED_MULTIPLIER * 10_000)
        } else {
            (self.speed * 20 / 23).max(2_500)
        };
        if next != self.speed {
            for sphere in &mut self.spheres {
                sphere.vx = sphere.vx * next / self.speed;
                sphere.vy = sphere.vy * next / self.speed;
            }
            self.speed = next;
        }
    }
    pub fn click(&mut self, x: i32, y: i32) -> bool {
        if let Some(sphere) = self.spheres.iter_mut().find(|s| s.hit_test(x, y)) {
            sphere.impel();
            true
        } else {
            for sphere in &mut self.spheres { sphere.impel(); }
            false
        }
    }
    pub fn resize(&mut self, width: i32, height: i32) {
        self.width = width;
        self.height = height;
        for s in &mut self.spheres { s.bounce_walls(width, height); }
    }
    pub fn advance(&mut self, elapsed_ms: u64) {
        let elapsed = self.remainder_ms + elapsed_ms.min(MAX_CATCH_UP_MS);
        let epochs = elapsed / FRAME_MS;
        self.remainder_ms = elapsed % FRAME_MS;
        self.epochs = self.epochs.saturating_add(epochs);
        for _ in 0..epochs {
            physics_step(&mut self.spheres, self.width, self.height);
            self.bounded &= self.spheres.iter().all(|s| s.px() - s.radius >= 0 && s.py() - s.radius >= 0 && s.px() + s.radius < self.width && s.py() + s.radius < self.height);
        }
    }
    pub fn epochs(&self) -> u64 { self.epochs }
    pub fn all_inside(&self) -> bool { self.bounded }
}
