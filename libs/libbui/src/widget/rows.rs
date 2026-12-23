//! Rows of one height in a view that scrolls: what a [`List`](super::list::List) and the file
//! browser share. [`Rows`] says where each row is, which rows can be seen, and which one is
//! under the pointer; it scrolls by the wheel, by its bar, and to a row, and it draws a row's
//! highlight and the bar. [`Typing`] jumps to a name as it is typed, and [`Clicks`] tells a
//! double-click from two clicks. What a row holds, and which rows are selected, stay the
//! widget's. Geometry is in logical units.

use alloc::{format, vec::Vec};
use core::ops::Range;

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, Key};
use crate::rect::Rect;
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};

/// The width at the view's right edge that takes presses for the bar.
const TRACK_W: i32 = 12;
/// The room the bar's thumb takes from a row's highlight.
const THUMB_ROOM: i32 = 8;
const MIN_THUMB: i32 = 24;
/// The least a wheel step scrolls; taller rows scroll by one row.
const WHEEL_STEP: i32 = 40;
/// How long typed letters keep adding to one name to jump to.
const TYPE_PAUSE_MS: u64 = 1000;
pub(crate) const DOUBLE_CLICK_MS: u64 = 400;
pub(crate) const DOUBLE_CLICK_REACH: i32 = 4;

/// `count` rows of one height, scrolled in `rect`.
#[derive(Clone, Copy, Debug)]
pub struct Rows {
    rect: Rect,
    row_h: i32,
    count: usize,
    /// The space above the first row, and below the last.
    lead: i32,
    tail: i32,
    scroll: i32,
    /// Where in the thumb a drag of it began.
    grab: Option<i32>,
}

impl Rows {
    pub fn new(rect: Rect, row_h: i32) -> Self {
        Self { rect, row_h: row_h.max(1), count: 0, lead: 0, tail: 0, scroll: 0, grab: None }
    }

    /// Place the view, its row height, and the space above the first row and below the last.
    /// Returns whether anything moved.
    pub fn place(&mut self, rect: Rect, row_h: i32, lead: i32, tail: i32) -> bool {
        let before = (self.rect, self.row_h, self.lead, self.tail);
        (self.rect, self.row_h, self.lead, self.tail) = (rect, row_h.max(1), lead, tail);
        self.set_scroll(self.scroll) || before != (self.rect, self.row_h, self.lead, self.tail)
    }

    /// The number of rows; the scroll stays where it is, or at the new end.
    pub fn set_count(&mut self, count: usize) {
        self.count = count;
        self.set_scroll(self.scroll);
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    pub fn count(&self) -> usize {
        self.count
    }

    /// The units scrolled past the top.
    pub fn scroll(&self) -> i32 {
        self.scroll
    }

    fn content_h(&self) -> i64 {
        self.count as i64 * i64::from(self.row_h) + i64::from(self.lead + self.tail)
    }

    fn max_scroll(&self) -> i32 {
        (self.content_h() - i64::from(self.rect.h.max(0))).clamp(0, i64::from(i32::MAX)) as i32
    }

    /// Whether the rows are taller than the view, which then has a bar.
    pub fn scrolls(&self) -> bool {
        self.max_scroll() > 0
    }

    /// Scroll to `to` units, or as near as the rows reach. Returns whether the view moved.
    pub fn set_scroll(&mut self, to: i32) -> bool {
        self.scroll_to(i64::from(to))
    }

    fn scroll_to(&mut self, to: i64) -> bool {
        let before = self.scroll;
        self.scroll = to.clamp(0, i64::from(self.max_scroll())) as i32;
        self.scroll != before
    }

    /// Scroll by `delta` units, positive down.
    pub fn scroll_by(&mut self, delta: i64) -> bool {
        self.scroll_to(i64::from(self.scroll) + delta)
    }

    /// The wheel: positive `steps` scroll up.
    pub fn wheel(&mut self, steps: i32) -> bool {
        self.scroll_by(-i64::from(steps) * i64::from(self.row_h.max(WHEEL_STEP)))
    }

    /// The top of `row`, from the top of the rows' own height.
    fn top(&self, row: usize) -> i64 {
        i64::from(self.lead) + row as i64 * i64::from(self.row_h)
    }

    /// Scroll just enough to show the whole of `row`, or its top where the view is shorter.
    pub fn reveal(&mut self, row: usize) -> bool {
        let lead = i64::from(self.lead);
        let (top, bottom) = (self.top(row) - lead, self.top(row) + i64::from(self.row_h) + lead);
        let view = i64::from(self.rect.h);
        if top < i64::from(self.scroll) {
            self.scroll_to(top)
        } else if bottom > i64::from(self.scroll) + view {
            self.scroll_to((bottom - view).min(top))
        } else {
            false
        }
    }

    /// Where `row` is in the window; it may lie outside the view.
    pub fn row_rect(&self, row: usize) -> Rect {
        let y = i64::from(self.rect.y) + self.top(row) - i64::from(self.scroll);
        let y = y.clamp(i64::from(i32::MIN / 2), i64::from(i32::MAX / 2)) as i32;
        Rect::new(self.rect.x, y, self.rect.w, self.row_h)
    }

    /// The rows at least partly in view.
    pub fn visible(&self) -> Range<usize> {
        if self.rect.h <= 0 || self.rect.w <= 0 {
            return 0..0;
        }
        let from = i64::from(self.scroll - self.lead);
        let to = from + i64::from(self.rect.h);
        let row_h = i64::from(self.row_h);
        let end = ((to + row_h - 1).max(0) / row_h).min(self.count as i64) as usize;
        ((from.max(0) / row_h) as usize).min(end)..end
    }

    /// The row at a point in the view; the bar covers the rows' right edge.
    pub fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.rect.contains(x, y) || self.on_track(x, y) {
            return None;
        }
        let at = i64::from(y - self.rect.y) + i64::from(self.scroll) - i64::from(self.lead);
        let row = usize::try_from(at.div_euclid(i64::from(self.row_h))).ok()?;
        (row < self.count).then_some(row)
    }

    /// The row a movement key goes to from `at`, among the rows `ok` allows, if it is a
    /// movement key and a row is allowed.
    pub fn step(&self, key: Key, at: Option<usize>, ok: impl Fn(usize) -> bool) -> Option<usize> {
        let rows: Vec<usize> = (0..self.count).filter(|&r| ok(r)).collect();
        let last = rows.len().checked_sub(1)?;
        let at = at.and_then(|at| rows.iter().position(|&r| r == at));
        let page = ((self.rect.h / self.row_h) as usize).saturating_sub(1).max(1);
        let to = match (key, at) {
            (Key::Down, None) | (Key::Home, _) | (Key::PageUp, None) => 0,
            (Key::Up, None) | (Key::End, _) | (Key::PageDown, None) => last,
            (Key::Down, Some(i)) => (i + 1).min(last),
            (Key::Up, Some(i)) => i.saturating_sub(1),
            (Key::PageDown, Some(i)) => (i + page).min(last),
            (Key::PageUp, Some(i)) => i.saturating_sub(page),
            _ => return None,
        };
        Some(rows[to])
    }

    // ---- The bar ----

    fn track(&self) -> Rect {
        Rect::new(self.rect.right() - TRACK_W, self.rect.y, TRACK_W, self.rect.h)
    }

    /// The bar's thumb, as wide as the track that takes its presses.
    pub fn thumb(&self) -> Rect {
        let track = self.track();
        let (content, view) = (self.content_h().max(1), i64::from(self.rect.h));
        let h = ((view * i64::from(track.h) / content) as i32).clamp(MIN_THUMB.min(track.h), track.h.max(0));
        let room = i64::from(track.h - h);
        let y = track.y + (room * i64::from(self.scroll) / i64::from(self.max_scroll().max(1))) as i32;
        Rect::new(track.x, y, track.w, h)
    }

    /// Whether a point is on the bar: its thumb or the track above and below it.
    pub fn on_track(&self, x: i32, y: i32) -> bool {
        self.scrolls() && self.track().contains(x, y)
    }

    pub fn on_thumb(&self, x: i32, y: i32) -> bool {
        self.scrolls() && self.thumb().contains(x, y)
    }

    /// Whether the thumb is held.
    pub fn dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// A press at (`x`, `y`): on the thumb it takes hold of it, and on the track it scrolls a
    /// page that way. Returns false off the bar.
    pub fn press_bar(&mut self, x: i32, y: i32) -> bool {
        if !self.on_track(x, y) {
            return false;
        }
        let thumb = self.thumb();
        if thumb.contains(x, y) {
            self.grab = Some(y - thumb.y);
        } else {
            let page = i64::from((self.rect.h - self.row_h).max(self.row_h));
            self.scroll_by(if y < thumb.y { -page } else { page });
        }
        true
    }

    /// Move the held thumb with the pointer, or let go of it. Returns whether the thumb had the
    /// pointer, which the widget then keeps from its rows.
    pub fn drag_bar(&mut self, input: &InputState) -> bool {
        let Some(grab) = self.grab else { return false };
        if !input.mouse_down {
            self.grab = None;
            return false;
        }
        let track = self.track();
        let room = (track.h - self.thumb().h).max(1);
        let to = i64::from((input.mouse_y - grab - track.y).clamp(0, room));
        self.scroll_to(to * i64::from(self.max_scroll()) / i64::from(room));
        true
    }

    /// Let go of the thumb, as when the widget is disabled.
    pub fn release_bar(&mut self) {
        self.grab = None;
    }

    // ---- Drawing ----

    /// The highlight of `row`: the row inset from the view's sides, clear of the bar.
    pub fn band(&self, row: usize, theme: &Theme) -> Rect {
        let (r, inset) = (self.row_rect(row), theme.space.s);
        let room = if self.scrolls() { THUMB_ROOM } else { 0 };
        Rect::new(r.x + inset, r.y, r.w - 2 * inset - room, r.h)
    }

    /// Fill `row`'s highlight. Neighbouring selected rows `above` and `below` join it into one
    /// block, square where they meet.
    pub fn draw_band(&self, fb: &mut FrameBuf, row: usize, fill: Color, above: bool, below: bool, theme: &Theme) {
        let band = self.band(row, theme);
        let r = theme.radius.max(0);
        fill_round(fb, band, r, fill);
        if above {
            shapes::fill_rect(fb, band.x, band.y, band.w, r, fill);
        }
        if below {
            shapes::fill_rect(fb, band.x, band.bottom() - r, band.w, r, fill);
        }
    }

    /// The bar's thumb over the rows' right edge, wider and brighter while `live` (under the
    /// pointer or held), when the rows are taller than the view.
    pub fn draw_bar(&self, fb: &mut FrameBuf, live: bool, theme: &Theme) {
        if !self.scrolls() {
            return;
        }
        let t = self.thumb();
        let live = live || self.dragging();
        let (w, color) = if live { (8, theme.scroll_thumb_active) } else { (6, theme.scroll_thumb) };
        fill_round(fb, Rect::new(t.right() - w - 3, t.y + 3, w, t.h - 6), w / 2, color);
    }

    /// The bar and its thumb for the UI tree, under the widget `key`, as a `ScrollBar` reports
    /// them, when the rows are taller than the view.
    pub fn bar_nodes(&self, key: &str, clip: Rect, enabled: bool) -> Vec<Node> {
        if !self.scrolls() {
            return Vec::new();
        }
        let bar = format!("{key}/scroll");
        let mut track = super::node(&bar, Some(key), Role::Scrollbar, "", self.track(), clip);
        track.value = self.scroll.into();
        let thumb = super::node(&format!("{bar}/thumb"), Some(&bar), Role::ScrollThumb, "", self.thumb(), clip);
        let mut nodes = alloc::vec![track, thumb];
        for n in &mut nodes {
            super::flag(n, Flag::Enabled, enabled);
            super::flag(n, Flag::Pressed, self.dragging());
        }
        nodes
    }
}

/// Fill `r` with rounded corners, or square ones for a radius of 0.
pub(crate) fn fill_round(fb: &mut FrameBuf, r: Rect, radius: i32, color: Color) {
    if radius <= 0 {
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, color);
    } else {
        shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, color);
    }
}

/// Letters typed one after another, which jump to the name they start.
#[derive(Clone, Debug, Default)]
pub struct Typing {
    prefix: Vec<u8>,
    at_ms: u64,
}

impl Typing {
    /// Whether letters typed before `now_ms` still count.
    pub fn pending(&self, now_ms: u64) -> bool {
        !self.prefix.is_empty() && now_ms.saturating_sub(self.at_ms) <= TYPE_PAUSE_MS
    }

    /// Add `text`, typed at `now_ms`, and find the row to go to from `at` among `count`:
    /// `starts(row, prefix)` says whether a row can be chosen and its name starts that way. One
    /// letter typed again after a pause steps through the names that start with it; a longer
    /// prefix stays on a row it still matches, and gives no row to go to.
    pub fn jump(&mut self, text: &[u8], now_ms: u64, at: Option<usize>, count: usize, starts: impl Fn(usize, &[u8]) -> bool) -> Option<usize> {
        if !self.pending(now_ms) {
            self.prefix.clear();
        }
        self.prefix.extend_from_slice(text);
        self.at_ms = now_ms;
        if self.prefix.len() > text.len() && at.is_some_and(|at| starts(at, &self.prefix)) {
            return None;
        }
        // The first match after `at`, round to `at` itself.
        let from = at.map_or(0, |at| at + 1);
        (0..count).map(|k| (from + k) % count).find(|&row| starts(row, &self.prefix))
    }
}

/// Whether `name` starts with `prefix`, ignoring ASCII case.
pub fn starts_with(name: &[u8], prefix: &[u8]) -> bool {
    name.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// Tells a double-click on one item from two clicks. `K` names an item.
#[derive(Clone, Debug)]
pub struct Clicks<K> {
    last: Option<(K, u64, i32, i32)>,
}

impl<K> Default for Clicks<K> {
    fn default() -> Self {
        Self { last: None }
    }
}

impl<K: PartialEq> Clicks<K> {
    /// A press on `item`: true when it is the second of a double-click.
    pub fn press(&mut self, item: K, input: &InputState) -> bool {
        let double = self.last.take().is_some_and(|(old, t, x, y)| {
            old == item
                && input.time_ms.checked_sub(t).is_some_and(|since| since <= DOUBLE_CLICK_MS)
                && (input.mouse_x - x).abs() <= DOUBLE_CLICK_REACH
                && (input.mouse_y - y).abs() <= DOUBLE_CLICK_REACH
        });
        if !double {
            self.last = Some((item, input.time_ms, input.mouse_x, input.mouse_y));
        }
        double
    }

    /// The button came up with item `on` under it, if there was one. A press counts as a click
    /// when it ends on the item it began on.
    pub fn release(&mut self, on: Option<&K>) {
        if self.last.as_ref().map(|last| &last.0) != on {
            self.last = None;
        }
    }

    /// Forget the last click, as when the rows change under it.
    pub fn clear(&mut self) {
        self.last = None;
    }
}
