//! Confetti that bursts from the pointer and falls.
use libbui::tree::Tree;
use libbui::InputState;
use libgfx::{color::Color, shapes, surface::Surface};

use crate::scene::{Area, Scene, HEIGHT, WIDTH};
use crate::status;

/// Fixed-point scale factor (8 bits of fractional precision)
const FP_SCALE: i32 = 256;

/// Convert integer to fixed-point
const fn to_fp(n: i32) -> i32 {
    n * FP_SCALE
}

/// Convert fixed-point to integer (truncate)
const fn from_fp(fp: i32) -> i32 {
    fp / FP_SCALE
}

/// Maximum number of confetti particles
const MAX_PARTICLES: usize = 200;

/// How many particles to spawn per frame when mouse is present
const SPAWN_RATE: usize = 6;

/// Particle lifetime in frames
const PARTICLE_LIFETIME: u16 = 90;

/// A single confetti particle
#[derive(Clone, Copy)]
struct Particle {
    x: i32,       // fixed-point position
    y: i32,
    vx: i32,      // fixed-point velocity
    vy: i32,
    life: u16,    // frames remaining
    max_life: u16,
    size: i32,    // pixel size (1-4)
    color: Color,
    spin: u8,     // rotation phase for visual variety
}

impl Particle {
    const DEAD: Self = Self {
        x: 0, y: 0, vx: 0, vy: 0,
        life: 0, max_life: 0, size: 0,
        color: Color::BLACK, spin: 0,
    };

    fn is_alive(&self) -> bool {
        self.life > 0
    }

    fn px(&self) -> i32 {
        from_fp(self.x)
    }

    fn py(&self) -> i32 {
        from_fp(self.y)
    }

    /// Alpha factor 0-255 based on remaining life
    fn alpha(&self) -> u8 {
        if self.max_life == 0 { return 0; }
        let frac = (self.life as u32 * 255) / self.max_life as u32;
        frac as u8
    }
}

/// Confetti color palette - bright, festive colors
const PALETTE: [Color; 12] = [
    Color::rgb(255, 50, 50),    // Red
    Color::rgb(50, 255, 50),    // Green
    Color::rgb(50, 100, 255),   // Blue
    Color::rgb(255, 220, 50),   // Yellow
    Color::rgb(255, 100, 200),  // Pink
    Color::rgb(50, 220, 255),   // Cyan
    Color::rgb(255, 150, 50),   // Orange
    Color::rgb(200, 50, 255),   // Purple
    Color::rgb(255, 255, 255),  // White
    Color::rgb(50, 255, 200),   // Turquoise
    Color::rgb(255, 80, 150),   // Hot pink
    Color::rgb(180, 255, 50),   // Lime
];

/// Simple deterministic pseudo-RNG (xorshift32)
struct Rng {
    state: u32,
}

impl Rng {
    fn new(seed: u32) -> Self {
        Self { state: if seed == 0 { 1 } else { seed } }
    }

    fn next(&mut self) -> u32 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.state = x;
        x
    }

    /// Random i32 in [-range, range]
    fn range_signed(&mut self, range: i32) -> i32 {
        let r = (self.next() % (range as u32 * 2 + 1)) as i32;
        r - range
    }

    /// Random u32 in [0, max)
    fn range(&mut self, max: u32) -> u32 {
        self.next() % max
    }
}

/// Confetti particle system
struct ConfettiSystem {
    particles: [Particle; MAX_PARTICLES],
    next_slot: usize,
    bounds_w: i32,
    bounds_h: i32,
    rng: Rng,
    gravity: i32,
    bg_color: Color,
}

impl ConfettiSystem {
    fn new(width: i32, height: i32, seed: u32) -> Self {
        Self {
            particles: [Particle::DEAD; MAX_PARTICLES],
            next_slot: 0,
            bounds_w: width,
            bounds_h: height,
            rng: Rng::new(seed),
            gravity: 12, // gentle gravity in FP units
            bg_color: Color::rgb(10, 12, 25),
        }
    }

    /// Spawn a burst of confetti particles at (cx, cy)
    fn spawn_burst(&mut self, cx: i32, cy: i32, count: usize) {
        for _ in 0..count {
            let vx = self.rng.range_signed(600);
            let vy = -200 - (self.rng.range(500) as i32); // upward bias
            let size = 2 + (self.rng.range(3) as i32);    // 2-4 pixels
            let lifetime = (PARTICLE_LIFETIME as u32 - 20 + self.rng.range(40)) as u16;
            let color_idx = self.rng.range(PALETTE.len() as u32) as usize;
            let spin = self.rng.range(256) as u8;

            let p = Particle {
                x: to_fp(cx),
                y: to_fp(cy),
                vx,
                vy,
                life: lifetime,
                max_life: lifetime,
                size,
                color: PALETTE[color_idx],
                spin,
            };

            self.particles[self.next_slot] = p;
            self.next_slot = (self.next_slot + 1) % MAX_PARTICLES;
        }
    }

    fn update(&mut self) {
        for p in self.particles.iter_mut() {
            if !p.is_alive() {
                continue;
            }

            // Apply gravity
            p.vy += self.gravity;

            // Air resistance (very slight damping)
            p.vx = (p.vx * 253) / FP_SCALE;
            p.vy = (p.vy * 254) / FP_SCALE;

            // Update position
            p.x += p.vx;
            p.y += p.vy;

            // Spin animation
            p.spin = p.spin.wrapping_add(7);

            // Age the particle
            p.life = p.life.saturating_sub(1);

            // Kill particles that fall off screen
            let px = from_fp(p.x);
            let py = from_fp(p.y);
            if px < 0 || py < 0 || px + p.size > self.bounds_w || py + p.size > self.bounds_h {
                p.life = 0;
            }
        }
    }

    fn resize(&mut self, width: i32, height: i32) {
        self.bounds_w = width; self.bounds_h = height;
        for p in &mut self.particles {
            if p.px() < 0 || p.py() < 0 || p.px() + p.size > width || p.py() + p.size > height { p.life = 0; }
        }
    }
}

const FRAME_MS: u64 = 16;

pub struct Confetti {
    system: ConfettiSystem,
    area: Area,
    /// Where the pointer pours confetti from.
    pointer: Option<(i32, i32)>,
    remainder_ms: u64,
    epochs: u64,
}

impl Confetti {
    pub fn new() -> Self {
        Self { system: ConfettiSystem::new(WIDTH, HEIGHT, 1), area: Area::START, pointer: None, remainder_ms: 0, epochs: 0 }
    }
}

impl Scene for Confetti {
    const TITLE: &'static str = "Confetti";
    fn resize(&mut self, area: Area) {
        self.area = area;
        self.system.resize(area.w, area.h);
        self.pointer = None;
    }
    fn advance(&mut self, elapsed_ms: u64) {
        let elapsed = self.remainder_ms + elapsed_ms;
        self.remainder_ms = elapsed % FRAME_MS;
        for _ in 0..elapsed / FRAME_MS {
            if let Some((x, y)) = self.pointer {
                self.system.spawn_burst(x, y, SPAWN_RATE);
            }
            if self.epochs % 60 == 0 {
                self.system.spawn_burst(self.area.w / 2, 20.min(self.area.h - 1), 8);
            }
            self.system.update();
            self.epochs += 1;
        }
    }
    fn pointer(&mut self, input: &InputState) -> bool {
        // A piece is up to 4 units across, and starts whole.
        let inside = |&(x, y): &(i32, i32)| x >= 0 && y >= 0 && x + 4 <= self.area.w && y + 4 <= self.area.h;
        self.pointer = Some((input.mouse_x, input.mouse_y)).filter(inside);
        if let Some((x, y)) = self.pointer {
            self.system.spawn_burst(x, y, 2);
        }
        self.pointer.is_some()
    }
    fn draw(&self, fb: &mut Surface) {
        fb.clear(self.system.bg_color);
        let s = self.area.scale;
        for p in self.system.particles.iter().filter(|p| p.is_alive()) {
            // Faded by its remaining life, and tumbling: its spin narrows it.
            let alpha = p.alpha();
            let faded = |c: u8| (u16::from(c) * u16::from(alpha) / 255) as u8;
            let color = Color::rgb(faded(p.color.r), faded(p.color.g), faded(p.color.b));
            let (x, y) = (p.x * s / FP_SCALE, p.y * s / FP_SCALE);
            let (w, h) = (if p.spin < 128 { p.size * s } else { (p.size * s + 1) / 2 }, p.size * s);
            shapes::fill_rect(fb, x, y, w, h, color);
            // A bright corner on a young piece, for sparkle.
            if alpha > 180 && p.size >= 3 {
                shapes::fill_rect(fb, x, y, s, s, Color::WHITE);
            }
        }
    }
    fn tree(&self) -> Tree {
        let objects: Vec<_> = self.system.particles.iter().filter(|p| p.is_alive()).map(|p| status::Object {
            bounds: [p.px(), p.py(), p.size, p.size].map(i64::from),
            value: serde_json::json!({}),
        }).collect();
        status::build("confetti", 100, self.epochs, true, self.area, "particle", &objects)
    }
}
