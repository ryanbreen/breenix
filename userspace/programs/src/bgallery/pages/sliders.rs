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
        let mut live = at(Rect::new(0, 0, 0, 0), 0.4).named("Sample level");
        live.set_step(5.0);
        Self { states: Vec::new(), live, report: String::new() }
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Sliders"
    }
    fn about(&self) -> &'static str {
        "A value in a range, set by dragging the thumb or from the keyboard."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (w, h) = (140, 20);
        l.states();
        self.states.clear();
        for (caption, value, state) in [
            ("Minimum", 0.0, 0),
            ("Normal, half", 0.5, 0),
            ("Maximum", 1.0, 0),
            ("Hover", 0.5, 1),
            ("Pressed", 0.5, 2),
            ("Focused", 0.5, 3),
            ("Disabled", 0.5, 4),
        ] {
            let mut s = at(l.cell(caption, w, h), value);
            match state {
                1 => { s.update(&hover(s.rect)); }
                2 => { s.update(&press(s.rect)); }
                3 => s.set_focused(true),
                4 => s.set_enabled(false),
                _ => {}
            }
            self.states.push((caption, s));
        }
        self.states.push(("Short", at(l.cell("Short", 48, h), 0.5)));
        l.new_row();
        self.states.push(("Long", at(l.cell("Long", 420.min(l.inner_width()), 36), 0.3)));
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
