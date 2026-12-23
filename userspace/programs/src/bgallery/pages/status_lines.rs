//! Status line: libbui::widget::status_line.
use libbui::text::Align;
use libbui::tree::Node;
use libbui::widget::button::Button;
use libbui::widget::status_line::{StatusKind, StatusLine};
use libbui::{InputState, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, Layout, Reply};

/// What each live button shows.
const MESSAGES: [(&[u8], Option<StatusKind>, &str); 4] = [
    (b"Note", Some(StatusKind::Note), "The sample folder is empty"),
    (b"Success", Some(StatusKind::Success), "Sample file saved"),
    (b"Error", Some(StatusKind::Error), "Couldn\u{2019}t save the sample file: no space left on device"),
    (b"Clear", None, ""),
];
const BUTTON_W: i32 = 88;
const REST: &str = "No message yet";

pub struct Page {
    states: Vec<(&'static str, StatusLine)>,
    live: StatusLine,
    buttons: [Button; 4],
    now_ms: u64,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let none = Rect::new(0, 0, 0, 0);
        let mut live = StatusLine::new(none);
        live.set_rest(REST);
        Self { states: Vec::new(), live, buttons: MESSAGES.map(|(name, ..)| Button::new(none, name)), now_ms: 0, report: String::new() }
    }
    fn choose(&mut self, i: usize) {
        let (_, kind, text) = MESSAGES[i];
        self.report = match kind {
            Some(StatusKind::Error) => "Stays until another message or Clear".into(),
            Some(_) => "Ends after five seconds".into(),
            None => "Back to the resting line".into(),
        };
        match kind {
            Some(kind) => self.live.show(kind, text, self.now_ms),
            None => self.live.clear(),
        }
    }
}

fn line(kind: Option<StatusKind>, text: &str) -> StatusLine {
    let mut line = StatusLine::new(Rect::new(0, 0, 0, 0));
    match kind {
        Some(kind) => line.show(kind, text, 0),
        None => line.set_rest(text),
    }
    line
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Status lines"
    }
    fn about(&self) -> &'static str {
        "How the last thing went. A note or a success ends on its own, and an error stays."
    }
    fn lay(&mut self, l: &mut Layout) {
        let (h, w) = (StatusLine::height(l.theme), 230.min(l.inner_width()));
        l.states();
        let long = MESSAGES[2].2;
        self.states = [
            ("Resting", w, line(None, "3 sample files")),
            ("Note", w, line(Some(StatusKind::Note), "The sample folder is empty")),
            ("Success", w, line(Some(StatusKind::Success), "Sample file saved")),
            ("Error", w, line(Some(StatusKind::Error), "No sample file here")),
            ("Centered", w, line(Some(StatusKind::Success), "Sample file saved").aligned(Align::Center)),
            ("Longer than its box", w, line(Some(StatusKind::Error), long)),
        ]
        .into_iter()
        .map(|(caption, w, mut line)| {
            line.set_rect(l.cell(caption, w, h));
            (caption, line)
        })
        .collect();
        let (gap, control) = (l.theme.space.m, l.theme.control_height);
        let across = ((l.inner_width() + gap) / (BUTTON_W + gap)).clamp(1, 4);
        let rows = (4 + across - 1) / across;
        let area = l.try_it(rows * (control + gap) + gap + h);
        for (i, b) in (0..).zip(&mut self.buttons) {
            b.rect = Rect::new(area.x + i % across * (BUTTON_W + gap), area.y + i / across * (control + gap), BUTTON_W, control);
        }
        self.live.set_rect(Rect::new(area.x, area.bottom() - h, area.w, h));
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, line) in &self.states {
            line.draw(fb, theme);
        }
        for b in &self.buttons {
            b.draw(fb, theme);
        }
        self.live.draw(fb, theme);
    }
    fn stops(&self) -> usize {
        self.buttons.len()
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        for (i, b) in self.buttons.iter_mut().enumerate() {
            b.set_focused(stop == Some(i));
        }
        stop.map(|i| self.buttons[i].rect)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        self.now_ms = input.time_ms;
        let mut reply = Reply::default();
        for i in 0..self.buttons.len() {
            let b = &mut self.buttons[i];
            let clicked = b.update(input) == WidgetEvent::Clicked;
            reply.redraw |= b.last_update_redraw() || clicked;
            if input.mouse_pressed && b.rect.contains(input.mouse_x, input.mouse_y) {
                reply.pressed = Some(i);
            }
            if clicked {
                self.choose(i);
            }
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let Some(i) = (0..self.buttons.len()).find(|&i| self.buttons[i].key(key) == WidgetEvent::Clicked) else { return false };
        self.choose(i);
        true
    }
    fn set_time(&mut self, time_ms: u64) {
        self.now_ms = time_ms;
    }
    fn wake(&mut self) -> Option<u64> {
        self.live.wake()
    }
    fn tick(&mut self, now_ms: u64) -> bool {
        self.live.tick(now_ms)
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        let names = ["Try note", "Try success", "Try error", "Try clear"];
        out.extend(page::nodes_of(names.into_iter().zip(&self.buttons), parent, clip, theme));
        out.extend(page::nodes_of([("Try it", &self.live)], parent, clip, theme));
        out
    }
}
