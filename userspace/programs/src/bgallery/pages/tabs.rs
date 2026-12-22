//! Tabs: libbui::widget::tab_bar.
use libbui::tree::Node;
use libbui::widget::tab_bar::TabBar;
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, hover_at, Layout, Reply};

const THREE: [&[u8]; 3] = [b"First", b"Second", b"Third"];
const LIVE: [&[u8]; 4] = [b"Sample tab 1", b"Sample tab 2", b"Sample tab 3", b"Sample tab 4"];

pub struct Page {
    states: Vec<(&'static str, TabBar)>,
    live: TabBar,
    body: Rect,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let live = TabBar::new(Rect::new(0, 0, 0, 0), LIVE.to_vec(), libbui::Theme::active());
        Self { states: Vec::new(), live, body: Rect::new(0, 0, 0, 0), report: String::new() }
    }
}

/// The middle of tab `i` of `n` equal tabs across `r`.
fn over(r: Rect, i: i32, n: i32) -> InputState {
    hover_at(r.x + r.w * (2 * i + 1) / (2 * n), r.y + r.h / 2)
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Tabs"
    }
    fn about(&self) -> &'static str {
        "A row of tabs that chooses which page of a view shows."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        let (w, h) = (280, 28);
        let bar = |r: Rect, labels: &[&'static [u8]]| {
            let mut b = TabBar::new(r, labels.to_vec(), t);
            b.layout(t);
            b
        };
        l.states();
        let normal = bar(l.cell("Normal", w, h), &THREE);
        let mut hovered = bar(l.cell("Hover on Second", w, h), &THREE);
        hovered.update(&over(hovered.rect(), 1, 3));
        let mut selected = bar(l.cell("Third selected", w, h), &THREE);
        selected.set_selected(2);
        let mut focused = bar(l.cell("Focused", w, h), &THREE);
        focused.set_focused(true);
        let mut disabled = bar(l.cell("Disabled", w, h), &THREE);
        disabled.set_enabled(false);
        let pills = bar(l.cell("Pills", w, h), &THREE).with_pills();
        let mut pills_hover = bar(l.cell("Pills, hover on Third", w, t.strip.height), &THREE).with_pills();
        let pill = ((w - 2 * t.strip.margin) / 3).min(t.strip.width);
        pills_hover.update(&hover_at(pills_hover.rect().x + t.strip.margin + 5 * pill / 2, pills_hover.rect().y + 8));
        let many: Vec<&'static [u8]> = vec![b"Overview", b"Details", b"History", b"Sharing", b"Settings", b"Advanced"];
        let overflow = bar(l.cell("Long labels in 280", w, h), &many);
        let mut scrolled = bar(l.cell("Long labels, scrolled by 2", w, h), &many);
        scrolled.scroll_by(2);
        let small = bar(l.cell("Very small", 90, 16), &THREE);
        let large = bar(l.cell("Large", 520, 44), &THREE);
        self.states = vec![
            ("Normal", normal),
            ("Hover on Second", hovered),
            ("Third selected", selected),
            ("Focused", focused),
            ("Disabled", disabled),
            ("Pills", pills),
            ("Pills, hover on Third", pills_hover),
            ("Long labels in 280", overflow),
            ("Long labels, scrolled by 2", scrolled),
            ("Very small", small),
            ("Large", large),
        ];
        let area = l.try_it(h + 64);
        self.live.set_rect(Rect::new(area.x, area.y, 480, h));
        self.live.layout(t);
        self.body = Rect::new(area.x, area.y + h, 480, 64);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, b) in &self.states {
            b.draw(fb, theme);
        }
        self.live.draw(fb, theme);
        let b = self.body;
        page::fill(fb, Rect::new(b.x, b.y, b.w, 1), theme.border);
        let text = format!("Contents of sample tab {}", self.live.selected() + 1);
        libbui::text::draw_text_at(fb, text.as_bytes(), b.x + 12, b.y + 24, theme.text.body, theme.text_secondary, theme);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.live.set_focused(stop == Some(0));
        stop.map(|_| self.live.rect())
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        if let WidgetEvent::ValueChanged(i) = self.live.update(input) {
            self.report = format!("Selected \u{201c}{}\u{201d}", String::from_utf8_lossy(LIVE[i as usize]));
        }
        reply.redraw = self.live.last_update_redraw();
        if input.mouse_pressed && self.live.rect().contains(input.mouse_x, input.mouse_y) {
            reply.pressed = Some(0);
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if matches!(key.key, Key::Left | Key::Right) {
            let name = if key.key == Key::Left { "Left" } else { "Right" };
            self.report = format!("{name}: no response, because TabBar takes no keys");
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
