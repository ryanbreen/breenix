//! Bounce's spheres and the figures over them, drawn.
use libbui::text::{self, Align};
use libbui::tree::Tree;
use libbui::{InputState, Rect, Theme};
use libgfx::color::Color;
use libgfx::surface::{self, Format, Surface};
use libgfx::{blit, shapes, smooth};
use std::cell::RefCell;

use super::fps::FpsCounter;
use super::sim::{Simulation, Sphere, NUM_SPHERES};
use crate::scene::{Area, Scene, HEIGHT, WIDTH};
use crate::status;

const BACK: Color = Color::rgb(10, 10, 25);

pub struct Bounce {
    pub sim: Simulation,
    area: Area,
    fps: FpsCounter,
    /// The last frame's time in UI milliseconds.
    now_ms: u64,
    pictures: RefCell<Option<Pictures>>,
}

impl Bounce {
    pub fn new(now_ms: u64) -> Self {
        Self { sim: Simulation::new(WIDTH, HEIGHT), area: Area::START, fps: FpsCounter::new(now_ms), now_ms, pictures: RefCell::default() }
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
        self.pictures.take();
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
        let mut pictures = self.pictures.borrow_mut();
        if pictures.is_none() {
            *pictures = Pictures::new(&self.sim.spheres, self.area.scale);
        }
        draw_spheres(fb, &self.sim.spheres, self.area.scale, pictures.as_ref());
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
            value: libjson::json!({"vx": s.vx, "vy": s.vy}),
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

/// A 3D-looking sphere with specular highlight and shading, light at upper-left.
///
/// The sphere is a smooth-edged disc under a stack of filled circles, which shrink toward the
/// specular highlight as they step from the far limb to the highlight, each in the shading at
/// its step's point. Each circle lies inside the one before it.
struct Ball {
    /// The disc's box, in device pixels.
    x: i32,
    y: i32,
    radius: i32,
    base: Color,
}

impl Ball {
    fn of(sphere: &Sphere, scale: i32) -> Self {
        let at = |v: i64| ((v * i64::from(scale)) >> 10) as i32;
        let radius = sphere.radius * scale;
        let (red, green, blue) = sphere.color;
        Self { x: at(sphere.x) - radius, y: at(sphere.y) - radius, radius, base: Color::rgb(red, green, blue) }
    }

    fn meets(&self, other: &Self) -> bool {
        let apart = |a: i32, aw: i32, b: i32, bw: i32| a + aw <= b || b + bw <= a;
        !apart(self.x, 2 * self.radius, other.x, 2 * other.radius) && !apart(self.y, 2 * self.radius, other.y, 2 * other.radius)
    }

    /// The shading `i` steps from the far limb, which is opposite the highlight.
    fn color(&self, i: i32) -> Color {
        let (r, t) = (self.radius as f32, i as f32 / (SHADE_STEPS - 1) as f32);
        // The highlight, where the normal is halfway between the light and the viewer.
        let (from, to) = (0.67 * r, -0.27 * r);
        let q = (from + (to - from) * t) as i64;
        shade(q, q, self.radius.into(), self.base)
    }

    fn disc(&self, fb: &mut Surface) {
        smooth::disc(fb, self.x, self.y, 2 * self.radius, self.color(0));
    }

    fn circles(&self, fb: &mut Surface) {
        let r = self.radius as f32;
        for i in 1..SHADE_STEPS {
            let t = i as f32 / (SHADE_STEPS - 1) as f32;
            let ring = (r * (1.0 - 0.95 * t)) as i32;
            let off = (-0.27 * r * t) as i32;
            let (cx, cy) = (self.x + self.radius + off, self.y + self.radius + off);
            shapes::fill_circle(fb, cx, cy, ring.max(1), self.color(i));
        }
    }
}

/// The spheres, drawn once: a frame copies them. The top row has each sphere on the
/// background, and the row under it the circles alone.
struct Pictures {
    sheet: Surface,
    /// Where each sphere's column starts.
    columns: [i32; NUM_SPHERES],
    row: i32,
}

impl Pictures {
    fn new(spheres: &[Sphere; NUM_SPHERES], scale: i32) -> Option<Self> {
        let side = |s: &Sphere| 2 * s.radius * scale;
        let (mut columns, mut width) = ([0; NUM_SPHERES], 0);
        for (column, sphere) in columns.iter_mut().zip(spheres) {
            *column = width;
            width += side(sphere);
        }
        let row = spheres.iter().map(side).max().unwrap_or(0);
        let mut sheet = Surface::new(width as usize, 2 * row as usize, Format::BGRA_PREMULTIPLIED).ok()?;
        sheet.batch(|fb| {
            shapes::fill_rect(fb, 0, 0, width, row, BACK);
            for (&x, sphere) in columns.iter().zip(spheres) {
                let ball = Ball { x, y: 0, ..Ball::of(sphere, scale) };
                ball.disc(fb);
                ball.circles(fb);
                Ball { y: row, ..ball }.circles(fb);
            }
        });
        sheet.error().is_none().then_some(Self { sheet, columns, row })
    }
}

/// Draw the spheres on the background, each over the ones before it.
///
/// One that is clear of the others is a copy of its picture, and all of those share a draw.
/// Where the boxes of two meet, the disc's smooth edge blends with what is under it.
fn draw_spheres(fb: &mut Surface, spheres: &[Sphere; NUM_SPHERES], scale: i32, pictures: Option<&Pictures>) {
    let balls = spheres.each_ref().map(|s| Ball::of(s, scale));
    let Some(pictures) = pictures else {
        for ball in &balls {
            ball.disc(fb);
            ball.circles(fb);
        }
        return;
    };
    let mut clear = Vec::with_capacity(NUM_SPHERES);
    for (i, ball) in balls.iter().enumerate() {
        let (x, side) = (pictures.columns[i], 2 * ball.radius);
        let place = surface::Rect { x: ball.x, y: ball.y, w: side, h: side };
        if balls.iter().enumerate().any(|(j, other)| j != i && ball.meets(other)) {
            ball.disc(fb);
            blit::blit_over_parts(fb, &pictures.sheet, &[(place, (x, pictures.row))]);
        } else {
            clear.push((place, (x, 0)));
        }
    }
    blit::blit_parts(fb, &pictures.sheet, &clear, 1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_of_the_spheres_are_the_spheres() {
        let mut met = 0;
        for scale in [1, 2] {
            let mut bounce = Bounce::new(0);
            let pictures = Pictures::new(&bounce.sim.spheres, scale).unwrap();
            for frame in 0..150 {
                bounce.advance(48);
                let spheres = &bounce.sim.spheres;
                let [mut copied, mut drawn] = [0; 2].map(|_| Surface::logical(WIDTH, HEIGHT, scale as u32));
                for (fb, pictures) in [(&mut copied, Some(&pictures)), (&mut drawn, None)] {
                    fb.clear(BACK);
                    draw_spheres(fb, spheres, scale, pictures);
                }
                let balls = spheres.each_ref().map(|s| Ball::of(s, scale));
                met += usize::from(balls.iter().enumerate().any(|(i, b)| balls[..i].iter().any(|o| b.meets(o))));
                for y in 0..drawn.height() {
                    for x in 0..drawn.width() {
                        assert!(copied.get_pixel(x, y) == drawn.get_pixel(x, y), "frame {frame} at {scale}: ({x}, {y})");
                    }
                }
            }
        }
        assert!((20..280).contains(&met), "{met} frames of 300 with spheres that meet");
    }
}
