//! List: libbui::widget::list, on the rows it shares with the file browser.
use libbui::tree::Node;
use libbui::widget::file_browser::icons::Icon;
use libbui::widget::list::{List, ListEvent, ListItem};
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, hover_at, press_at, Layout, Reply};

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

/// Two sections of rows with icons.
fn sections() -> Vec<ListItem> {
    let icons = [Icon::Folder, Icon::Image, Icon::Text, Icon::Program];
    let row = |i: usize| ListItem::new(&format!("row-{i}"), &format!("Sample row {i}")).icon(icons[i % 4]);
    let mut out = vec![ListItem::heading("first", "First section")];
    out.extend((1..=6).map(row));
    out.push(ListItem::heading("second", "Second section"));
    out.extend((7..=24).map(row));
    out
}

/// Rows with an icon and a second line.
fn detailed() -> Vec<ListItem> {
    vec![
        ListItem::new("folder", "Sample folder").detail("Six items").icon(Icon::Folder),
        ListItem::new("picture", "Sample picture").detail("A picture with a second line too long for its row").icon(Icon::Image),
        ListItem::new("notes", "Sample notes").detail("Text").icon(Icon::Text),
        ListItem::new("program", "Sample program").detail("A program").icon(Icon::Program),
    ]
}

impl Page {
    pub fn new() -> Self {
        Self { states: Vec::new(), live: List::new(Rect::new(0, 0, 0, 0), 24, sections()), report: String::new() }
    }
    fn act(&mut self, event: ListEvent, how: &str) {
        let (did, i) = match event {
            ListEvent::None => return,
            ListEvent::Selected(i) => ("Selected", i),
            ListEvent::Activated(i) => ("Opened", i),
        };
        self.report = format!("{did} \u{201c}{}\u{201d} ({how})", self.live.items()[i].name);
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Lists"
    }
    fn about(&self) -> &'static str {
        "Rows to choose one from. A double-click or Return opens a row, and typing jumps to a name."
    }
    fn lay(&mut self, l: &mut Layout) {
        let row = l.theme.row_height;
        let tall = row + 20;
        // Four whole rows inside the frame.
        let (w, h) = (150, 4 * row + 10);
        let at = |list: &List, i: usize| {
            let r = list.rect_of(i);
            (r.x + 20, r.y + r.h / 2)
        };
        l.states();
        let normal = list(l.cell("Normal", w, h), row, 6);
        let mut hovered = list(l.cell("Hover", w, h), row, 6);
        let (x, y) = at(&hovered, 1);
        hovered.update(&hover_at(x, y));
        let mut selected = list(l.cell("Selected", w, h), row, 6);
        let (x, y) = at(&selected, 1);
        selected.update(&press_at(x, y));
        let mut focused = list(l.cell("Focused, selected", w, h), row, 6);
        focused.set_focused(true);
        focused.key(&KeyInput::new(Key::Down));
        focused.key(&KeyInput::new(Key::Down));
        let mut disabled = list(l.cell("Disabled", w, h), row, 6);
        disabled.select(Some(0));
        disabled.set_enabled(false);
        let mut scrolled = list(l.cell("Scrolled", w, h), row, 12);
        scrolled.set_offset(3 * row + row / 2);
        let long = List::new(
            l.cell("Long text in 150", w, h),
            row,
            vec![ListItem::new("long", "A much longer sample row than the list is wide"), ListItem::new("short", "Short row")],
        );
        let empty = List::new(l.cell("Empty", w, h), row, Vec::new()).empty_message("No sample rows");
        let small = list(l.cell("Very small", 60, 30), row, 6);
        l.new_row();
        let mut sectioned = List::new(l.cell("Sections and icons", 220, 7 * row + 10), row, sections());
        sectioned.set_focused(true);
        sectioned.select(Some(2));
        let mut second = List::new(l.cell("A second line", 260, 4 * tall + 10), tall, detailed());
        second.set_focused(true);
        second.select(Some(1));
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
            ("Sections and icons", sectioned),
            ("A second line", second),
        ];
        let area = l.try_it(9 * row + 10);
        self.live.set_row_height(row);
        self.live.set_rect(Rect::new(area.x, area.y, 260.min(area.w), 9 * row + 10));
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
        let event = self.live.update(input);
        self.act(event, "pointer");
        let mut reply = Reply { redraw: self.live.last_update_redraw() || event != ListEvent::None, pressed: None };
        if input.mouse_pressed && self.live.rect().contains(input.mouse_x, input.mouse_y) {
            reply.pressed = Some(0);
        }
        reply
    }
    fn set_time(&mut self, time_ms: u64) {
        self.live.set_time(time_ms);
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let event = self.live.key(key);
        self.act(event, "keyboard");
        self.live.last_update_redraw() || event != ListEvent::None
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
