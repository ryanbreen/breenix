//! The pointer's shape: an I-beam over text, a hand over a link, and arrows over a divider.
//!
//! A widget that sees the pointer over itself asks for a shape with [`want`] while it handles the
//! event, so an app only passes its pointer events on. The window loop
//! takes the request after each pointer event with [`take`] and tells the desktop. Without a
//! request the pointer is the arrow. An app calls `want` itself for a part it draws, such as a link.
//!
//! A menu also comes and goes under a pointer that stays still. It says so with [`cover`], and
//! [`Followed`] settles the shape for a loop after each event.

use core::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Shape {
    #[default]
    Arrow,
    /// An I-beam, over text a press puts the caret in.
    Text,
    /// A hand, over something a press follows.
    Hand,
    /// Arrows left and right, over a divider between columns or a box's side.
    ResizeColumns,
    /// Arrows up and down, over a divider between rows or a box's top or foot.
    ResizeRows,
    /// Arrows to the upper left and the lower right, over a box's corner there.
    ResizeFalling,
    /// Arrows to the lower left and the upper right.
    ResizeRising,
    /// None at all: the window draws what the hand holds there itself.
    Hidden,
}

static WANTED: AtomicU8 = AtomicU8::new(Shape::Arrow as u8);

/// Ask for `shape` where the pointer is now. The last request during an event stands.
pub fn want(shape: Shape) {
    WANTED.store(shape as u8, Ordering::Relaxed);
}

/// The shape asked for since the last `take`.
pub fn take() -> Shape {
    let wanted = WANTED.swap(Shape::Arrow as u8, Ordering::Relaxed);
    [Shape::Text, Shape::Hand, Shape::ResizeColumns, Shape::ResizeRows, Shape::ResizeFalling, Shape::ResizeRising, Shape::Hidden].into_iter().find(|s| *s as u8 == wanted).unwrap_or_default()
}

/// 1 when a menu has opened since the loop last looked, 2 when one has closed.
static COVERED: AtomicU8 = AtomicU8::new(0);

/// A menu opened, and has the pointer, or closed, and what lies under the pointer has it again.
pub(crate) fn cover(open: bool) {
    COVERED.store(if open { 1 } else { 2 }, Ordering::Relaxed);
}

/// The shape as a window's loop follows it, and as the desktop last heard it.
#[derive(Debug, Default)]
pub struct Followed {
    shape: Shape,
    told: Shape,
}

impl Followed {
    /// The app has had an event, a `pointer` one or another. `again` gives it the pointer once
    /// more where it is, with no press or release: a menu that closed does not know what it lay
    /// over.
    pub fn after(&mut self, pointer: bool, again: impl FnOnce()) {
        if pointer {
            self.shape = take();
        }
        match COVERED.swap(0, Ordering::Relaxed) {
            1 => self.shape = Shape::Arrow,
            2 => {
                take();
                again();
                self.shape = take();
            }
            _ => {}
        }
    }

    /// The shape, if the desktop has not heard it yet.
    pub fn news(&mut self) -> Option<Shape> {
        let news = self.shape != self.told;
        self.told = self.shape;
        news.then_some(self.shape)
    }
}
