//! Radio buttons: libbui::widget::radio.
use libbui::tree::Node;
use libbui::widget::radio::{RadioEvent, RadioGroup};
use libbui::{InputState, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, hover, press, Layout, Reply};

const LIVE: [&str; 4] = ["Sample choice A", "Sample choice B", "Unavailable", "Sample choice C"];

pub struct Page {
    states: Vec<(&'static str, RadioGroup)>,
    live: RadioGroup,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let mut live = RadioGroup::new(Rect::new(0, 0, 0, 0), "Sample choices", LIVE);
        live.select(Some(0));
        live.set_option_enabled(2, false);
        Self { states: Vec::new(), live, report: String::new() }
    }
    fn report_event(&mut self, event: RadioEvent, how: &str) -> bool {
        let RadioEvent::Selected(i) = event else { return false };
        self.report = format!("Chose \u{201c}{}\u{201d} ({how})", LIVE[i]);
        true
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Radio buttons"
    }
    fn about(&self) -> &'static str {
        "One choice out of a few. The group is one stop for Tab, and the arrows move the choice."
    }
    fn lay(&mut self, l: &mut Layout) {
        l.states();
        self.states.clear();
        // In each sample the first option is chosen, and both are in the state it names.
        for (state, caption) in ["Normal", "Hover on", "Hover off", "Pressed on", "Pressed off", "Focused", "Disabled"].into_iter().enumerate() {
            let mut g = RadioGroup::new(Rect::new(0, 0, 0, 0), caption, ["Chosen", "Not chosen"]);
            g.set_rect(l.cell(caption, 108, g.height(l.theme)));
            g.select(Some(0));
            match state {
                1 => { g.update(&hover(g.option_rect(0))); }
                2 => { g.update(&hover(g.option_rect(1))); }
                3 => { g.update(&press(g.option_rect(0))); }
                4 => { g.update(&press(g.option_rect(1))); }
                5 => g.set_focused(true),
                6 => g.set_enabled(false),
                _ => {}
            }
            self.states.push((caption, g));
        }
        let mut long = RadioGroup::new(Rect::new(0, 0, 0, 0), "Long text", ["Ask before replacing a sample file", "Keep both"]);
        long.set_rect(l.cell("Long text in 132", 132, long.height(l.theme)));
        self.states.push(("Long text in 132", long));
        let area = l.try_it(self.live.height(l.theme));
        self.live.set_rect(Rect::new(area.x, area.y, 200.min(area.w), area.h));
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, g) in &self.states {
            g.draw(fb, theme);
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
        self.report_event(event, "pointer");
        let inside = self.live.rect().contains(input.mouse_x, input.mouse_y);
        Reply { redraw: self.live.last_update_redraw(), pressed: (input.mouse_pressed && inside).then_some(0) }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let event = self.live.key(key);
        self.report_event(event, "keyboard")
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, g)| (*c, g)), parent, clip, theme);
        out.extend(page::nodes_of([("Try it", &self.live)], parent, clip, theme));
        out
    }
}
