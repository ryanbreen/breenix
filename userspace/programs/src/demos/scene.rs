//! What the animated demos have in common. A scene moves and draws itself and does not know
//! its window, so `tools/gfx-refgen/gallery` draws the same scenes on the host.
use libbui::tree::Tree;
use libbui::InputState;
use libgfx::surface::Surface;

/// The demos' windows, in logical units.
pub const WIDTH: i32 = 400;
pub const HEIGHT: i32 = 300;

/// A scene's size in logical units, and the device pixels to each. Things move in logical
/// units and are drawn at the nearest device pixel, so motion is as fine as the display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub w: i32,
    pub h: i32,
    pub scale: i32,
}

impl Area {
    /// The area a scene starts with, before its window has said better.
    pub const START: Self = Self { w: WIDTH, h: HEIGHT, scale: 1 };
}

pub trait Scene {
    /// The window's title.
    const TITLE: &'static str;
    fn resize(&mut self, area: Area);
    fn advance(&mut self, elapsed_ms: u64);
    /// The pointer moved, or its button changed. Whether that changed the scene.
    fn pointer(&mut self, _input: &InputState) -> bool {
        false
    }
    fn draw(&self, fb: &mut Surface);
    fn tree(&self) -> Tree;
}
