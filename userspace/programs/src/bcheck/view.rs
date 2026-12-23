//! What System Check shows: how far it is, and each check in its category's group. Logical
//! units throughout; this file does not call breengel or libbreenix, so the host renderer
//! draws exactly what the app draws.
use libbui::text::{self, Align};
use libbui::tree::{Flag, Node, Role, Tree};
use libbui::widget::progress::{Progress, ProgressBar, TRACK};
use libbui::widget::scroll_bar::ScrollBar;
use libbui::widget::{group, Widget};
use libbui::{drawing, theme::Hue, InputState, Key, KeyInput, Rect, Theme};
use libgfx::color::Color;
use libgfx::smooth;
use libgfx::surface::Surface;

use super::{catalog, node};

/// The window's starting size.
pub const WIDTH: i32 = 500;
pub const HEIGHT: i32 = 480;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Waiting,
    Running { pid: u32 },
    Passed,
    Failed,
}

pub struct Check {
    pub name: String,
    pub category: String,
    pub argv: Vec<String>,
    pub deadline_ms: u64,
    pub status: Status,
    /// Why it ended as it did, once it has.
    pub verdict: String,
    pub elapsed_ms: u64,
}

/// The checks a catalog lists. A line that does not parse is a check that failed.
pub fn checks(catalog: &str) -> Vec<Check> {
    let check = |name, category: &str, argv, deadline_ms| Check {
        name, category: category.into(), argv, deadline_ms, status: Status::Waiting, verdict: String::new(), elapsed_ms: 0,
    };
    catalog::parse(catalog).into_iter().map(|entry| match entry {
        Ok(entry) => check(entry.name, &entry.category, entry.argv, entry.deadline_ms),
        Err(error) => Check {
            status: Status::Failed,
            verdict: format!("invalid catalog: {}", error.reason),
            ..check(format!("line {}", error.line), "catalog", Vec::new(), 0)
        },
    }).collect()
}

fn category_name(category: &str) -> &str {
    match category {
        "core" => "Core",
        "fs" => "Files",
        "ipc" => "Communication between programs",
        "proc" => "Processes",
        "sig" => "Signals",
        "net" => "Network",
        _ => "Other",
    }
}

struct Totals {
    total: usize,
    passed: usize,
    failed: usize,
    running: usize,
}

impl Totals {
    fn done(&self) -> usize {
        self.passed + self.failed
    }
}

/// A run of checks in one category: its caption, and the card their rows are in, from the
/// list's top.
struct Section {
    caption: Rect,
    card: Rect,
    first: usize,
    rows: Vec<i32>,
}

pub struct View {
    pub checks: Vec<Check>,
    size: (i32, i32),
    /// The mark at the header's left, its two lines, and the bar under them.
    mark: Rect,
    title: Rect,
    detail: Rect,
    bar: Rect,
    list: Rect,
    sections: Vec<Section>,
    scroll: ScrollBar,
}

impl View {
    pub fn new(checks: Vec<Check>) -> Self {
        let empty = Rect::new(0, 0, 0, 0);
        let mut view = Self {
            checks, size: (0, 0), mark: empty, title: empty, detail: empty, bar: empty, list: empty,
            sections: Vec::new(), scroll: ScrollBar::new(empty, 0, 0),
        };
        view.layout((WIDTH, HEIGHT));
        view
    }

    pub fn layout(&mut self, size: (i32, i32)) {
        self.size = size;
        let theme = Theme::active();
        let (sp, (w, h)) = (theme.space, size);
        let inner = (w - 2 * sp.xl).max(0);

        // The mark is as tall as the two lines beside it.
        let title_h = text::line_height_at(theme.text.title, theme);
        let detail_h = text::line_height_at(theme.text.small, theme);
        let side = theme.tiles.large.max(title_h + detail_h);
        self.mark = Rect::new(sp.xl, sp.xl, side, side);
        let x = self.mark.right() + sp.l;
        let y = sp.xl + (side - title_h - detail_h) / 2;
        self.title = Rect::new(x, y, (w - sp.xl - x).max(0), title_h);
        self.detail = Rect::new(x, y + title_h, self.title.w, detail_h);
        self.bar = Rect::new(sp.xl, self.mark.bottom() + sp.l, inner, TRACK);

        let top = self.bar.bottom() + sp.xl;
        self.list = Rect::new(0, top, w, (h - top).max(0));
        let caption_h = text::line_height_at(theme.text.small, theme);
        let mut y = sp.l;
        self.sections.clear();
        for (first, check) in self.checks.iter().enumerate() {
            let row = theme.group.row_height;
            match self.sections.last_mut() {
                Some(section) if self.checks[section.first].category == check.category => {
                    section.rows.push(row);
                    section.card.h += row;
                    y += row;
                }
                last => {
                    if last.is_some() {
                        y += theme.group.gap;
                    }
                    let caption = Rect::new(sp.xl + theme.group.pad, y, (inner - 2 * theme.group.pad).max(0), caption_h);
                    y += caption_h + sp.s;
                    let card = Rect::new(sp.xl, y, inner, row);
                    self.sections.push(Section { caption, card, first, rows: vec![row] });
                    y += row;
                }
            }
        }
        let width = ScrollBar::DEFAULT_WIDTH;
        self.scroll.set_rect(Rect::new(w - width, self.list.y, width, self.list.h));
        self.scroll.set_dimensions(y + sp.xl, self.list.h);
    }

    pub fn pointer(&mut self, input: &InputState) -> bool {
        self.scroll.update(input);
        self.scroll.last_update_redraw()
    }

    pub fn wheel(&mut self, steps: i32) -> bool {
        self.scroll.scroll(steps);
        self.scroll.last_update_redraw()
    }

    pub fn key(&mut self, key: &KeyInput<'_>) -> bool {
        // The bar scrolls in steps of 40 units.
        let page = (self.list.h / 40 - 1).max(1);
        self.wheel(match key.key {
            Key::Up => 1,
            Key::Down => -1,
            Key::PageUp => page,
            Key::PageDown | Key::Space => -page,
            Key::Home => i32::MAX,
            Key::End => -i32::MAX,
            _ => return false,
        })
    }

    /// The scroll bar's track, and how far the list is scrolled, when there is more to see.
    pub fn scrolled(&self) -> Option<(Rect, i32)> {
        self.scroll.can_scroll().then(|| (self.scroll.rect(), self.scroll.offset()))
    }

    fn totals(&self) -> Totals {
        let count = |of: fn(&Status) -> bool| self.checks.iter().filter(|c| of(&c.status)).count();
        Totals {
            total: self.checks.len(),
            passed: count(|s| *s == Status::Passed),
            failed: count(|s| *s == Status::Failed),
            running: count(|s| matches!(s, Status::Running { .. })),
        }
    }

    /// The header's lines, and how the whole is going.
    fn summary(&self) -> (String, String, Status) {
        let t = self.totals();
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        let failed = if t.failed == 0 { String::new() } else { format!(", {} failed", t.failed) };
        if t.done() < t.total {
            let title = match self.checks.iter().find(|c| matches!(c.status, Status::Running { .. })) {
                Some(check) => format!("Checking {}", check.name),
                None => "Starting".into(),
            };
            (title, format!("{} of {} done{failed}", t.done(), t.total), Status::Running { pid: 0 })
        } else if t.total == 0 {
            ("Nothing to check".into(), "The catalog lists no checks".into(), Status::Waiting)
        } else if t.failed == 0 {
            ("Everything works".into(), format!("{} check{} passed", t.total, plural(t.total)), Status::Passed)
        } else {
            (format!("{} check{} failed", t.failed, plural(t.failed)), format!("{} of {} passed", t.passed, t.total), Status::Failed)
        }
    }

    fn progress(&self) -> ProgressBar {
        let (t, theme) = (self.totals(), Theme::active());
        let part = |n: usize| n as f32 / t.total.max(1) as f32;
        // A running check shows at least the track's rounded end.
        let running = if t.running == 0 { 0.0 } else { part(t.running).max(TRACK as f32 / self.bar.w.max(1) as f32) };
        let mut bar = ProgressBar::new(self.bar);
        bar.set(Progress::Segments(vec![
            (part(t.passed), group::hue(theme, Hue::Green)),
            (part(t.failed), group::hue(theme, Hue::Red)),
            (running, group::hue(theme, Hue::Blue)),
        ]));
        bar
    }

    pub fn draw(&self, fb: &mut Surface, theme: &Theme) {
        fb.clear(theme.panel_bg);
        let (title, detail, status) = self.summary();
        group::draw_tile(fb, &self.mark, theme.tiles.large_radius, color(status, theme).unwrap_or(group::hue(theme, Hue::Graphite)));
        let side = self.mark.w * 7 / 9;
        let inset = (self.mark.w - side) / 2;
        draw_glyph(fb, status, &Rect::new(self.mark.x + inset, self.mark.y + inset, side, side), theme);
        let fitted = text::fit(&title, self.title.w, theme.text.title, theme);
        text::draw_text_medium_at(fb, fitted.as_bytes(), self.title.x, self.title.y, theme.text.title, theme.text_primary, theme);
        text::draw_in(fb, &detail, &self.detail, Align::Left, theme.text.small, theme.text_secondary, theme);
        self.progress().draw(fb, theme);

        let list = self.list;
        drawing::fill_rect(fb, 0, list.y - theme.border_width, list.w, theme.border_width, theme.separator);
        drawing::push_clip(fb, libgfx::surface::Rect::new(list.x, list.y, list.w, list.h));
        for section in &self.sections {
            let (caption, card) = (self.place(section.caption), self.place(section.card));
            if card.bottom() <= list.y || caption.y >= list.bottom() {
                continue;
            }
            let name = category_name(&self.checks[section.first].category);
            text::draw_in(fb, name, &caption, Align::Left, theme.text.small, theme.text_secondary, theme);
            group::draw_group(fb, &card, theme);
            group::draw_rules(fb, &card, &section.rows, theme);
            for (i, check) in self.checks[section.first..].iter().take(section.rows.len()).enumerate() {
                let row = group::row_rect(&card, &section.rows, i);
                if row.bottom() > list.y && row.y < list.bottom() {
                    draw_row(fb, check, row, theme);
                }
            }
        }
        fb.pop_clip();
        self.scroll.draw(fb, theme);
    }

    /// Where the list's `r` is in the window.
    fn place(&self, r: Rect) -> Rect {
        Rect::new(r.x, r.y + self.list.y - self.scroll.offset(), r.w, r.h)
    }

    pub fn tree(&self) -> Tree {
        let window = Rect::new(0, 0, self.size.0, self.size.1);
        let rows: Vec<_> = self.checks.iter().map(|check| node::Row {
            name: &check.name,
            state: match check.status {
                Status::Waiting => node::State::Pending,
                Status::Running { pid } => node::State::Running { pid },
                Status::Passed | Status::Failed => {
                    node::State::Done { verdict: &check.verdict, failed: check.status == Status::Failed }
                }
            },
        }).collect();
        let node = |key: &str, parent: Option<&str>, role, name: &str, value, bounds: Rect| Node {
            key: key.into(), parent: parent.map(Into::into), role, name: name.into(), value,
            bounds: bounds.as_tree_rect(), clip: bounds.intersection(window).as_tree_rect(),
            flags: vec![Flag::Enabled, Flag::Visible],
        };
        let mut children = vec![
            node("totals", Some("rows"), Role::Status, &self.summary().0, node::totals(&rows),
                Rect::new(self.title.x, self.title.y, self.title.w, self.title.h + self.detail.h)),
            self.progress().tree_node("progress", Some("rows"), window),
        ];
        if self.scroll.can_scroll() {
            children.extend(self.scroll.tree_nodes("scroll", Some("rows"), window, Theme::active()));
        }
        Tree { root: node("rows", None, Role::List, "Rows", node::rows(&rows, self.scroll.offset()), window), children }
    }
}

/// The colour a status is told by, for a check that has started.
fn color(status: Status, theme: &Theme) -> Option<Color> {
    let hue = match status {
        Status::Waiting => return None,
        Status::Running { .. } => Hue::Blue,
        Status::Passed => Hue::Green,
        Status::Failed => Hue::Red,
    };
    Some(group::hue(theme, hue))
}

fn draw_row(fb: &mut Surface, check: &Check, row: Rect, theme: &Theme) {
    let (pad, gap, side) = (theme.group.pad, theme.space.m, theme.check_size);
    let mark = Rect::new(row.x + pad, row.y + (row.h - side) / 2, side, side);
    let disc = |fb: &mut Surface, r: Rect, c| drawing::rounded_rect(fb, r.x, r.y, r.w, r.h, r.w / 2, c);
    match color(check.status, theme) {
        Some(color) => disc(fb, mark, color),
        None => {
            // An empty ring.
            let line = theme.border_width;
            disc(fb, mark, theme.border);
            disc(fb, Rect::new(mark.x + line, mark.y + line, side - 2 * line, side - 2 * line), theme.group.back);
        }
    }
    draw_glyph(fb, check.status, &mark, theme);

    let (note, note_color) = match check.status {
        Status::Waiting => (String::new(), theme.text_secondary),
        Status::Running { .. } => ("Checking\u{2026}".into(), theme.text_secondary),
        Status::Passed => (seconds(check.elapsed_ms), theme.text_secondary),
        Status::Failed => (check.verdict.clone(), theme.dialog.error_text),
    };
    let inner = Rect::new(mark.right() + gap, row.y, (row.right() - pad - mark.right() - gap).max(0), row.h);
    // The name comes first; the note has what the name leaves, and at least half the row.
    let name_w = text::text_width_at(check.name.as_bytes(), theme.text.body, theme);
    let note_w = text::text_width_at(note.as_bytes(), theme.text.small, theme)
        .min((inner.w - name_w - gap).max(inner.w / 2));
    let name = Rect::new(inner.x, inner.y, (inner.w - note_w - gap).max(0), inner.h);
    text::draw_in(fb, &check.name, &name, Align::Left, theme.text.body, theme.text_primary, theme);
    let right = Rect::new(inner.right() - note_w, inner.y, note_w, inner.h);
    text::draw_in(fb, &note, &right, Align::Right, theme.text.small, note_color, theme);
}

/// How long a check took, to a tenth of a second.
fn seconds(ms: u64) -> String {
    let tenths = (ms + 50) / 100;
    if tenths == 0 { "under 0.1 s".into() } else { format!("{}.{} s", tenths / 10, tenths % 10) }
}

/// A status's glyph in the square `at`: a check mark, a cross, or three dots. Laid out on
/// sixteenths of the square.
fn draw_glyph(fb: &mut Surface, status: Status, at: &Rect, theme: &Theme) {
    let s = fb.ui_scale() as i32;
    let (x, y, side) = (at.x * s, at.y * s, at.w * s);
    let color = theme.tiles.glyph;
    match status {
        Status::Waiting => {}
        Status::Running { .. } => {
            let dot = (side * 2 / 16).max(2);
            for i in [4, 8, 12] {
                smooth::disc(fb, x + side * i / 16 - dot / 2, y + side / 2 - dot / 2, dot, color);
            }
        }
        Status::Passed => {
            let points = [[4.0, 8.4], [5.2, 7.2], [7.1, 9.1], [11.0, 4.9], [12.2, 6.1], [7.1, 11.5]];
            let unit = side as f32 / 16.0;
            smooth::outline(fb, CHECK_MARK, x, y, side, side, || vec![points.iter().map(|p| p.map(|v| v * unit)).collect()], color);
        }
        Status::Failed => {
            let cross = side * 7 / 16;
            smooth::cross(fb, x + (side - cross) / 2, y + (side - cross) / 2, cross, (side * 2 / 16).max(2), color);
        }
    }
}

/// The check mark's name among the shapes libgfx keeps.
const CHECK_MARK: u64 = 0x6263_6865_636b;
