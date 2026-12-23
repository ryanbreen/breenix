//! Scroll view: libbui::widget::scroll_view.
use libbui::tree::{Flag, Node, Role};
use libbui::widget::scroll_view::ScrollView;
use libbui::widget::draw_frame;
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, hover_at, press_at, Layout, Reply};

/// A tile's size, and the gap round it.
const TILE: (i32, i32) = (72, 44);
const GAP: i32 = 8;

/// What a board's border leaves.
fn inside(frame: Rect) -> Rect {
    frame.inset(Theme::active().border_width.max(1))
}

/// A framed board of numbered tiles in a scroll view.
struct Board {
    frame: Rect,
    view: ScrollView,
    columns: i32,
    rows: i32,
    chosen: Option<i32>,
}

impl Board {
    fn new(frame: Rect, columns: i32, rows: i32) -> Self {
        let mut board = Self { frame, view: ScrollView::new(inside(frame)), columns, rows, chosen: None };
        let last = board.tile(columns * rows - 1);
        board.view.set_content(last.right() + GAP, last.bottom() + GAP);
        board
    }

    /// Where tile `i` is on the board.
    fn tile(&self, i: i32) -> Rect {
        let (w, h) = TILE;
        Rect::new(GAP + i % self.columns * (w + GAP), GAP + i / self.columns * (h + GAP), w, h)
    }

    /// The tiles that can be seen, and where they are in the window.
    fn shown(&self) -> impl Iterator<Item = (i32, Rect)> + '_ {
        let view = self.view.view();
        (0..self.columns * self.rows).map(|i| (i, self.view.place(self.tile(i)))).filter(move |(_, r)| {
            let part = r.intersection(view);
            part.w > 0 && part.h > 0
        })
    }

    fn at(&self, x: i32, y: i32) -> Option<i32> {
        self.shown().find(|(_, r)| self.view.view().contains(x, y) && r.contains(x, y)).map(|(i, _)| i)
    }

    fn draw(&self, fb: &mut Surface, theme: &Theme, focused: bool) {
        draw_frame(fb, &self.frame, theme, theme.widget_bg, focused);
        self.view.draw_with(fb, theme, |fb| {
            for (i, r) in self.shown() {
                let chosen = self.chosen == Some(i);
                let (fill, ink) = if chosen { (theme.accent, theme.text_active) } else { (theme.widget_bg_hover, theme.text_primary) };
                page::round(fb, r, theme.radius, fill);
                libbui::text::draw_in(fb, &(i + 1).to_string(), &r, libbui::text::Align::Center, theme.text.body, ink, theme);
            }
        });
    }
}

pub struct Page {
    states: Vec<(&'static str, Board)>,
    live: Board,
    /// The tile a press went down on: it is chosen when the button comes up over it.
    held: Option<i32>,
    focused: bool,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let live = Board::new(Rect::new(0, 0, 0, 0), 12, 10);
        Self { states: Vec::new(), live, held: None, focused: false, report: String::new() }
    }

    fn say(&mut self, how: &str) {
        let (x, y) = self.live.view.offset();
        self.report = format!("Scrolled {x} across and {y} down ({how})");
    }

    /// Choose tile `i` and bring the whole of it into view.
    fn choose(&mut self, i: i32) {
        self.live.chosen = Some(i);
        let r = self.live.tile(i);
        self.live.view.reveal(Rect::new(r.x - GAP, r.y - GAP, r.w + 2 * GAP, r.h + 2 * GAP));
        let (x, y) = self.live.view.offset();
        self.report = format!("Tile {} in view, scrolled {x} across and {y} down", i + 1);
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Scroll views"
    }
    fn about(&self) -> &'static str {
        "A view of taller or wider content. A bar shows where there is more to see."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (w, h) = (220.min(l.inner_width()), 130);
        l.states();
        let down = Board::new(l.cell("Taller than the view", w, h), 2, 8);
        let across = Board::new(l.cell("Wider than the view", w, h), 8, 2);
        let mut both = Board::new(l.cell("Taller and wider", w, h), 8, 8);
        both.view.set_offset(150, 120);
        let mut hovered = Board::new(l.cell("Pointer over the thumb", w, h), 8, 8);
        let v = hovered.view.rect();
        hovered.view.update(&hover_at(v.right() - 6, v.y + 8));
        let mut dragging = Board::new(l.cell("Dragging", w, h), 8, 8);
        let v = dragging.view.rect();
        dragging.view.update(&press_at(v.x + 8, v.bottom() - 6));
        dragging.view.update(&InputState::from_raw(v.x + 48, v.bottom() - 6, 1, 1, 0));
        let mut disabled = Board::new(l.cell("Disabled", w, h), 8, 8);
        disabled.view.set_enabled(false);
        let fits = Board::new(l.cell("Everything fits", w, h), 2, 2);
        self.states = vec![
            ("Taller than the view", down),
            ("Wider than the view", across),
            ("Taller and wider", both),
            ("Pointer over the thumb", hovered),
            ("Dragging", dragging),
            ("Disabled", disabled),
            ("Everything fits", fits),
        ];
        let area = l.try_it(240);
        self.live.frame = Rect::new(area.x, area.y, 480.min(area.w), 240);
        self.live.view.set_rect(inside(self.live.frame));
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, board) in &self.states {
            board.draw(fb, theme, false);
        }
        self.live.draw(fb, theme, self.focused);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.focused = stop.is_some();
        stop.map(|_| self.live.frame)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let (x, y) = (input.mouse_x, input.mouse_y);
        let pressed = (input.mouse_pressed && self.live.frame.contains(x, y)).then_some(0);
        let before = self.live.view.offset();
        let taken = self.live.view.update(input);
        let mut redraw = self.live.view.last_update_redraw();
        if self.live.view.offset() != before {
            self.say("pointer");
        }
        let over = self.live.at(x, y).filter(|_| !taken);
        if input.mouse_pressed {
            self.held = over;
        } else if !input.mouse_down {
            let held = self.held.take().filter(|_| input.mouse_released);
            if let Some(i) = held.filter(|_| held == over) {
                self.choose(i);
                redraw = true;
            }
        }
        Reply { redraw, pressed }
    }
    fn wake(&mut self) -> Option<u64> {
        self.live.view.wake()
    }
    fn tick(&mut self, now_ms: u64) -> bool {
        let moved = self.live.view.tick(now_ms);
        if moved {
            self.say("held press");
        }
        moved
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let (at, columns, count) = (self.live.chosen.unwrap_or(0), self.live.columns, self.live.columns * self.live.rows);
        let to = match key.key {
            _ if self.live.chosen.is_none() => None,
            Key::Left => Some(at - 1),
            Key::Right => Some(at + 1),
            Key::Up => Some(at - columns),
            Key::Down => Some(at + columns),
            _ => None,
        };
        // The arrows move from tile to tile once one is chosen; the view has the other keys.
        if let Some(to) = to {
            if (0..count).contains(&to) {
                self.choose(to);
            }
            return true;
        }
        let moved = self.live.view.key(key);
        if moved {
            self.say("keyboard");
        }
        moved
    }
    fn wheel(&mut self, x: i32, y: i32, steps: i32) -> bool {
        if !self.live.frame.contains(x, y) {
            return false;
        }
        // At its end, the page behind it goes on scrolling.
        let moved = self.live.view.wheel(0, steps);
        if moved {
            self.say("wheel");
        }
        moved
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, &b.view)), parent, clip, theme);
        let key = page::key(parent, "Try it");
        out.extend(page::nodes_of([("Try it", &self.live.view)], parent, clip, theme));
        if self.focused {
            out.iter_mut().filter(|n| n.key == key).for_each(|n| n.flags.push(Flag::Focused));
        }
        let view = self.live.view.view().intersection(clip);
        for (i, r) in self.live.shown() {
            let name = (i + 1).to_string();
            let mut n = page::node(page::key(&key, &format!("Tile {name}")), &key, Role::Text, &name, r, view);
            if self.live.chosen == Some(i) {
                n.flags.push(Flag::Selected);
            }
            out.push(n);
        }
        out
    }
}
