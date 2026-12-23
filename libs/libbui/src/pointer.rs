//! The pointer's shape: an I-beam over text, a hand over a link, and arrows over a divider.
//!
//! A widget that sees the pointer over itself asks for a shape with [`want`] while it handles the
//! event, so an app only passes its pointer events on. The window loop
//! takes the request after each pointer event with [`take`] and tells the desktop. Without a
//! request the pointer is the arrow. An app calls `want` itself for a part it draws, such as a link.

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
    /// Arrows left and right, over a divider between columns.
    ResizeColumns,
}

static WANTED: AtomicU8 = AtomicU8::new(Shape::Arrow as u8);

/// Ask for `shape` where the pointer is now. The last request during an event stands.
pub fn want(shape: Shape) {
    WANTED.store(shape as u8, Ordering::Relaxed);
}

/// The shape asked for since the last `take`.
pub fn take() -> Shape {
    let wanted = WANTED.swap(Shape::Arrow as u8, Ordering::Relaxed);
    [Shape::Text, Shape::Hand, Shape::ResizeColumns].into_iter().find(|s| *s as u8 == wanted).unwrap_or_default()
}
