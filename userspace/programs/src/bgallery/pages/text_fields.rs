//! Text field: libbui::widget::text_field.
use libbui::tree::Node;
use libbui::widget::text_field::{TextEvent, TextField};
use libbui::{InputState, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, press, Layout, Reply};

const SAMPLE: &str = "Sample text";
/// The live copies: one for text, and one for a password.
const LIVE: [&str; 2] = ["Name", "Password"];

pub struct Page {
    states: Vec<(&'static str, TextField)>,
    live: [TextField; 2],
    report: String,
}

fn blank(r: Rect) -> TextField {
    TextField::new(r, 64)
}
fn field(r: Rect, text: &str) -> TextField {
    let mut f = blank(r);
    f.insert_str(text);
    f
}
fn focused(mut f: TextField) -> TextField {
    f.set_focused(true);
    f
}

impl Page {
    pub fn new() -> Self {
        let live = |i: usize, hint| blank(Rect::new(0, 0, 0, 0)).name(LIVE[i]).placeholder(hint);
        Self { states: Vec::new(), live: [live(0, "Type here"), live(1, "Password").secret()], report: String::new() }
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Text fields"
    }
    fn about(&self) -> &'static str {
        "One line of editable text: selecting, the clipboard, undo, and passwords."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (w, h) = (160, l.theme.control_height);
        l.states();
        let mut states = vec![
            ("Empty", blank(l.cell("Empty", w, h))),
            ("Placeholder", blank(l.cell("Placeholder", w, h)).placeholder("Sample hint")),
            ("Normal", field(l.cell("Normal", w, h), SAMPLE)),
        ];
        let mut pressed = field(l.cell("Pressed", w, h), SAMPLE);
        pressed.update(&press(pressed.rect));
        states.push(("Pressed", pressed));
        states.push(("Focused", focused(field(l.cell("Focused", w, h), SAMPLE))));
        states.push(("Focused, empty", focused(blank(l.cell("Focused, empty", w, h)).placeholder("Sample hint"))));
        let mut selected = focused(field(l.cell("Focused, selection", w, h), SAMPLE));
        selected.select(7, 11);
        states.push(("Focused, selection", selected));
        for (caption, active) in [("Error", false), ("Error, focused", true)] {
            let mut wrong = field(l.cell(caption, w, h), "sample@");
            wrong.set_error(true);
            wrong.set_focused(active);
            states.push((caption, wrong));
        }
        let secret = |r| {
            let mut f = blank(r).secret();
            f.insert_str("sample text");
            f
        };
        states.push(("Secret", secret(l.cell("Secret", w, h))));
        states.push(("Secret, focused", focused(secret(l.cell("Secret, focused", w, h)))));
        let mut disabled = field(l.cell("Disabled", w, h), SAMPLE);
        disabled.set_enabled(false);
        states.push(("Disabled", disabled));
        let mut long = field(l.cell("Long text in 160", w, h), "A much longer sample sentence than the field can show");
        long.select(0, 0);
        states.push(("Long text in 160", long));
        states.push(("Long, at its end", focused(field(l.cell("Long, at its end", w, h), "A much longer sample sentence than the field can show"))));
        let mut small = field(l.cell("Very small", 48, 14), SAMPLE);
        small.select(0, 0);
        states.push(("Very small", small));
        let large = blank(Rect::new(0, 0, 300, 40)).text_size(l.theme.text.heading);
        let mut large = focused(large);
        large.set_rect(l.cell("Large", 300, 40));
        large.insert_str(SAMPLE);
        states.push(("Large", large));
        self.states = states;
        let gap = 12;
        let area = l.try_it(2 * h + gap);
        for (i, f) in self.live.iter_mut().enumerate() {
            f.set_rect(Rect::new(area.x, area.y + i as i32 * (h + gap), 300.min(area.w), h));
            f.set_theme(l.theme);
        }
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, f) in &self.states {
            f.draw(fb, theme);
        }
        for f in &self.live {
            f.draw(fb, theme);
        }
    }
    fn stops(&self) -> usize {
        self.live.len()
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        for (i, f) in self.live.iter_mut().enumerate() {
            f.set_focused(stop == Some(i));
        }
        stop.map(|i| self.live[i].rect)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        for (i, f) in self.live.iter_mut().enumerate() {
            f.update(input);
            reply.redraw |= f.last_update_redraw();
            if input.mouse_pressed && f.is_focused() {
                reply.pressed = Some(i);
            }
        }
        reply
    }
    fn key(&mut self, key: &libbui::KeyInput<'_>) -> bool {
        let Some(i) = self.live.iter().position(TextField::is_focused) else { return false };
        let f = &mut self.live[i];
        let event = f.key(key);
        // What is in the password field stays there: only its length is shown.
        let holds = if f.secret_bytes().is_some() { format!("{} characters", f.len()) } else { format!("\u{201c}{}\u{201d}", f.text()) };
        self.report = match event {
            TextEvent::None => return f.last_update_redraw(),
            TextEvent::Changed => format!("{} changed: {holds}", LIVE[i]),
            TextEvent::Submitted => format!("{} submitted: {holds}", LIVE[i]),
        };
        true
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        out.extend(page::nodes_of(LIVE.into_iter().zip(&self.live), parent, clip, theme));
        out
    }
}
