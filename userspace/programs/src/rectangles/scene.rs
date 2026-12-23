//! Six rectangles that bounce off the window's sides.
use libbui::tree::Tree;
use libgfx::color::Color;
use libgfx::shapes;
use libgfx::surface::Surface;

use crate::scene::{Area, Scene};
use crate::status;

const BACK: Color = Color::rgb(15, 15, 30);
const FRAME_MS: u64 = 16;

/// Positions and velocities are hundredths of a logical unit.
struct AnimRect {
    x: i32,
    y: i32,
    vx: i32,
    vy: i32,
    w: i32,
    h: i32,
    color: Color,
}

impl AnimRect {
    const fn new(x: i32, y: i32, vx: i32, vy: i32, w: i32, h: i32, color: Color) -> Self {
        Self { x: x * 100, y: y * 100, vx, vy, w, h, color }
    }
    fn clamp(&mut self, area: Area) {
        let max_x = (area.w - self.w.min(area.w)).max(0) * 100;
        let max_y = (area.h - self.h.min(area.h)).max(0) * 100;
        if self.x < 0 || self.x > max_x {
            self.vx = -self.vx;
        }
        if self.y < 0 || self.y > max_y {
            self.vy = -self.vy;
        }
        self.x = self.x.clamp(0, max_x);
        self.y = self.y.clamp(0, max_y);
    }
}

pub struct Rectangles {
    rects: [AnimRect; 6],
    area: Area,
    remainder_ms: u64,
    epochs: u64,
}

impl Rectangles {
    pub fn new() -> Self {
        Self {
            rects: [
                AnimRect::new(50, 40, 900, 700, 120, 80, Color::rgb(255, 50, 50)),    // Red
                AnimRect::new(200, 150, -800, 600, 90, 110, Color::rgb(50, 255, 50)), // Green
                AnimRect::new(100, 300, 750, -850, 140, 60, Color::rgb(50, 50, 255)), // Blue
                AnimRect::new(300, 100, -700, -750, 70, 130, Color::rgb(255, 255, 50)), // Yellow
                AnimRect::new(150, 400, 850, 500, 100, 100, Color::rgb(255, 50, 255)), // Magenta
                AnimRect::new(350, 250, -650, 800, 110, 70, Color::rgb(50, 255, 255)), // Cyan
            ],
            area: Area::START,
            remainder_ms: 0,
            epochs: 0,
        }
    }
}

impl Scene for Rectangles {
    const TITLE: &'static str = "Rectangles";
    fn resize(&mut self, area: Area) {
        self.area = area;
        for r in &mut self.rects {
            r.clamp(area);
        }
    }
    fn advance(&mut self, elapsed_ms: u64) {
        let elapsed = self.remainder_ms + elapsed_ms;
        self.remainder_ms = elapsed % FRAME_MS;
        for _ in 0..elapsed / FRAME_MS {
            for r in &mut self.rects {
                r.x += r.vx;
                r.y += r.vy;
                r.clamp(self.area);
            }
            self.epochs += 1;
        }
    }
    fn draw(&self, fb: &mut Surface) {
        fb.clear(BACK);
        let Area { w, h, scale } = self.area;
        for r in &self.rects {
            shapes::fill_rect(fb, r.x * scale / 100, r.y * scale / 100, r.w.min(w) * scale, r.h.min(h) * scale, r.color);
        }
    }
    fn tree(&self) -> Tree {
        let Area { w, h, .. } = self.area;
        let objects: Vec<_> = self.rects.iter().map(|r| status::Object {
            bounds: [r.x / 100, r.y / 100, r.w.min(w), r.h.min(h)].map(i64::from),
            value: serde_json::json!({}),
        }).collect();
        status::build("rectangles", 100, self.epochs, true, self.area, "rectangle", &objects)
    }
}
