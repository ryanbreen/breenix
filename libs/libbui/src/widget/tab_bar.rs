//! A strip of tabs: rounded pills from the left, each with a label and, if the app asks, a
//! close button, and an add button after the last.
//!
//! ```text
//! let mut bar = TabBar::new(rect, labels, theme).closable().with_add();
//! bar.set_label(i, "notes.txt")             // a label may be text made at run time
//! bar.add_tab("untitled")                   // its index; the selection stays
//! bar.remove_tab(i)                         // the selected tab stays selected
//! bar.update(&InputState) -> TabEvent       // Selected(i), Close(i), or Add, on a release
//! bar.key(&KeyInput) -> TabEvent            // Selected(i)
//! bar.scroll_by(tabs)                       // the wheel, when there are too many to fit
//! bar.set_mark(i, true)                     // a dot: the tab has something unsaved
//! ```
//!
//! With `movable()` a press selects a tab at once, and a drag along the strip carries it to
//! another place: `Moved` says so each time it passes a neighbour, for the app to move what the
//! tab shows too.
//!
//! The bar selects a tab itself. `Close` and `Add` are requests: the app does what they ask,
//! and then calls `remove_tab` or `add_tab`. Tabs share the strip, down to the look's narrowest
//! tab; past that they scroll, and the side with more of them fades out. Selecting a tab brings
//! it into view. Offer the bar each key before the rest of the window: Control Tab and Control
//! Shift Tab step through the tabs, around the ends, whichever control has the keyboard. Left,
//! Right, Home, and End do it while the bar has the keyboard itself.
//!
//! The look with square corners draws the flat tabs of docs/gui/breengel.md, 14.3.

use alloc::{format, string::String, vec::Vec};
use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, Key, KeyInput};
use crate::rect::Rect;
use crate::text::{self, Align};
use crate::theme::Theme;
use crate::widget;

/// What the bar reports for an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabEvent {
    None,
    /// Another tab is selected now.
    Selected(usize),
    /// This tab's close button was pressed. The tab is still there.
    Close(usize),
    /// The add button was pressed.
    Add,
    /// A drag carried a tab from one place to another. The tabs between them made room.
    Moved { from: usize, to: usize },
}

/// A part of the bar the pointer can press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Tab(usize),
    Close(usize),
    Add,
}

/// How far the fade reaches over tabs that go on past the strip's end, in logical units.
const FADE: i32 = 20;

pub struct TabBar {
    /// The look the bar is laid out with, which input and drawing measure tabs by.
    look: Theme,
    enabled: bool,
    focused: bool,
    redraw: bool,
    rect: Rect,
    labels: Vec<String>,
    /// Which tabs have something unsaved.
    marks: Vec<bool>,
    closable: bool,
    movable: bool,
    add: bool,
    selected: usize,
    /// The first tab in view, when there are too many to fit.
    first: usize,
    pointer: Option<(i32, i32)>,
    /// The button is down, and the part it went down on.
    down: bool,
    held: Option<Part>,
    /// How far from the left end of the tab that a drag carries the pointer took it, and whether
    /// it has gone far enough to be a drag.
    grab: Option<(i32, bool)>,
}

/// How far the pointer goes with a tab before it is a drag, in logical units.
const DRAG: i32 = 5;

impl TabBar {
    pub fn new(rect: Rect, labels: Vec<&[u8]>, theme: &Theme) -> Self {
        Self {
            look: *theme,
            enabled: true,
            focused: false,
            redraw: false,
            rect,
            marks: alloc::vec![false; labels.len()],
            labels: labels.into_iter().map(widget::name).collect(),
            closable: false,
            movable: false,
            add: false,
            selected: 0,
            first: 0,
            pointer: None,
            down: false,
            held: None,
            grab: None,
        }
    }
    /// Give each tab a close button. The selected tab shows its own, and another tab shows its
    /// own under the pointer.
    pub fn closable(mut self) -> Self {
        self.closable = true;
        self
    }
    /// Let a drag carry a tab to another place.
    pub fn movable(mut self) -> Self {
        self.movable = true;
        self
    }
    /// Put an add button after the last tab.
    pub fn with_add(mut self) -> Self {
        self.add = true;
        self
    }

    pub fn count(&self) -> usize {
        self.labels.len()
    }
    pub fn selected(&self) -> usize {
        self.selected
    }
    /// Select a tab and bring it into view. False if there is no such tab.
    pub fn set_selected(&mut self, index: usize) -> bool {
        if index >= self.labels.len() {
            return false;
        }
        self.selected = index;
        self.show(index);
        true
    }
    pub fn label(&self, index: usize) -> Option<&str> {
        self.labels.get(index).map(String::as_str)
    }
    /// Rename a tab. Whether its name changed.
    pub fn set_label(&mut self, index: usize, label: impl AsRef<[u8]>) -> bool {
        let label = widget::name(label.as_ref());
        match self.labels.get_mut(index) {
            Some(old) if *old != label => {
                *old = label;
                crate::layout::layout_changed();
                true
            }
            _ => false,
        }
    }
    /// Mark a tab as one with something unsaved. Whether that changed.
    pub fn set_mark(&mut self, index: usize, mark: bool) -> bool {
        self.marks.get_mut(index).is_some_and(|old| core::mem::replace(old, mark) != mark)
    }
    /// Add a tab after the last. Returns its index.
    pub fn add_tab(&mut self, label: impl AsRef<[u8]>) -> usize {
        self.marks.push(false);
        self.labels.push(widget::name(label.as_ref()));
        crate::layout::layout_changed();
        self.labels.len() - 1
    }
    /// Remove a tab. The selected tab stays selected; when it is the one removed, the tab after
    /// it is, or the new last tab.
    pub fn remove_tab(&mut self, index: usize) {
        if index >= self.labels.len() {
            return;
        }
        self.labels.remove(index);
        self.marks.remove(index);
        let moved = |i: usize| if index < i { i - 1 } else { i };
        self.selected = moved(self.selected).min(self.labels.len().saturating_sub(1));
        self.first = moved(self.first);
        // A press follows its tab too, and ends with it.
        self.held = match self.held {
            Some(Part::Tab(i) | Part::Close(i)) if i == index => None,
            Some(Part::Tab(i)) => Some(Part::Tab(moved(i))),
            Some(Part::Close(i)) => Some(Part::Close(moved(i))),
            held => held,
        };
        self.grab = self.grab.filter(|_| self.held.is_some());
        self.show(self.selected);
        crate::layout::layout_changed();
    }
    /// Whether a drag has a tab now.
    pub fn drags(&self) -> bool {
        self.dragged().is_some()
    }

    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            self.show(self.selected);
            crate::layout::layout_changed();
        }
    }
    /// Lay out with `theme`: before input, and again when the user changes the font.
    pub fn layout(&mut self, theme: &Theme) {
        self.look = *theme;
        self.show(self.selected);
        crate::layout::layout_changed();
        self.redraw = true;
    }
    /// What the bar leaves of `full_rect`, whose top it covers.
    pub fn content_rect(&self, full_rect: &Rect) -> Rect {
        Rect::new(full_rect.x, full_rect.y + self.rect.h, full_rect.w, full_rect.h - self.rect.h)
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            (self.held, self.grab) = (None, None);
        }
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    // ── Geometry ───────────────────────────────────────────────────────

    fn square(&self) -> bool {
        self.look.radius <= 0
    }
    /// The room for tabs: the strip without its margins and the add button.
    fn area(&self) -> Rect {
        let (r, strip) = (self.rect, self.look.strip);
        let margin = if self.square() { 0 } else { strip.margin };
        let add = if self.add { strip.button + 2 * strip.side } else { 0 };
        Rect::new(r.x + margin, r.y, (r.w - 2 * margin - add).max(0), r.h)
    }
    /// The narrowest a tab gets before the strip scrolls: a flat tab shows its whole label.
    fn least_width(&self, index: usize) -> i32 {
        if !self.square() {
            return self.look.strip.min_width.min(self.area().w);
        }
        let close = if self.closable { self.look.strip.button + self.look.space.s } else { 0 };
        text::text_width(self.labels[index].as_bytes(), &self.look).saturating_add(16 + close)
    }
    fn overflows(&self) -> bool {
        let share = self.area().w / self.labels.len().max(1) as i32;
        (0..self.labels.len()).any(|i| self.least_width(i) > share)
    }
    fn width(&self, index: usize) -> i32 {
        if self.overflows() {
            return self.least_width(index);
        }
        let share = self.area().w / self.labels.len().max(1) as i32;
        if self.square() { share } else { share.min(self.look.strip.width) }
    }
    fn before(&self, index: usize) -> i32 {
        (0..index.min(self.labels.len())).map(|i| self.width(i)).sum()
    }
    /// How far the tabs are scrolled. Pills stop with the last one at the strip's end.
    fn offset(&self) -> i32 {
        let offset = self.before(self.first);
        if self.square() { offset } else { offset.min(self.most_offset()) }
    }
    fn most_offset(&self) -> i32 {
        (self.before(self.labels.len()) - self.area().w).max(0)
    }
    fn tab_rect(&self, index: usize) -> Rect {
        let area = self.area();
        Rect::new(area.x + self.before(index) - self.offset(), area.y, self.width(index), area.h)
    }
    /// The tab that a drag carries, and where it is.
    fn dragged(&self) -> Option<(usize, Rect)> {
        let (Some(Part::Tab(i)), Some((from, true)), Some((x, _))) = (self.held, self.grab, self.pointer) else { return None };
        let (area, tab) = (self.area(), self.tab_rect(i));
        let end = (area.x + self.before(self.labels.len()) - self.offset()).min(area.right());
        Some((i, Rect::new((x - from).min(end - tab.w).max(area.x), tab.y, tab.w, tab.h)))
    }
    /// The part of a tab that is filled.
    fn body(&self, tab: Rect) -> Rect {
        let strip = &self.look.strip;
        if self.square() {
            return tab;
        }
        Rect::new(tab.x + strip.side, tab.y + strip.rise, tab.w - 2 * strip.side, tab.h - 2 * strip.rise)
    }
    /// A tab's close button, as far from the pill's end as from its top.
    fn close_rect(&self, tab: Rect) -> Rect {
        let (body, side) = (self.body(tab), self.look.strip.button);
        let gap = ((body.h - side) / 2).max(0);
        Rect::new(body.right() - gap - side, body.y + (body.h - side) / 2, side, side)
    }
    fn add_rect(&self) -> Rect {
        let (area, strip) = (self.area(), &self.look.strip);
        let end = (area.x + self.before(self.labels.len()) - self.offset()).min(area.right());
        Rect::new(end + strip.side, area.y + (area.h - strip.button) / 2, strip.button, strip.button)
    }
    /// Where tabs show: they scroll out under the strip's left margin.
    fn window(&self) -> Rect {
        let area = self.area();
        Rect::new(self.rect.x, area.y, area.right() - self.rect.x, area.h)
    }

    fn part_at(&self, x: i32, y: i32) -> Option<Part> {
        if !self.rect.contains(x, y) {
            return None;
        }
        if self.add && self.add_rect().contains(x, y) {
            return Some(Part::Add);
        }
        if !self.window().contains(x, y) {
            return None;
        }
        let i = (0..self.labels.len()).find(|&i| self.tab_rect(i).contains(x, y))?;
        let close = self.closable && self.close_rect(self.tab_rect(i)).contains(x, y);
        Some(if close { Part::Close(i) } else { Part::Tab(i) })
    }
    /// The part to light up: under the pointer, unless a press that began elsewhere is held.
    fn lit(&self) -> Option<Part> {
        let (x, y) = self.pointer.filter(|_| self.enabled)?;
        self.part_at(x, y).filter(|part| !self.down || self.held == Some(*part))
    }
    fn lit_tab(&self) -> Option<usize> {
        match self.lit() {
            Some(Part::Tab(i) | Part::Close(i)) => Some(i),
            _ => None,
        }
    }
    fn shows_close(&self, index: usize) -> bool {
        self.closable && self.enabled && (index == self.selected && !self.marks[index] || self.lit_tab() == Some(index)) && self.dragged().is_none()
    }

    // ── Input ──────────────────────────────────────────────────────────

    /// Scroll a strip with too many tabs to fit by so many of them; more than 0 shows later ones.
    pub fn scroll_by(&mut self, tabs: i32) {
        let last = if self.square() {
            self.labels.len().saturating_sub(1)
        } else {
            // The first tab from which the strip is full to its end.
            (0..self.labels.len()).find(|&i| self.before(i) >= self.most_offset()).unwrap_or(0)
        };
        let to = (self.first.min(last) as i64 + i64::from(tabs)).clamp(0, last as i64) as usize;
        self.redraw = self.first != to;
        if self.redraw {
            self.first = to;
            crate::layout::layout_changed();
        }
    }
    /// Scroll so that tab `index` is whole in the strip, or as near as it fits.
    fn show(&mut self, index: usize) {
        let before = self.offset();
        if !self.overflows() {
            self.first = 0;
        }
        self.first = self.first.min(index);
        while self.first < index && self.tab_rect(index).right() > self.area().right() {
            self.first += 1;
        }
        if self.offset() != before {
            crate::layout::layout_changed();
        }
    }
    fn choose(&mut self, index: usize) -> TabEvent {
        self.show(index);
        if index == self.selected {
            return TabEvent::None;
        }
        self.selected = index;
        TabEvent::Selected(index)
    }

    /// A drag passes a neighbour where its middle passes the neighbour's.
    fn carry(&mut self) -> TabEvent {
        let Some((x, _)) = self.pointer else { return TabEvent::None };
        let (Some(Part::Tab(from)), Some((grab, far))) = (self.held, self.grab) else { return TabEvent::None };
        if !far && (x - grab - self.tab_rect(from).x).abs() < DRAG {
            return TabEvent::None;
        }
        self.grab = Some((grab, true));
        let Some((_, at)) = self.dragged() else { return TabEvent::None };
        let middle = |r: Rect| r.x + r.w / 2;
        let to = if from > 0 && at.x < middle(self.tab_rect(from - 1)) {
            from - 1
        } else if from + 1 < self.labels.len() && at.right() > middle(self.tab_rect(from + 1)) {
            from + 1
        } else {
            return TabEvent::None;
        };
        self.labels.swap(from, to);
        self.marks.swap(from, to);
        self.held = Some(Part::Tab(to));
        // The selected tab stays so, which need not be this one: a key can have chosen another since the press.
        if self.selected == from {
            self.selected = to;
        } else if self.selected == to {
            self.selected = from;
        }
        self.show(to);
        crate::layout::layout_changed();
        TabEvent::Moved { from, to }
    }

    /// The pointer: a part acts on a release over it after a press on it.
    pub fn update(&mut self, input: &InputState) -> TabEvent {
        self.redraw = false;
        if !self.enabled {
            return TabEvent::None;
        }
        let looks = |bar: &Self| (bar.lit(), bar.lit().is_some() && bar.down, bar.selected, bar.offset(), bar.dragged().map(|(i, r)| (i, r.x)));
        let before = looks(self);
        let (x, y) = (input.mouse_x, input.mouse_y);
        self.pointer = Some((x, y));
        let part = self.part_at(x, y);
        if input.mouse_pressed {
            self.held = part;
            self.grab = None;
            if let Some(Part::Tab(i)) = part.filter(|_| self.movable) {
                let event = self.choose(i);
                // It can have moved into view under the pointer.
                self.grab = Some((x - self.tab_rect(i).x, false));
                self.down = input.mouse_down;
                self.redraw = before != looks(self);
                return event;
            }
        }
        if self.movable && input.mouse_down && !input.mouse_released {
            let event = self.carry();
            if event != TabEvent::None {
                self.redraw = true;
                return event;
            }
        }
        let acts = if input.mouse_released { self.held.filter(|held| part == Some(*held)) } else { None };
        self.down = input.mouse_down && !input.mouse_released;
        if !self.down {
            (self.held, self.grab) = (None, None);
        }
        let event = match acts {
            Some(Part::Tab(i)) => self.choose(i),
            Some(Part::Close(i)) => TabEvent::Close(i),
            Some(Part::Add) => TabEvent::Add,
            None => TabEvent::None,
        };
        self.redraw = before != looks(self);
        event
    }

    pub fn key(&mut self, input: &KeyInput<'_>) -> TabEvent {
        self.redraw = false;
        let count = self.labels.len();
        if !self.enabled || count == 0 || input.alt || input.logo {
            return TabEvent::None;
        }
        let to = match input.key {
            Key::Tab if input.ctrl => (self.selected + if input.shift { count - 1 } else { 1 }) % count,
            _ if input.ctrl || !self.focused => return TabEvent::None,
            Key::Left => self.selected.saturating_sub(1),
            Key::Right => (self.selected + 1).min(count - 1),
            Key::Home => 0,
            Key::End => count - 1,
            _ => return TabEvent::None,
        };
        let event = self.choose(to);
        self.redraw = true;
        event
    }

    // ── Drawing ────────────────────────────────────────────────────────

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        // Drawing and input share the font selected by layout().
        let mut theme = *theme;
        theme.use_bitmap_font = self.look.use_bitmap_font;
        theme.text.body = self.look.text.body;
        let theme = &theme;
        let (r, square, window) = (self.rect, self.square(), self.window());
        push_clip(fb, r);
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, if square { theme.panel_bg } else { theme.strip.back });
        push_clip(fb, window);
        let dragged = self.dragged();
        // The one that a drag carries lies over the others.
        let order = (0..self.labels.len()).filter(|&i| dragged.is_none_or(|(at, _)| at != i)).map(|i| (i, self.tab_rect(i)));
        for (i, tab) in order.chain(dragged) {
            if tab.right() <= window.x || tab.x >= window.right() {
                continue;
            }
            if square { self.draw_flat(fb, i, tab, theme) } else { self.draw_pill(fb, i, tab, theme) }
        }
        if !square {
            self.draw_fades(fb, theme);
        }
        fb.pop_clip();
        if !square {
            self.draw_ring(fb, theme);
        }
        if self.add {
            let ink = self.draw_button(fb, Part::Add, self.add_rect(), theme);
            draw_plus(fb, self.add_rect(), ink);
        }
        fb.pop_clip();
        if self.focused && self.enabled && square {
            widget::draw_focus_ring(fb, &self.rect, theme);
        }
    }

    fn draw_pill(&self, fb: &mut FrameBuf, i: usize, tab: Rect, theme: &Theme) {
        let (strip, body) = (&theme.strip, self.body(tab));
        let (selected, lit) = (i == self.selected, self.lit_tab());
        let plain = |i: usize| i != self.selected && lit != Some(i);
        if !plain(i) {
            let fill = if selected && self.enabled { strip.active } else { strip.hover };
            shapes::rounded_rect(fb, body.x, body.y, body.w, body.h, body.h / 2, fill);
        }
        // A hairline tells two bare neighbours apart, both of them in view.
        if i > 0 && plain(i) && plain(i - 1) && tab.x > self.area().x {
            let inset = body.h / 5;
            shapes::fill_rect(fb, tab.x, body.y + inset, theme.border_width, body.h - 2 * inset, theme.separator);
        }
        let ink = if selected && self.enabled { strip.text_active } else { self.quiet(theme) };
        self.draw_label(fb, i, tab, strip.text_size, ink, theme);
    }

    /// The colour of marks and of labels that are not selected: dimmed in a disabled bar.
    fn quiet(&self, theme: &Theme) -> Color {
        let strip = &theme.strip;
        if self.enabled { strip.text } else { strip.text.blend(strip.back, 120) }
    }

    /// The ring round the selected tab of a bar with the keyboard. It reaches past the tab, so
    /// it is whole beside the add button too, unless the tab itself is cut off by the strip's end.
    fn draw_ring(&self, fb: &mut FrameBuf, theme: &Theme) {
        if !self.focused || !self.enabled || self.selected >= self.labels.len() {
            return;
        }
        let (tab, window) = (self.tab_rect(self.selected), self.window());
        let whole = tab.x >= self.area().x && tab.right() <= window.right();
        push_clip(fb, if whole { self.rect } else { window });
        let body = self.body(tab);
        widget::draw_ring(fb, &body, body.h / 2, theme);
        fb.pop_clip();
    }

    /// The square look's tab: its colours and lines are docs/gui/breengel.md, 14.3's.
    fn draw_flat(&self, fb: &mut FrameBuf, i: usize, r: Rect, theme: &Theme) {
        let selected = i == self.selected;
        let fill = if selected {
            theme.widget_bg_active
        } else if self.lit_tab() == Some(i) {
            theme.widget_bg_hover
        } else {
            theme.widget_bg
        };
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, fill);
        if selected {
            shapes::fill_rect(fb, r.x, r.y + r.h - 2, r.w, 2, theme.accent);
        }
        if i > 0 {
            shapes::fill_rect(fb, r.x, r.y + 2, 1, r.h - 4, theme.separator);
        }
        let ink = if self.enabled && selected { theme.text_active } else { theme.text_secondary };
        if self.closable {
            self.draw_label(fb, i, r, theme.text.body, ink, theme);
        } else {
            text::draw_text_centered(fb, self.labels[i].as_bytes(), &r, ink, theme);
        }
    }

    /// The label in the tab's middle, moved aside or shortened to keep clear of the close button.
    fn draw_label(&self, fb: &mut FrameBuf, i: usize, tab: Rect, size: f32, ink: Color, theme: &Theme) {
        let (body, close, space) = (self.body(tab), self.close_rect(tab), theme.space);
        let left = body.x + space.m;
        let right = if self.closable { close.x - space.xs } else { body.right() - space.m };
        let room = Rect::new(left, body.y, (right - left).max(0), body.h);
        let width = text::text_width_at(self.labels[i].as_bytes(), size, theme);
        // The room to one side of the tab's middle, as far as it goes on both.
        let half = (body.x + body.w / 2 - left).min(right - body.x - body.w / 2);
        // A pill's label is shortened in the middle: tabs' names often differ at the end alone.
        let label = if self.square() { self.labels[i].as_str().into() } else { text::fit_middle(&self.labels[i], room.w, size, theme) };
        if width <= 2 * half {
            text::draw_in(fb, &label, &Rect::new(body.x + body.w / 2 - half, body.y, 2 * half, body.h), Align::Center, size, ink, theme);
        } else {
            text::draw_in(fb, &label, &room, if width <= room.w { Align::Right } else { Align::Left }, size, ink, theme);
        }
        if self.marks[i] && !self.shows_close(i) {
            let side = close.w * 2 / 5;
            shapes::rounded_rect(fb, close.x + (close.w - side) / 2, close.y + (close.h - side) / 2, side, side, side / 2, ink);
        }
        if self.shows_close(i) {
            let ink = self.draw_button(fb, Part::Close(i), close, theme);
            let s = fb.ui_scale() as i32;
            let side = close.w * s / 2;
            let weight = (3 * s / 2).max(1);
            libgfx::smooth::cross(fb, close.x * s + (close.w * s - side) / 2, close.y * s + (close.h * s - side) / 2, side, weight, ink);
        }
    }

    /// The disc behind a button's mark while it is lit. Returns the mark's colour.
    fn draw_button(&self, fb: &mut FrameBuf, part: Part, r: Rect, theme: &Theme) -> Color {
        let strip = &theme.strip;
        if self.lit() != Some(part) {
            return if self.square() { strip.text } else { self.quiet(theme) };
        }
        let fill = if self.down { strip.button_active } else { strip.button_hover };
        shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, r.h / 2, fill);
        strip.text_active
    }

    /// Fade the tabs out at an end that hides more of them.
    fn draw_fades(&self, fb: &mut FrameBuf, theme: &Theme) {
        let (offset, window) = (self.offset(), self.window());
        for (hides, end, step) in [(offset > 0, window.x, 1), (offset < self.most_offset(), window.right() - 1, -1)] {
            for i in 0..if hides { FADE } else { 0 } {
                // One shade covers three quarters at most, so the end takes two.
                let alpha = 190 * (FADE - i) / FADE;
                for _ in 0..2 {
                    shapes::shade(fb, end + step * i, window.y, 1, window.h, theme.strip.back, alpha as u8);
                }
            }
        }
    }
}

fn push_clip(fb: &mut FrameBuf, r: Rect) {
    shapes::push_clip(fb, libgfx::surface::Rect::new(r.x, r.y, r.w, r.h));
}

/// A plus half as wide as `r`, in its middle, with strokes on whole device pixels.
fn draw_plus(fb: &mut FrameBuf, r: Rect, ink: Color) {
    let s = fb.ui_scale() as i32;
    let weight = (3 * s / 2).max(1);
    let reach = (r.w * s / 2 - weight) / 2;
    let side = 2 * reach + weight;
    let (x, y) = (r.x * s + (r.w * s - side) / 2, r.y * s + (r.h * s - side) / 2);
    libgfx::shapes::fill_rect(fb, x, y + reach, side, weight, ink);
    libgfx::shapes::fill_rect(fb, x + reach, y, weight, reach, ink);
    libgfx::shapes::fill_rect(fb, x + reach, y + reach + weight, weight, reach, ink);
}

impl super::Widget for TabBar {
    type Event = TabEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { TabBar::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { TabBar::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::{Flag, Role};
        let mut n = super::node(key, parent, Role::Tablist, "", self.rect, clip);
        n.value = self.selected.into();
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        n
    }
    /// The bar, the tabs in view (`key/0` is the bar's first, in view or not), and the buttons that show.
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> Vec<crate::tree::Node> {
        use crate::tree::{Flag, Role};
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        let button = |key: &str, parent: &str, name: &str, r: Rect, part: Part, clip: Rect| {
            let mut n = super::node(key, Some(parent), Role::Button, name, r, clip);
            super::flag(&mut n, Flag::Enabled, self.enabled);
            super::flag(&mut n, Flag::Hovered, self.lit() == Some(part));
            super::flag(&mut n, Flag::Pressed, self.lit() == Some(part) && self.down);
            // A tab the strip cuts off can hide its whole button.
            n.flags.contains(&Flag::Visible).then_some(n)
        };
        let within = self.window().intersection(clip);
        for (i, label) in self.labels.iter().enumerate() {
            let (tab, id) = (self.tab_rect(i), format!("{key}/{i}"));
            let mut n = super::node(&id, Some(key), Role::Tab, label, tab, within);
            if !n.flags.contains(&Flag::Visible) {
                continue;
            }
            super::flag(&mut n, Flag::Enabled, self.enabled);
            super::flag(&mut n, Flag::Selected, i == self.selected);
            super::flag(&mut n, Flag::Focused, self.focused && i == self.selected);
            super::flag(&mut n, Flag::Hovered, self.lit_tab() == Some(i));
            if self.marks[i] {
                n.value = "unsaved".into();
            }
            nodes.push(n);
            if self.shows_close(i) {
                nodes.extend(button(&format!("{id}/close"), &id, &format!("Close {label}"), self.close_rect(tab), Part::Close(i), within));
            }
        }
        if self.add {
            nodes.extend(button(&format!("{key}/add"), key, "New Tab", self.add_rect(), Part::Add, self.rect.intersection(clip)));
        }
        nodes
    }
}
