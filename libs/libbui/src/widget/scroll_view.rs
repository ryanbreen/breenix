//! Scroll view: a window onto content that may be larger, down, across, or both.
//!
//! The view keeps the offset, its bars, and the clip. The app says how large the content is
//! ([`ScrollView::set_content`]) and lays it out from (0, 0) in units of its own;
//! [`ScrollView::place`] says where a part of it is in the window, and
//! [`ScrollView::reveal`] scrolls just enough to show one. A bar shows only while there is
//! more to see that way. Geometry is in logical units.
//!
//! ```
#![doc = concat!("use ", env!("CARGO_CRATE_NAME"), "::{Rect, widget::scroll_view::ScrollView};")]
//!
//! let mut view = ScrollView::new(Rect::new(20, 10, 200, 100));
//! view.set_content(0, 500); // No wider than the view.
//! view.wheel(0, -2);
//! assert_eq!(view.offset(), (0, 80));
//! let row = Rect::new(0, 300, 50, 20);
//! assert!(view.reveal(row));
//! assert_eq!(view.place(row), Rect::new(20, 90, 50, 20));
//! ```
use alloc::{format, vec::Vec};

use libgfx::surface::Surface as FrameBuf;

use super::scroll_bar::ScrollBar;
use super::Widget;
use crate::shortcut::types_text;
use crate::tree::{Flag, Node, Role};
use crate::{drawing, InputState, Key, KeyInput, Rect, Theme};

/// The room a bar takes at the view's right side or bottom.
const BAR: i32 = ScrollBar::DEFAULT_WIDTH;

#[derive(Clone, Copy, Debug)]
pub struct ScrollView {
    rect: Rect,
    /// The part of `rect` that shows the content.
    view: Rect,
    content: (i32, i32),
    /// The room kept right of and below the content whether or not a bar is there.
    gutter: i32,
    across: ScrollBar,
    down: ScrollBar,
    enabled: bool,
    redraw: bool,
}

impl ScrollView {
    pub fn new(rect: Rect) -> Self {
        let bar = Rect::new(0, 0, 0, 0);
        let mut view = Self {
            rect, view: rect, content: (0, 0), gutter: 0, across: ScrollBar::horizontal(bar, 0, 0),
            down: ScrollBar::new(bar, 0, 0), enabled: true, redraw: false,
        };
        view.fit();
        view
    }

    /// Keep at least `room` free right of and below the content, so that a bar that comes or
    /// goes does not change how much of it shows.
    pub fn with_gutter(mut self, room: i32) -> Self {
        self.gutter = room.max(BAR);
        self.fit();
        self
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Place the view. The offset stays, or goes to the new end.
    pub fn set_rect(&mut self, rect: Rect) {
        self.rect = rect;
        self.fit();
    }

    /// The content's size. A `width` or `height` of 0 does not scroll that way.
    pub fn set_content(&mut self, width: i32, height: i32) {
        self.content = (width, height);
        self.fit();
    }

    fn fit(&mut self) {
        let (r, (w, h)) = (self.rect, self.content);
        // Either bar takes room that can make the other one needed.
        let bar = if self.gutter == 0 { BAR } else { 0 };
        let (room_w, room_h) = (r.w - self.gutter, r.h - self.gutter);
        let down = h > room_h || (w > room_w && h > room_h - bar);
        let across = w > room_w || (h > room_h && w > room_w - bar);
        let view_w = (room_w - if down { bar } else { 0 }).max(0);
        let view_h = (room_h - if across { bar } else { 0 }).max(0);
        self.view = Rect::new(r.x, r.y, view_w, view_h);
        self.down.set_rect(Rect::new(r.right() - BAR, r.y, BAR, view_h));
        self.down.set_dimensions(h, view_h);
        self.across.set_rect(Rect::new(r.x, r.bottom() - BAR, view_w, BAR));
        self.across.set_dimensions(w, view_w);
    }

    /// The part of the window that shows the content: the view without its bars.
    pub fn view(&self) -> Rect {
        self.view
    }

    /// How far the content is scrolled across and down.
    pub fn offset(&self) -> (i32, i32) {
        (self.across.offset(), self.down.offset())
    }

    /// Scroll to an offset, or as near as the content reaches. Returns whether it moved.
    pub fn set_offset(&mut self, across: i32, down: i32) -> bool {
        let moved = self.across.set_offset(across);
        self.down.set_offset(down) | moved
    }

    /// Whether there is more content than the view shows.
    pub fn can_scroll(&self) -> bool {
        self.down.can_scroll() || self.across.can_scroll()
    }

    /// Where a part of the content is in the window; it may lie outside the view.
    pub fn place(&self, part: Rect) -> Rect {
        let (x, y) = self.offset();
        Rect::new(self.rect.x + part.x - x, self.rect.y + part.y - y, part.w, part.h)
    }

    /// Scroll just enough to show the whole of a part of the content, or its start where the
    /// view is smaller. Returns whether the view moved.
    pub fn reveal(&mut self, part: Rect) -> bool {
        let to = |offset: i32, view: i32, from: i32, to: i32| {
            if to - offset > view { (to - view).min(from) } else { offset.min(from) }
        };
        let (view, (x, y)) = (self.view(), self.offset());
        self.set_offset(to(x, view.w, part.x, part.right()), to(y, view.h, part.y, part.bottom()))
    }

    /// The wheel: `dx` steps right and `dy` steps up. Returns whether the view moved.
    pub fn wheel(&mut self, dx: i32, dy: i32) -> bool {
        self.across.scroll(dx.saturating_neg());
        self.down.scroll(dy);
        self.redraw = self.across.last_update_redraw() || self.down.last_update_redraw();
        self.redraw
    }

    /// The keys that scroll: the arrows, Page Up and Page Down (or Space), Home, and End.
    /// Returns whether the view moved.
    pub fn key(&mut self, input: &KeyInput<'_>) -> bool {
        self.redraw = false;
        if !self.enabled || !types_text(input) || input.alt {
            return false;
        }
        self.redraw = match input.key {
            Key::Up => return self.wheel(0, 1),
            Key::Down => return self.wheel(0, -1),
            Key::Left => return self.wheel(-1, 0),
            Key::Right => return self.wheel(1, 0),
            Key::PageUp => self.down.page(false),
            Key::PageDown => self.down.page(true),
            Key::Space => self.down.page(!input.shift),
            Key::Home => self.set_offset(0, 0),
            Key::End => self.set_offset(self.across.offset(), i32::MAX),
            _ => false,
        };
        self.redraw
    }

    /// The pointer over the bars. Returns true when a bar took it; it is then not the
    /// content's.
    pub fn update(&mut self, input: &InputState) -> bool {
        // A bar that has a press keeps the pointer from the other one.
        let (down, across) = (self.down.held(), self.across.held());
        let took_down = !across && self.down.update(input);
        let took_across = !down && !took_down && self.across.update(input);
        self.redraw = !across && self.down.last_update_redraw() || !down && !took_down && self.across.last_update_redraw();
        took_down || took_across
    }

    /// Whether a bar has a press, and with it the pointer until the release.
    pub fn held(&self) -> bool {
        self.down.held() || self.across.held()
    }

    /// While a bar's track is held, how many milliseconds later to call `tick`; each wait is
    /// given once ([`ScrollBar::wake`]).
    pub fn wake(&mut self) -> Option<u64> {
        self.down.wake().or_else(|| self.across.wake())
    }

    /// Scroll on toward a press held on a track. Returns whether the view moved.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        self.redraw = self.down.tick(now_ms) | self.across.tick(now_ms);
        self.redraw
    }

    /// Whether the last call that took input changed the drawing.
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.down.set_enabled(enabled);
        self.across.set_enabled(enabled);
    }

    /// Draw the bars over whatever the app drew behind them.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        self.down.draw(fb, theme);
        self.across.draw(fb, theme);
    }

    /// Draw `content`, kept inside the view, and then the bars.
    pub fn draw_with(&self, fb: &mut FrameBuf, theme: &Theme, content: impl FnOnce(&mut FrameBuf)) {
        let view = self.view();
        drawing::push_clip(fb, libgfx::surface::Rect::new(view.x, view.y, view.w, view.h));
        content(fb);
        fb.pop_clip();
        self.draw(fb, theme);
    }

    /// The bars that show, for the UI tree under the app's node `key`: `<key>/scroll` down and
    /// `<key>/scroll-across`, each with its thumb.
    pub fn bar_nodes(&self, key: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut nodes = Vec::new();
        for (bar, name) in [(&self.down, "scroll"), (&self.across, "scroll-across")] {
            if bar.can_scroll() {
                nodes.extend(bar.tree_nodes(&format!("{key}/{name}"), Some(key), clip, theme));
            }
        }
        nodes
    }
}

impl Widget for ScrollView {
    type Event = bool;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { ScrollView::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> bool { ScrollView::update(self, input) }
    /// The view, with the content's size and how far it is scrolled.
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::Canvas, "", self.rect, clip);
        super::flag(&mut n, Flag::Enabled, self.enabled);
        n.value = serde_json::json!({ "content": self.content, "offset": self.offset() });
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        nodes.extend(self.bar_nodes(key, clip, theme));
        nodes
    }
}
