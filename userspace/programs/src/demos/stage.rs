//! A demo's window: breengel's app runner, playing a scene.
use breengel::app::{run, App, AppError, Ui, UiEvent};
use breengel::tree::Tree;
use breengel::{Handled, Surface, Theme};

use crate::scene::{Area, Scene, HEIGHT, WIDTH};

struct Stage<S>(S);

impl<S: Scene> App for Stage<S> {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled {
        let changed = match event {
            UiEvent::Layout => {
                ui.set_animating(true);
                let (w, h) = ui.size();
                self.0.resize(Area { w, h, scale: ui.scale() as i32 });
                true
            }
            UiEvent::Frame { elapsed_ms } => {
                self.0.advance(*elapsed_ms);
                true
            }
            UiEvent::Pointer(input) => self.0.pointer(input),
            _ => false,
        };
        if changed { Handled::Redraw } else { Handled::NoChange }
    }
    fn draw(&mut self, fb: &mut Surface, _: &Theme) {
        self.0.draw(fb);
    }
    fn tree(&self) -> Tree {
        self.0.tree()
    }
}

/// Play `scene` in a window of the demos' size until it is closed.
pub fn play<S: Scene>(scene: S) -> Result<(), AppError> {
    run(S::TITLE, (WIDTH, HEIGHT), &mut Stage(scene))
}
