//! Check box: libbui::widget::checkbox.
use libbui::tree::Node;
use libbui::widget::checkbox::Checkbox;
use libbui::{InputState, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, press, Layout, Reply};

const LIVE: [&[u8]; 3] = [b"Sample option A", b"Sample option B", b"Sample option C"];

pub struct Page {
    states: Vec<(&'static str, Checkbox)>,
    live: Vec<Checkbox>,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let live = LIVE.iter().map(|l| Checkbox::new(Rect::new(0, 0, 0, 0), l)).collect();
        Self { states: Vec::new(), live, report: String::new() }
    }
    fn toggled(&mut self, i: usize, on: bool) {
        let label = String::from_utf8_lossy(LIVE[i]);
        self.report = format!("Toggled \u{201c}{label}\u{201d}: {}", if on { "checked" } else { "not checked" });
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Check boxes"
    }
    fn about(&self) -> &'static str {
        "An option that is on or off, with its label to the right."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (w, h) = (132, 20);
        let label: &'static [u8] = b"Option";
        l.states();
        let normal = Checkbox::new(l.cell("Normal", w, h), label);
        let mut checked = Checkbox::new(l.cell("Checked", w, h), label);
        checked.checked = true;
        let mut hovered = Checkbox::new(l.cell("Hover", w, h), label);
        hovered.update(&InputState::from_raw(hovered.rect.x + 7, hovered.rect.y + 10, 0, 0, 0));
        // A press toggles at once, so the pressed sample is also checked.
        let mut pressed = Checkbox::new(l.cell("Pressed", w, h), label);
        pressed.update(&press(Rect::new(pressed.rect.x, pressed.rect.y, 14, h)));
        let mut focused = Checkbox::new(l.cell("Focused", w, h), label);
        focused.set_focused(true);
        let mut disabled = Checkbox::new(l.cell("Disabled", w, h), label);
        disabled.set_enabled(false);
        let mut disabled_on = Checkbox::new(l.cell("Disabled, checked", w, h), label);
        disabled_on.checked = true;
        disabled_on.set_enabled(false);
        l.new_row();
        let row = l.cell("Long text in 132", l.inner_width(), h);
        let long = Checkbox::new(Rect::new(row.x, row.y, w, h), b"Ask before replacing a sample file that already exists");
        l.new_row();
        let mut small = Checkbox::new(l.cell("Very small", 48, 10), b"Tiny");
        small.checked = true;
        let mut large = Checkbox::new(l.cell("Large", 220, 40), b"Large option");
        large.checked = true;
        self.states = vec![
            ("Normal", normal),
            ("Checked", checked),
            ("Hover", hovered),
            ("Pressed", pressed),
            ("Focused", focused),
            ("Disabled", disabled),
            ("Disabled, checked", disabled_on),
            ("Long text in 132", long),
            ("Very small", small),
            ("Large", large),
        ];
        let area = l.try_it(3 * 28 - 8);
        for (i, c) in self.live.iter_mut().enumerate() {
            c.rect = Rect::new(area.x, area.y + i as i32 * 28, 200.min(area.w), h);
        }
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, c) in &self.states {
            c.draw(fb, theme);
        }
        for c in &self.live {
            c.draw(fb, theme);
        }
    }
    fn stops(&self) -> usize {
        self.live.len()
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        for (i, c) in self.live.iter_mut().enumerate() {
            c.set_focused(stop == Some(i));
        }
        stop.map(|i| self.live[i].rect)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        for i in 0..self.live.len() {
            if let WidgetEvent::Toggled(on) = self.live[i].update(input) {
                self.toggled(i, on);
                reply.pressed = Some(i);
            }
            reply.redraw |= self.live[i].last_update_redraw();
        }
        reply.redraw |= reply.pressed.is_some();
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        for i in 0..self.live.len() {
            if let WidgetEvent::Toggled(on) = self.live[i].key(key) {
                self.toggled(i, on);
                return true;
            }
        }
        false
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        let live = ["Try option A", "Try option B", "Try option C"];
        out.extend(page::nodes_of(live.iter().copied().zip(self.live.iter()), parent, clip, theme));
        out
    }
}
