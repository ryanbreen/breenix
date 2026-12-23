//! Progress bar: libbui::widget::progress.
use libbui::tree::Node;
use libbui::theme::Hue;
use libbui::widget::button::Button;
use libbui::widget::group;
use libbui::widget::progress::{Progress, ProgressBar, ProgressEvent};
use libbui::{InputState, Key, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, Layout, Reply};

/// The live copy's items, one per Advance.
const ITEMS: u32 = 12;

pub struct Page {
    states: Vec<(&'static str, ProgressBar)>,
    live: ProgressBar,
    advance: Button,
    reset: Button,
    done: u32,
    report: String,
}

/// A sample bar `w` wide in a cell, with the height its lines need.
fn sample(l: &mut Layout, caption: &'static str, w: i32, bar: ProgressBar) -> (&'static str, ProgressBar) {
    let mut bar = bar;
    bar.set_rect(Rect::new(0, 0, w, 0));
    let h = bar.height();
    bar.set_rect(l.cell(caption, w, h));
    (caption, bar)
}

fn bar(progress: Progress) -> ProgressBar {
    let mut b = ProgressBar::new(Rect::new(0, 0, 0, 0));
    b.set(progress);
    b
}

impl Page {
    pub fn new() -> Self {
        let mut page = Self {
            states: Vec::new(),
            live: ProgressBar::new(Rect::new(0, 0, 0, 0)).title("Copying 12 items to \u{201c}Documents\u{201d}").cancellable(true),
            advance: Button::new(Rect::new(0, 0, 0, 0), b"Advance"),
            reset: Button::new(Rect::new(0, 0, 0, 0), b"Reset"),
            done: 0,
            report: String::new(),
        };
        page.show();
        page
    }
    fn show(&mut self) {
        self.live.set(Progress::Fraction(self.done as f32 / ITEMS as f32));
        self.live.set_detail(Some(format!("{} of {ITEMS} items", self.done)));
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Progress bars"
    }
    fn about(&self) -> &'static str {
        "How much of a task is done, with an optional title, detail line, and Cancel."
    }
    fn lay(&mut self, l: &mut Layout) {
        let w = 240.min(l.inner_width());
        let hue = |hue| group::hue(l.theme, hue);
        let segments = bar(Progress::Segments(vec![(0.55, hue(Hue::Green)), (0.15, hue(Hue::Red)), (0.05, hue(Hue::Blue))]));
        l.states();
        let mut unknown = bar(Progress::Unknown);
        for _ in 0..5 {
            unknown.step();
        }

        let mut titled = bar(Progress::Fraction(0.6)).title("Preparing").detail("3 of 5 folders");
        titled.set(Progress::Fraction(0.6));
        let mut focused = bar(Progress::Fraction(0.3)).cancellable(true);
        focused.set_focused(true);
        let mut cancelled = bar(Progress::Fraction(0.3)).cancellable(true);
        cancelled.set_focused(true);
        cancelled.key(&KeyInput::new(Key::Space));
        let mut disabled = bar(Progress::Fraction(0.5)).title("Paused").detail("Waiting for the disk");
        disabled.set_enabled(false);
        self.states = vec![
            sample(l, "Empty", w, bar(Progress::Fraction(0.0))),
            sample(l, "Partly done", w, bar(Progress::Fraction(0.42))),
            sample(l, "Done", w, bar(Progress::Fraction(1.0))),
            sample(l, "Unknown total, after 5 steps", w, unknown),
            sample(l, "Segments", w, segments),
            sample(l, "Title and detail", w, titled),
            sample(l, "With Cancel", w, bar(Progress::Fraction(0.3)).cancellable(true)),
            sample(l, "Cancel focused", w, focused),
            sample(l, "After Cancel", w, cancelled),
            sample(l, "Disabled", w, disabled),
        ];
        let h = l.theme.control_height;
        let gap = 12;
        self.live.set_rect(Rect::new(0, 0, 420.min(l.inner_width()), 0));
        let bar_h = self.live.height();
        // The two buttons side by side, or one above the other where the column is narrow.
        let across = l.inner_width() >= 2 * 100 + gap;
        let buttons_h = if across { h } else { 2 * h + gap };
        let area = l.try_it(bar_h + gap + buttons_h);
        self.live.set_rect(Rect::new(area.x, area.y, 420.min(area.w), bar_h));
        let y = area.y + bar_h + gap;
        self.advance.rect = Rect::new(area.x, y, 100.min(area.w), h);
        self.reset.rect = if across { Rect::new(area.x + 100 + gap, y, 100, h) } else { Rect::new(area.x, y + h + gap, 100.min(area.w), h) };
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, b) in &self.states {
            b.draw(fb, theme);
        }
        self.live.draw(fb, theme);
        self.advance.draw(fb, theme);
        self.reset.draw(fb, theme);
    }
    fn stops(&self) -> usize {
        3
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.live.set_focused(stop == Some(0));
        self.advance.set_focused(stop == Some(1));
        self.reset.set_focused(stop == Some(2));
        match stop? {
            0 => Some(self.live.rect()),
            1 => Some(self.advance.rect),
            _ => Some(self.reset.rect),
        }
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply { redraw: true, pressed: None };
        if input.mouse_pressed {
            let at = |r: Rect| r.contains(input.mouse_x, input.mouse_y);
            reply.pressed = [self.live.cancel_rect(), self.advance.rect, self.reset.rect].into_iter().position(at);
        }
        if self.live.update(input) == ProgressEvent::Cancel {
            self.report = format!("Cancelled after {} of {ITEMS}", self.done);
        }
        if self.advance.update(input) == WidgetEvent::Clicked {
            self.step("Clicked Advance");
        }
        if self.reset.update(input) == WidgetEvent::Clicked {
            self.restart("Clicked Reset");
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if self.live.key(key) == ProgressEvent::Cancel {
            self.report = format!("Cancelled from the keyboard after {} of {ITEMS}", self.done);
            return true;
        }
        if self.advance.key(key) == WidgetEvent::Clicked {
            self.step("Advance from the keyboard");
            return true;
        }
        if self.reset.key(key) == WidgetEvent::Clicked {
            self.restart("Reset from the keyboard");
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
        out.extend(page::nodes_of([("Try advance", &self.advance), ("Try reset", &self.reset)], parent, clip, theme));
        out
    }
}

impl Page {
    fn step(&mut self, how: &str) {
        if self.live.is_cancelled() {
            self.report = format!("{how}: cancelled, so nothing moves until Reset");
            return;
        }
        self.done = (self.done + 1).min(ITEMS);
        self.show();
        self.report = format!("{how}: {} of {ITEMS}", self.done);
    }
    fn restart(&mut self, how: &str) {
        self.done = 0;
        self.live.reset();
        self.show();
        self.report = format!("{how}: Cancel is live again");
    }
}
