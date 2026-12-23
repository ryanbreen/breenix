//! The particles, drawn.
use libbui::tree::Tree;
use libgfx::color::Color;
use libgfx::smooth;
use libgfx::surface::Surface;

use super::sim::Simulation;
use crate::scene::{Area, Scene, HEIGHT, WIDTH};
use crate::status;

const BACK: Color = Color::rgb(15, 20, 35);

pub struct Particles {
    sim: Simulation,
    area: Area,
}

impl Particles {
    pub fn new() -> Self {
        Self { sim: Simulation::new(WIDTH, HEIGHT), area: Area::START }
    }
}

impl Scene for Particles {
    const TITLE: &'static str = "Particles";
    fn resize(&mut self, area: Area) {
        self.area = area;
        self.sim.resize(area.w, area.h);
    }
    fn advance(&mut self, elapsed_ms: u64) {
        self.sim.advance(elapsed_ms);
    }
    fn draw(&self, fb: &mut Surface) {
        fb.clear(BACK);
        let s = self.area.scale;
        for p in &self.sim.particles {
            // Positions are 1/256ths of a logical unit.
            let (x, y, r) = (p.x * s / 256, p.y * s / 256, p.radius * s);
            smooth::disc(fb, x - r, y - r, 2 * r, Color::rgb(p.color.r, p.color.g, p.color.b));
            if p.radius > 6 {
                let shine = (r / 2).max(4);
                smooth::disc(fb, x - r / 3 - shine / 2, y - r / 3 - shine / 2, shine, Color::WHITE);
            }
        }
    }
    fn tree(&self) -> Tree {
        let objects: Vec<_> = self.sim.particles.iter().map(|p| status::Object {
            bounds: [p.px() - p.radius, p.py() - p.radius, p.radius * 2, p.radius * 2].map(i64::from),
            value: serde_json::json!({"vx": p.vx, "vy": p.vy}),
        }).collect();
        status::build("particles", 100, self.sim.epochs(), self.sim.all_inside(), self.area, "particle", &objects)
    }
}
