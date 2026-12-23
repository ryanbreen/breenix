//! What the launcher shows and what its input means, on libbui alone, so host tests and the
//! host renderer (`tools/gfx-refgen/gallery`) run the same panel. The search field is a
//! `libbui::widget::text_field::TextField` and the programs are a
//! `libbui::widget::list::List`, whose rows' content is drawn here.

use libbui::text::{self, Align};
use libbui::tree::{Flag, Node, Role, Tree};
use libbui::widget::file_browser::icons::{self, mix, Icon, Palette};
use libbui::widget::group;
use libbui::widget::list::{List, ListEvent, ListItem};
use libbui::widget::status_line::{StatusKind, StatusLine};
use libbui::widget::text_field::{TextEvent, TextField};
use libbui::widget::Widget;
use libbui::{drawing, InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use super::catalog::{self, Entry, Mode, ParseError};
use super::layout::Layout;
use super::node;

/// The longest search.
const QUERY_MAX: usize = 128;
/// The side of a program's icon, and the space before and after it.
const ICON: i32 = 24;
const ICON_GAP: i32 = 10;

/// What input asks of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Nothing,
    Redraw,
    /// Start the selected program.
    Launch,
    Close,
}

pub struct View {
    entries: Vec<Entry>,
    errors: Vec<ParseError>,
    size: (i32, i32),
    pub search: TextField,
    /// The programs the search leaves, in catalog order.
    pub list: List,
    /// Why the program last chosen did not start, or else what the keys do.
    status: StatusLine,
    /// Whether the window has the keyboard.
    pub focused: bool,
    /// The user's display font, as the UI tree gives it.
    pub font: (String, f32),
}

impl View {
    pub fn new((entries, errors): (Vec<Entry>, Vec<ParseError>)) -> Self {
        let theme = Theme::active();
        let nowhere = Rect::new(0, 0, 0, 0);
        let mut search = TextField::new(nowhere, QUERY_MAX).name("Search").placeholder("Search applications\u{2026}")
            .text_size(theme.text.title);
        let mut list = List::new(nowhere, 1, Vec::new()).bare(theme.group.back).empty_message("No matches");
        // Typing goes to the search field; Up, Down, and Return act on the list the whole time.
        search.set_focused(true);
        list.set_focused(true);
        let mut status = StatusLine::new(nowhere);
        status.set_rest("Return to open, Esc to close");
        let mut view = Self { entries, errors, size: (0, 0), search, list, status, focused: false, font: (String::new(), 0.0) };
        view.find();
        view
    }

    /// The programs listed for the search.
    fn found(&self) -> Vec<&Entry> {
        catalog::filter(&self.entries, self.search.text())
    }

    /// The program Return starts.
    pub fn chosen(&self) -> Option<&Entry> {
        self.list.selected().and_then(|row| self.found().get(row).copied())
    }

    /// List the programs for an edited search from the top, with the first one selected.
    fn find(&mut self) {
        let items = self.found().iter().enumerate()
            .map(|(i, app)| ListItem::new(&i.to_string(), &app.name).detail(&app.description)).collect();
        self.list.set_items(items);
        self.list.set_offset(0);
        self.list.select(Some(0));
        self.status.clear();
    }

    pub fn failed(&mut self, error: String) {
        // An error has no end, so its time does not matter.
        self.status.show(StatusKind::Error, error, 0);
    }

    pub fn layout(&mut self, size: (i32, i32)) {
        self.size = size;
        let theme = Theme::active();
        let l = Layout::new(size, self.errors.len());
        self.search.set_rect(l.search);
        self.search.set_theme(theme);
        self.list.set_theme(theme);
        self.list.set_row_height(l.row_h);
        self.list.set_rect(l.list);
        self.status.set_rect(l.hint);
    }

    fn listed(&mut self, event: ListEvent) -> Act {
        match event {
            ListEvent::Activated(_) => return Act::Launch,
            ListEvent::Selected(_) => self.status.clear(),
            ListEvent::None => {}
        }
        if self.list.last_update_redraw() { Act::Redraw } else { Act::Nothing }
    }

    pub fn key(&mut self, input: &KeyInput<'_>) -> Act {
        match input.key {
            Key::Escape => Act::Close,
            Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Enter => {
                let event = self.list.key(input);
                self.listed(event)
            }
            _ => {
                if self.search.key(input) == TextEvent::Changed {
                    self.find();
                    return Act::Redraw;
                }
                if self.search.last_update_redraw() { Act::Redraw } else { Act::Nothing }
            }
        }
    }

    pub fn pointer(&mut self, input: &InputState) -> Act {
        if input.mouse_pressed && !self.on_panel(input.mouse_x, input.mouse_y) {
            return Act::Close;
        }
        self.search.update(input);
        let edited = self.search.last_update_redraw();
        // It keeps the keyboard wherever the press was.
        self.search.set_focused(true);
        let event = self.list.update(input);
        match self.listed(event) {
            Act::Nothing if edited => Act::Redraw,
            act => act,
        }
    }

    pub fn wheel(&mut self, dy: i32) -> Act {
        self.list.scroll(dy);
        self.listed(ListEvent::None)
    }

    /// Whether logical (`x`, `y`) is on the panel, whose round corners leave out the window's.
    fn on_panel(&self, x: i32, y: i32) -> bool {
        let r = Theme::active().launcher.radius;
        let past = |v: i32, size: i32| (r - v).max(v - (size - 1 - r)).max(0);
        let (dx, dy) = (past(x, self.size.0), past(y, self.size.1));
        dx * dx + dy * dy <= r * r
    }

    pub fn draw(&self, fb: &mut Surface, theme: &Theme) {
        let l = Layout::new(self.size, self.errors.len());
        fb.clear(theme.group.back);
        draw_edge(fb, self.size, theme);
        self.search.draw(fb, theme);

        let found = self.found();
        let palette = Palette::of(theme);
        let t = theme.text;
        let (name_h, line_h) = (text::line_height_at(t.body, theme), text::line_height_at(t.small, theme));
        self.list.draw_with(fb, theme, |fb, row| {
            let Some(app) = found.get(row.index) else { return };
            let r = row.rect;
            let tile = Rect::new(r.x + ICON_GAP, r.y + (r.h - ICON) / 2, ICON, ICON);
            if let Some(icon) = app_icon(app) {
                icons::draw(fb, icon, tile.x, tile.y, ICON, &palette);
            } else {
                let hue = group::avatar_hue(app.name.as_bytes());
                group::draw_tile(fb, &tile, theme.tiles.radius, group::hue(theme, hue));
                let initial: String = app.name.chars().take(1).flat_map(char::to_uppercase).collect();
                text::draw_in(fb, &initial, &tile, Align::Center, t.body, theme.tiles.glyph, theme);
            }
            let x = tile.right() + ICON_GAP;
            let line = |y: i32, h: i32| Rect::new(x, y, r.right() - ICON_GAP - x, h);
            let top = r.y + (r.h - name_h - line_h) / 2;
            text::draw_in(fb, &app.name, &line(top, name_h), Align::Left, t.body, row.ink, theme);
            text::draw_in(fb, &app.description, &line(top + name_h, line_h), Align::Left, t.small, row.quiet, theme);
        });

        for (e, r) in self.errors.iter().zip(&l.errors) {
            let line = format!("Line {}: {}", e.line, e.reason);
            text::draw_in(fb, &line, r, Align::Left, t.small, theme.dialog.error_text, theme);
        }
        self.status.draw(fb, theme);
    }

    /// The search, the programs in view, and what went wrong.
    pub fn tree(&self) -> Tree {
        let bounds = Rect::new(0, 0, self.size.0, self.size.1);
        let mut value = node::value(&self.found(), &self.errors, self.search.text(), self.list.selected(),
            self.list.visible(), self.focused, &self.font.0, self.font.1);
        value["error"] = serde_json::json!(self.status.message().map(|(_, error)| error));
        let theme = Theme::active();
        let mut children = self.search.tree_nodes("search", Some("apps"), bounds, theme);
        children.extend(self.list.tree_nodes("programs", Some("apps"), bounds, theme));
        children.push(self.status.tree_node("status", Some("apps"), bounds));
        let area = bounds.as_tree_rect();
        Tree {
            root: Node {
                key: "apps".into(), parent: None, role: Role::List, name: "Applications".into(), value,
                bounds: area, clip: area, flags: vec![Flag::Enabled, Flag::Visible],
            },
            children,
        }
    }
}

/// The icon a program shows in the list, for the programs that have one of their own.
fn app_icon(app: &Entry) -> Option<Icon> {
    match app.argv.first().map(String::as_str) {
        Some("/usr/bin/bfiles") => Some(Icon::Files),
        Some("/usr/bin/bterm") => Some(Icon::Program),
        _ if app.mode == Mode::Terminal => Some(Icon::Program),
        _ => None,
    }
}

/// The panel's edge, lit from the top left, around a rounded middle: the look's gradient runs from corner to
/// corner across it.
fn draw_edge(fb: &mut Surface, (w, h): (i32, i32), theme: &Theme) {
    /// One colour covers this much of the edge.
    const STEP: i32 = 8;
    let look = &theme.launcher;
    let (r, line) = (look.radius, look.border_width);
    let color = |x: i32, y: i32| {
        let last = look.border.len() as i32 - 1;
        // Where between the corners, in 256ths of the way from one stop to the next.
        let at = (last * 256 * (x * h + y * w) / (2 * w * h).max(1)).clamp(0, last * 256 - 1);
        let stop = (at / 256) as usize;
        mix(look.border[stop], look.border[stop + 1], (at % 256) as u8)
    };
    // The window manager rounds the window, so the corners are filled to their points.
    for (x, y) in [(0, 0), (w - r, 0), (0, h - r), (w - r, h - r)] {
        drawing::fill_rect(fb, x, y, r, r, color(x + r / 2, y + r / 2));
    }
    for x in (r..w - r).step_by(STEP as usize) {
        let part = STEP.min(w - r - x);
        drawing::fill_rect(fb, x, 0, part, line, color(x + part / 2, 0));
        drawing::fill_rect(fb, x, h - line, part, line, color(x + part / 2, h));
    }
    for y in (r..h - r).step_by(STEP as usize) {
        let part = STEP.min(h - r - y);
        drawing::fill_rect(fb, 0, y, line, part, color(0, y + part / 2));
        drawing::fill_rect(fb, w - line, y, line, part, color(w, y + part / 2));
    }
    drawing::rounded_rect(fb, line, line, w - 2 * line, h - 2 * line, r - line, theme.group.back);
}
