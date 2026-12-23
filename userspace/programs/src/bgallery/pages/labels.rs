//! Label: libbui::widget::label.
use libbui::tree::Node;
use libbui::widget::label::Label;
use libbui::widget::slider::Slider;
use libbui::{InputState, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, Layout, Reply};

const SAMPLE: &[u8] = b"Sample label text that grows and shrinks";
const MIN_W: f32 = 20.0;
const MAX_W: f32 = 320.0;

pub struct Page {
    states: Vec<(&'static str, Label)>,
    live: Label,
    width: Slider,
    /// The Try it card's width, the live label's limit.
    room: i32,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let mut width = Slider::new(Rect::new(0, 0, 0, 0), MIN_W, MAX_W);
        width.set_step(10.0);
        width.value = 0.6;
        Self { states: Vec::new(), live: Label::new(Rect::new(0, 0, 0, 0), SAMPLE), width, room: 0, report: String::new() }
    }
    /// The live label's width: the slider's, no wider than the card. Layout and the slider
    /// both use it, so a relayout leaves the label as the slider set it.
    fn live_width(&self) -> i32 {
        (self.width.mapped_value() as i32).min(self.room)
    }
    fn changed(&mut self) {
        self.live.rect.w = self.live_width();
        let note = if self.live.rect.w < self.width.mapped_value() as i32 { ", as wide as the card" } else { "" };
        self.report = format!("Width {} units{note} (the accent line is the label's right edge)", self.live.rect.w);
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Labels"
    }
    fn about(&self) -> &'static str {
        "One line of text that takes no input."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        let h = 16.max(libbui::text::line_height_at(t.text.body, t));
        l.states();
        let normal = Label::new(l.cell("Normal", 160, h), b"Sample label");
        let secondary = Label::with_color(l.cell("Secondary color", 160, h), b"Sample label", t.text_secondary);
        let accent = Label::with_color(l.cell("Accent color", 160, h), b"Sample label", t.accent);
        let long = Label::new(l.cell("Long text in 160", 160, h), b"A much longer sample label than its box can hold");
        let utf8 = Label::new(l.cell("Accented text in 100", 100, h), "Gr\u{fc}\u{df}e \u{e4}\u{f6}\u{fc} \u{e9}\u{e8}\u{ea} \u{f1}".as_bytes());
        let small = Label::new(l.cell("Very small", 32, 10), b"Sample");
        let large = Label::new(l.cell("Large", 280, 40), b"A label in a tall box");
        self.states = vec![
            ("Normal", normal),
            ("Secondary color", secondary),
            ("Accent color", accent),
            ("Long text in 160", long),
            ("Accented text in 100", utf8),
            ("Very small", small),
            ("Large", large),
        ];
        let area = l.try_it(2 * t.control_height + 12);
        self.width.rect = Rect::new(area.x, area.y, 240.min(area.w), 20);
        self.room = area.w;
        self.live.rect = Rect::new(area.x, area.y + t.control_height + 12, self.live_width(), h);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, l) in &self.states {
            l.draw(fb, theme);
        }
        self.width.draw(fb, theme);
        // The live label's box, so its width can be seen.
        let r = self.live.rect;
        page::fill(fb, Rect::new(r.x + r.w, r.y - 4, 1, r.h + 8), theme.accent);
        self.live.draw(fb, theme);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.width.set_focused(stop == Some(0));
        stop.map(|_| self.width.rect)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        if let WidgetEvent::ValueChanged(_) = self.width.update(input) {
            self.changed();
        }
        reply.redraw = self.width.last_update_redraw();
        if input.mouse_pressed && self.width.rect.contains(input.mouse_x, input.mouse_y) {
            reply.pressed = Some(0);
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if let WidgetEvent::ValueChanged(_) = self.width.key(key) {
            self.changed();
            return true;
        }
        false
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        out.extend(page::nodes_of([("Try width", &self.width)], parent, clip, theme));
        out.extend(page::nodes_of([("Try label", &self.live)], parent, clip, theme));
        out
    }
}
