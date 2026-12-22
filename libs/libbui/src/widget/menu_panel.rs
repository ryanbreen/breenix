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
    /// The input chose no item and left the menu open.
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

/// A floating panel of menu items at a rectangle. In a rectangle shorter than the items'
/// natural height the rows tighten, to a line each at the least (ruling DEV-645); when rows of
/// a line each are still too many, they scroll between arrow strips at the panel's top and
/// foot. A press on a strip scrolls one row (`press_strip`).
pub struct MenuPanel {
    items: Vec<MenuItem>,
    rect: Rect,
    hover: Option<usize>,
    /// The first item a scrolling panel shows.
    first: usize,
}

/// How a panel's rows fit its rectangle: their height, and the arrow strips' (0 when it
/// shows its rows without scrolling).
#[derive(Clone, Copy)]
struct Fit {
    row: i32,
    strip: i32,
}

impl MenuPanel {
    pub fn new(items: Vec<MenuItem>) -> Self {
        Self { items, rect: Rect::new(0, 0, 0, 0), hover: None, first: 0 }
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

    /// Place the panel. A height below `size().1` tightens its rows, then scrolls them.
    pub fn set_rect(&mut self, rect: Rect, theme: &Theme) {
        self.rect = rect;
        self.first = self.first.min(self.last_first(theme));
    }

    /// The height of the panel with its rows tightened just enough to fit `room`; empty
    /// when rows of a line each do not fit and the panel must scroll.
    pub fn fit_height(&self, room: i32, theme: &Theme) -> Option<i32> {
        let m = Metrics::of(theme);
        let (fixed, rows) = self.fixed_and_rows(&m);
        let natural = fixed + rows * m.row;
        if natural <= room || rows == 0 {
            return (natural <= room).then_some(natural);
        }
        let row = ((room - fixed) / rows).clamp(m.line, m.row);
        let h = fixed + rows * row;
        (h <= room).then_some(h)
    }

    /// The least height a scrolling panel takes: its two strips and one row.
    pub fn least_height(theme: &Theme) -> i32 {
        let m = Metrics::of(theme);
        2 * Self::strip_height(&m) + m.line
    }

    /// The panel's natural width and height: its rows, the widest label and shortcut, at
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
    pub fn view_state(&self) -> (Option<usize>, usize) {
        (self.hover, self.first)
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

    /// Follow the pointer: highlight the item under it (no item when it is off them). Returns the
    /// highlighted item.
    pub fn pointer(&mut self, x: i32, y: i32, theme: &Theme) -> Option<usize> {
        self.hover = self.item_at(x, y, theme);
        self.hover
    }

    /// A press at (`x`, `y`): on a scrolling panel's arrow strip it scrolls one row that way,
    /// where rows are hidden, and clears the highlight. True when the press was on a strip, at
    /// the menu's end too, so the caller holds the pointer until the release (DEV-655): the
    /// gesture only scrolls, wherever the button comes up.
    pub fn press_strip(&mut self, x: i32, y: i32, theme: &Theme) -> bool {
        let (top, bottom) = self.arrows(theme);
        let step = if top.contains(x, y) {
            -1
        } else if bottom.contains(x, y) {
            1
        } else {
            return false;
        };
        self.scroll_by(step, theme);
        self.hover = None;
        true
    }

    /// Scroll by `rows` items (negative is up), as a wheel does. When the rows move, the
    /// highlight goes: the item it was on has left the pointer, and may have left the view, so
    /// Return would choose an item the user no longer sees lit. The pointer's next move lights
    /// the row under it again.
    pub fn scroll_by(&mut self, rows: i32, theme: &Theme) {
        let first = (self.first as i64 + i64::from(rows)).clamp(0, self.last_first(theme) as i64) as usize;
        if first != self.first {
            self.first = first;
            self.hover = None;
        }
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
        // A scrolling panel's arrows, where rows are hidden that way.
        let (top, bottom) = self.arrows(theme);
        let last = self.last_first(theme);
        for (strip, up, more) in [(top, true, self.first > 0), (bottom, false, self.first < last)] {
            if strip.h > 0 && more {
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

    /// The fixed height (padding and separators) and the number of item rows.
    fn fixed_and_rows(&self, m: &Metrics) -> (i32, i32) {
        let rows = self.items.iter().filter(|item| !item.separator).count() as i32;
        let separators = self.items.len() as i32 - rows;
        (2 * m.pad_y + separators * m.separator, rows)
    }

    fn rows_height(&self, m: &Metrics) -> i32 {
        let (fixed, rows) = self.fixed_and_rows(m);
        fixed - 2 * m.pad_y + rows * m.row
    }

    fn strip_height(m: &Metrics) -> i32 {
        m.pad_y.max((m.line + 1) / 2)
    }

    /// How the rows fit the rectangle: at full height, tightened, or a line each and scrolling.
    fn fit(&self, theme: &Theme) -> Fit {
        let m = Metrics::of(theme);
        let (fixed, rows) = self.fixed_and_rows(&m);
        let h = self.rect.h;
        if rows == 0 || fixed + rows * m.row <= h {
            return Fit { row: m.row, strip: 0 };
        }
        let row = ((h - fixed) / rows).clamp(m.line, m.row);
        if fixed + rows * row <= h {
            return Fit { row, strip: 0 };
        }
        Fit { row: m.line, strip: Self::strip_height(&m) }
    }

    /// The rows' room: inside the padding, or between the arrow strips of a scrolling panel.
    fn view(&self, theme: &Theme) -> Rect {
        let edge = match self.fit(theme).strip {
            0 => Metrics::of(theme).pad_y,
            strip => strip,
        };
        Rect::new(self.rect.x, self.rect.y + edge, self.rect.w, (self.rect.h - 2 * edge).max(0))
    }

    /// A scrolling panel's arrow strips at its top and foot; empty when it shows its rows without scrolling.
    fn arrows(&self, theme: &Theme) -> (Rect, Rect) {
        let strip = self.fit(theme).strip;
        let r = self.rect;
        (Rect::new(r.x, r.y, r.w, strip), Rect::new(r.x, r.bottom() - strip, r.w, strip))
    }

    /// The part of the panel that shows rows.
    fn visible_rows(&self, theme: &Theme) -> Rect {
        self.view(theme)
    }

    fn item_height(item: &MenuItem, m: &Metrics, fit: Fit) -> i32 {
        if item.separator { m.separator } else { fit.row }
    }

    /// The last item that can be first: from it to the menu's end, the rows fill the view.
    fn last_first(&self, theme: &Theme) -> usize {
        let fit = self.fit(theme);
        if fit.strip == 0 {
            return 0;
        }
        let (m, room) = (Metrics::of(theme), self.view(theme).h);
        let mut used = 0;
        let mut first = self.items.len();
        while first > 0 {
            used += Self::item_height(&self.items[first - 1], &m, fit);
            if used > room {
                break;
            }
            first -= 1;
        }
        first.min(self.items.len().saturating_sub(1))
    }

    /// Each item with its row in the panel, from the first one shown; rows before it sit above
    /// the view and rows past the view's foot below it, and neither is drawn (`shows`).
    fn rows<'a>(&'a self, theme: &Theme) -> impl Iterator<Item = (usize, &'a MenuItem, Rect)> + 'a {
        let (m, fit) = (Metrics::of(theme), self.fit(theme));
        let first = if fit.strip == 0 { 0 } else { self.first };
        let above: i32 = self.items[..first].iter().map(|item| Self::item_height(item, &m, fit)).sum();
        let mut y = self.view(theme).y - above;
        let (x, w) = (self.rect.x, self.rect.w);
        self.items.iter().enumerate().map(move |(i, item)| {
            let h = Self::item_height(item, &m, fit);
            let row = Rect::new(x, y, w, h);
            y += h;
            (i, item, row)
        })
    }

    /// Scroll so item `i` shows whole between the arrow strips.
    fn reveal(&mut self, i: usize, theme: &Theme) {
        if self.fit(theme).strip == 0 {
            return;
        }
        let view = self.view(theme);
        let last = self.last_first(theme);
        if i < self.first {
            self.first = i;
        }
        while self.first < last {
            let below = self.rows(theme).nth(i).is_some_and(|(_, _, row)| row.bottom() > view.bottom());
            if !below {
                break;
            }
            self.first += 1;
        }
    }
}

/// Whether a scrolled panel draws `row`: only when it fits inside `view`, so no cut-off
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
    let reach = ((Metrics::of(theme).line * s * 2 + 2) / 5).min(strip.h * s * 2 / 3);
    let weight = ((theme.check_size * s + 4) / 9).max(2);
    let cx = (strip.x * 2 + strip.w) * s / 2;
    let top = (strip.y * 2 + strip.h) * s / 2 - reach / 2;
    // The cross's middle is the chevron's point: at its top for an up arrow.
    let middle = if up { top } else { top + reach };
    fb.push_clip(libgfx::surface::Rect::new(cx - reach, top, 2 * reach, reach));
    libgfx::smooth::cross(fb, cx - reach, middle - reach, 2 * reach, weight, theme.text_secondary);
    fb.pop_clip();
}
