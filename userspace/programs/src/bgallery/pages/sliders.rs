//! Slider: libbui::widget::slider.
use libbui::tree::Node;
use libbui::widget::slider::Slider;
use libbui::{InputState, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, hover, press, Layout, Reply};

pub struct Page {
    states: Vec<(&'static str, Slider)>,
    live: Slider,
    report: String,
}

fn at(r: Rect, value: f32) -> Slider {
    let mut s = Slider::new(r, 0.0, 100.0);
    s.value = value;
    s
}

impl Page {
    pub fn new() -> Self {
        let mut live = at(Rect::new(0, 0, 0, 0), 0.4);
        live.set_step(5.0);
        Self { states: Vec::new(), live, report: String::new() }
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Sliders"
    }
    fn about(&self) -> &'static str {
        "A value in a range, set by dragging the thumb or with Left and Right."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (w, h) = (140, 20);
        l.states();
        let zero = at(l.cell("Minimum", w, h), 0.0);
        let half = at(l.cell("Normal, half", w, h), 0.5);
        let full = at(l.cell("Maximum", w, h), 1.0);
        let mut hovered = at(l.cell("Hover", w, h), 0.5);
        hovered.update(&hover(hovered.rect));
        let mut pressed = at(l.cell("Pressed", w, h), 0.5);
        pressed.update(&press(pressed.rect));
        let mut focused = at(l.cell("Focused", w, h), 0.5);
        focused.set_focused(true);
        let mut disabled = at(l.cell("Disabled", w, h), 0.5);
        disabled.set_enabled(false);
        let small = at(l.cell("Very small", 24, 10), 0.5);
        l.new_row();
        let large = at(l.cell("Large", 420, 36), 0.3);
        self.states = vec![
            ("Minimum", zero),
            ("Normal, half", half),
            ("Maximum", full),
            ("Hover", hovered),
            ("Pressed", pressed),
            ("Focused", focused),
            ("Disabled", disabled),
            ("Very small", small),
            ("Large", large),
        ];
        let area = l.try_it(h);
        self.live.rect = Rect::new(area.x, area.y, 300.min(area.w), h);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, s) in &self.states {
            s.draw(fb, theme);
        }
        self.live.draw(fb, theme);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.live.set_focused(stop == Some(0));
        stop.map(|_| self.live.rect)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        if let WidgetEvent::ValueChanged(v) = self.live.update(input) {
            self.report = format!("Value {v:.0} of 0 to 100 (dragged)");
        }
        reply.redraw = self.live.last_update_redraw();
        if input.mouse_pressed && self.live.rect.contains(input.mouse_x, input.mouse_y) {
            reply.pressed = Some(0);
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if let WidgetEvent::ValueChanged(v) = self.live.key(key) {
            self.report = format!("Value {v:.0} of 0 to 100 (step 5, by key)");
            return true;
        }
        false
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
