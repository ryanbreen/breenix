//! What the log viewer shows: a file to a tab, its lines in the user's fixed-width font, and a
//! status bar. This file does not call breengel or libbreenix, so the host renderer draws
//! exactly what the app draws.
use libbui::shortcut::types_text;
use libbui::text::{self, Align, Runs};
use libbui::tree::{Flag, Node, Role, Tree};
use libbui::widget::tab_bar::{TabBar, TabEvent};
use libbui::widget::{group, Widget};
use libbui::{drawing, InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;
use libgfx::ttf_font::CachedFont;

use super::layout::Layout;
use super::node;
use super::tail::Tail;
use super::view::{Command, View};

/// The window's starting size.
pub const WIDTH: i32 = 600;
pub const HEIGHT: i32 = 400;

/// The digits of a line number, and the columns between it and its line.
const NUMBER: usize = 5;
const GUTTER: usize = 2;

pub struct Tab {
    pub path: String,
    pub tail: Tail,
    pub view: View,
    /// Whether the file has been there to read.
    pub open: bool,
    /// Why the file could not be read the last time, unless it was not there.
    pub error: Option<String>,
}

impl Tab {
    pub fn new(path: String) -> Self {
        Self { path, tail: Tail::new(), view: View::new(), open: false, error: None }
    }

    fn apply(&mut self, command: Command, visible: usize) {
        self.view.apply(command, &lines(&self.tail), visible);
    }
}

fn lines(tail: &Tail) -> Vec<&[u8]> {
    (0..tail.line_count()).map(|i| tail.line(i)).collect()
}

/// The user's fixed-width font, which the lines are drawn in.
#[derive(Default)]
pub struct Mono {
    pub font: Option<CachedFont>,
    pub size: f32,
    pub path: String,
}

pub struct Screen {
    pub tabs: Vec<Tab>,
    pub mono: Mono,
    bar: TabBar,
    size: (i32, i32),
    layout: Layout,
}

impl Screen {
    pub fn new(paths: Vec<String>) -> Self {
        let labels = paths.iter().map(|path| path.rsplit('/').next().unwrap_or(path).as_bytes()).collect();
        let bar = TabBar::new(Rect::new(0, 0, 0, 0), labels, Theme::active());
        let mut screen = Self {
            tabs: paths.into_iter().map(Tab::new).collect(),
            mono: Mono { size: 14.0, ..Mono::default() },
            bar,
            size: (WIDTH, HEIGHT),
            layout: Layout::new(None, 14.0, 1, (WIDTH, HEIGHT), 0, 0),
        };
        screen.layout((WIDTH, HEIGHT), 1);
        screen
    }

    /// The tabs' height: 0 in a window with one log.
    fn strip_h(&self) -> i32 {
        if self.tabs.len() > 1 { Theme::active().strip.height } else { 0 }
    }

    fn status(&self) -> Rect {
        let h = Theme::active().control_height;
        Rect::new(0, (self.size.1 - h).max(0), self.size.0, h)
    }

    /// Lay out for a window of `size` logical units, or for a new font.
    pub fn layout(&mut self, size: (i32, i32), scale: u32) {
        self.size = size;
        let strip = self.strip_h();
        self.bar.layout(Theme::active());
        self.bar.set_rect(Rect::new(0, 0, size.0, strip));
        self.layout = Layout::new(self.mono.font.as_ref(), self.mono.size, scale, size, strip, self.status().h);
        for tab in &mut self.tabs {
            settle(tab, self.layout.visible);
        }
    }

    /// Tab `index` has other lines than before.
    pub fn refresh(&mut self, index: usize) {
        settle(&mut self.tabs[index], self.layout.visible);
    }

    pub fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if self.bar.key(key) != TabEvent::None {
            return true;
        }
        let selected = self.bar.selected();
        let typed = if types_text(key) { key.text } else { "" };
        let command = if self.tabs[selected].view.editing {
            match key.key {
                Key::Enter => Command::Enter,
                Key::Escape => Command::Escape,
                Key::Backspace => Command::Backspace,
                _ => {
                    for c in typed.bytes() {
                        self.tabs[selected].apply(Command::Character(c), self.layout.visible);
                    }
                    return !typed.is_empty();
                }
            }
        } else {
            match (key.key, typed) {
                (Key::Up, _) | (_, "k") => Command::Up,
                (Key::Down, _) | (_, "j") => Command::Down,
                (Key::PageUp, _) => Command::PageUp,
                (Key::PageDown, _) | (_, " ") => Command::PageDown,
                (Key::Home, _) | (_, "g") => Command::Top,
                (Key::End, _) | (_, "G") => Command::Bottom,
                (_, "f") => Command::ToggleFollow,
                (_, "/") => Command::Search,
                (_, "n") => Command::Next,
                (_, "N") => Command::Previous,
                (Key::Tab, _) => {
                    let count = self.tabs.len();
                    let step = if key.shift { count - 1 } else { 1 };
                    return self.bar.set_selected((selected + step) % count) && count > 1;
                }
                _ => return false,
            }
        };
        self.tabs[selected].apply(command, self.layout.visible);
        true
    }

    /// Whether the keyboard is typing a search, and not giving commands.
    pub fn searching(&self) -> bool {
        self.tabs[self.bar.selected()].view.editing
    }

    /// The wheel at `at` turned by `steps`: over the tabs it scrolls them.
    pub fn wheel(&mut self, at: (i32, i32), steps: i32) -> bool {
        if self.bar.rect().contains(at.0, at.1) {
            self.bar.scroll_by(-steps);
            return self.bar.last_update_redraw();
        }
        self.tabs[self.bar.selected()].apply(Command::Wheel(steps), self.layout.visible);
        true
    }

    pub fn pointer(&mut self, input: &InputState) -> bool {
        self.bar.update(input) != TabEvent::None || self.bar.last_update_redraw()
    }

    pub fn draw(&mut self, fb: &mut Surface, theme: &Theme) {
        let colors = &theme.log;
        fb.clear(colors.back);
        if self.strip_h() != 0 {
            self.bar.draw(fb, theme);
        }
        let tab = &self.tabs[self.bar.selected()];
        let layout = &self.layout;
        if !tab.open || tab.tail.line_count() == 0 {
            let mut area = Rect::new(theme.space.xl, self.strip_h(), self.size.0 - 2 * theme.space.xl, self.status().y - self.strip_h());
            let note = match &tab.error {
                Some(_) => format!("Can\u{2019}t read {}", tab.path),
                None if tab.open => "This log is empty".into(),
                None => format!("Waiting for {}", tab.path),
            };
            if let Some(error) = &tab.error {
                // The reason stands under the note, the two centred together.
                let (h, under) = (text::line_height_at(theme.text.heading, theme), text::line_height_at(theme.text.body, theme));
                let top = area.y + (area.h - h - theme.space.s - under) / 2;
                let reason = Rect::new(area.x, top + h + theme.space.s, area.w, under);
                text::draw_in(fb, error, &reason, Align::Center, theme.text.body, theme.text_secondary, theme);
                (area.y, area.h) = (top, h);
            }
            text::draw_in(fb, &note, &area, Align::Center, theme.text.heading, theme.text_secondary, theme);
        }
        let all = [0, 0, fb.width() as i32, fb.height() as i32];
        // The numbers' column, and how many characters of a line fit beside it.
        let from = NUMBER + GUTTER;
        let columns = ((layout.content.w as f32 / layout.advance) as usize).saturating_sub(from);
        let start = layout.content.x + (from as f32 * layout.advance) as i32;
        let mut text = Runs::default();
        for row in 0..layout.visible.min(tab.tail.line_count().saturating_sub(tab.view.offset)) {
            let line = tab.view.offset + row;
            let [x, y, w, h] = layout.row_rect(row);
            if tab.view.matched == Some(line) {
                libgfx::shapes::fill_rect(fb, x, y, w, h, colors.matched);
            }
            text.push(format!("{:>NUMBER$}", tab.tail.line_number(line)), x, y, &layout.text, colors.line_number, all);
            let shown = shown(tab.tail.line(line), columns, self.mono.font.is_some());
            text.push(shown, start, y, &layout.text, colors.text, all);
        }
        text.draw(fb, self.mono.font.as_mut());
        self.draw_status(fb, theme);
    }

    fn draw_status(&self, fb: &mut Surface, theme: &Theme) {
        let (bar, sp, size) = (self.status(), theme.space, theme.text.small);
        let tab = &self.tabs[self.bar.selected()];
        drawing::fill_rect(fb, bar.x, bar.y, bar.w, bar.h, theme.panel_bg);
        drawing::fill_rect(fb, bar.x, bar.y, bar.w, theme.border_width, theme.separator);
        let mut right = bar.right() - sp.l;
        if tab.view.follow && tab.open {
            let label = "Following";
            let (kind, badge) = (group::BadgeKind::Accent, theme.badge);
            let w = group::badge_width(text::text_width_at(label.as_bytes(), theme.text.caption, theme), theme);
            let pill = Rect::new(right - w, bar.y + (bar.h - badge.height) / 2, w, badge.height);
            group::draw_badge_back(fb, &pill, kind, theme);
            text::draw_in(fb, label, &pill, Align::Center, theme.text.caption, group::badge_colors(kind, theme).1, theme);
            right = pill.x - sp.m;
        }
        let place = self.place();
        let place_w = text::text_width_at(place.as_bytes(), size, theme).min(right - sp.l);
        text::draw_in(fb, &place, &Rect::new(right - place_w, bar.y, place_w, bar.h), Align::Right, size, theme.text_secondary, theme);

        let left = Rect::new(bar.x + sp.l, bar.y, (right - place_w - sp.l - bar.x - sp.l).max(0), bar.h);
        if !tab.view.editing {
            return text::draw_in(fb, &tab.path, &left, Align::Left, size, theme.text_secondary, theme);
        }
        let prompt = "Find:";
        text::draw_in(fb, prompt, &left, Align::Left, size, theme.text_secondary, theme);
        let x = left.x + text::text_width_at(prompt.as_bytes(), size, theme) + sp.s;
        // The end of what is typed stays in sight.
        let (mut draft, room) = (tab.view.draft(), (left.right() - x - sp.s).max(0));
        while text::text_width_at(draft.as_bytes(), size, theme) > room {
            let mut rest = draft.chars();
            rest.next();
            draft = rest.as_str();
        }
        text::draw_in(fb, draft, &Rect::new(x, bar.y, room, bar.h), Align::Left, size, theme.text_primary, theme);
        let caret = x + text::text_width_at(draft.as_bytes(), size, theme) + theme.border_width;
        let h = text::line_height_at(size, theme);
        drawing::fill_rect(fb, caret, bar.y + (bar.h - h) / 2, theme.border_width, h, theme.accent);
    }

    /// Where the window is in the log, or what the search found.
    fn place(&self) -> String {
        let tab = &self.tabs[self.bar.selected()];
        let count = tab.tail.line_count();
        if !tab.view.query.is_empty() {
            let found = match tab.view.matches {
                0 => "No matches".into(),
                1 => "1 match".into(),
                n => format!("{n} matches"),
            };
            return format!("{found} for \u{201c}{}\u{201d}", tab.view.query);
        }
        if count == 0 {
            return String::new();
        }
        let last = (tab.view.offset + self.layout.visible).min(count) - 1;
        format!("Lines {}\u{2013}{} of {}", tab.tail.line_number(tab.view.offset), tab.tail.line_number(last), tab.tail.line_number(count - 1))
    }

    pub fn tree(&self) -> Tree {
        let window = Rect::new(0, 0, self.size.0, self.size.1);
        let (index, status) = (self.bar.selected(), self.status());
        let tab = &self.tabs[index];
        let node = |key: &str, parent: Option<&str>, role, name: &str, value, bounds: Rect| Node {
            key: key.into(), parent: parent.map(Into::into), role, name: name.into(), value,
            bounds: bounds.as_tree_rect(), clip: bounds.intersection(window).as_tree_rect(),
            flags: vec![Flag::Enabled, Flag::Visible],
        };
        let lines = node::lines_view(&tab.tail, tab.view.offset, self.layout.visible, tab.view.matched);
        let mut state = node::status_view(index, &tab.path, tab.view.follow, tab.open, &tab.view.query, tab.view.matched,
            tab.view.matches, &tab.tail, &self.mono.path, self.mono.size);
        if let Some(error) = &tab.error {
            (state["state"], state["error"]) = ("unreadable".into(), error.as_str().into());
        }
        let mut children = vec![node("status", Some("lines"), Role::Status, "Status", state, status)];
        if self.strip_h() != 0 {
            children.extend(self.bar.tree_nodes("tabs", Some("lines"), window, Theme::active()));
        }
        Tree { root: node("lines", None, Role::List, "Lines", lines, window), children }
    }
}

/// Keep a tab's view within its lines, at the end of them when it follows.
fn settle(tab: &mut Tab, visible: usize) {
    tab.view.refresh(&lines(&tab.tail), visible);
    if tab.view.follow {
        tab.view.bottom(tab.tail.line_count(), visible);
    }
}

/// A line as the grid shows it: tabs reach the next eighth column, a byte that is not text is
/// "?", and a line longer than `columns` ends with an ellipsis (three dots in the bitmap font).
fn shown(line: &[u8], columns: usize, outlines: bool) -> String {
    let mut out: Vec<char> = Vec::new();
    for c in String::from_utf8_lossy(line).chars() {
        match c {
            '\t' => out.resize((out.len() / 8 + 1) * 8, ' '),
            '\r' => {}
            c if c.is_control() || c == char::REPLACEMENT_CHARACTER => out.push('?'),
            c => out.push(c),
        }
    }
    if out.len() > columns {
        let mark = if outlines { "\u{2026}" } else { "..." };
        out.truncate(columns.saturating_sub(mark.chars().count()));
        out.extend(mark.chars().take(columns));
    }
    out.into_iter().collect()
}
