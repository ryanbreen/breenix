//! Text field: libbui::widget::text_field.
use libbui::tree::Node;
use libbui::widget::text_field::TextField;
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, hover, press, Layout, Reply};

const SAMPLE: &str = "Sample text";

pub struct Page {
    states: Vec<(&'static str, TextField)>,
    live: TextField,
    report: String,
}

fn field(r: Rect, text: &str) -> TextField {
    let mut f = TextField::new(r, 64);
    f.insert_str(text);
    f
}

impl Page {
    pub fn new() -> Self {
        Self { states: Vec::new(), live: TextField::new(Rect::new(0, 0, 0, 0), 64), report: String::new() }
    }
    fn after(&mut self, before: &str, key: Option<Key>) -> bool {
        let now = self.live.text();
        if now != before {
            self.report = format!("Text \u{201c}{now}\u{201d} ({} characters)", now.chars().count());
            return true;
        }
        if key == Some(Key::Enter) {
            self.report = "Return: no response, because TextField reports no submit".into();
            return true;
        }
        self.live.last_update_redraw()
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Text fields"
    }
    fn about(&self) -> &'static str {
        "One line of editable text, with a caret and a selection."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (w, h) = (160, l.theme.control_height);
        l.states();
        let empty = field(l.cell("Empty", w, h), "");
        let normal = field(l.cell("Normal", w, h), SAMPLE);
        let mut hovered = field(l.cell("Hover", w, h), SAMPLE);
        hovered.update(&hover(hovered.rect));
        let mut pressed = field(l.cell("Pressed", w, h), SAMPLE);
        pressed.update(&press(pressed.rect));
        let mut focused = field(l.cell("Focused", w, h), SAMPLE);
        focused.set_focused(true);
        let mut selected = field(l.cell("Focused, selection", w, h), SAMPLE);
        selected.set_focused(true);
        let mut shift_left = KeyInput::new(Key::Left);
        shift_left.shift = true;
        for _ in 0..4 {
            selected.key(&shift_left);
        }
        let mut disabled = field(l.cell("Disabled", w, h), SAMPLE);
        disabled.set_enabled(false);
        let long = field(l.cell("Long text in 160", w, h), "A much longer sample sentence than the field can show");
        let small = field(l.cell("Very small", 48, 14), SAMPLE);
        let large = field(l.cell("Large", 300, 40), SAMPLE);
        self.states = vec![
            ("Empty", empty),
            ("Normal", normal),
            ("Hover", hovered),
            ("Pressed", pressed),
            ("Focused", focused),
            ("Focused, selection", selected),
            ("Disabled", disabled),
            ("Long text in 160", long),
            ("Very small", small),
            ("Large", large),
        ];
        let area = l.try_it(h);
        self.live.rect = Rect::new(area.x, area.y, 300.min(area.w), h);
        self.live.set_theme(l.theme);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, f) in &self.states {
            f.draw(fb, theme);
        }
        // TextField has no placeholder, so the empty live field is blank.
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
        let before = self.live.is_focused();
        self.live.update(input);
        let mut reply = Reply { redraw: self.live.last_update_redraw(), pressed: None };
        if input.mouse_pressed && self.live.is_focused() {
            reply.pressed = Some(0);
        }
        reply.redraw |= before != self.live.is_focused();
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let before = self.live.text().to_string();
        self.live.key(key);
        self.after(&before, Some(key.key))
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
