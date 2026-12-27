//! Tabs: libbui::widget::tab_bar.
use libbui::tree::Node;
use libbui::widget::tab_bar::{TabBar, TabEvent};
use libbui::widget::Widget;
use libbui::{InputState, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, hover_at, Layout, Reply};

const THREE: [&[u8]; 3] = [b"First", b"Second", b"Third"];
const SIX: [&[u8]; 6] = [b"Overview", b"Details", b"History", b"Sharing", b"Settings", b"Advanced"];
const LONG: [&[u8]; 3] = [b"Quarterly report, second draft.txt", "Résumé and cover letter.pdf".as_bytes(), b"notes"];

pub struct Page {
    states: Vec<(&'static str, TabBar)>,
    live: TabBar,
    /// The number the next tab gets.
    next: usize,
    body: Rect,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let mut live = TabBar::new(Rect::new(0, 0, 0, 0), Vec::new(), Theme::active()).closable().with_add();
        for i in 1..=4 {
            live.add_tab(format!("Sample tab {i}"));
        }
        Self { states: Vec::new(), live, next: 5, body: Rect::new(0, 0, 0, 0), report: String::new() }
    }

    fn follow(&mut self, event: TabEvent, by: &str) -> bool {
        let name = |bar: &TabBar, i| format!("\u{201c}{}\u{201d}", bar.label(i).unwrap_or_default());
        self.report = match event {
            TabEvent::None | TabEvent::Moved { .. } => return false,
            TabEvent::Selected(i) => format!("Selected {}{by}", name(&self.live, i)),
            TabEvent::Close(i) => {
                let closed = name(&self.live, i);
                self.live.remove_tab(i);
                format!("Closed {closed}")
            }
            TabEvent::Add => {
                let i = self.live.add_tab(format!("Sample tab {}", self.next));
                self.next += 1;
                self.live.set_selected(i);
                format!("Added {}", name(&self.live, i))
            }
        };
        true
    }
}

/// The pointer over the middle of the bar's part `key` (a tab is its number).
fn over(bar: &TabBar, key: &str) -> InputState {
    let nodes = bar.tree_nodes("tabs", None, bar.rect(), Theme::active());
    let part = nodes.iter().find(|n| n.key == format!("tabs/{key}")).map_or([0; 4], |n| n.bounds.map(|v| v as i32));
    hover_at(part[0] + part[2] / 2, part[1] + part[3] / 2)
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Tabs"
    }
    fn about(&self) -> &'static str {
        "A row of tabs that chooses which page of a view shows."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        let h = t.strip.height;
        let bar = |r: Rect, labels: &[&[u8]]| TabBar::new(r, labels.to_vec(), t);
        l.states();
        let normal = bar(l.cell("Normal", 360, h), &THREE);
        let mut hovered = bar(l.cell("Hover on Third", 360, h), &THREE);
        hovered.update(&over(&hovered, "2"));
        let mut focused = bar(l.cell("Focused, Second selected", 360, h), &THREE);
        focused.set_selected(1);
        focused.set_focused(true);
        let mut disabled = bar(l.cell("Disabled", 360, h), &THREE);
        disabled.set_enabled(false);
        let buttons = bar(l.cell("Close and add buttons", 360, h), &THREE).closable().with_add();
        let mut close = bar(l.cell("Hover on Second\u{2019}s close button", 360, h), &THREE).closable().with_add();
        close.update(&over(&close, "1"));
        close.update(&over(&close, "1/close"));
        let mut pressed = bar(l.cell("Close button pressed", 360, h), &THREE).closable().with_add();
        let on = over(&pressed, "0/close");
        pressed.update(&InputState { mouse_down: true, mouse_pressed: true, ..on });
        let mut add = bar(l.cell("Hover on the add button", 360, h), &THREE).closable().with_add();
        add.update(&over(&add, "add"));
        let long = bar(l.cell("Long labels", 360, h), &LONG).closable().with_add();
        let one = bar(l.cell("One tab", 360, h), &THREE[..1]).closable().with_add();
        let many = bar(l.cell("Six tabs in 360, first selected", 360, h), &SIX).closable().with_add();
        let mut middle = bar(l.cell("Third selected, scrolled by one", 360, h), &SIX).closable().with_add();
        middle.set_selected(2);
        middle.scroll_by(1);
        let mut end = bar(l.cell("Last selected", 360, h), &SIX).closable().with_add();
        end.set_selected(5);
        let small = bar(l.cell("Narrow", 150, h), &THREE).closable();
        self.states = vec![
            ("Normal", normal),
            ("Hover on Third", hovered),
            ("Focused, Second selected", focused),
            ("Disabled", disabled),
            ("Close and add buttons", buttons),
            ("Hover on Second\u{2019}s close button", close),
            ("Close button pressed", pressed),
            ("Hover on the add button", add),
            ("Long labels", long),
            ("One tab", one),
            ("Six tabs in 360, first selected", many),
            ("Third selected, scrolled by one", middle),
            ("Last selected", end),
            ("Narrow", small),
        ];
        let area = l.try_it(h + 64);
        self.live.layout(t);
        self.live.set_rect(Rect::new(area.x, area.y, 480.min(area.w), h));
        self.body = Rect::new(area.x, area.y + h, 480.min(area.w), 64);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, b) in &self.states {
            b.draw(fb, theme);
        }
        self.live.draw(fb, theme);
        let b = self.body;
        page::fill(fb, Rect::new(b.x, b.y, b.w, 1), theme.border);
        let text = match self.live.label(self.live.selected()) {
            Some(name) => format!("Contents of {name}"),
            None => "No tabs".into(),
        };
        libbui::text::draw_text_at(fb, text.as_bytes(), b.x + 12, b.y + 24, theme.text.body, theme.text_secondary, theme);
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
        let redraw = self.live.last_update_redraw() | self.follow(event, "");
        let on = input.mouse_pressed && self.live.rect().contains(input.mouse_x, input.mouse_y);
        Reply { redraw, pressed: on.then_some(0) }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let event = self.live.key(key);
        self.follow(event, " (keyboard)")
    }
    fn wheel(&mut self, x: i32, y: i32, steps: i32) -> bool {
        self.live.rect().contains(x, y) && {
            self.live.scroll_by(-steps);
            self.live.last_update_redraw()
        }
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
