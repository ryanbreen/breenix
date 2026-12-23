//! The gallery's window contents: a sidebar of parts, and the open part's page, which scrolls
//! with the wheel and a scroll bar. Logical units throughout; this file does not call breengel or
//! libbreenix, so the host renderer draws exactly what the app draws.
use libbui::tree::{Flag, Node, Role, Tree};
use libbui::widget::scroll_bar::ScrollBar;
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;
use serde_json::json;

use crate::page::{self, em, Layout, Page, Text};

/// The window's starting size in logical units.
pub const WIDTH: i32 = 900;
pub const HEIGHT: i32 = 640;
/// The window's title, which the launcher and the suite find it by.
pub const TITLE: &str = "Widget Gallery";

const BAR_W: i32 = ScrollBar::DEFAULT_WIDTH;
/// The page's margin, which narrows to `MIN_MARGIN` in a narrow window.
const MARGIN: i32 = 32;
const MIN_MARGIN: i32 = 12;
/// The narrowest page column: the sidebar and margins give way to keep it, so the live
/// controls (the picker's Open and Cancel among them) stay whole down to a 320-wide window.
/// Narrower than that, the column keeps this width and its right side is clipped.
const MIN_COLUMN: i32 = 180;
/// The narrowest the sidebar gets; its names are shortened with an ellipsis to fit.
const MIN_SIDEBAR: i32 = 96;
const SIDEBAR_TOP: i32 = 44;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Stop(usize),
}

pub struct Gallery {
    pages: Vec<Box<dyn Page>>,
    current: usize,
    focus: Focus,
    w: i32,
    h: i32,
    bar: ScrollBar,
    /// The sidebar's own scroll, for windows shorter than its rows.
    side: ScrollBar,
    texts: Vec<Text>,
    cards: Vec<Rect>,
    report: Option<Rect>,
    pointer: (i32, i32),
    /// Whether the left button is held, and the time of the last pointer event. The wheel's
    /// move under a still pointer carries them, so a held button is not read as released.
    held: bool,
    time_ms: u64,
    hovered_row: Option<usize>,
    height: i32,
}

impl Gallery {
    pub fn new(w: i32, h: i32) -> Self {
        let mut g = Self {
            pages: crate::pages::all(),
            current: 0,
            focus: Focus::Sidebar,
            w,
            h,
            bar: ScrollBar::new(Rect::new(w - BAR_W, 0, BAR_W, h), h, h),
            side: ScrollBar::new(Rect::new(0, 0, 0, 0), h, h),
            texts: Vec::new(),
            cards: Vec::new(),
            report: None,
            pointer: (-1, -1),
            held: false,
            time_ms: 0,
            hovered_row: None,
            height: 0,
        };
        g.lay();
        g.lay_side();
        g
    }

    pub fn page_names(&self) -> Vec<&'static str> {
        self.pages.iter().map(|p| p.name()).collect()
    }
    pub fn current(&self) -> usize {
        self.current
    }
    pub fn focus(&self) -> Focus {
        self.focus
    }
    pub fn scroll(&self) -> i32 {
        self.bar.offset()
    }
    /// The open page's whole height.
    pub fn page_height(&self) -> i32 {
        self.height
    }
    pub fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }

    /// The window's new logical size.
    pub fn resize(&mut self, w: i32, h: i32) {
        if (w, h) != (self.w, self.h) {
            (self.w, self.h) = (w.max(1), h.max(1));
            self.lay();
            self.lay_side();
        }
    }

    /// Lay the open page out again, as after a font change.
    pub fn relayout(&mut self) {
        self.lay();
        self.lay_side();
    }

    /// Show page `index` from its top.
    pub fn open(&mut self, index: usize) -> bool {
        if index >= self.pages.len() || index == self.current {
            return false;
        }
        if let Focus::Stop(_) = self.focus {
            self.pages[self.current].focus(None);
            self.focus = Focus::Sidebar;
        }
        self.current = index;
        self.bar = ScrollBar::new(self.bar_rect(), self.h, self.h);
        self.lay();
        self.reveal_row(index);
        true
    }

    /// A sidebar row's rectangle, at the sidebar's scroll.
    pub fn row(&self, index: usize) -> Rect {
        let s = self.theme().sidebar;
        let right = if self.side.can_scroll() { self.side_rect().x - 2 } else { self.side_w() - s.pad };
        let y = SIDEBAR_TOP + index as i32 * s.row_height - self.side.offset();
        Rect::new(s.pad, y, (right - s.pad).max(0), s.row_height)
    }

    /// The sidebar's scroll bar, along its right edge.
    fn side_rect(&self) -> Rect {
        Rect::new(self.side_w() - BAR_W, 0, BAR_W, self.h)
    }

    /// Size the sidebar's scroll to its rows and the window's height.
    fn lay_side(&mut self) {
        let s = self.theme().sidebar;
        let rows = SIDEBAR_TOP + self.pages.len() as i32 * s.row_height + s.pad;
        self.side.set_rect(self.side_rect());
        self.side.set_dimensions(rows, self.h);
        self.reveal_row(self.current);
    }

    /// Scroll the sidebar so row `index` is whole in the window.
    fn reveal_row(&mut self, index: usize) {
        let r = self.row(index);
        let step = 40;
        let steps = if r.y + r.h > self.h {
            -((r.y + r.h - self.h + step - 1) / step)
        } else if r.y < 0 {
            (-r.y + step - 1) / step
        } else {
            0
        };
        if steps != 0 {
            self.side.scroll(steps);
        }
    }

    /// The row under (`x`, `y`), if it lies in the sidebar.
    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.sidebar().contains(x, y) {
            return None;
        }
        (0..self.pages.len()).find(|&i| self.row(i).contains(x, y))
    }

    fn theme(&self) -> &'static Theme {
        Theme::active()
    }
    /// The sidebar's width: the theme's, narrowed in a narrow window to keep the page column.
    fn side_w(&self) -> i32 {
        let full = self.theme().sidebar.width;
        let room = self.w - (1 + 2 * MIN_MARGIN + BAR_W + MIN_COLUMN);
        full.min(room).max(MIN_SIDEBAR.min(full))
    }
    fn sidebar(&self) -> Rect {
        Rect::new(0, 0, self.side_w(), self.h)
    }
    /// The page's side margin: `MARGIN`, or less where the column would be narrower than
    /// `MIN_COLUMN`.
    fn margin(&self) -> i32 {
        ((self.content().w - BAR_W - MIN_COLUMN) / 2).clamp(MIN_MARGIN, MARGIN)
    }
    /// The page's area, right of the sidebar.
    pub fn content(&self) -> Rect {
        let x = self.side_w() + 1;
        Rect::new(x, 0, (self.w - x).max(0), self.h)
    }
    fn bar_rect(&self) -> Rect {
        Rect::new(self.w - BAR_W, 0, BAR_W, self.h)
    }

    /// Lay the open page out at the current scroll.
    fn lay(&mut self) {
        let theme = self.theme();
        let c = self.content();
        let m = self.margin();
        let width = (c.w - 2 * m - BAR_W).clamp(MIN_COLUMN, 760);
        let x = c.x + m + ((c.w - 2 * m - BAR_W - width) / 2).max(0);
        let page = &mut self.pages[self.current];
        let mut l = Layout::new(theme, x, MARGIN - self.bar.offset(), width, c);
        l.title(page.name(), page.about());
        page.lay(&mut l);
        // The top margin and the page, so the last card can be scrolled into view.
        let height = MARGIN + l.finish();
        self.height = height;
        self.bar.set_rect(self.bar_rect());
        let before = self.bar.offset();
        self.bar.set_dimensions(height, self.h);
        (self.texts, self.cards, self.report) = (l.texts, l.cards, l.report);
        if self.bar.offset() != before {
            // The page got shorter than its scroll; lay it out at the clamped scroll.
            self.lay();
        }
    }

    /// A pointer event in window coordinates. True when the window should be drawn again.
    pub fn pointer(&mut self, input: &InputState) -> bool {
        self.pointer = (input.mouse_x, input.mouse_y);
        (self.held, self.time_ms) = (input.mouse_down, input.time_ms);
        if self.pages[self.current].holds_pointer() {
            // The page's open menu sees the event first; a press outside closes it and is used
            // up, so it neither opens a sidebar page nor moves a scroll bar.
            let reply = self.pages[self.current].pointer(input);
            let mut redraw = reply.redraw || self.hovered_row.take().is_some();
            if let Some(stop) = reply.pressed {
                redraw |= self.set_focus_where(Focus::Stop(stop), false);
            }
            return redraw;
        }
        let mut redraw = false;
        let before = self.side.offset();
        if self.side.update(input) {
            redraw = self.side.last_update_redraw() || self.side.offset() != before || self.hovered_row.is_some();
            self.hovered_row = None;
            return redraw;
        }
        let row = self.row_at(input.mouse_x, input.mouse_y);
        let hovered = row.filter(|_| !input.mouse_down || input.mouse_pressed);
        if hovered != self.hovered_row {
            self.hovered_row = hovered;
            redraw = true;
        }
        if input.mouse_pressed && self.sidebar().contains(input.mouse_x, input.mouse_y) {
            if let Some(i) = row {
                redraw |= self.open(i);
            }
            redraw |= self.set_focus(Focus::Sidebar);
        }
        let before = self.bar.offset();
        let consumed = self.bar.update(input);
        redraw |= self.bar.last_update_redraw();
        if self.bar.offset() != before {
            self.lay();
            redraw = true;
        }
        if consumed {
            return redraw;
        }
        let reply = self.pages[self.current].pointer(input);
        redraw |= reply.redraw;
        if let Some(stop) = reply.pressed {
            // The press landed on the control, so it is in sight. Scrolling it now would move
            // it from under the release, which then misses it.
            redraw |= self.set_focus_where(Focus::Stop(stop), false);
        }
        redraw
    }

    /// While a scroll bar's track is held, how many milliseconds later to call `tick`; each wait
    /// is given once.
    pub fn wake(&mut self) -> Option<u64> {
        self.side.wake().or_else(|| self.bar.wake()).or_else(|| self.pages[self.current].wake())
    }

    /// The wait is over: scroll on. True when the window should be drawn again.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        let page = self.bar.tick(now_ms);
        if page {
            self.lay();
        }
        self.side.tick(now_ms) | page | self.pages[self.current].tick(now_ms)
    }

    /// Wheel steps, positive up, at the last pointer position.
    pub fn wheel(&mut self, steps: i32) -> bool {
        let (x, y) = self.pointer;
        if self.sidebar().contains(x, y) {
            let before = self.side.offset();
            self.side.scroll(steps);
            if self.side.offset() == before {
                return false;
            }
            // The rows moved under a still pointer.
            self.hovered_row = self.row_at(x, y);
            return true;
        }
        if self.content().contains(x, y) && self.pages[self.current].wheel(x, y, steps) {
            return true;
        }
        let before = self.bar.offset();
        self.bar.scroll(steps);
        if self.bar.offset() != before {
            self.lay();
            // The widgets moved under a still pointer, with the button as it is: a held button
            // stays held, so a drag goes on and a press is not taken for a click.
            let buttons = u32::from(self.held);
            self.pages[self.current].pointer(&InputState::from_raw(x, y, buttons, buttons, self.time_ms));
            return true;
        }
        false
    }

    fn set_focus(&mut self, focus: Focus) -> bool {
        self.set_focus_where(focus, true)
    }

    /// Move the keyboard to `focus`, scrolling the control into sight when `reveal` is true.
    fn set_focus_where(&mut self, focus: Focus, reveal: bool) -> bool {
        if focus == self.focus {
            return false;
        }
        self.focus = focus;
        let stop = match focus {
            Focus::Stop(i) => Some(i),
            Focus::Sidebar => None,
        };
        if let Some(r) = self.pages[self.current].focus(stop) {
            if reveal {
                self.reveal(r);
            }
        }
        true
    }

    /// Scroll so `r` is in sight.
    fn reveal(&mut self, r: Rect) {
        let step = 40;
        let (top, bottom) = (MARGIN / 2, self.h - MARGIN / 2);
        let steps = if r.y + r.h > bottom {
            -((r.y + r.h - bottom + step - 1) / step).min((r.y - top).max(0) / step + 1)
        } else if r.y < top {
            (top - r.y + step - 1) / step
        } else {
            0
        };
        if steps != 0 {
            let before = self.bar.offset();
            self.bar.scroll(steps);
            if self.bar.offset() != before {
                self.lay();
            }
        }
    }

    /// The secondary (right) button pressed at (`x`, `y`). True when the window should be drawn
    /// again.
    pub fn secondary(&mut self, x: i32, y: i32) -> bool {
        self.pointer = (x, y);
        let outside = !self.content().contains(x, y) || self.bar.can_scroll() && self.bar_rect().contains(x, y);
        if outside && !self.pages[self.current].holds_pointer() {
            return false;
        }
        let reply = self.pages[self.current].secondary(x, y);
        let mut redraw = reply.redraw;
        if let Some(stop) = reply.pressed {
            redraw |= self.set_focus_where(Focus::Stop(stop), false);
        }
        redraw
    }

    /// The time, in milliseconds, of the key about to be passed to `key`.
    pub fn set_time(&mut self, time_ms: u64) {
        self.pages[self.current].set_time(time_ms);
    }

    /// A key, after the window's own shortcuts. True when the window should be drawn again.
    pub fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let stops = self.pages[self.current].stops();
        let field_tab = matches!(self.focus, Focus::Stop(_)) && self.pages[self.current].takes_tab();
        if key.key == Key::Tab && !field_tab {
            // The sidebar, then each live control, and round again.
            let order = stops + 1;
            let at = match self.focus {
                Focus::Sidebar => 0,
                Focus::Stop(i) => i + 1,
            };
            let next = if key.shift { (at + order - 1) % order } else { (at + 1) % order };
            return self.set_focus(if next == 0 { Focus::Sidebar } else { Focus::Stop(next - 1) });
        }
        match self.focus {
            Focus::Sidebar => {
                let last = self.pages.len() - 1;
                let to = match key.key {
                    Key::Up => self.current.saturating_sub(1),
                    Key::Down => (self.current + 1).min(last),
                    Key::Home => 0,
                    Key::End => last,
                    Key::PageUp | Key::PageDown => {
                        let (x, y) = self.pointer;
                        self.pointer = (self.content().x, 0);
                        let moved = self.wheel(if key.key == Key::PageUp { self.h / 40 } else { -(self.h / 40) });
                        self.pointer = (x, y);
                        return moved;
                    }
                    _ => return false,
                };
                self.open(to)
            }
            Focus::Stop(_) => self.pages[self.current].key(key),
        }
    }

    pub fn draw(&self, fb: &mut Surface) {
        let theme = self.theme();
        fb.clear(theme.panel_bg);
        // The page, clipped to its area.
        let c = self.content();
        page::clip(fb, c);
        for card in &self.cards {
            libbui::widget::group::draw_group(fb, card, theme);
        }
        if let Some(r) = self.report {
            page::fill(fb, Rect::new(r.x + page::PAD, r.y, r.w - 2 * page::PAD, theme.border_width), theme.group.rule);
            let label = "Last reported";
            let y = r.y + (r.h - em(theme.text.small)) / 2;
            libbui::text::draw_text_at(fb, label.as_bytes(), r.x + page::PAD, y, theme.text.small, theme.text_secondary, theme);
            let lx = r.x + page::PAD + (libbui::text::text_width_at(label.as_bytes(), theme.text.small, theme) + theme.space.l).max(96);
            let said = self.pages[self.current].report();
            let said = if said.is_empty() { "Nothing yet" } else { said };
            let color = if self.pages[self.current].report().is_empty() { theme.text_secondary } else { theme.text_primary };
            let shown = page::fit(said, r.x + r.w - page::PAD - lx, theme.text.small, theme);
            libbui::text::draw_text_at(fb, shown.as_bytes(), lx, y, theme.text.small, color, theme);
        }
        for t in &self.texts {
            page::draw(fb, t, theme);
        }
        self.pages[self.current].draw(fb, theme);
        fb.pop_clip();
        self.bar.draw(fb, theme);
        self.draw_sidebar(fb, theme);
    }

    fn draw_sidebar(&self, fb: &mut Surface, theme: &Theme) {
        let s = self.sidebar();
        let side = theme.sidebar;
        page::fill(fb, s, side.back);
        page::fill(fb, Rect::new(s.x + s.w, s.y, theme.border_width, s.h), theme.separator);
        page::clip(fb, s);
        let caption = page::fit("Shared parts", s.w - side.pad - 10 - side.pad, theme.text.small, theme);
        let caption_y = SIDEBAR_TOP - em(theme.text.small) - 10 - self.side.offset();
        libbui::text::draw_text_at(fb, caption.as_bytes(), side.pad + 10, caption_y, theme.text.small, theme.text_secondary, theme);
        for (i, page) in self.pages.iter().enumerate() {
            let r = self.row(i);
            if i == self.current {
                let fill = if self.focus == Focus::Sidebar { theme.selected_focus } else { theme.selected_soft };
                page::round(fb, Rect::new(r.x, r.y + 1, r.w, r.h - 2), theme.radius + 2, fill);
            } else if self.hovered_row == Some(i) {
                page::round(fb, Rect::new(r.x, r.y + 1, r.w, r.h - 2), theme.radius + 2, theme.widget_bg);
            }
            let color = if i == self.current { theme.text_active } else { theme.text_primary };
            let y = r.y + (r.h - em(theme.text.body)) / 2;
            let name = page::fit(page.name(), r.w - 20, theme.text.body, theme);
            libbui::text::draw_text_at(fb, name.as_bytes(), r.x + 10, y, theme.text.body, color, theme);
        }
        fb.pop_clip();
        self.side.draw(fb, theme);
    }

    /// The window's semantic tree in logical units: each page in the sidebar, and the open
    /// page's controls that can be seen.
    pub fn tree(&self) -> Tree {
        let theme = self.theme();
        let (w, h) = self.size();
        let window = Rect::new(0, 0, w, h);
        let page = &self.pages[self.current()];
        let root = Node {
            key: "gallery".into(),
            parent: None,
            role: Role::Window,
            name: TITLE.into(),
            value: json!({
                "page": page.name(),
                "pages": self.page_names(),
                "focus": match self.focus() { Focus::Sidebar => json!("sidebar"), Focus::Stop(i) => json!(i) },
                "scroll": self.scroll(),
                "height": self.page_height(),
                "report": page.report(),
            }),
            bounds: window.as_tree_rect(),
            clip: window.as_tree_rect(),
            flags: vec![Flag::Enabled, Flag::Visible],
        };
        let sidebar = self.sidebar();
        let mut list = page::node("sidebar".into(), "gallery", Role::List, "Shared parts", sidebar, window);
        if self.focus == Focus::Sidebar {
            list.flags.push(Flag::Focused);
        }
        let mut children = vec![list];
        for (i, p) in self.pages.iter().enumerate() {
            let mut n = page::node(page::key("sidebar", p.name()), "sidebar", Role::Listitem, p.name(), self.row(i), sidebar);
            if i == self.current {
                n.flags.push(Flag::Selected);
            }
            // Rows scrolled out of the sidebar are not reported.
            if n.clip[2] > 0 && n.clip[3] > 0 {
                children.push(n);
            }
        }
        if self.side.can_scroll() {
            children.extend(self.side.tree_nodes("sidebar/scroll", Some("sidebar"), sidebar, theme));
        }
        let c = self.content();
        let content = page::node("page".into(), "gallery", Role::Canvas, page.name(), c, window);
        children.push(content);
        let mut nodes = Vec::new();
        if let Some(r) = self.report {
            let mut n = page::node("page/report".into(), "page", Role::Status, page.report(), r, c);
            n.value = json!({ "report": page.report() });
            nodes.push(n);
        }
        nodes.extend(page.nodes("page", c, theme));
        if self.bar.can_scroll() {
            nodes.extend(self.bar.tree_nodes("page/scroll", Some("page"), window, theme));
        }
        // Only what can be seen, so the tree stays inside its page.
        children.extend(nodes.into_iter().filter(|n| n.clip[2] > 0 && n.clip[3] > 0));
        Tree { root, children }
    }
}
