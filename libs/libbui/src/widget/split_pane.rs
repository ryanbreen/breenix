//! Two panes side by side with a divider the user drags.
//!
//! # Interface
//!
//! ```text
//! let mut split = SplitPane::new(rect, first_width, min_first, min_second);
//! split.set_rect(rect)                    // the window resized; the chosen width comes back where it fits
//! split.first() / split.second()          // the panes' rectangles, for the app to lay out and draw
//! split.update(&InputState) -> SplitEvent // Resized(first width) when it moved; call before the panes
//! split.is_dragging()                     // while true the pointer is the divider's, not the panes'
//! split.key(&KeyInput) -> SplitEvent      // when focused: Left/Right move 16 units, Home/End go to the limits
//! split.draw(fb, theme)                   // the divider only; the app draws the panes
//! ```
//!
//! The divider is a `LINE`-unit line between the panes, inside a `GRAB`-unit grab area that
//! also covers the panes' edges. It is brighter while the pointer is over it and while it is
//! dragged. Each pane keeps its minimum width; when the rectangle is too narrow for both, the
//! first pane keeps what it can and the second gets the rest, and neither is ever negative. The
//! width the user chose is kept apart from the width shown, so a window made narrow and then wide
//! again shows the chosen width. A double-click on the divider (two presses within
//! `DOUBLE_CLICK_MS` by `InputState::time_ms`) restores the starting width.
//!
//! Tree: a `splitter` at the grab area, value the first pane's width.

use alloc::vec::Vec;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, Key, KeyInput};
use crate::pointer;
use crate::rect::Rect;
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};
use super::Widget;

/// The divider's line and grab area, in logical units.
pub const LINE: i32 = 1;
pub const GRAB: i32 = 8;
/// How far one Left or Right moves the divider.
pub const KEY_STEP: i32 = 16;
/// The longest gap between the two presses of a double-click.
pub const DOUBLE_CLICK_MS: u64 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitEvent {
    None,
    /// The first pane's shown width changed to this.
    Resized(i32),
}

pub struct SplitPane {
    rect: Rect,
    /// The width the user chose (or the starting one), shown where it fits.
    chosen: i32,
    start: i32,
    min_first: i32,
    min_second: i32,
    hovered: bool,
    dragging: bool,
    /// The pointer's distance from the line when the drag began.
    anchor: i32,
    last_press: Option<u64>,
    focused: bool,
    enabled: bool,
}

impl SplitPane {
    pub fn new(rect: Rect, first_width: i32, min_first: i32, min_second: i32) -> Self {
        Self {
            rect,
            chosen: first_width,
            start: first_width,
            min_first: min_first.max(0),
            min_second: min_second.max(0),
            hovered: false,
            dragging: false,
            anchor: 0,
            last_press: None,
            focused: false,
            enabled: true,
        }
    }

    /// The widest the first pane can be in the current rectangle, and the narrowest.
    fn limits(&self) -> (i32, i32) {
        let room = (self.rect.w - LINE).max(0);
        let hi = (room - self.min_second).max(0);
        let lo = self.min_first.min(room);
        (lo, hi.max(lo))
    }

    fn clamp(&self, width: i32) -> i32 {
        let (lo, hi) = self.limits();
        width.clamp(lo, hi)
    }

    /// The first pane's shown width.
    pub fn first_width(&self) -> i32 { self.clamp(self.chosen) }

    pub fn first(&self) -> Rect {
        Rect::new(self.rect.x, self.rect.y, self.first_width(), self.rect.h)
    }
    pub fn second(&self) -> Rect {
        let x = self.rect.x + self.first_width() + LINE;
        Rect::new(x, self.rect.y, (self.rect.right() - x).max(0), self.rect.h)
    }
    /// The divider's line.
    pub fn divider(&self) -> Rect {
        Rect::new(self.rect.x + self.first_width(), self.rect.y, LINE, self.rect.h)
    }
    /// The area a press grabs the divider in.
    pub fn grab(&self) -> Rect {
        let line = self.divider();
        Rect::new(line.x - (GRAB - LINE) / 2, self.rect.y, GRAB, self.rect.h).intersection(self.rect)
    }

    pub fn rect(&self) -> Rect { self.rect }
    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            crate::layout::layout_changed();
        }
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.dragging = false;
            self.hovered = false;
        }
    }
    pub fn set_focused(&mut self, focused: bool) { self.focused = focused; }
    pub fn is_dragging(&self) -> bool { self.dragging }

    /// Show `width` (clamped to the limits) and remember it as the user's choice.
    fn choose(&mut self, width: i32) -> SplitEvent {
        let before = self.first_width();
        self.chosen = self.clamp(width);
        if self.first_width() == before { return SplitEvent::None; }
        crate::layout::layout_changed();
        SplitEvent::Resized(self.first_width())
    }

    pub fn update(&mut self, input: &InputState) -> SplitEvent {
        if !self.enabled { return SplitEvent::None; }
        let over = self.grab().contains(input.mouse_x, input.mouse_y);
        self.hovered = over && !input.mouse_down || self.dragging;
        if self.hovered || over && input.mouse_pressed { pointer::want(pointer::Shape::ResizeColumns); }
        if input.mouse_pressed && over {
            if self.last_press.is_some_and(|t| input.time_ms.saturating_sub(t) <= DOUBLE_CLICK_MS) {
                self.last_press = None;
                self.dragging = false;
                return self.choose(self.start);
            }
            self.last_press = Some(input.time_ms);
            self.dragging = true;
            self.hovered = true;
            self.anchor = input.mouse_x - self.divider().x;
            return SplitEvent::None;
        }
        if self.dragging {
            if !input.mouse_down {
                self.dragging = false;
                self.hovered = over;
            }
            return self.choose(input.mouse_x - self.anchor - self.rect.x);
        }
        SplitEvent::None
    }

    pub fn key(&mut self, input: &KeyInput<'_>) -> SplitEvent {
        if !self.focused || !self.enabled { return SplitEvent::None; }
        let (lo, hi) = self.limits();
        match input.key {
            Key::Left => self.choose(self.first_width() - KEY_STEP),
            Key::Right => self.choose(self.first_width() + KEY_STEP),
            Key::Home => self.choose(lo),
            Key::End => self.choose(hi),
            _ => SplitEvent::None,
        }
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let line = self.divider();
        if line.h <= 0 || self.rect.w <= 0 { return; }
        let color = if !self.enabled {
            theme.separator.blend(theme.panel_bg, 120)
        } else if self.dragging || self.focused {
            theme.accent
        } else if self.hovered {
            theme.border
        } else {
            theme.separator
        };
        shapes::fill_rect(fb, line.x, line.y, line.w, line.h, color);
        // A held or focused divider widens to show it is the one moving.
        if self.enabled && (self.dragging || self.focused) {
            shapes::fill_rect(fb, line.x - 1, line.y, line.w + 2, line.h, color);
        }
    }
}

impl Widget for SplitPane {
    type Event = SplitEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { SplitPane::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { SplitPane::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::Splitter, "", self.grab(), clip);
        n.value = self.first_width().into();
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        super::flag(&mut n, Flag::Hovered, self.hovered);
        super::flag(&mut n, Flag::Pressed, self.dragging);
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> Vec<Node> {
        alloc::vec![self.tree_node(key, parent, clip)]
    }
}
