//! Turning lines, pulsing squares, a wave, and bouncing balls.
use libbui::tree::Tree;
use libgfx::{color::Color, shapes, smooth, surface::Surface};

use crate::scene::{Area, Scene};
use crate::status;

/// Pre-computed sine table (0-359 degrees, scaled by 1000)
const SIN_TABLE: [i32; 360] = [
    0, 17, 35, 52, 70, 87, 105, 122, 139, 156, 174, 191, 208, 225, 242, 259, 276, 292, 309, 326,
    342, 358, 375, 391, 407, 423, 438, 454, 469, 485, 500, 515, 530, 545, 559, 574, 588, 602, 616,
    629, 643, 656, 669, 682, 695, 707, 719, 731, 743, 755, 766, 777, 788, 799, 809, 819, 829, 839,
    848, 857, 866, 875, 883, 891, 899, 906, 914, 921, 927, 934, 940, 946, 951, 956, 961, 966, 970,
    974, 978, 982, 985, 988, 990, 993, 995, 996, 998, 999, 999, 1000, 1000, 1000, 999, 999, 998,
    996, 995, 993, 990, 988, 985, 982, 978, 974, 970, 966, 961, 956, 951, 946, 940, 934, 927, 921,
    914, 906, 899, 891, 883, 875, 866, 857, 848, 839, 829, 819, 809, 799, 788, 777, 766, 755, 743,
    731, 719, 707, 695, 682, 669, 656, 643, 629, 616, 602, 588, 574, 559, 545, 530, 515, 500, 485,
    469, 454, 438, 423, 407, 391, 375, 358, 342, 326, 309, 292, 276, 259, 242, 225, 208, 191, 174,
    156, 139, 122, 105, 87, 70, 52, 35, 17, 0, -17, -35, -52, -70, -87, -105, -122, -139, -156,
    -174, -191, -208, -225, -242, -259, -276, -292, -309, -326, -342, -358, -375, -391, -407, -423,
    -438, -454, -469, -485, -500, -515, -530, -545, -559, -574, -588, -602, -616, -629, -643, -656,
    -669, -682, -695, -707, -719, -731, -743, -755, -766, -777, -788, -799, -809, -819, -829, -839,
    -848, -857, -866, -875, -883, -891, -899, -906, -914, -921, -927, -934, -940, -946, -951, -956,
    -961, -966, -970, -974, -978, -982, -985, -988, -990, -993, -995, -996, -998, -999, -999, -1000,
    -1000, -1000, -999, -999, -998, -996, -995, -993, -990, -988, -985, -982, -978, -974, -970,
    -966, -961, -956, -951, -946, -940, -934, -927, -921, -914, -906, -899, -891, -883, -875, -866,
    -857, -848, -839, -829, -819, -809, -799, -788, -777, -766, -755, -743, -731, -719, -707, -695,
    -682, -669, -656, -643, -629, -616, -602, -588, -574, -559, -545, -530, -515, -500, -485, -469,
    -454, -438, -423, -407, -391, -375, -358, -342, -326, -309, -292, -276, -259, -242, -225, -208,
    -191, -174, -156, -139, -122, -105, -87, -70, -52, -35, -17,
];

/// Get sine value (scaled by 1000) for angle in degrees
fn sin(angle: i32) -> i32 {
    let a = ((angle % 360) + 360) % 360;
    SIN_TABLE[a as usize]
}

/// Get cosine value (scaled by 1000) for angle in degrees
fn cos(angle: i32) -> i32 {
    sin(angle + 90)
}

/// Bouncing ball state
struct Ball {
    x: i32,
    y: i32,
    vx: i32,
    vy: i32,
    radius: i32,
    color: Color,
}

impl Ball {
    fn new(x: i32, y: i32, vx: i32, vy: i32, radius: i32, color: Color) -> Self {
        Self { x, y, vx, vy, radius, color }
    }

    fn update(&mut self, width: i32, height: i32) {
        self.x += self.vx;
        self.y += self.vy;

        self.clamp(width, height);
    }

    fn clamp(&mut self, width: i32, height: i32) {
        self.radius = self.radius.min((width - 1).min(height - 1).max(0) / 2);
        let max_x = (width - self.radius - 1).max(self.radius);
        let max_y = (height - self.radius - 1).max(self.radius);
        if self.x < self.radius || self.x > max_x { self.vx = -self.vx; }
        if self.y < self.radius || self.y > max_y { self.vy = -self.vy; }
        self.x = self.x.clamp(self.radius, max_x);
        self.y = self.y.clamp(self.radius, max_y);
    }
}

/// Convert hue (0-359) to RGB color
fn hue_to_rgb(hue: u32) -> Color {
    let h = hue % 360;
    let x = (255 * (60 - (h % 60).min(60 - (h % 60)))) / 60;

    match h / 60 {
        0 => Color::rgb(255, x as u8, 0),
        1 => Color::rgb(x as u8, 255, 0),
        2 => Color::rgb(0, 255, x as u8),
        3 => Color::rgb(0, x as u8, 255),
        4 => Color::rgb(x as u8, 0, 255),
        _ => Color::rgb(255, 0, x as u8),
    }
}

const BACK: Color = Color::rgb(10, 20, 40);
const WAVE: Color = Color::rgb(0, 150, 255);
const FRAME_MS: u64 = 16;
const LINES: i32 = 12;
const SQUARES: i32 = 5;

pub struct Demo {
    balls: [Ball; 4],
    area: Area,
    /// Degrees round the cycle the lines, the squares, and the wave share.
    frame: i32,
    remainder_ms: u64,
    epochs: u64,
}

impl Demo {
    pub fn new() -> Self {
        Self {
            balls: [
                Ball::new(100, 100, 3, 2, 20, Color::rgb(255, 100, 100)),
                Ball::new(200, 150, -2, 3, 15, Color::rgb(100, 255, 100)),
                Ball::new(150, 200, 2, -2, 25, Color::rgb(100, 100, 255)),
                Ball::new(300, 100, -3, -2, 18, Color::rgb(255, 255, 100)),
            ],
            area: Area::START,
            frame: 0,
            remainder_ms: 0,
            epochs: 0,
        }
    }
    fn center(&self) -> (i32, i32) {
        (self.area.w / 2, self.area.h / 2)
    }
    /// The end of line `i` from the centre, in units `scale` to the logical one.
    fn spoke(&self, i: i32, scale: i32) -> (i32, i32) {
        let ((cx, cy), a) = (self.center(), self.angle(i));
        let radius = 80.min(cx).min(cy).min(self.area.w - 1 - cx).min(self.area.h - 1 - cy).max(0);
        ((cx * 1000 + radius * cos(a)) * scale / 1000, (cy * 1000 + radius * sin(a)) * scale / 1000)
    }
    fn angle(&self, i: i32) -> i32 {
        (self.frame * 2 + i * 360 / LINES) % 360
    }
    /// Half the side of square `i`.
    fn square(&self, i: i32) -> i32 {
        let (cx, cy) = self.center();
        (20 + i * 15 + (sin(self.frame * 3) + 1000) / 100).min(cx).min(cy).max(0)
    }
}

/// A line one logical unit thick between two device points.
fn stroke(fb: &mut Surface, (x0, y0): (i32, i32), (x1, y1): (i32, i32), scale: i32, color: Color) {
    let level = (x1 - x0).abs() > (y1 - y0).abs();
    for i in 0..scale {
        let (dx, dy) = if level { (0, i) } else { (i, 0) };
        shapes::draw_line(fb, x0 + dx, y0 + dy, x1 + dx, y1 + dy, color);
    }
}

impl Scene for Demo {
    const TITLE: &'static str = "Demo";
    fn resize(&mut self, area: Area) {
        self.area = area;
        for ball in &mut self.balls {
            ball.clamp(area.w, area.h);
        }
    }
    fn advance(&mut self, elapsed_ms: u64) {
        let elapsed = self.remainder_ms + elapsed_ms;
        self.remainder_ms = elapsed % FRAME_MS;
        for _ in 0..elapsed / FRAME_MS {
            self.frame = (self.frame + 1) % 360;
            self.epochs += 1;
            for ball in &mut self.balls {
                ball.update(self.area.w, self.area.h);
            }
        }
    }
    fn draw(&self, fb: &mut Surface) {
        let (Area { w, h, scale: s }, (cx, cy)) = (self.area, self.center());
        fb.clear(BACK);
        for i in 0..LINES {
            stroke(fb, (cx * s, cy * s), self.spoke(i, s), s, hue_to_rgb(self.angle(i) as u32));
        }
        for i in 0..SQUARES {
            let half = self.square(i);
            let color = Color::rgb((255 - i * 40) as u8, (100 + i * 30) as u8, (200 - i * 20) as u8);
            for t in 0..s {
                let (x, y, side) = ((cx - half) * s + t, (cy - half) * s + t, half * 2 * s - 2 * t);
                shapes::draw_rect(fb, x, y, side, side, color);
            }
        }
        let wave = |x: i32| (x * s, ((h - 36) * 1000 + sin(self.frame * 3 + x * 2) * 30) * s / 1000);
        for x in (4..w + 4).step_by(4) {
            stroke(fb, wave(x - 4), wave(x), s, WAVE);
        }
        for ball in &self.balls {
            let r = ball.radius;
            smooth::disc(fb, (ball.x - r) * s, (ball.y - r) * s, (2 * r + 1) * s, ball.color);
        }
    }
    fn tree(&self) -> Tree {
        let (cx, cy) = self.center();
        let plain = |bounds: [i32; 4]| status::Object { bounds: bounds.map(i64::from), value: serde_json::json!({}) };
        let lines = (0..LINES).map(|i| {
            let (x, y) = self.spoke(i, 1);
            plain([cx.min(x), cy.min(y), (cx - x).abs() + 1, (cy - y).abs() + 1])
        });
        let squares = (0..SQUARES).map(|i| {
            let half = self.square(i);
            plain([cx - half, cy - half, half * 2, half * 2])
        });
        let balls = self.balls.iter().map(|b| status::Object {
            bounds: [b.x - b.radius, b.y - b.radius, b.radius * 2 + 1, b.radius * 2 + 1].map(i64::from),
            value: serde_json::json!({"vx": b.vx, "vy": b.vy}),
        });
        let objects: Vec<_> = lines.chain(squares).chain(balls).collect();
        status::build("demo", 100, self.epochs, true, self.area, "object", &objects)
    }
}
