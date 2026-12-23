//! Where a floating panel goes: the context menu, the popover, and the tooltip share it, so
//! each keeps its panel and the panel's shadow inside the window the same way.

use super::group;
use crate::{Rect, Theme};

/// A side of a control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Above,
    Below,
    Left,
    Right,
}

/// The part of `within` a floating panel may cover, so that its shadow stays inside too.
pub(crate) fn room(within: Rect, theme: &Theme) -> Rect {
    let reach = group::floating_reach(&Rect::new(0, 0, 0, 0), theme);
    let (left, top) = (within.x - reach.x, within.y - reach.y);
    let (right, bottom) = (within.right() - reach.right(), within.bottom() - reach.bottom());
    Rect::new(left, top, (right - left).max(0), (bottom - top).max(0))
}

/// A start in `lo..hi` for a panel `size` long: `after`, or ending at `before` when only that
/// fits, and then moved as little as it must to stay inside.
pub(crate) fn along(after: i32, before: i32, size: i32, lo: i32, hi: i32) -> i32 {
    let start = if after + size > hi && before - size >= lo { before - size } else { after };
    start.min(hi - size).max(lo)
}

/// A `w` by `h` panel `gap` off `anchor`'s `side`, centred on it, or off the opposite side when
/// only that has the room; then moved as little as it must to stay in `room`. Where it would
/// cover the anchor on both, it goes below or above instead of beside, or right or left instead
/// of above and below. With the panel comes the side it is on, unless it had to cover the anchor.
pub(crate) fn beside(anchor: Rect, side: Side, gap: i32, size: (i32, i32), room: Rect) -> (Rect, Option<Side>) {
    let first = on_axis(anchor, side, gap, size, room);
    let across = if matches!(side, Side::Left | Side::Right) { Side::Below } else { Side::Right };
    match first.1 {
        Some(_) => first,
        None => Some(on_axis(anchor, across, gap, size, room)).filter(|p| p.1.is_some()).unwrap_or(first),
    }
}

/// `beside`, on `side` or its opposite alone.
fn on_axis(anchor: Rect, side: Side, gap: i32, (w, h): (i32, i32), room: Rect) -> (Rect, Option<Side>) {
    let near = |low: i32, high: i32, size: i32, lo: i32, hi: i32, first_low: bool| {
        // `along` tries the far side first; mirrored, it tries the near one.
        if first_low { -along(-(low - gap), -(high + gap), size, -hi, -lo) - size } else { along(high + gap, low - gap, size, lo, hi) }
    };
    let middle = |centre: i32, size: i32, lo: i32, hi: i32| (centre - size / 2).min(hi - size).max(lo);
    let (x, y) = match side {
        Side::Left | Side::Right => (
            near(anchor.x, anchor.right(), w, room.x, room.right(), side == Side::Left),
            middle(anchor.center_y(), h, room.y, room.bottom()),
        ),
        Side::Above | Side::Below => (
            middle(anchor.center_x(), w, room.x, room.right()),
            near(anchor.y, anchor.bottom(), h, room.y, room.bottom(), side == Side::Above),
        ),
    };
    let panel = Rect::new(x, y, w, h);
    let across = matches!(side, Side::Left | Side::Right);
    let on = if across && panel.x >= anchor.right() {
        Some(Side::Right)
    } else if across && panel.right() <= anchor.x {
        Some(Side::Left)
    } else if !across && panel.y >= anchor.bottom() {
        Some(Side::Below)
    } else if !across && panel.bottom() <= anchor.y {
        Some(Side::Above)
    } else {
        None
    };
    (panel, on)
}
