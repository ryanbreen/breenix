//! List: libbui::widget::list.
use libbui::tree::Node;
use libbui::widget::list::{List, ListItem};
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, hover, press_at, Layout, Reply};

pub struct Page {
    states: Vec<(&'static str, List)>,
    live: List,
    report: String,
}

fn rows(n: usize) -> Vec<ListItem> {
    (1..=n).map(|i| ListItem::new(&format!("row-{i}"), &format!("Sample row {i}"))).collect()
}

fn list(r: Rect, row_h: i32, n: usize) -> List {
    List::new(r, row_h, rows(n))
}

impl Page {
    pub fn new() -> Self {
        Self { states: Vec::new(), live: list(Rect::new(0, 0, 0, 0), 24, 40), report: String::new() }
    }
    fn selected(&mut self, i: usize, how: &str) {
        self.report = format!("Selected \u{201c}Sample row {}\u{201d} ({how})", i + 1);
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Lists"
    }
    fn about(&self) -> &'static str {
        "Rows to choose one from, with the wheel and Up, Down, Home, and End."
    }
    fn lay(&mut self, l: &mut Layout) {
        let row = l.theme.row_height;
        let (w, h) = (150, 4 * row);
        let row_y = |r: Rect, i: i32| r.y + i * row + row / 2;
        l.states();
        let normal = list(l.cell("Normal", w, h), row, 6);
        let mut hovered = list(l.cell("Hover", w, h), row, 6);
        hovered.update(&hover(Rect::new(hovered.rect().x, row_y(hovered.rect(), 1), w, 1)));
        let mut selected = list(l.cell("Selected", w, h), row, 6);
        let r = selected.rect();
        selected.update(&press_at(r.x + 20, row_y(r, 1)));
        let mut focused = list(l.cell("Focused, selected", w, h), row, 6);
        focused.set_focused(true);
        focused.key(&KeyInput::new(Key::Down));
        focused.key(&KeyInput::new(Key::Down));
        let mut disabled = list(l.cell("Disabled", w, h), row, 6);
        let r = disabled.rect();
        disabled.update(&press_at(r.x + 20, row_y(r, 0)));
        disabled.set_enabled(false);
        let mut scrolled = list(l.cell("Scrolled", w, h), row, 12);
        scrolled.set_offset(3 * row + row / 2);
        let long = List::new(
            l.cell("Long text in 150", w, h),
            row,
            vec![ListItem::new("long", "A much longer sample row than the list is wide"), ListItem::new("short", "Short row")],
        );
        let empty = List::new(l.cell("Empty", w, h), row, Vec::new());
        let small = list(l.cell("Very small", 60, 30), row, 6);
        l.new_row();
        let large = list(l.cell("Large rows", 300, 4 * 40), 40, 6);
        self.states = vec![
            ("Normal", normal),
            ("Hover", hovered),
            ("Selected", selected),
            ("Focused, selected", focused),
            ("Disabled", disabled),
            ("Scrolled", scrolled),
            ("Long text in 150", long),
            ("Empty", empty),
            ("Very small", small),
            ("Large rows", large),
        ];
        let area = l.try_it(7 * row);
        self.live.set_rect(Rect::new(area.x, area.y, 260.min(area.w), 7 * row));
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, list) in &self.states {
            list.draw(fb, theme);
        }
        self.live.draw(fb, theme);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.live.set_focused(stop == Some(0));
        stop.map(|_| self.live.rect())
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        if let WidgetEvent::ValueChanged(i) = self.live.update(input) {
            self.selected(i as usize, "pointer");
        }
        reply.redraw = self.live.last_update_redraw();
        if input.mouse_pressed && self.live.rect().contains(input.mouse_x, input.mouse_y) {
            reply.pressed = Some(0);
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if let WidgetEvent::ValueChanged(i) = self.live.key(key) {
            self.selected(i as usize, "keyboard");
        }
        self.live.last_update_redraw()
    }
    fn wheel(&mut self, x: i32, y: i32, steps: i32) -> bool {
        if !self.live.rect().contains(x, y) {
            return false;
        }
        self.live.scroll(steps);
        if self.live.last_update_redraw() {
            self.report = format!("Scrolled to {} units from the top", self.live.offset());
        }
        true
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        out.extend(page::nodes_of([("Try it", &self.live)], parent, clip, theme));
        out
    }
}
