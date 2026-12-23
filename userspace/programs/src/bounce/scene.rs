//! Bounce's spheres and the figures over them, drawn.
use libbui::text::{self, Align};
use libbui::tree::Tree;
use libbui::{InputState, Rect, Theme};
use libgfx::color::Color;
use libgfx::surface::Surface;
use libgfx::{shapes, smooth};

use super::fps::FpsCounter;
use super::sim::{Simulation, Sphere};
use crate::scene::{Area, Scene, HEIGHT, WIDTH};
use crate::status;

const BACK: Color = Color::rgb(10, 10, 25);

pub struct Bounce {
    pub sim: Simulation,
    area: Area,
    fps: FpsCounter,
    /// The last frame's time in UI milliseconds.
    now_ms: u64,
}

impl Bounce {
    pub fn new(now_ms: u64) -> Self {
        Self { sim: Simulation::new(WIDTH, HEIGHT), area: Area::START, fps: FpsCounter::new(now_ms), now_ms }
    }
    /// The next frame is for this time. The frame drawn for each is what the rate counts.
    pub fn frame_at(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
    }
    /// Count the frame being drawn.
    pub fn count_frame(&mut self) {
        self.fps.tick(self.now_ms);
    }
    pub fn fps(&self) -> u32 {
        self.fps.display_fps
    }
}

impl Scene for Bounce {
    const TITLE: &'static str = "Bounce";
    fn resize(&mut self, area: Area) {
        self.area = area;
        self.sim.resize(area.w, area.h);
    }
    fn advance(&mut self, elapsed_ms: u64) {
        // The simulation takes a bounded step; a test's long one goes in as several.
        for start in (0..elapsed_ms).step_by(super::sim::MAX_CATCH_UP_MS as usize) {
            self.sim.advance((elapsed_ms - start).min(super::sim::MAX_CATCH_UP_MS));
        }
    }
    fn pointer(&mut self, input: &InputState) -> bool {
        if input.mouse_pressed {
            self.sim.click(input.mouse_x, input.mouse_y);
        }
        input.mouse_pressed
    }
    fn draw(&self, fb: &mut Surface) {
        fb.clear(BACK);
        for sphere in &self.sim.spheres {
            draw_sphere(fb, sphere, self.area.scale);
        }
        let theme = Theme::active();
        let (edge, size) = (theme.space.l, theme.text.heading);
        let line = text::line_height_at(size, theme);
        let foot = Rect::new(edge, self.area.h - edge - line, (self.area.w - 2 * edge).max(0), line);
        text::draw_in(fb, &format!("{} FPS", self.fps()), &foot, Align::Left, size, theme.overlay_text, theme);
        text::draw_in(fb, &format!("Speed {}%", self.sim.speed_pct()), &foot, Align::Right, size, theme.overlay_text, theme);
    }
    fn tree(&self) -> Tree {
        let objects: Vec<_> = self.sim.spheres.iter().map(|s| status::Object {
            bounds: [s.px() - s.radius, s.py() - s.radius, s.radius * 2, s.radius * 2].map(i64::from),
            value: serde_json::json!({"vx": s.vx, "vy": s.vy}),
        }).collect();
        status::build("bounce", self.sim.speed_pct(), self.sim.epochs(), self.sim.all_inside(), self.area, "sphere", &objects)
    }
}

/// Light direction (upper-left, normalized ×1024 for fixed-point):
/// (-0.5, -0.5, 0.707) normalized ≈ (-512, -512, 724).
const LIGHT_X: i64 = -512;
const LIGHT_Y: i64 = -512;
const LIGHT_Z: i64 = 724;

/// The sphere's colour at `(dx, dy)` from its centre: the dot product of the surface normal
/// with the light direction, plus a specular highlight for the glossy spot.
fn shade(dx: i64, dy: i64, radius: i64, base: Color) -> Color {
    let r2 = radius * radius;
    // Surface normal z component (sphere equation: nx=dx, ny=dy, nz=sqrt(r²-dx²-dy²))
    let nz = (r2 - dx * dx - dy * dy).max(0).isqrt();

    // Diffuse: dot(normal, light) / (|normal| * 1024)
    // |normal| = radius (since nx²+ny²+nz²=r²). The light wraps round to the far limb, which
    // is dim and not black.
    let dot = dx * LIGHT_X + dy * LIGHT_Y + nz * LIGHT_Z;
    let diffuse = ((dot / radius).clamp(-1024, 1024) + 1024) / 2;

    // Specular: reflect = 2 * dot(n,l) * n - l, how close its z is to the viewer,
    // raised to the 4th power for shininess.
    let reflect_z = (2 * dot * nz / r2 - LIGHT_Z).max(0);
    let spec2 = reflect_z * reflect_z / 1024;
    let spec4 = spec2 * spec2 / 1024;

    // Diffuse + specular
    let channel = |c: u8| ((c as i64 * diffuse / 1024) + spec4 * 200 / 1024).min(255) as u8;
    Color::rgb(channel(base.r), channel(base.g), channel(base.b))
}

/// How many nested circles draw one sphere.
const SHADE_STEPS: i32 = 36;

/// Draw a 3D-looking sphere with specular highlight and shading, light at upper-left.
///
/// The sphere is a smooth-edged disc under a stack of filled circles, which shrink toward the
/// specular highlight as they step from the far limb to the highlight, each in the shading at
/// its step's point. Each circle lies inside the one before it.
fn draw_sphere(fb: &mut Surface, sphere: &Sphere, scale: i32) {
    let at = |v: i64| ((v * i64::from(scale)) >> 10) as i32;
    let (cx, cy) = (at(sphere.x), at(sphere.y));
    let radius = sphere.radius * scale;
    let (red, green, blue) = sphere.color;
    let r = radius as f32;
    // The highlight, where the normal is halfway between the light and the viewer.
    let (hx, hy) = (-0.27 * r, -0.27 * r);
    // The far limb, opposite the highlight.
    let (ex, ey) = (0.67 * r, 0.67 * r);
    for i in 0..SHADE_STEPS {
        let t = i as f32 / (SHADE_STEPS - 1) as f32;
        let (qx, qy) = (ex + (hx - ex) * t, ey + (hy - ey) * t);
        let color = shade(qx as i64, qy as i64, radius.into(), Color::rgb(red, green, blue));
        if i == 0 {
            smooth::disc(fb, cx - radius, cy - radius, 2 * radius, color);
            continue;
        }
        let ring = (r * (1.0 - 0.95 * t)) as i32;
        let (ox, oy) = ((hx * t) as i32, (hy * t) as i32);
        shapes::fill_circle(fb, cx + ox, cy + oy, ring.max(1), color);
    }
}
