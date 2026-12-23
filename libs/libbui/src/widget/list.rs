//! A list to choose one row from, on the file browser's rows ([`super::rows`]).
//!
//! The app supplies the rows ([`ListItem`]: a name, and optionally an icon, a second line, or a
//! section heading), and the list draws and reports only those in view. A press selects a row;
//! a double-click or Return activates it. Up, Down, Page Up, Page Down, Home, and End move, and
//! typing jumps to a name. An app that draws a row's content itself uses [`List::draw_with`].
use alloc::{format, string::String, vec::Vec};

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use super::file_browser::icons::{self, mix, Icon, Palette};
use super::rows::{starts_with, Clicks, Rows, Typing};
use super::Widget;
use crate::shortcut::types_text;
use crate::tree::{Flag, Node, Role};
use crate::{drawing, text, InputState, Key, KeyInput, Rect, Theme};

/// One row. Its key names it in the UI tree and carries the selection over a change of rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    pub key: String,
    pub name: String,
    /// A second line under the name, drawn where the row is tall enough for it.
    pub detail: String,
    pub icon: Option<Icon>,
    /// A section's heading, which cannot be selected.
    pub heading: bool,
}
impl ListItem {
    pub fn new(key: &str, name: &str) -> Self {
        Self { key: key.into(), name: name.into(), detail: String::new(), icon: None, heading: false }
    }
    pub fn heading(key: &str, name: &str) -> Self {
        Self { heading: true, ..Self::new(key, name) }
    }
    pub fn detail(mut self, detail: &str) -> Self {
        self.detail = detail.into();
        self
    }
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// What a call reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListEvent {
    None,
    /// The selection moved to this row.
    Selected(usize),
    /// This row, now selected, was double-clicked or had Return pressed on it.
    Activated(usize),
}

/// A row for [`List::draw_with`] to draw the content of, over its highlight.
pub struct RowView<'a> {
    pub index: usize,
    pub item: &'a ListItem,
    /// The highlight's rectangle, which the content stays inside.
    pub rect: Rect,
    /// The colours of the name and of the second line.
    pub ink: Color,
    pub quiet: Color,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Hover {
    #[default]
    Nothing,
    Row(usize),
    Thumb,
}

pub struct List {
    rect: Rect,
    items: Vec<ListItem>,
    row_height: i32,
    rows: Rows,
    theme: Theme,
    /// The colour behind a list drawn without its own frame.
    bare: Option<Color>,
    empty: String,
    selected: Option<usize>,
    hover: Hover,
    pointer: Option<(i32, i32)>,
    clicks: Clicks<usize>,
    /// Whether a press on a row is still held.
    held: bool,
    /// The row a double-click's second press landed on, which its release there activates.
    armed: Option<usize>,
    typing: Typing,
    now_ms: u64,
    enabled: bool,
    focused: bool,
    redraw: bool,
}
impl List {
    pub fn new(rect: Rect, row_height: i32, items: Vec<ListItem>) -> Self {
        let mut list = Self {
            rect, items, row_height, rows: Rows::new(rect, row_height), theme: *Theme::active(),
            bare: None, empty: String::new(), selected: None, hover: Hover::Nothing, pointer: None,
            clicks: Clicks::default(), held: false, armed: None, typing: Typing::default(), now_ms: 0,
            enabled: true, focused: false, redraw: false,
        };
        list.rows.set_count(list.items.len());
        list.place();
        list
    }
    /// Draw no frame or background: the list lies on something `back` coloured.
    pub fn bare(mut self, back: Color) -> Self {
        self.bare = Some(back);
        self.place();
        self
    }
    /// What an empty list says in place of rows.
    pub fn empty_message(mut self, message: &str) -> Self {
        self.empty = message.into();
        self
    }

    pub fn items(&self) -> &[ListItem] { &self.items }
    pub fn selected(&self) -> Option<usize> { self.selected }
    pub fn offset(&self) -> i32 { self.rows.scroll() }
    /// Where a row is; it may lie outside the list's view.
    pub fn rect_of(&self, row: usize) -> Rect { self.rows.row_rect(row) }
    /// The rows at least partly in view.
    pub fn visible(&self) -> core::ops::Range<usize> { self.rows.visible() }
    pub fn last_update_redraw(&self) -> bool { self.redraw }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.hover = Hover::Nothing;
            self.armed = None;
            self.rows.release_bar();
        }
    }
    pub fn set_focused(&mut self, focused: bool) { self.focused = focused; }
    /// The time of the next key, for typing to a name (keys carry no time of their own).
    pub fn set_time(&mut self, time_ms: u64) { self.now_ms = time_ms; }
    /// The look the rows are laid out for: the active one unless set.
    pub fn set_theme(&mut self, theme: &Theme) {
        self.theme = *theme;
        self.place();
    }
    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            self.place();
        }
    }
    pub fn set_row_height(&mut self, row_height: i32) {
        if self.row_height != row_height {
            self.row_height = row_height;
            self.place();
        }
    }
    /// Show these rows instead. The selection stays on the row with its key, if there is one.
    pub fn set_items(&mut self, items: Vec<ListItem>) {
        let key = self.selected.map(|i| core::mem::take(&mut self.items[i].key));
        self.items = items;
        self.selected = key.and_then(|key| self.items.iter().position(|item| item.key == key && !item.heading));
        self.rows.set_count(self.items.len());
        self.clicks.clear();
        self.armed = None;
        self.typing = Typing::default();
        self.moved();
    }
    /// Select a row and scroll to it, or clear the selection. A heading is not selected.
    pub fn select(&mut self, row: Option<usize>) {
        match row {
            Some(row) => { self.choose(row); }
            None if self.selected.is_some() => { self.selected = None; self.redraw = true; }
            None => {}
        }
    }
    pub fn set_offset(&mut self, offset: i32) {
        if self.rows.set_scroll(offset) { self.moved(); }
    }
    /// The wheel: positive up, 40 units or one taller row for each step.
    pub fn scroll(&mut self, delta_y: i32) {
        self.redraw = false;
        if self.enabled && self.rows.wheel(delta_y) { self.moved(); }
    }

    /// The square looks draw the plain list: no hover, no bar, and the accent on the selected
    /// row whoever has the keyboard. The pictures of drawing tests use one.
    fn square(theme: &Theme) -> bool { theme.radius <= 0 }
    /// Give the rows their place inside the frame.
    fn place(&mut self) {
        let t = &self.theme;
        let (rect, room) = if Self::square(t) || self.bare.is_some() { (self.rect, 0) }
            else { (self.rect.inset(t.border_width), t.space.xs) };
        if self.rows.place(rect, self.row_height, room, room) { self.moved(); }
    }
    /// The rows moved: publish it, and find the one now under a still pointer.
    fn moved(&mut self) {
        self.redraw = true;
        crate::layout::layout_changed();
        if !self.rows.dragging() { self.hover = self.pointer.map_or(Hover::Nothing, |(x, y)| self.hit(x, y)); }
    }
    fn hit(&self, x: i32, y: i32) -> Hover {
        if self.rows.on_thumb(x, y) && !Self::square(&self.theme) { return Hover::Thumb; }
        match self.row_at(x, y) {
            Some(row) if self.selectable(row) => Hover::Row(row),
            _ => Hover::Nothing,
        }
    }
    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        // Without a bar the rows reach the right edge.
        let x = if Self::square(&self.theme) && self.rows.on_track(x, y) { self.rect.x } else { x };
        self.rows.row_at(x, y)
    }
    fn selectable(&self, row: usize) -> bool { self.items.get(row).is_some_and(|item| !item.heading) }
    fn choose(&mut self, row: usize) -> ListEvent {
        if !self.selectable(row) { return ListEvent::None; }
        // A section's first row comes into view with its heading.
        let mut moved = row > 0 && self.items[row - 1].heading && self.rows.reveal(row - 1);
        moved |= self.rows.reveal(row);
        if moved { self.moved(); }
        if self.selected == Some(row) { return ListEvent::None; }
        self.selected = Some(row);
        self.redraw = true;
        ListEvent::Selected(row)
    }

    pub fn update(&mut self, input: &InputState) -> ListEvent {
        self.redraw = false;
        let (x, y) = (input.mouse_x, input.mouse_y);
        self.pointer = Some((x, y));
        if !self.enabled { return ListEvent::None; }
        let (held, before) = (self.rows.dragging(), self.rows.scroll());
        if self.rows.drag_bar(input) {
            if self.rows.scroll() != before { self.moved(); }
            return ListEvent::None;
        }
        self.redraw = held;
        // A button held from elsewhere passes over without marking rows.
        let hover = if input.mouse_down && !input.mouse_pressed { Hover::Nothing } else { self.hit(x, y) };
        if hover != self.hover {
            self.hover = hover;
            self.redraw |= !Self::square(&self.theme);
        }
        if self.held && !input.mouse_down {
            // Up without a release means the compositor took the button, so that is no click.
            let on = if input.mouse_released { self.row_at(x, y) } else { None };
            self.held = false;
            self.clicks.release(on.as_ref());
            return match self.armed.take() {
                Some(row) if on == Some(row) => ListEvent::Activated(row),
                _ => ListEvent::None,
            };
        }
        if !input.mouse_pressed { return ListEvent::None; }
        self.armed = None;
        if !Self::square(&self.theme) && self.rows.press_bar(x, y) {
            self.moved();
            return ListEvent::None;
        }
        let Some(row) = self.row_at(x, y).filter(|&row| self.selectable(row)) else { return ListEvent::None };
        self.held = true;
        if self.clicks.press(row, input) { self.armed = Some(row); }
        // Scrolling a partly shown row into view now would put another under a second click.
        if self.selected == Some(row) { return ListEvent::None; }
        self.selected = Some(row);
        self.redraw = true;
        ListEvent::Selected(row)
    }
    pub fn key(&mut self, input: &KeyInput<'_>) -> ListEvent {
        self.redraw = false;
        if !self.enabled || !self.focused || !types_text(input) || input.alt { return ListEvent::None; }
        let to = match input.key {
            Key::Enter => return self.selected.map_or(ListEvent::None, ListEvent::Activated),
            Key::Char | Key::Space if !input.text.is_empty() && (input.key == Key::Char || self.typing.pending(self.now_ms)) => {
                let items = &self.items;
                self.typing.jump(input.text.as_bytes(), self.now_ms, self.selected, items.len(),
                    |row, prefix| !items[row].heading && starts_with(items[row].name.as_bytes(), prefix))
            }
            key => self.rows.step(key, self.selected, |row| self.selectable(row)),
        };
        to.map_or(ListEvent::None, |row| self.choose(row))
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let palette = Palette::of(theme);
        self.draw_with(fb, theme, |fb, row| draw_item(fb, &row, &palette, theme));
    }
    /// Draw the list with `content` drawing what each row in view holds; headings and the
    /// message for no rows stay the list's.
    pub fn draw_with(&self, fb: &mut FrameBuf, theme: &Theme, mut content: impl FnMut(&mut FrameBuf, RowView<'_>)) {
        let square = Self::square(theme);
        let r = self.rect;
        if square {
            drawing::push_clip(fb, libgfx::surface::Rect::new(r.x, r.y, r.w, r.h));
            if self.bare.is_none() { drawing::fill_rect(fb, r.x, r.y, r.w, r.h, theme.widget_bg); }
        } else {
            if self.bare.is_none() { super::draw_frame(fb, &r, theme, theme.widget_bg, self.focused && self.enabled); }
            let view = self.rows.rect();
            drawing::push_clip(fb, libgfx::surface::Rect::new(view.x, view.y, view.w, view.h));
        }
        let back = self.bare.unwrap_or(theme.widget_bg);
        let focused = self.focused && self.enabled;
        let selected_back = if focused { theme.selected_focus } else { theme.selected_soft };
        for index in self.rows.visible() {
            let (item, row) = (&self.items[index], self.rows.row_rect(index));
            let chosen = self.selected == Some(index);
            if square {
                if chosen { super::draw_selection(fb, &row, theme); }
                let ink = if !self.enabled { theme.text_secondary } else { theme.text_primary };
                let name = text::fit(&item.name, row.w - 2 * theme.row_inset, theme.text.body, theme);
                text::draw_text(fb, name.as_bytes(), row.x + theme.row_inset,
                    row.y + (row.h - text::text_height(theme)) / 2, ink, theme);
                continue;
            }
            let band = self.rows.band(index, theme);
            if item.heading {
                let line = Rect::new(band.x, row.y + theme.space.xs, band.w, row.h - theme.space.xs);
                let name = text::fit(&item.name, band.w - 2 * theme.space.m, theme.text.caption, theme);
                text::draw_label_at(fb, name.as_bytes(), band.x + theme.space.m, &line, theme.text.caption, theme.text_secondary, theme);
                continue;
            }
            if chosen {
                let fill = if self.enabled { selected_back } else { mix(selected_back, back, 128) };
                self.rows.draw_band(fb, index, fill, false, false, theme);
            } else if self.enabled && self.hover == Hover::Row(index) {
                self.rows.draw_band(fb, index, mix(back, theme.text_primary, 14), false, false, theme);
            }
            let (ink, quiet) = if !self.enabled {
                (mix(theme.text_primary, back, 140), mix(theme.text_secondary, back, 120))
            } else if chosen && focused {
                (theme.text_active, mix(theme.text_active, selected_back, 60))
            } else {
                (theme.text_primary, theme.text_secondary)
            };
            content(fb, RowView { index, item, rect: band, ink, quiet, enabled: self.enabled });
        }
        if self.items.is_empty() && !self.empty.is_empty() {
            let message = text::fit(&self.empty, r.w - 2 * theme.space.m, theme.text.body, theme);
            text::draw_label(fb, message.as_bytes(), &r, theme.text.body, theme.text_secondary, theme);
        }
        if !square { self.rows.draw_bar(fb, self.hover == Hover::Thumb, theme); }
        fb.pop_clip();
        if square && focused { super::draw_focus_ring(fb, &r, theme); }
    }
}

/// The list's own row: the icon, the name, and the second line where the row is tall enough.
fn draw_item(fb: &mut FrameBuf, row: &RowView<'_>, palette: &Palette, theme: &Theme) {
    let (t, r) = (theme.text, row.rect);
    let (name_h, detail_h) = (text::line_height_at(t.body, theme), text::line_height_at(t.small, theme));
    let two = !row.item.detail.is_empty() && name_h + detail_h <= r.h;
    let mut x = r.x + theme.space.m;
    if let Some(icon) = row.item.icon {
        let size = (if two { 24 } else { 16 }).min(r.h);
        let palette = if row.enabled { *palette } else { palette.faded(theme.widget_bg, 140) };
        icons::draw(fb, icon, x, r.y + (r.h - size) / 2, size, &palette);
        x += size + theme.space.m;
    }
    let width = r.right() - theme.space.m - x;
    let name = text::fit(&row.item.name, width, t.body, theme);
    if two {
        let top = r.y + (r.h - name_h - detail_h) / 2;
        let detail = text::fit(&row.item.detail, width, t.small, theme);
        text::draw_label_at(fb, name.as_bytes(), x, &Rect::new(x, top, width, name_h), t.body, row.ink, theme);
        text::draw_label_at(fb, detail.as_bytes(), x, &Rect::new(x, top + name_h, width, detail_h), t.small, row.quiet, theme);
    } else {
        text::draw_label_at(fb, name.as_bytes(), x, &r, t.body, row.ink, theme);
    }
}

impl Widget for List {
    type Event = ListEvent;
    fn rect(&self) -> Rect { self.rect }
    fn update(&mut self, input: &InputState) -> ListEvent { List::update(self, input) }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { List::draw(self, fb, theme); }
    /// The list itself: how many rows it has, the first in view, and the selected one's key.
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::List, "", self.rect, clip);
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        n.value = serde_json::json!({
            "count": self.items.len(), "first": self.rows.visible().start,
            "selected": self.selected.map(|i| self.items[i].key.as_str()),
        });
        n
    }
    /// The list and the rows in view, so a long list's tree stays small.
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        let clip = self.rows.rect().intersection(clip);
        for i in self.rows.visible() {
            let item = &self.items[i];
            let role = if item.heading { Role::Label } else { Role::Listitem };
            let mut n = super::node(&format!("{key}/{}", item.key), Some(key), role, &item.name, self.rows.row_rect(i), clip);
            if !n.flags.contains(&Flag::Visible) { continue; }
            if !item.detail.is_empty() { n.value = item.detail.as_str().into(); }
            super::flag(&mut n, Flag::Enabled, self.enabled);
            super::flag(&mut n, Flag::Selected, self.selected == Some(i));
            super::flag(&mut n, Flag::Hovered, self.hover == Hover::Row(i) && !Self::square(theme));
            nodes.push(n);
        }
        if !Self::square(theme) { nodes.extend(self.rows.bar_nodes(key, clip, self.enabled)); }
        nodes
    }
}
