//! What Font Picker shows: the fonts by what they are for, and the chosen one's preview at the
//! size in use. Logical units throughout; this file does not call breengel or libbreenix, so the
//! host renderer draws exactly what the app draws.
use libbui::shortcut::types_text;
use libbui::text::{self, Align};
use libbui::tree::{Flag, Node, Role, Tree};
use libbui::widget::button::{Button, Kind};
use libbui::widget::form::{Form, FormEvent, Part, Row, Section};
use libbui::widget::list::{List, ListEvent, ListItem};
use libbui::widget::progress::{Progress, ProgressBar};
use libbui::widget::status_line::StatusLine;
use libbui::widget::{group, Widget};
use libbui::{drawing, InputState, Key, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;
use libgfx::ttf_font::{self, CachedFont, Font};

use super::node;

/// The window's starting size.
pub const WIDTH: i32 = 680;
pub const HEIGHT: i32 = 480;

const MIN_SIZE: f32 = 6.0;
const MAX_SIZE: f32 = 48.0;
const STEP: f32 = 1.0;

/// The preview's first line, large enough to see the letters' shapes, and its size.
const LETTERS: &str = "Aa Bb Gg Qq 123";
const LETTERS_SIZE: f32 = 36.0;
/// The lines at the size in use. A fixed-width font is for code, so it shows the characters that
/// are easy to mistake for each other.
const TEXT: [&str; 5] = [
    "The quick brown fox jumps over the lazy dog",
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
    "abcdefghijklmnopqrstuvwxyz",
    "0123456789 & 50% (a + b)?",
    "How vexingly quick daft zebras jump!",
];
const CODE: [&str; 5] = [
    "The quick brown fox jumps over the lazy dog",
    "0123456789 0O 1Il| `'\" ;: ,.",
    "{} [] () <> != <= => -> && ||",
    "let area = |w: f32, h: f32| w * h;",
    "$ ls -l ~/Documents | sort > list.txt",
];
const PREVIEW_LEAST: i32 = 96;
/// The least room beside the button for the status; with less it has a row of its own.
const STATUS_LEAST: i32 = 160;

const NOWHERE: Rect = Rect { x: 0, y: 0, w: 0, h: 0 };
// The rows of the form at the right.
const TITLE: &str = "title";
const PREVIEW: &str = "preview";
const SIZE: &str = "size";

/// A font file, and the font in it or why it cannot be used.
pub struct Entry {
    pub path: String,
    pub name: String,
    pub mono: bool,
    pub font: Result<Font, String>,
}

/// The font one kind of text uses, and its size.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Setting {
    pub path: String,
    pub size: f32,
}

/// What the user asked for, for the app to save.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Use the font of this entry.
    Use(usize),
    /// Show this kind of text at this size.
    Resize { mono: bool, size: f32 },
}

/// Which part has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    List,
    Form,
    Button,
}

pub struct View {
    pub fonts: Vec<Entry>,
    /// The fixed-width text's font and size, and the interface's.
    pub mono: Setting,
    pub display: Setting,
    pub status: StatusLine,
    /// The folder's fonts are still being read: how many of how many are done.
    reading: Option<(usize, usize)>,
    /// Why there are no fonts to show.
    empty: String,
    size: (i32, i32),
    list: List,
    /// The entry on each of the list's rows; a heading has no entry.
    rows: Vec<Option<usize>>,
    form: Form,
    button: Button,
    focus: Focus,
    /// A key moved the focus, so the button shows it.
    ring: bool,
    /// The chosen font's glyphs, for the preview.
    glyphs: Option<(usize, CachedFont)>,
    action: Option<Action>,
}

impl View {
    pub fn new(mono: Setting, display: Setting) -> Self {
        let theme = Theme::active();
        let mut view = Self {
            fonts: Vec::new(), mono, display, status: StatusLine::new(NOWHERE), reading: None, empty: String::new(),
            size: (WIDTH, HEIGHT), list: List::new(NOWHERE, theme.sidebar.row_height, Vec::new()).bare(theme.sidebar.back),
            rows: Vec::new(), form: Form::new(NOWHERE), button: Button::new(NOWHERE, "Use This Font").kind(Kind::Default),
            focus: Focus::List, ring: false, glyphs: None, action: None,
        };
        view.layout((WIDTH, HEIGHT));
        view
    }

    // ---- What it shows ----

    /// `done` of `total` font files are read. Whether that is news.
    pub fn reading(&mut self, done: usize, total: usize) -> bool {
        self.reading.replace((done, total)) != Some((done, total))
    }

    /// Show these fonts, or `empty` if there are no fonts, with the fixed-width text's chosen.
    pub fn set_fonts(&mut self, mut fonts: Vec<Entry>, empty: String) {
        fonts.sort_by(|a, b| b.mono.cmp(&a.mono).then_with(|| a.name.cmp(&b.name)));
        let mut items = Vec::new();
        self.rows.clear();
        for (mono, key, heading) in [(true, "mono", "Fixed width"), (false, "display", "Interface")] {
            if !fonts.iter().any(|font| font.mono == mono) {
                continue;
            }
            items.push(ListItem::heading(key, heading));
            self.rows.push(None);
            for (i, font) in fonts.iter().enumerate().filter(|(_, font)| font.mono == mono) {
                items.push(ListItem::new(&font.path, &font.name));
                self.rows.push(Some(i));
            }
        }
        self.list.set_items(items);
        let chosen = fonts.iter().position(|font| font.path == self.mono.path).unwrap_or(0);
        self.list.select(self.rows.iter().position(|row| *row == Some(chosen)));
        let plural = if fonts.len() == 1 { "" } else { "s" };
        self.status.set_rest(format!("{} font{plural}", fonts.len()));
        (self.fonts, self.empty, self.reading, self.glyphs) = (fonts, empty, None, None);
        self.layout(self.size);
    }

    /// The index of the chosen font.
    fn chosen(&self) -> Option<usize> {
        self.list.selected().and_then(|row| self.rows[row])
    }
    fn entry(&self) -> Option<&Entry> {
        self.chosen().map(|i| &self.fonts[i])
    }
    fn setting(&self, mono: bool) -> &Setting {
        if mono { &self.mono } else { &self.display }
    }
    fn in_use(&self, font: &Entry) -> bool {
        self.setting(font.mono).path == font.path
    }

    /// Show the settings and the chosen font as they are now.
    pub fn refresh(&mut self) {
        let sections = |view: &Self, preview: i32| view.entry().map(|font| {
            let theme = Theme::active();
            let size = view.setting(font.mono).size;
            let at = size as i32;
            // The range ends where a step would leave the size as it is.
            let range = at - i32::from(size > MIN_SIZE)..=at + i32::from(size < MAX_SIZE);
            let lines = text::line_height_at(theme.text.title, theme) + text::line_height_at(theme.text.small, theme);
            let note = if font.mono {
                "The size of all fixed-width text, as in Terminal."
            } else {
                "The size of the text in windows, menus, and buttons."
            };
            vec![
                Section::new("").bare().row(Row::custom(TITLE, lines)),
                Section::new("").row(Row::custom(PREVIEW, preview)),
                Section::new("").row(Row::stepper(SIZE, "Text size", at, range).showing(&shown(size))).note(note),
            ]
        }).unwrap_or_default();
        // The preview has the height the other rows leave.
        self.form.set_sections(sections(self, PREVIEW_LEAST));
        let spare = self.form.rect().h - self.form.content_height();
        if spare > 0 {
            self.form.set_sections(sections(self, PREVIEW_LEAST + spare));
        }
        let (usable, in_use) = self.entry().map_or((false, false), |font| (font.font.is_ok(), self.in_use(font)));
        self.button.set_label(if in_use { "In Use" } else { "Use This Font" });
        self.button.set_enabled(usable && !in_use);
        if self.focus == Focus::Button && (!usable || in_use) {
            self.focus = Focus::List;
        }
        self.apply_focus();
    }

    pub fn layout(&mut self, size: (i32, i32)) {
        self.size = size;
        let (theme, h) = (Theme::active(), size.1);
        let sp = theme.space;
        let side = self.side();
        self.list.set_theme(theme);
        self.list.set_rect(Rect::new(0, sp.m, side - theme.border_width, (h - sp.m).max(0)));
        let (foot, own_row) = self.foot();
        self.form.set_theme(theme);
        self.form.set_rect(Rect::new(side, 0, foot.w, foot.y));
        let button_w = self.button_width();
        self.button.rect = Rect::new(foot.right() - sp.xxl - button_w, foot.bottom() - sp.l - theme.control_height, button_w, theme.control_height);
        let x = foot.x + sp.xxl;
        self.status.set_rect(if own_row {
            Rect::new(x, foot.y + sp.l, (foot.right() - sp.xxl - x).max(0), StatusLine::height(theme))
        } else {
            Rect::new(x, foot.y, (self.button.rect.x - sp.l - x).max(0), foot.h)
        });
        self.refresh();
    }
    /// The list's width, which a narrow window shares with the preview.
    fn side(&self) -> i32 {
        Theme::active().sidebar.width.min(self.size.0 * 2 / 5)
    }
    /// As wide as the longer of its labels, so it stays put when the font comes into use.
    fn button_width(&self) -> i32 {
        let room = (self.size.0 - self.side()).max(0);
        Button::new(NOWHERE, "Use This Font").preferred_width(Theme::active()).min(room * 3 / 5)
    }
    /// The strip under the preview, with what the last change did and the button, and whether
    /// the first has a row of its own above the button.
    fn foot(&self) -> (Rect, bool) {
        let (theme, side) = (Theme::active(), self.side());
        let (sp, w) = (theme.space, (self.size.0 - side).max(0));
        let own_row = w - 2 * sp.xxl - self.button_width() - sp.l < STATUS_LEAST;
        let h = theme.control_height + 2 * sp.l + if own_row { StatusLine::height(theme) + sp.m } else { 0 };
        (Rect::new(side, (self.size.1 - h).max(0), w, h), own_row)
    }

    // ---- What the user does ----

    /// What the user asked for since the last call.
    pub fn take_action(&mut self) -> Option<Action> {
        self.action.take()
    }

    fn apply_focus(&mut self) {
        self.list.set_focused(self.focus == Focus::List);
        self.button.set_focused(self.focus == Focus::Button && self.ring);
        if self.focus != Focus::Form {
            self.form.focus(None);
        }
    }
    fn tab(&mut self, forward: bool) {
        let button = self.entry().is_some_and(|font| font.font.is_ok() && !self.in_use(font));
        self.ring = true;
        self.focus = match (self.focus, forward) {
            (Focus::List, false) | (Focus::Form, true) if button => Focus::Button,
            (Focus::List, _) | (Focus::Button, false) if self.form.step(forward) => Focus::Form,
            _ => Focus::List,
        };
        self.apply_focus();
    }

    fn use_chosen(&mut self) {
        self.action = self.chosen().map(Action::Use);
    }
    /// Ask for the chosen font's kind of text to be a step larger or smaller.
    fn resize(&mut self, up: bool) {
        let Some(mono) = self.entry().map(|font| font.mono) else { return };
        let size = self.setting(mono).size + if up { STEP } else { -STEP };
        self.action = Some(Action::Resize { mono, size: size.clamp(MIN_SIZE, MAX_SIZE) });
    }

    fn list_event(&mut self, event: ListEvent) -> bool {
        match event {
            ListEvent::None => return self.list.last_update_redraw(),
            ListEvent::Selected(_) => self.refresh(),
            ListEvent::Activated(_) => self.use_chosen(),
        }
        true
    }
    fn form_event(&mut self, event: FormEvent) -> bool {
        if let (FormEvent::Stepped(_, to), Some(font)) = (event, self.entry()) {
            self.resize(to > self.setting(font.mono).size as i32);
            return true;
        }
        self.form.last_update_redraw()
    }

    /// A key at `now_ms`; whether the window changed.
    pub fn key(&mut self, key: &KeyInput<'_>, now_ms: u64) -> bool {
        if types_text(key) && matches!(key.text, "+" | "=" | "-") {
            self.resize(key.text != "-");
            return true;
        }
        if key.key == Key::Tab && !key.primary() && !key.alt {
            self.tab(!key.shift);
            return true;
        }
        match self.focus {
            Focus::List => {
                self.list.set_time(now_ms);
                let event = self.list.key(key);
                self.list_event(event)
            }
            Focus::Form => {
                let event = self.form.key(key);
                self.form_event(event)
            }
            Focus::Button => {
                if self.button.key(key) == WidgetEvent::Clicked {
                    self.use_chosen();
                }
                true
            }
        }
    }

    /// The pointer; whether the window changed.
    pub fn pointer(&mut self, input: &InputState) -> bool {
        let event = self.list.update(input);
        if input.mouse_pressed && self.list.rect().contains(input.mouse_x, input.mouse_y) {
            self.focus = Focus::List;
            self.apply_focus();
        }
        let mut changed = self.list_event(event);
        if self.button.update(input) == WidgetEvent::Clicked {
            self.use_chosen();
        }
        changed |= self.button.last_update_redraw();
        let event = self.form.update(input);
        if self.form.focused().is_some() && self.focus != Focus::Form {
            self.focus = Focus::Form;
            self.apply_focus();
        }
        self.form_event(event) || changed
    }

    /// The wheel with the pointer at `x`.
    pub fn wheel(&mut self, x: i32, dx: i32, dy: i32) -> bool {
        if x >= self.side() {
            return self.form.wheel(dx, dy);
        }
        self.list.scroll(dy);
        self.list.last_update_redraw()
    }
    /// While the preview's scroll bar track is held: how long to wait before `tick`.
    pub fn wake(&mut self) -> Option<u64> {
        self.form.wake()
    }
    pub fn tick(&mut self, now_ms: u64) -> bool {
        self.form.tick(now_ms)
    }

    // ---- Drawing ----

    pub fn draw(&mut self, fb: &mut Surface, theme: &Theme) {
        fb.clear(theme.panel_bg);
        let (side, line, (_, h)) = (self.side(), theme.border_width, self.size);
        drawing::fill_rect(fb, 0, 0, side, h, theme.sidebar.back);
        drawing::fill_rect(fb, side - line, 0, line, h, theme.separator);
        self.list.draw_with(fb, theme, |fb, row| {
            let Some(font) = self.rows[row.index].map(|i| &self.fonts[i]) else { return };
            let (r, mark) = (row.rect, theme.check_size);
            let x = r.x + theme.space.m;
            let check = Rect::new(r.right() - theme.space.m - mark, r.y + (r.h - mark) / 2, mark, mark);
            let name = Rect::new(x, r.y, (check.x - theme.space.s - x).max(0), r.h);
            let ink = if font.font.is_ok() { row.ink } else { row.quiet };
            text::draw_in(fb, &font.name, &name, Align::Left, theme.text.body, ink, theme);
            if self.in_use(font) {
                let s = fb.ui_scale() as i32;
                group::draw_check(fb, check.x * s, check.y * s, mark * s, row.ink);
            }
        });

        let (foot, _) = self.foot();
        let room = Rect::new(side, 0, foot.w, foot.y);
        if self.reading.is_some() {
            self.progress().draw(fb, theme);
        } else if self.fonts.is_empty() {
            let inner = Rect::new(room.x + theme.space.xl, room.y, (room.w - 2 * theme.space.xl).max(0), room.h);
            text::draw_in(fb, &self.empty, &inner, Align::Center, theme.text.body, theme.text_secondary, theme);
        }
        let mut glyphs = self.glyphs.take();
        if let Some(i) = self.chosen() {
            if glyphs.as_ref().is_none_or(|(of, _)| *of != i) {
                glyphs = self.fonts[i].font.as_ref().ok().map(|font| (i, CachedFont::new(font.clone(), 128)));
            }
            let font = &self.fonts[i];
            self.form.draw_with(fb, theme, |fb, part| {
                match part.key {
                    TITLE => self.draw_title(fb, font, &part, theme),
                    _ => match (&font.font, &mut glyphs) {
                        (Ok(_), Some((_, glyphs))) => self.draw_preview(fb, font, glyphs, &part, theme),
                        _ => text::draw_in(fb, "No preview", &part.rect, Align::Center, theme.text.body, theme.text_secondary, theme),
                    },
                }
                true
            });
        }
        self.glyphs = glyphs;

        if !self.fonts.is_empty() || self.status.message().is_some() {
            drawing::fill_rect(fb, foot.x, foot.y, foot.w, line, theme.separator);
            self.status.draw(fb, theme);
        }
        if !self.fonts.is_empty() {
            self.button.draw(fb, theme);
        }
    }

    fn progress(&self) -> ProgressBar {
        let (done, total) = self.reading.unwrap_or_default();
        let (side, (foot, _)) = (self.side(), self.foot());
        let w = 260.min(foot.w - 2 * Theme::active().space.xl).max(0);
        let mut bar = ProgressBar::new(Rect::new(0, 0, w, 0)).title("Reading fonts").detail(format!("{done} of {total}"));
        bar.set(Progress::Fraction(done as f32 / total.max(1) as f32));
        bar.set_rect(Rect::new(side + (foot.w - w) / 2, (self.size.1 - bar.height()) / 2, w, bar.height()));
        bar
    }

    /// The font's name, and under it what it is for or why it cannot be used.
    fn draw_title(&self, fb: &mut Surface, font: &Entry, part: &Part<'_>, theme: &Theme) {
        let r = part.rect;
        let title_h = text::line_height_at(theme.text.title, theme);
        let name = text::fit(&font.name, r.w, theme.text.title, theme);
        text::draw_text_medium_at(fb, name.as_bytes(), r.x, r.y, theme.text.title, theme.text_primary, theme);
        let (line, ink) = self.about(font, theme);
        text::draw_in(fb, &line, &Rect::new(r.x, r.y + title_h, r.w, r.h - title_h), Align::Left, theme.text.small, ink, theme);
    }
    fn about(&self, font: &Entry, theme: &Theme) -> (String, libgfx::color::Color) {
        let kind = if font.mono { "Fixed-width font" } else { "Interface font" };
        match &font.font {
            Err(why) => (format!("This file cannot be used: {why}"), theme.dialog.error_text),
            Ok(_) if self.in_use(font) => (format!("{kind}, in use"), theme.text_secondary),
            Ok(_) => (kind.into(), theme.text_secondary),
        }
    }

    /// The font itself: its letters large, then text at the size its kind of text has now.
    fn draw_preview(&self, fb: &mut Surface, font: &Entry, glyphs: &mut CachedFont, part: &Part<'_>, theme: &Theme) {
        let s = fb.ui_scale() as i32;
        let size = self.setting(font.mono).size.max(MIN_SIZE) * s as f32;
        let r = part.rect.inset(theme.group.pad);
        let height = |glyphs: &CachedFont, size| (glyphs.metrics(size).line_height + 0.5) as i32;
        let line_h = height(glyphs, size);
        let (width, bottom) = (r.w * s, r.bottom() * s);
        let mut y = r.y * s;
        drawing::push_clip(fb, libgfx::surface::Rect::new(r.x, r.y, r.w, r.h));
        // Where the letters leave room for some lines under them.
        let letters = LETTERS_SIZE * s as f32;
        let letters_h = height(glyphs, letters);
        if size < letters && letters_h + 4 * line_h <= r.h * s && ttf_font::text_width(glyphs, LETTERS, letters) <= width {
            ttf_font::draw_text(fb, glyphs, LETTERS, r.x * s, y, letters, theme.text_primary);
            y += letters_h + line_h / 2;
        }
        for paragraph in if font.mono { CODE } else { TEXT } {
            for line in wrap(paragraph, width, |line| ttf_font::text_width(glyphs, line, size)) {
                // Whole lines only, and the first even if it is cut.
                if y + line_h > bottom && y > r.y * s {
                    break;
                }
                ttf_font::draw_text(fb, glyphs, &line, r.x * s, y, size, theme.text_primary);
                y += line_h;
            }
            y += line_h / 3;
        }
        fb.pop_clip();
    }

    /// The window: the fonts, the settings with how the last save went, and the parts.
    pub fn tree(&self, save: Option<&str>, error: Option<&str>) -> Tree {
        let (window, theme) = (Rect::new(0, 0, self.size.0, self.size.1), Theme::active());
        let rows: Vec<_> = self.fonts.iter().map(|font| node::Row {
            name: &font.name, path: &font.path, section: if font.mono { "mono" } else { "display" },
            usable: font.font.is_ok(), active: self.in_use(font),
        }).collect();
        let root = Node {
            key: "fonts".into(), parent: None, role: Role::List, name: "Fonts".into(), value: node::fonts(&rows, self.chosen()),
            bounds: window.as_tree_rect(), clip: window.as_tree_rect(), flags: vec![Flag::Enabled, Flag::Visible],
        };
        let mut status = self.status.tree_node("status", Some("fonts"), window);
        status.value = node::status(&self.mono.path, self.mono.size, &self.display.path, self.display.size, save, error);
        let mut children = vec![status];
        children.extend(self.list.tree_nodes("list", Some("fonts"), window, theme));
        if self.reading.is_some() {
            children.push(self.progress().tree_node("reading", Some("fonts"), window));
        }
        if !self.fonts.is_empty() {
            children.extend(self.form.tree_nodes("font", Some("fonts"), window, theme));
            children.push(self.button.tree_node("use", Some("fonts"), window));
        }
        Tree { root, children }
    }
}

/// A size as it is written: "14", or "10.5".
pub fn shown(size: f32) -> String {
    let tenths = (size * 10.0 + 0.5) as u32;
    if tenths % 10 == 0 { format!("{}", tenths / 10) } else { format!("{}.{}", tenths / 10, tenths % 10) }
}

/// `text` in lines at most `width` wide as `measure` has it, broken between words, or inside a
/// word that is wider than a line.
fn wrap(text: &str, width: i32, mut measure: impl FnMut(&str) -> i32) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let line = lines.last_mut().unwrap();
        let longer = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if measure(&longer) <= width {
            *line = longer;
            continue;
        }
        if !line.is_empty() {
            lines.push(String::new());
        }
        for c in word.chars() {
            let line = lines.last_mut().unwrap();
            line.push(c);
            if line.chars().count() > 1 && measure(line) > width {
                line.pop();
                lines.push(c.to_string());
            }
        }
    }
    lines
}
