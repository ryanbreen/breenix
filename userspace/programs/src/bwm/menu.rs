//! The session menu: in a desktop session (`BREENIX_SESSION=desktop`) a press on the taskbar's
//! name opens a panel below it whose one item logs out. Outside a session the name is a label.
//! This is the menu's state and its places; `chrome` draws it.

use super::*;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

/// The panel's place below the bar, its width, the item's height, and the space around the
/// item. The sizes leave room for the item's name at the largest `font.size`.
const LEFT: i32 = 4;
const BELOW: i32 = 4;
const WIDTH: i32 = 144;
const ITEM: i32 = 28;
const MARGIN: i32 = 4;

pub(super) const LOG_OUT: &[u8] = b"Log out";

const NONE: u8 = 0;
const CLOSED: u8 = 1;
const OPEN: u8 = 2;
/// Open, with the pointer over the item.
const LIT: u8 = 3;
static STATE: AtomicU8 = AtomicU8::new(NONE);

/// What a press did.
#[derive(Debug, PartialEq)]
pub(super) enum Press {
    Nothing,
    /// The menu opened or closed.
    Changed,
    LogOut,
}

fn inside([x0, y0, x1, y1]: look::Rect, (x, y): (i32, i32)) -> bool {
    x >= x0 && x < x1 && y >= y0 && y < y1
}

/// Give the name its menu: bwm calls this once at start in a desktop session.
pub(super) fn enable() { STATE.store(CLOSED, Relaxed); }

pub(super) fn enabled() -> bool { STATE.load(Relaxed) != NONE }

/// The open panel and its item in pixels, and whether the pointer is over the item.
pub(super) fn open() -> Option<(look::Rect, look::Rect, bool)> {
    let state = STATE.load(Relaxed);
    if state < OPEN { return None; }
    let (x, y) = (pxi(LEFT), px(look().taskbar_height) as i32 + pxi(BELOW));
    let panel = [x, y, x + pxi(WIDTH), y + pxi(ITEM + 2 * MARGIN)];
    let m = pxi(MARGIN);
    Some((panel, [panel[0] + m, panel[1] + m, panel[2] - m, panel[3] - m], state == LIT))
}

/// Whether the open panel covers a point, and so takes its clicks.
pub(super) fn covers(x: i32, y: i32) -> bool {
    open().is_some_and(|(panel, _, _)| inside(panel, (x, y)))
}

/// A press on the taskbar or the panel, where `name` is the part of the bar that opens it.
pub(super) fn press(name: look::Rect, at: (i32, i32)) -> Press {
    match open() {
        None if enabled() && inside(name, at) => {
            STATE.store(OPEN, Relaxed);
            Press::Changed
        }
        None => Press::Nothing,
        // The panel's margin is no item.
        Some((panel, item, _)) if inside(panel, at) && !inside(item, at) => Press::Nothing,
        Some((_, item, _)) => {
            STATE.store(CLOSED, Relaxed);
            if inside(item, at) { Press::LogOut } else { Press::Changed }
        }
    }
}

/// Whether a press at a point is the menu's: on the taskbar or the open panel.
pub(super) fn takes(at: (i32, i32)) -> bool {
    at.1 < px(look().taskbar_height) as i32 || covers(at.0, at.1)
}

/// Close the open menu for a fresh press of any button elsewhere, also one a window took;
/// whether it closed.
pub(super) fn dismiss(routed: &pointer_route::Routed, at: (i32, i32)) -> bool {
    routed.fresh_press && !takes(at) && close()
}

/// Close the menu; whether it was open.
pub(super) fn close() -> bool {
    let open = open().is_some();
    if open { STATE.store(CLOSED, Relaxed); }
    open
}

/// Light the item under the pointer. Returns the item when that changed.
pub(super) fn hover(at: (i32, i32)) -> Option<look::Rect> {
    let (_, item, lit) = open()?;
    let over = inside(item, at);
    if over == lit { return None; }
    STATE.store(if over { LIT } else { OPEN }, Relaxed);
    Some(item)
}
