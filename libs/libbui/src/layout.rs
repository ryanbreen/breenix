use core::sync::atomic::{AtomicU64, Ordering};

// Conservative process-wide invalidation: windows publish the same monotonic version.
static LAYOUT_VERSION: AtomicU64 = AtomicU64::new(1);

pub fn layout_version() -> u64 { LAYOUT_VERSION.load(Ordering::Relaxed) }

/// Report changed hit-test geometry before committing its pixels and semantic tree.
pub fn layout_changed() { LAYOUT_VERSION.fetch_add(1, Ordering::Relaxed); }

use alloc::vec::Vec;

use crate::rect::Rect;
use crate::theme::Theme;

/// A window's `device` pixels in logical units of `scale` pixels. Part of a unit counts as a whole
/// one, so what fills the logical size covers the last row and column of a window of an odd size.
pub fn logical(device: usize, scale: u32) -> i32 {
    device.div_ceil(scale.max(1) as usize) as i32
}

/// The part of `area` an app lays its content out in: `area` without the look's content inset
/// on its four sides, at `scale` pixels to the logical unit (ruling DEV-545). An app's
/// backgrounds still reach its window's edges.
pub fn content_rect(area: Rect, scale: u32) -> Rect {
    let inset = Theme::active().content_inset * scale as i32;
    Rect::new(area.x + inset, area.y + inset, (area.w - 2 * inset).max(0), (area.h - 2 * inset).max(0))
}

/// Lay out `count` items horizontally within `container`.
///
/// Returns a `Vec<Rect>` of `count` items, each `item_width` wide and the
/// full height of the container, spaced `spacing` pixels apart.
pub fn h_stack(container: &Rect, item_width: i32, count: usize, spacing: i32) -> Vec<Rect> {
    layout_changed();
    let mut rects = Vec::with_capacity(count);
    let mut x = container.x;
    for _ in 0..count {
        rects.push(Rect::new(x, container.y, item_width, container.h));
        x += item_width + spacing;
    }
    rects
}

/// Lay out `count` items vertically within `container`.
///
/// Returns a `Vec<Rect>` of `count` items, each `item_height` tall and the
/// full width of the container, spaced `spacing` pixels apart.
pub fn v_stack(container: &Rect, item_height: i32, count: usize, spacing: i32) -> Vec<Rect> {
    layout_changed();
    let mut rects = Vec::with_capacity(count);
    let mut y = container.y;
    for _ in 0..count {
        rects.push(Rect::new(container.x, y, container.w, item_height));
        y += item_height + spacing;
    }
    rects
}

/// Center a rectangle of size (`w`, `h`) within `container`.
pub fn center(container: &Rect, w: i32, h: i32) -> Rect {
    layout_changed();
    Rect::new(
        container.x + (container.w - w) / 2,
        container.y + (container.h - h) / 2,
        w,
        h,
    )
}

/// Right-align a rectangle of size (`w`, `h`) within `container` with a right margin.
pub fn align_right(container: &Rect, w: i32, h: i32, margin: i32) -> Rect {
    layout_changed();
    Rect::new(
        container.x + container.w - w - margin,
        container.y + (container.h - h) / 2,
        w,
        h,
    )
}
