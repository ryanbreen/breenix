//! Switch: libbui::widget::switch.
use libbui::tree::Node;
use libbui::widget::switch::Switch;
use libbui::{InputState, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, hover, press, Layout, Reply};

const LIVE: [&str; 2] = ["Sample setting", "Another setting"];

pub struct Page {
    states: Vec<(&'static str, Switch)>,
    live: Vec<Switch>,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let mut live: Vec<Switch> = LIVE.iter().map(|l| Switch::new(Rect::new(0, 0, 0, 0), l)).collect();
        live[0].on = true;
        Self { states: Vec::new(), live, report: String::new() }
    }
    fn toggled(&mut self, i: usize, on: bool) {
        self.report = format!("Turned \u{201c}{}\u{201d} {}", LIVE[i], if on { "on" } else { "off" });
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Switches"
    }
    fn about(&self) -> &'static str {
        "A setting that takes effect at once, by a click anywhere in its row, or on Space."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (w, h) = Switch::size(l.theme);
        l.states();
        self.states.clear();
        for (on, captions) in [
            (false, ["Off", "Off, hover", "Off, pressed", "Off, focused", "Off, disabled"]),
            (true, ["On", "On, hover", "On, pressed", "On, focused", "On, disabled"]),
        ] {
            for (state, caption) in captions.into_iter().enumerate() {
                let cell = l.cell(caption, 96, h);
                let mut s = Switch::new(Rect::new(cell.x, cell.y, w, h), caption);
                s.on = on;
                match state {
                    1 => { s.update(&hover(s.rect())); }
                    2 => { s.update(&press(s.rect())); }
                    3 => s.set_focused(true),
                    4 => s.set_enabled(false),
                    _ => {}
                }
                self.states.push((caption, s));
            }
            l.new_row();
        }
        let row = l.theme.row_height;
        self.states.push(("With its label", Switch::new(l.cell("With its label", 200, row), "Sample setting")));
        let long = "Ask before replacing a sample file that already exists";
        self.states.push(("Long text in 200", Switch::new(l.cell("Long text in 200", 200, row), long)));
        let mut off = Switch::new(l.cell("Label, disabled", 200, row), "Unavailable setting");
        off.set_enabled(false);
        self.states.push(("Label, disabled", off));
        let row = l.theme.group.row_height;
        let area = l.try_it(row * self.live.len() as i32);
        for (i, s) in self.live.iter_mut().enumerate() {
            s.set_rect(Rect::new(area.x, area.y + i as i32 * row, 260.min(area.w), row));
        }
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, s) in &self.states {
            s.draw(fb, theme);
        }
        for s in &self.live {
            s.draw(fb, theme);
        }
    }
    fn stops(&self) -> usize {
        self.live.len()
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        for (i, s) in self.live.iter_mut().enumerate() {
            s.set_focused(stop == Some(i));
        }
        stop.map(|i| self.live[i].rect())
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        for i in 0..self.live.len() {
            if let WidgetEvent::Toggled(on) = self.live[i].update(input) {
                self.toggled(i, on);
            }
            reply.redraw |= self.live[i].last_update_redraw();
            if input.mouse_pressed && self.live[i].rect().contains(input.mouse_x, input.mouse_y) {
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
        let mut out = page::nodes_of(self.states.iter().map(|(c, s)| (*c, s)), parent, clip, theme);
        let live = ["Try sample setting", "Try another setting"];
        out.extend(page::nodes_of(live.iter().copied().zip(self.live.iter()), parent, clip, theme));
        out
    }
}
