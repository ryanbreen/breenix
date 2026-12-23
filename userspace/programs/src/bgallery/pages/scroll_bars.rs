//! Scroll bar: libbui::widget::scroll_bar.
use libbui::tree::Node;
use libbui::widget::scroll_bar::ScrollBar;
use libbui::widget::Widget;
use libbui::{InputState, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, hover_at, press_at, Layout, Reply};

const LINES: i32 = 40;
const LINE_H: i32 = 20;

pub struct Page {
    states: Vec<(&'static str, ScrollBar)>,
    view: Rect,
    live: ScrollBar,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let live = ScrollBar::new(Rect::new(0, 0, 0, 0), LINES * LINE_H + 16, 160);
        Self { states: Vec::new(), view: Rect::new(0, 0, 0, 0), live, report: String::new() }
    }
    fn moved(&mut self, how: &str) {
        self.report = format!("Offset {} of {} ({how})", self.live.offset(), self.live.max_scroll());
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Scroll bars"
    }
    fn about(&self) -> &'static str {
        "The thumb shows and moves the part of the content in view. A press beside it scrolls a page."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (w, h) = (ScrollBar::DEFAULT_WIDTH, 120);
        let bar = |r: Rect| ScrollBar::new(r, 600, 120);
        l.states();
        let top = bar(l.cell("At the top", w, h));
        let mut middle = bar(l.cell("Middle", w, h));
        middle.scroll(-6);
        let mut bottom = bar(l.cell("At the bottom", w, h));
        bottom.scroll(-100);
        let mut hovered = bar(l.cell("Hover", w, h));
        let r = hovered.rect();
        hovered.update(&hover_at(r.x + w / 2, r.y + 6));
        let mut dragging = bar(l.cell("Dragging", w, h));
        let r = dragging.rect();
        dragging.update(&press_at(r.x + w / 2, r.y + 6));
        let mut disabled = bar(l.cell("Disabled", w, h));
        disabled.scroll(-6);
        disabled.set_enabled(false);
        let fits = ScrollBar::new(l.cell("Content fits", w, h), 100, 120);
        let small = ScrollBar::new(l.cell("Very small", 6, 30), 600, 30);
        let large = {
            let mut b = ScrollBar::new(l.cell("Large", 24, 200), 600, 200);
            b.scroll(-3);
            b
        };
        let mut across = ScrollBar::horizontal(l.cell("Across", 160, w), 600, 160);
        across.scroll(-4);
        self.states = vec![
            ("At the top", top),
            ("Middle", middle),
            ("At the bottom", bottom),
            ("Hover", hovered),
            ("Dragging", dragging),
            ("Disabled", disabled),
            ("Content fits", fits),
            ("Very small", small),
            ("Large", large),
            ("Across", across),
        ];
        let area = l.try_it(160);
        self.view = Rect::new(area.x, area.y, 300.min(area.w), 160);
        self.live.set_rect(Rect::new(self.view.x + self.view.w - w, self.view.y, w, self.view.h));
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, b) in &self.states {
            b.draw(fb, theme);
        }
        let v = self.view;
        page::round(fb, v, theme.radius, theme.border);
        page::round(fb, v.inset(1), theme.radius - 1, theme.widget_bg);
        page::clip(fb, v.inset(1));
        for i in 0..LINES {
            let y = v.y + 8 + i * LINE_H - self.live.offset();
            if y + LINE_H < v.y || y > v.y + v.h {
                continue;
            }
            let text = format!("Sample line {} of {LINES}", i + 1);
            libbui::text::draw_text_at(fb, text.as_bytes(), v.x + 10, y, theme.text.body, theme.text_primary, theme);
        }
        self.live.draw(fb, theme);
        fb.pop_clip();
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let before = self.live.offset();
        self.live.update(input);
        if self.live.offset() != before {
            self.moved("pointer");
        }
        Reply { redraw: self.live.last_update_redraw(), pressed: None }
    }
    fn wake(&mut self) -> Option<u64> {
        self.live.wake()
    }
    fn tick(&mut self, now_ms: u64) -> bool {
        let moved = self.live.tick(now_ms);
        if moved {
            self.moved("held press");
        }
        moved
    }
    fn wheel(&mut self, x: i32, y: i32, steps: i32) -> bool {
        if !self.view.contains(x, y) {
            return false;
        }
        let before = self.live.offset();
        self.live.scroll(steps);
        if self.live.offset() != before {
            self.moved("wheel");
        }
        true
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        out.push(page::node(page::key(parent, "Try view"), parent, libbui::tree::Role::Canvas, "Sample lines", self.view, clip));
        out.extend(page::nodes_of([("Try it", &self.live)], parent, clip, theme));
        out
    }
}

