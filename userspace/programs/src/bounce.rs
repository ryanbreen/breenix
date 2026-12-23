//! Bouncing spheres demo for Breenix.
//!
//! Renders 3D-looking spheres with specular highlights that bounce off screen
//! edges and collide with each other using elastic collision physics. Plus and minus, or the
//! wheel, change their speed, and a click kicks the sphere under it, or the whole set.
//!
//! Created for Gus!

#[path = "bounce/fps.rs"]
mod fps;
#[path = "bounce/scene.rs"]
mod balls;
#[path = "demos/scene.rs"]
mod scene;
#[path = "bounce/sim.rs"]
mod sim;
#[path = "demos/status.rs"]
mod status;

use balls::Bounce;
use breengel::app::{run, App, AppError, Ui, UiEvent};
use breengel::tree::Tree;
use breengel::{Handled, Surface, Theme};
use libbui::shortcut::types_text;
use scene::{Area, Scene, HEIGHT, WIDTH};

impl App for Bounce {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled {
        match event {
            UiEvent::Layout => {
                ui.set_animating(true);
                let (w, h) = ui.size();
                self.resize(Area { w, h, scale: ui.scale() as i32 });
            }
            UiEvent::Frame { elapsed_ms } => {
                self.advance(*elapsed_ms);
                self.frame_at(ui.now_ms());
            }
            // The press that raised the window or gave it the keyboard only does that.
            UiEvent::Pointer(input) if !ui.raised_window() && self.pointer(input) => {}
            UiEvent::Wheel { dy, .. } => {
                for _ in 0..dy.unsigned_abs() {
                    self.sim.change_speed(*dy > 0);
                }
            }
            UiEvent::Key(key) if types_text(key) && matches!(key.text, "+" | "=" | "-") => {
                self.sim.change_speed(key.text != "-");
            }
            _ => return Handled::NoChange,
        }
        Handled::Redraw
    }
    fn draw(&mut self, fb: &mut Surface, _: &Theme) {
        self.count_frame();
        Scene::draw(self, fb);
    }
    fn tree(&self) -> Tree {
        Scene::tree(self)
    }
}

fn main() -> Result<(), AppError> {
    println!("Bounce spheres demo starting (for Gus!)");
    run(Bounce::TITLE, (WIDTH, HEIGHT), &mut Bounce::new(breengel::clock::now_ns() / 1_000_000))
}
