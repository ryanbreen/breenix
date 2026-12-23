//! Split pane: libbui::widget::split_pane.
use libbui::tree::{Node, Role};
use libbui::widget::split_pane::{SplitEvent, SplitPane};
use libbui::{InputState, KeyInput, Rect, Theme};
use libgfx::color::Color;
use libgfx::surface::Surface;

use crate::page::{self, hover_at, press_at, Layout, Reply};

/// The live copy's starting first width and the panes' minimums.
const START: i32 = 160;
const MIN_FIRST: i32 = 96;
const MIN_SECOND: i32 = 120;

pub struct Page {
    states: Vec<(&'static str, SplitPane)>,
    live: SplitPane,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        Self {
            states: Vec::new(),
            live: SplitPane::new(Rect::new(0, 0, 0, 0), START, MIN_FIRST, MIN_SECOND),
            report: String::new(),
        }
    }
}

/// The two panes of `split`, framed, each with a name and its width, dimmed when disabled.
fn panes(fb: &mut Surface, split: &SplitPane, enabled: bool, theme: &Theme, names: [&str; 2]) {
    let dim = |ink: Color| if enabled { ink } else { ink.blend(theme.widget_bg, 110) };
    let (ink, quiet) = (dim(theme.text_primary), dim(theme.text_secondary));
    let r = split.rect();
    page::round(fb, r.inset(-1), theme.radius, theme.border);
    page::round(fb, r, theme.radius - 1, theme.widget_bg);
    page::clip(fb, r);
    let first = split.first();
    page::fill(fb, first, dim(theme.widget_bg_active));
    for (pane, name) in [first, split.second()].into_iter().zip(names) {
        if pane.w <= 0 {
            continue;
        }
        let size = theme.text.small;
        let line = page::em(size) + 4;
        let text = page::fit(name, pane.w - 16, size, theme);
        libbui::text::draw_text_at(fb, text.as_bytes(), pane.x + 8, pane.y + 8, size, ink, theme);
        let wide = format!("{} wide", pane.w);
        let wide = page::fit(&wide, pane.w - 16, size, theme);
        libbui::text::draw_text_at(fb, wide.as_bytes(), pane.x + 8, pane.y + 8 + line, size, quiet, theme);
    }
    fb.pop_clip();
    split.draw(fb, theme);
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Split panes"
    }
    fn about(&self) -> &'static str {
        "Two panes side by side, with a divider that drags between their minimum widths."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (w, h) = (220.min(l.inner_width()), 80);
        let split = |r: Rect| SplitPane::new(r, w / 2, 60, 60);
        l.states();
        let normal = split(l.cell("Normal", w, h));
        let mut hovered = split(l.cell("Pointer over the divider", w, h));
        let d = hovered.divider();
        hovered.update(&hover_at(d.x, d.y + h / 2));
        let mut dragging = split(l.cell("Dragging", w, h));
        let d = dragging.divider();
        dragging.update(&press_at(d.x, d.y + h / 2));
        dragging.update(&InputState::from_raw(d.x - 30, d.y + h / 2, 1, 1, 0));
        let mut focused = split(l.cell("Focused", w, h));
        focused.set_focused(true);
        let mut disabled = split(l.cell("Disabled", w, h));
        disabled.set_enabled(false);
        let narrow = split(l.cell("Too narrow for both minimums", 90, h));
        self.states = vec![
            ("Normal", normal),
            ("Pointer over the divider", hovered),
            ("Dragging", dragging),
            ("Focused", focused),
            ("Disabled", disabled),
            ("Too narrow for both minimums", narrow),
        ];
        let area = l.try_it(140);
        self.live.set_rect(Rect::new(area.x + 1, area.y + 1, 480.min(area.w - 2), 138));
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (caption, s) in &self.states {
            panes(fb, s, *caption != "Disabled", theme, ["Folders", "Files"]);
        }
        panes(fb, &self.live, true, theme, ["Sidebar", "Content"]);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.live.set_focused(stop.is_some());
        stop.map(|_| self.live.grab())
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let pressed = input.mouse_pressed && self.live.grab().contains(input.mouse_x, input.mouse_y);
        // A press only grabs the divider; one that resizes is the double-click's second.
        if let SplitEvent::Resized(w) = self.live.update(input) {
            let how = if pressed { "double-click restored it" } else { "dragged" };
            self.report = format!("Sidebar {w} wide ({how})");
        }
        Reply { redraw: true, pressed: pressed.then_some(0) }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        match self.live.key(key) {
            SplitEvent::Resized(w) => {
                self.report = format!("Sidebar {w} wide (keyboard)");
                true
            }
            SplitEvent::None => false,
        }
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, s)| (*c, s)), parent, clip, theme);
        let view = page::key(parent, "Try it");
        out.push(page::node(view.clone(), parent, Role::Canvas, "Sidebar and content", self.live.rect(), clip));
        out.extend(page::nodes_of([("Divider", &self.live)], &view, clip, theme));
        out
    }
}
