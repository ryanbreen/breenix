//! Button: libbui::widget::button.
use libbui::tree::Node;
use libbui::widget::button::Button;
use libbui::{InputState, Key, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, hover, press, Layout, Reply};

const LIVE: [&[u8]; 3] = [b"Sample action", b"Another action", b"Unavailable"];
/// The narrowest a live button gets side by side with the others, so its label still shows.
const MIN_ACROSS: i32 = 112;

pub struct Page {
    states: Vec<(&'static str, Button)>,
    live: Vec<Button>,
    clicks: [u32; 2],
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let mut live: Vec<Button> = LIVE.iter().map(|l| Button::new(Rect::new(0, 0, 0, 0), *l)).collect();
        live[2].set_enabled(false);
        Self { states: Vec::new(), live, clicks: [0; 2], report: String::new() }
    }
    /// Live button `i` acted, by the pointer or the keyboard.
    fn clicked(&mut self, i: usize, how: &str) {
        self.clicks[i] += 1;
        let times = if self.clicks[i] == 1 { "once".into() } else { format!("{} times", self.clicks[i]) };
        self.report = format!("{how} \u{201c}{}\u{201d} ({times})", String::from_utf8_lossy(LIVE[i]));
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Buttons"
    }
    fn about(&self) -> &'static str {
        "Push buttons that act when the pointer is released over them."
    }
    fn lay(&mut self, l: &mut Layout) {
        let h = l.theme.control_height;
        l.states();
        let normal = Button::new(l.cell("Normal", 96, h), b"Button");
        let mut hovered = Button::new(l.cell("Hover", 96, h), b"Button");
        hovered.update(&hover(hovered.rect));
        let mut pressed = Button::new(l.cell("Pressed", 96, h), b"Button");
        pressed.update(&press(pressed.rect));
        let mut focused = Button::new(l.cell("Focused", 96, h), b"Button");
        focused.set_focused(true);
        let mut disabled = Button::new(l.cell("Disabled", 96, h), b"Button");
        disabled.set_enabled(false);
        let long = Button::new(l.roomy("Long text in 96", 240, 96, h), b"A much longer sample label");
        let small = Button::new(l.cell("Very small", 40, 16), b"OK");
        let large = Button::new(l.cell("Large", 200, 44), b"Large button");
        self.states = vec![
            ("Normal", normal),
            ("Hover", hovered),
            ("Pressed", pressed),
            ("Focused", focused),
            ("Disabled", disabled),
            ("Long text in 96", long),
            ("Very small", small),
            ("Large", large),
        ];
        // Three across, or one to a row where three would cut their labels short.
        let gap = 12;
        let room = l.inner_width();
        let across = (room - 2 * gap) / 3 >= MIN_ACROSS;
        let rows = if across { 1 } else { self.live.len() as i32 };
        let area = l.try_it(rows * h + (rows - 1) * gap);
        let w = if across { 136.min((area.w - 2 * gap) / 3) } else { 136.min(area.w) };
        for (i, b) in self.live.iter_mut().enumerate() {
            let i = i as i32;
            b.rect = if across {
                Rect::new(area.x + i * (w + gap), area.y, w, h)
            } else {
                Rect::new(area.x, area.y + i * (h + gap), w, h)
            };
        }
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, b) in &self.states {
            b.draw(fb, theme);
        }
        for b in &self.live {
            b.draw(fb, theme);
        }
    }
    fn stops(&self) -> usize {
        2
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        for (i, b) in self.live.iter_mut().enumerate() {
            b.set_focused(stop == Some(i));
        }
        stop.map(|i| self.live[i].rect)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        for i in 0..self.live.len() {
            let b = &mut self.live[i];
            let clicked = b.update(input) == WidgetEvent::Clicked;
            reply.redraw |= b.last_update_redraw();
            if input.mouse_pressed && i < 2 && b.rect.contains(input.mouse_x, input.mouse_y) {
                reply.pressed = Some(i);
            }
            if clicked {
                self.clicked(i, "Clicked");
                reply.redraw = true;
            }
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let pressed = (0..self.live.len()).find(|&i| self.live[i].key(key) == WidgetEvent::Clicked);
        let Some(i) = pressed else { return false };
        self.clicked(i, if key.key == Key::Space { "Space on" } else { "Return on" });
        true
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        let live = ["Try sample action", "Try another action", "Try unavailable"];
        out.extend(page::nodes_of(live.iter().copied().zip(self.live.iter()), parent, clip, theme));
        out
    }
}
