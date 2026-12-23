//! Check box: libbui::widget::checkbox.
use libbui::tree::Node;
use libbui::widget::checkbox::Checkbox;
use libbui::{InputState, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, hover, press, Layout, Reply};

const LIVE: [&str; 3] = ["Sample option A", "Sample option B", "Sample option C"];

pub struct Page {
    states: Vec<(&'static str, Checkbox)>,
    live: Vec<Checkbox>,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let mut live: Vec<Checkbox> = LIVE.iter().map(|l| Checkbox::new(Rect::new(0, 0, 0, 0), l)).collect();
        live[2].set_mixed(true);
        Self { states: Vec::new(), live, report: String::new() }
    }
    fn toggled(&mut self, i: usize, on: bool) {
        let label = LIVE[i];
        self.report = format!("Toggled \u{201c}{label}\u{201d}: {}", if on { "checked" } else { "not checked" });
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Check boxes"
    }
    fn about(&self) -> &'static str {
        "An option that is on, off, or mixed. A click or Space turns it over."
    }
    fn lay(&mut self, l: &mut Layout) {
        let h = 20;
        l.states();
        self.states.clear();
        // Off, on, and mixed, each in its five states.
        for (value, captions) in [
            ["Normal", "Hover", "Pressed", "Focused", "Disabled"],
            ["Checked", "Checked, hover", "Checked, pressed", "Checked, focused", "Checked, disabled"],
            ["Mixed", "Mixed, hover", "Mixed, pressed", "Mixed, focused", "Mixed, disabled"],
        ].into_iter().enumerate() {
            for (state, caption) in captions.into_iter().enumerate() {
                let mut c = Checkbox::new(l.cell(caption, 100, h), "Option");
                c.checked = value == 1;
                c.set_mixed(value == 2);
                match state {
                    1 => { c.update(&hover(c.rect)); }
                    2 => { c.update(&press(c.rect)); }
                    3 => c.set_focused(true),
                    4 => c.set_enabled(false),
                    _ => {}
                }
                self.states.push((caption, c));
            }
            l.new_row();
        }
        let long = "Ask before replacing a sample file that already exists";
        self.states.push(("Long text in 132", Checkbox::new(l.cell("Long text in 132", 132, h), long)));
        let mut large = Checkbox::new(l.cell("Tall", 160, 40), "Tall option");
        large.checked = true;
        self.states.push(("Tall", large));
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
            }
            reply.redraw |= self.live[i].last_update_redraw();
            if input.mouse_pressed && self.live[i].rect.contains(input.mouse_x, input.mouse_y) {
                reply.pressed = Some(i);
            }
        }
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
