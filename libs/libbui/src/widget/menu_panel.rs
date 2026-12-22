//! The panel a menu's items float in, shared by the menu bar's drop-downs (`menu_bar.rs`) and
//! the context menu (`context_menu.rs`): its size and rows, hit testing, keyboard movement,
//! scrolling when it is taller than the room it is given, drawing, and UI tree nodes. Its
//! sizes are the menu bar's (`menu_metrics.rs`, ruling DEV-645).

use alloc::{borrow::Cow, string::String, vec::Vec};
use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use super::menu_bar::Metrics;
use crate::drawing as shapes;
use crate::input::{Key, KeyInput};
use crate::rect::Rect;
use crate::shortcut::Shortcut;
use crate::text;
use crate::theme::Theme;

/// Opaque action ID returned when a menu item is chosen.
pub type MenuAction = u16;

/// Sentinel for "no action" (separators and placeholders).
pub const NO_ACTION: MenuAction = 0;

/// What a menu reports for one input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuEvent {
    /// Nothing for the app to do.
    None,
    /// An item was chosen; payload is the item's `action` ID. The menu has closed.
    Activated(MenuAction),
    /// The menu closed without a choice (Escape, or a press outside it). Only the context
    /// menu reports it; the menu bar closes its drop-down quietly.
    Closed,
}

/// A single entry in a menu. Its label is static text or text made at run time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub label: Cow<'static, [u8]>,
    pub action: MenuAction,
    pub shortcut: Shortcut,
    pub enabled: bool,
    /// The item can carry a check mark; its menu then keeps a column for the marks.
    pub checkable: bool,
    pub checked: bool,
    pub separator: bool,
}

impl MenuItem {
    /// Normal, enabled menu item.
    pub fn new(label: impl Into<Cow<'static, [u8]>>, action: MenuAction, shortcut: Shortcut) -> Self {
        Self { label: label.into(), action, shortcut, enabled: true, checkable: false, checked: false, separator: false }
    }

    /// Disabled (dimmed) menu item.
    pub fn disabled(label: impl Into<Cow<'static, [u8]>>, action: MenuAction, shortcut: Shortcut) -> Self {
        Self { enabled: false, ..Self::new(label, action, shortcut) }
    }

    /// Horizontal separator line.
    pub fn separator() -> Self {
        Self { enabled: false, separator: true, ..Self::new(&b""[..], NO_ACTION, Shortcut::NONE) }
    }

    /// Checkable item (shows a check mark when `checked == true`).
    pub fn checkable(label: impl Into<Cow<'static, [u8]>>, action: MenuAction, shortcut: Shortcut, checked: bool) -> Self {
        Self { checkable: true, checked, ..Self::new(label, action, shortcut) }
    }

    /// Whether the pointer or the keyboard can land on it.
    pub fn selectable(&self) -> bool {
        self.enabled && !self.separator
    }
}

/// A floating panel of menu items at a rectangle. A rectangle shorter than the items' height
/// scrolls them, with an arrow strip at the end that has more.
pub struct MenuPanel {
    items: Vec<MenuItem>,
    rect: Rect,
    hover: Option<usize>,
    /// How far the rows are scrolled up, in logical units.
    scroll: i32,
}

impl MenuPanel {
    pub fn new(items: Vec<MenuItem>) -> Self {
        Self { items, rect: Rect::new(0, 0, 0, 0), hover: None, scroll: 0 }
    }

    pub fn items(&self) -> &[MenuItem] {
        &self.items
    }

    /// Set `enabled` on the first item with `action`; whether one was found.
    pub fn set_enabled(&mut self, action: MenuAction, enabled: bool) -> bool {
        self.items.iter_mut().find(|item| item.action == action).map(|item| item.enabled = enabled).is_some()
    }

    /// Set `checked` on the first item with `action`; whether one was found.
    pub fn set_checked(&mut self, action: MenuAction, checked: bool) -> bool {
        self.items.iter_mut().find(|item| item.action == action).map(|item| item.checked = checked).is_some()
    }

    /// Whether the menu keeps a column for check marks.
    pub fn has_checks(&self) -> bool {
        self.items.iter().any(|item| item.checkable || item.checked)
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Place the panel. A height below `size().1` scrolls its rows.
    pub fn set_rect(&mut self, rect: Rect, theme: &Theme) {
        self.rect = rect;
        self.scroll = self.scroll.clamp(0, self.max_scroll(theme));
    }

    /// The panel's natural width and height: every row, the widest label and shortcut, at
    /// least the look's narrowest menu and at most `max_width(theme)`.
    pub fn size(&self, theme: &Theme) -> (i32, i32) {
        let m = Metrics::of(theme);
        let mut w = m.min_width;
        for item in self.items.iter().filter(|item| !item.separator) {
            let mut row = self.label_offset(&m) + text::text_width(&item.label, theme) + m.pad_x;
            if item.shortcut.is_some() {
                row += m.shortcut_gap + shortcut_width(&item.shortcut, theme);
            }
            w = w.max(row);
        }
        (w.min(max_width(theme)), self.rows_height(&m) + 2 * m.pad_y)
    }

    /// The highlighted item.
    pub fn hovered(&self) -> Option<usize> {
        self.hover
    }

    /// What the pointer and keys change in the drawing: the highlight and the scroll.
    pub fn view_state(&self) -> (Option<usize>, i32) {
        (self.hover, self.scroll)
    }

    pub fn set_hovered(&mut self, item: Option<usize>, theme: &Theme) {
        self.hover = item.filter(|&i| self.items.get(i).is_some_and(MenuItem::selectable));
        if let Some(i) = self.hover {
            self.reveal(i, theme);
        }
    }

    /// The selectable item at (`x`, `y`), if the point is on a row the panel shows.
    pub fn item_at(&self, x: i32, y: i32, theme: &Theme) -> Option<usize> {
        if !self.visible_rows(theme).contains(x, y) {
            return None;
        }
        let view = self.visible_rows(theme);
        self.rows(theme)
            .find(|(_, _, row)| row.contains(x, y))
            .filter(|(_, item, row)| item.selectable() && shows(row, &view))
            .map(|(i, _, _)| i)
    }

    /// Follow the pointer: highlight the item under it (none off the items), and scroll a row
    /// while it rests on an arrow strip. Returns the highlighted item.
    pub fn pointer(&mut self, x: i32, y: i32, theme: &Theme) -> Option<usize> {
        let (top, bottom) = self.arrows(theme);
        if top.contains(x, y) {
            self.scroll_by(-1, theme);
        } else if bottom.contains(x, y) {
            self.scroll_by(1, theme);
        }
        self.hover = self.item_at(x, y, theme);
        self.hover
    }

    /// Scroll by `rows` rows (negative is up), as a wheel does.
    pub fn scroll_by(&mut self, rows: i32, theme: &Theme) {
        let m = Metrics::of(theme);
        self.scroll = (self.scroll + rows * m.row).clamp(0, self.max_scroll(theme));
    }

    /// Move the highlight for a key: Up and Down step over separators and disabled items and
    /// wrap, Home and End go to the first and last, and a letter goes to the next item whose
    /// label starts with it. Return and Space give the highlighted item to choose.
    pub fn key(&mut self, input: &KeyInput<'_>, theme: &Theme) -> Option<usize> {
        let n = self.items.len();
        let pick = |from: Option<usize>, back: bool, ok: &dyn Fn(&MenuItem) -> bool| -> Option<usize> {
            (1..=n).map(|step| match from {
                Some(i) if back => (i + n - step) % n,
                Some(i) => (i + step) % n,
                None if back => n - step,
                None => step - 1,
            }).find(|&i| self.items[i].selectable() && ok(&self.items[i]))
        };
        let next = match input.key {
            Key::Enter | Key::Space => return self.hover,
            Key::Up => pick(self.hover, true, &|_| true),
            Key::Down => pick(self.hover, false, &|_| true),
            Key::Home => pick(None, false, &|_| true),
            Key::End => pick(None, true, &|_| true),
            Key::Char if crate::shortcut::types_text(input) => {
                let Some(c) = input.text.chars().next() else { return None };
                pick(self.hover, false, &|item| starts_with(&item.label, c))
            }
            _ => None,
        };
        if next.is_some() {
            self.set_hovered(next, theme);
        }
        None
    }

    /// Draw the panel over what is behind it.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let m = Metrics::of(theme);
        let dd = self.rect;
        super::group::draw_floating(fb, &dd, theme);
        let view = self.visible_rows(theme);
        shapes::push_clip(fb, libgfx::surface::Rect::new(view.x, view.y, view.w, view.h));
        let th = text::text_height(theme);
        let label_x = dd.x + self.label_offset(&m);
        for (i, item, row) in self.rows(theme) {
            if !shows(&row, &view) {
                continue;
            }
            if item.separator {
                let line = theme.border_width;
                shapes::fill_rect(fb, dd.x + m.pad_x, row.y + (row.h - line) / 2, dd.w - 2 * m.pad_x, line, theme.separator);
                continue;
            }
            let lit = self.hover == Some(i) && item.selectable();
            if lit {
                fill_highlight(fb, &Rect::new(row.x + m.inset, row.y, row.w - 2 * m.inset, row.h), theme, theme.accent);
            }
            let (label_color, shortcut_color) = if !item.enabled {
                (theme.text_secondary, theme.text_secondary.blend(theme.group.back, 150))
            } else if lit {
                (theme.text_active, theme.text_active)
            } else {
                (theme.text_primary, theme.text_secondary)
            };
            let ty = row.y + (row.h - th) / 2;
            if item.checked {
                let cell = dd.x + m.inset + theme.space.xs;
                draw_check(fb, cell, row.y, label_x - theme.space.xs - cell, row.h, label_color, theme);
            }
            let mut room = dd.right() - m.pad_x - label_x;
            if item.shortcut.is_some() {
                let sw = shortcut_width(&item.shortcut, theme);
                draw_shortcut(fb, &item.shortcut, dd.right() - m.pad_x, ty, shortcut_color, theme);
                room -= sw + m.shortcut_gap;
            }
            text::draw_text(fb, &fit(&item.label, room, theme), label_x, ty, label_color, theme);
        }
        fb.pop_clip();
        let (top, bottom) = self.arrows(theme);
        for (strip, up) in [(top, true), (bottom, false)] {
            if strip.h > 0 {
                draw_arrow(fb, strip, up, theme);
            }
        }
    }

    /// The `menuitem` nodes, `menu_key/<index>`, under the menu node `menu_key`: enabled,
    /// checked, hovered, and visible while `shown` and on a row the panel shows; the value is
    /// `value(item)`.
    pub fn item_nodes(&self, menu_key: &str, clip: Rect, shown: bool, theme: &Theme,
        value: impl Fn(&MenuItem) -> serde_json::Value) -> Vec<crate::tree::Node> {
        use crate::tree::{Flag, Role};
        let rows_view = self.visible_rows(theme);
        let view = rows_view.intersection(clip);
        let mut nodes = Vec::new();
        for (j, item, row) in self.rows(theme) {
            if item.separator {
                continue;
            }
            let mut n = super::node(&alloc::format!("{menu_key}/{j}"), Some(menu_key), Role::Menuitem,
                &super::name(&item.label), row, view);
            let visible = shown && shows(&row, &rows_view) && n.clip[2] > 0 && n.clip[3] > 0;
            super::flag(&mut n, Flag::Visible, visible);
            super::flag(&mut n, Flag::Enabled, item.enabled);
            super::flag(&mut n, Flag::Checked, item.checked);
            super::flag(&mut n, Flag::Hovered, shown && self.hover == Some(j));
            n.value = value(item);
            nodes.push(n);
        }
        nodes
    }

    /// The shortcut as a tree value: its plain text, or null.
    pub fn shortcut_value(item: &MenuItem) -> serde_json::Value {
        if !item.shortcut.is_some() {
            return serde_json::Value::Null;
        }
        let mut buf = [0u8; 24];
        let n = item.shortcut.format(&mut buf);
        serde_json::Value::String(String::from_utf8_lossy(&buf[..n]).into_owned())
    }

    // ── Geometry ─────────────────────────────────────────────────────────────

    /// Where an item's label starts inside the panel: under its heading's label, or past the
    /// check-mark column in a menu that has one.
    fn label_offset(&self, m: &Metrics) -> i32 {
        m.pad_x + if self.has_checks() { m.check } else { 0 }
    }

    fn row_height(item: &MenuItem, m: &Metrics) -> i32 {
        if item.separator { m.separator } else { m.row }
    }

    fn rows_height(&self, m: &Metrics) -> i32 {
        self.items.iter().map(|item| Self::row_height(item, m)).sum()
    }

    /// The rows' room inside the panel's padding.
    fn view(&self, theme: &Theme) -> Rect {
        let m = Metrics::of(theme);
        Rect::new(self.rect.x, self.rect.y + m.pad_y, self.rect.w, (self.rect.h - 2 * m.pad_y).max(0))
    }

    fn max_scroll(&self, theme: &Theme) -> i32 {
        (self.rows_height(&Metrics::of(theme)) - self.view(theme).h).max(0)
    }

    fn arrow_height(theme: &Theme) -> i32 {
        Metrics::of(theme).row * 2 / 3
    }

    /// The arrow strips at the top and the bottom of the view, empty when that end has no
    /// more rows.
    fn arrows(&self, theme: &Theme) -> (Rect, Rect) {
        let view = self.view(theme);
        let a = Self::arrow_height(theme).min(view.h / 2);
        let top = if self.scroll > 0 { a } else { 0 };
        let bottom = if self.scroll < self.max_scroll(theme) { a } else { 0 };
        (Rect::new(view.x, view.y, view.w, top), Rect::new(view.x, view.bottom() - bottom, view.w, bottom))
    }

    /// The part of the view that shows rows: the view without its arrow strips.
    fn visible_rows(&self, theme: &Theme) -> Rect {
        let view = self.view(theme);
        let (top, bottom) = self.arrows(theme);
        Rect::new(view.x, view.y + top.h, view.w, view.h - top.h - bottom.h)
    }

    /// Each item with its row in the panel, scrolled.
    fn rows<'a>(&'a self, theme: &Theme) -> impl Iterator<Item = (usize, &'a MenuItem, Rect)> + 'a {
        let m = Metrics::of(theme);
        let mut y = self.rect.y + m.pad_y - self.scroll;
        let (x, w) = (self.rect.x, self.rect.w);
        self.items.iter().enumerate().map(move |(i, item)| {
            let h = Self::row_height(item, &m);
            let row = Rect::new(x, y, w, h);
            y += h;
            (i, item, row)
        })
    }

    /// Scroll so item `i` is clear of the arrow strips.
    fn reveal(&mut self, i: usize, theme: &Theme) {
        let m = Metrics::of(theme);
        let top: i32 = self.items[..i].iter().map(|item| Self::row_height(item, &m)).sum();
        let bottom = top + Self::row_height(&self.items[i], &m);
        let (view, arrow, max) = (self.view(theme).h, Self::arrow_height(theme), self.max_scroll(theme));
        if max == 0 {
            return;
        }
        let shown_top = self.scroll + if self.scroll > 0 { arrow } else { 0 };
        let shown_bottom = self.scroll + view - if self.scroll < max { arrow } else { 0 };
        if top < shown_top {
            self.scroll = if top - arrow <= 0 { 0 } else { top - arrow };
        } else if bottom > shown_bottom {
            self.scroll = (bottom - view + arrow).min(max);
        }
    }
}

/// Whether a scrolled panel draws `row`: only when all of it is inside `view`, so no cut-off
/// row or sliver of one shows beside an arrow strip.
fn shows(row: &Rect, view: &Rect) -> bool {
    row.h > 0 && row.y >= view.y && row.bottom() <= view.bottom()
}

/// The widest a menu grows before its labels are shortened.
pub fn max_width(theme: &Theme) -> i32 {
    28 * Metrics::of(theme).line
}

/// Whether `label` starts with `c`, ignoring ASCII case.
fn starts_with(label: &[u8], c: char) -> bool {
    let first = core::str::from_utf8(label).ok().and_then(|s| s.chars().next());
    first.is_some_and(|f| f == c || f.to_ascii_lowercase() == c.to_ascii_lowercase())
}

/// `label`, shortened at a character boundary with an ellipsis to fit `room` units.
fn fit<'a>(label: &'a [u8], room: i32, theme: &Theme) -> Cow<'a, [u8]> {
    if text::text_width(label, theme) <= room {
        return Cow::Borrowed(label);
    }
    let ellipsis: &[u8] = if theme.use_bitmap_font { b"..." } else { "\u{2026}".as_bytes() };
    let mut end = label.len();
    while end > 0 {
        end -= 1;
        while end > 0 && (label[end] & 0xC0) == 0x80 {
            end -= 1;
        }
        let mut short = label[..end].to_vec();
        while short.last() == Some(&b' ') {
            short.pop();
        }
        short.extend_from_slice(ellipsis);
        if text::text_width(&short, theme) <= room {
            return Cow::Owned(short);
        }
    }
    Cow::Owned(ellipsis.to_vec())
}

/// The width a shortcut takes at a row's right.
fn shortcut_width(shortcut: &Shortcut, theme: &Theme) -> i32 {
    super::shortcut_label::width(shortcut, theme)
}

/// Draw a shortcut ending at `right`, its line's top at `y`: the Mac symbols, then the key.
fn draw_shortcut(fb: &mut FrameBuf, shortcut: &Shortcut, right: i32, y: i32, color: Color, theme: &Theme) {
    super::shortcut_label::draw(fb, shortcut, right, y, color, theme);
}

/// A highlight with the look's corners, or square in a look without them.
pub(crate) fn fill_highlight(fb: &mut FrameBuf, r: &Rect, theme: &Theme, color: Color) {
    if theme.radius > 0 {
        shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, theme.radius, color);
    } else {
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, color);
    }
}

/// A check mark centred in the `w` by `h` cell at (`x`, `y`): two anti-aliased strokes at
/// right angles, the short one down to the corner and the long one up from it. It is the upper
/// half of the look's smooth cross, clipped to the corner's row and the short stroke's length,
/// so its edges are as smooth as the check box's.
fn draw_check(fb: &mut FrameBuf, x: i32, y: i32, w: i32, h: i32, color: Color, theme: &Theme) {
    let s = fb.ui_scale() as i32;
    // In device pixels: the mark's height (the long stroke's reach), the short stroke's, and
    // the strokes' weight.
    let tall = (theme.check_size * s * 16 + 12) / 25;
    let short = (tall * 3 + 3) / 7;
    let weight = ((theme.check_size * s + 4) / 9).max(2);
    let left = (x * s) + ((w * s) - (short + tall)) / 2;
    let top = (y * s) + ((h * s) - tall) / 2;
    let corner = left + short;
    fb.push_clip(libgfx::surface::Rect::new(left, top, short + tall, tall));
    libgfx::smooth::cross(fb, corner - tall, top, 2 * tall, weight, color);
    fb.pop_clip();
}

/// A chevron pointing up or down in the middle of `strip`, the scroll arrows: the lower or
/// upper half of the look's smooth cross.
fn draw_arrow(fb: &mut FrameBuf, strip: Rect, up: bool, theme: &Theme) {
    let s = fb.ui_scale() as i32;
    let reach = (Metrics::of(theme).line * s * 2 + 2) / 5;
    let weight = ((theme.check_size * s + 4) / 9).max(2);
    let cx = (strip.x * 2 + strip.w) * s / 2;
    let top = (strip.y * 2 + strip.h) * s / 2 - reach / 2;
    // The cross's middle is the chevron's point: at its top for an up arrow.
    let middle = if up { top } else { top + reach };
    fb.push_clip(libgfx::surface::Rect::new(cx - reach, top, 2 * reach, reach));
    libgfx::smooth::cross(fb, cx - reach, middle - reach, 2 * reach, weight, theme.text_secondary);
    fb.pop_clip();
}
