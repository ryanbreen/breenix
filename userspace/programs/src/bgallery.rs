//! Widget Gallery: the shared desktop parts in their states, with a live copy of each to try
//! (ruling DEV-651 (4)). This file hands the gallery to breengel's app runner. The pages
//! (`bgallery/pages/`) and their layout (`bgallery/app.rs`) draw through libbui alone, so
//! `tools/gfx-refgen/gallery` draws the same pages on the host.
#[path = "bgallery/app.rs"]
mod app;
#[path = "bgallery/page.rs"]
mod page;
#[path = "bgallery/pages/mod.rs"]
mod pages;

use app::{Gallery, HEIGHT, TITLE, WIDTH};
use breengel::app::{run, App, AppError, Ui, UiEvent};
use breengel::{Handled, Surface, Theme};
use libbui::tree::Tree;

/// The timer a held press on a scroll bar's track scrolls on by.
const SCROLL: u64 = 1;

impl App for Gallery {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled {
        let changed = match event {
            UiEvent::Layout => {
                let (w, h) = ui.size();
                self.resize(w, h);
                self.relayout();
                true
            }
            UiEvent::Pointer(input) => self.pointer(input),
            UiEvent::SecondaryPress { x, y } => self.secondary(*x, *y),
            UiEvent::Wheel { dy, .. } => self.wheel(*dy),
            UiEvent::Timer { id: SCROLL, .. } => self.tick(ui.now_ms()),
            UiEvent::Key(key) => {
                self.set_time(ui.now_ms());
                self.key(key)
            }
            _ => false,
        };
        if let Some(delay_ms) = self.wake() {
            ui.timer(SCROLL, delay_ms, 0);
        }
        if changed { Handled::Redraw } else { Handled::NoChange }
    }
    fn draw(&mut self, fb: &mut Surface, _: &Theme) {
        Gallery::draw(self, fb);
    }
    fn tree(&self) -> Tree {
        Gallery::tree(self)
    }
}

fn main() -> Result<(), AppError> {
    run(TITLE, (WIDTH, HEIGHT), &mut Gallery::new(WIDTH, HEIGHT))
}
