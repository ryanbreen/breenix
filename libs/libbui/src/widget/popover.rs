//! A popover: a floating panel beside the control that opened it, with an arrow that points at
//! the control. The panel, its arrow, and closing are the popover's; what is in it is the app's.
//!
//! ```ignore
//! // A click on the control opens it. The app keeps it while it is open:
//! popover = Some(Popover::open("Colors", button.rect, Side::Right, (240, 180), window, theme));
//!
//! // While it is open, pointer events and keys go to it, not to the window beneath:
//! if let Some(p) = &mut popover {
//!     match p.update(&input) {                          // or p.key(&key_input)
//!         PopoverEvent::Closed => drop(popover.take()), // and keep the press from the window
//!         _ => content.update(&input),
//!     }
//! }
//! // Draw it over the window's content, and then what is in it, inside `p.rect()`:
//! p.draw(fb, theme);
//! ```
//!
//! It opens on the side asked for, centred on the control, or on the opposite side when only
//! that has the room, and moves along the control to stay inside `within`. Where neither has the
//! room it opens on one of the other two sides, and where no side has it, it covers the control
//! and has no arrow. A press outside it closes it, one on its own control included, and Escape
//! does too. A press inside that is dragged out of it leaves it open.

use alloc::string::String;
use alloc::vec::Vec;

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use super::placement::{beside, room};
pub use super::placement::Side;
use super::{group, Widget};
use crate::tree::{Flag, Node, Role};
use crate::{InputState, Key, KeyInput, Rect, Theme};

/// The arrow's length, half its base, and the space between its tip and the control.
const ARROW: i32 = 8;
const HALF: i32 = 9;
const CLEAR: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverEvent {
    None,
    /// The app drops it, and passes the input that closed it to no other control.
    Closed,
}

#[derive(Clone, Debug)]
pub struct Popover {
    name: String,
    anchor: Rect,
    side: Side,
    rect: Rect,
    /// The side of the control it is on, unless it covers the control.
    on: Option<Side>,
}

impl Popover {
    /// How far the panel stands off its control.
    pub const GAP: i32 = ARROW + CLEAR;

    /// Open a panel `size` large beside `anchor`, inside `within` (logical units).
    pub fn open(name: impl Into<String>, anchor: Rect, side: Side, size: (i32, i32), within: Rect, theme: &Theme) -> Self {
        let empty = Rect::new(0, 0, 0, 0);
        let mut popover = Self { name: name.into(), anchor, side, rect: empty, on: None };
        popover.set_place(anchor, size, within, theme);
        popover
    }

    /// Place it again, as after a resize.
    pub fn set_place(&mut self, anchor: Rect, size: (i32, i32), within: Rect, theme: &Theme) {
        self.anchor = anchor;
        (self.rect, self.on) = beside(anchor, self.side, Self::GAP, size, room(within, theme));
        crate::layout::layout_changed();
    }

    /// The panel, without its arrow and shadow.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// What it draws over: the panel, its arrow, and its shadow.
    pub fn covers(&self, theme: &Theme) -> Rect {
        let r = group::floating_reach(&self.rect, theme);
        let (mut x, mut y, mut right, mut bottom) = (r.x, r.y, r.right(), r.bottom());
        match self.on {
            Some(Side::Right) => x = x.min(self.rect.x - Self::GAP),
            Some(Side::Left) => right = right.max(self.rect.right() + Self::GAP),
            Some(Side::Below) => y = y.min(self.rect.y - Self::GAP),
            Some(Side::Above) => bottom = bottom.max(self.rect.bottom() + Self::GAP),
            None => {}
        }
        Rect::new(x, y, right - x, bottom - y)
    }

    /// The left button and the pointer. What does not close it is for the app's content.
    pub fn update(&mut self, input: &InputState) -> PopoverEvent {
        if input.mouse_pressed && !self.rect.contains(input.mouse_x, input.mouse_y) { self.close() } else { PopoverEvent::None }
    }

    /// A key while it is open: Escape closes it.
    pub fn key(&mut self, input: &KeyInput<'_>) -> PopoverEvent {
        if input.key == Key::Escape { self.close() } else { PopoverEvent::None }
    }

    fn close(&mut self) -> PopoverEvent {
        crate::layout::layout_changed();
        PopoverEvent::Closed
    }

    /// Draw the empty panel and its arrow.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        // The arrow joins the panel's hairline: its edge first, then its fill over both edges.
        let line = theme.border_width;
        // A square look edges the arrow in its solid shadow, as it does the panel.
        if theme.radius == 0 {
            self.draw_arrow(fb, -1, 1, theme.group.shadow, theme);
        }
        group::draw_floating(fb, &self.rect, theme);
        self.draw_arrow(fb, 0, line, theme.border, theme);
        self.draw_arrow(fb, line, line, theme.group.back, theme);
    }

    /// The arrow's outline moved `inward` toward the panel, its sides `inward` inside the
    /// arrow's edge, and its base `under` inside the panel.
    fn draw_arrow(&self, fb: &mut FrameBuf, inward: i32, under: i32, color: Color, theme: &Theme) {
        let Some(on) = self.on else { return };
        let (r, a) = (self.rect, self.anchor);
        let across = matches!(on, Side::Left | Side::Right);
        // It points at the control's middle, clear of the panel's corners.
        let clear = theme.group.radius + HALF + theme.border_width;
        let (centre, lo, hi) = if across { (a.center_y(), r.y, r.bottom()) } else { (a.center_x(), r.x, r.right()) };
        if hi - lo < 2 * clear {
            return;
        }
        let centre = centre.clamp(lo + clear, hi - clear);
        let s = fb.ui_scale() as i32;
        // Moving a side in by one unit moves the tip by the hypotenuse over the half base.
        let hypotenuse = libgfx::symbols::sqrt((ARROW * ARROW + HALF * HALF) as f32);
        let back = (inward * s) as f32 * hypotenuse / HALF as f32;
        let (length, half) = ((ARROW + under) * s, HALF * s);
        // Room for the edge drawn outside the outline, and for a base inside the panel.
        let pad = 4 * s;
        let (deep, wide) = (length + pad, 2 * (half + pad));
        let (x, y, w, h) = match on {
            Side::Right => ((r.x + under) * s - deep, centre * s - wide / 2, deep, wide),
            Side::Left => ((r.right() - under) * s, centre * s - wide / 2, deep, wide),
            Side::Below => (centre * s - wide / 2, (r.y + under) * s - deep, wide, deep),
            Side::Above => (centre * s - wide / 2, (r.bottom() - under) * s, wide, deep),
        };
        let key = 0xA220_0000_0000_0000u64 | (on as u64) << 32 | ((inward + 8) as u64 & 0xff) << 16 | (under as u64 & 0xff) << 8 | s as u64 & 0xff;
        libgfx::smooth::outline(fb, key, x, y, w, h, || {
            // From the base out to the tip, the tip rounded, and back to the base.
            let (tip, base) = (length as f32 - back, half as f32 * (length as f32 - back) / (ARROW * s) as f32);
            const ROUND: f32 = 0.26;
            let mut points: Vec<[f32; 2]> = alloc::vec![[0.0, -base]];
            for step in 0..=8 {
                let t = step as f32 / 8.0;
                let (p, q) = ((1.0 - t) * (1.0 - t) + t * t, t * t - (1.0 - t) * (1.0 - t));
                points.push([tip * (1.0 - ROUND * p), base * ROUND * q]);
            }
            points.push([0.0, base]);
            let middle = (half + pad) as f32;
            alloc::vec![points.into_iter().map(|[out, along]| match on {
                Side::Right => [deep as f32 - out, middle + along],
                Side::Left => [out, middle + along],
                Side::Below => [middle + along, deep as f32 - out],
                Side::Above => [middle + along, out],
            }).collect()]
        }, color);
    }
}

impl Widget for Popover {
    type Event = PopoverEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Popover::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> PopoverEvent { Popover::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::Dialog, &self.name, self.rect, clip);
        super::flag(&mut n, Flag::Expanded, true);
        n
    }
}
