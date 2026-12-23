//! Popover: libbui::widget::popover.
use libbui::text::{self, Align};
use libbui::tree::Node;
use libbui::widget::button::Button;
use libbui::widget::checkbox::Checkbox;
use libbui::widget::popover::{Popover, PopoverEvent, Side};
use libbui::{InputState, Key, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::surface::Surface;

use crate::page::{self, Layout, Reply};

const OPTIONS: [&str; 3] = ["Show grid", "Snap to grid", "Show rulers"];

/// A room, the control in it, and the popover that control opened.
struct Sample {
    caption: &'static str,
    room: Rect,
    control: Button,
    popover: Popover,
}

pub struct Page {
    states: Vec<Sample>,
    button: Button,
    options: [Checkbox; 3],
    /// The live copy's room: the part of the page the window shows.
    shown: Rect,
    live: Option<Popover>,
    /// The option the keyboard is on while the popover is open.
    at: usize,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let empty = Rect::new(0, 0, 0, 0);
        Self {
            states: Vec::new(),
            button: Button::new(empty, "View options"),
            options: OPTIONS.map(|o| Checkbox::new(empty, o)),
            shown: empty,
            live: None,
            at: 0,
            report: String::new(),
        }
    }
    fn open(&mut self, theme: &Theme) {
        let (pad, row) = (theme.group.pad, theme.control_height);
        let size = (160, 3 * row + 2 * pad);
        let popover = Popover::open("View options", self.button.rect, Side::Right, size, self.shown, theme);
        let r = popover.rect();
        for (i, o) in self.options.iter_mut().enumerate() {
            o.rect = Rect::new(r.x + pad, r.y + pad + i as i32 * row, r.w - 2 * pad, row);
        }
        self.live = Some(popover);
        self.report = "Opened".into();
    }
    fn closed(&mut self, report: &str) {
        self.live = None;
        self.show_focus(None);
        self.report = report.into();
    }
    fn show_focus(&mut self, option: Option<usize>) {
        for (i, o) in self.options.iter_mut().enumerate() {
            o.set_focused(option == Some(i));
        }
    }
    fn toggled(&mut self, i: usize, on: bool) {
        self.report = format!("{} {}", OPTIONS[i], if on { "on" } else { "off" });
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Popovers"
    }
    fn about(&self) -> &'static str {
        "A panel of controls beside the button that opened it. A press outside only closes it."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        // The control moved: a popover left open would point at where it was.
        self.live = None;
        self.show_focus(None);
        l.states();
        self.states.clear();
        let (w, h, bw, bh) = (200, 130, 56, t.control_height);
        for (caption, side, x, y) in [
            ("Below its control", Side::Below, 72, 14),
            ("Above its control", Side::Above, 72, 92),
            ("Right of its control", Side::Right, 12, 53),
            ("Left of its control", Side::Left, 132, 53),
            ("No room below, so above", Side::Below, 72, 92),
            ("Moved to stay inside", Side::Below, 140, 14),
        ] {
            let room = l.cell(caption, w, h);
            let control = Button::new(Rect::new(room.x + x, room.y + y, bw, bh), "Show");
            let popover = Popover::open("Sample", control.rect, side, (96, 48), room, t);
            self.states.push(Sample { caption, room, control, popover });
        }
        let area = l.try_it(3 * t.control_height + 2 * t.group.pad);
        let width = self.button.preferred_width(t);
        self.button.rect = Rect::new(area.x, area.y + (area.h - bh) / 2, width, bh);
        self.shown = l.view();
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for s in &self.states {
            page::round(fb, s.room, theme.radius, theme.border);
            page::round(fb, s.room.inset(theme.border_width), (theme.radius - theme.border_width).max(0), theme.panel_bg);
            s.control.draw(fb, theme);
            s.popover.draw(fb, theme);
            text::draw_in(fb, "Contents", &s.popover.rect(), Align::Center, theme.text.body, theme.text_secondary, theme);
        }
        self.button.draw(fb, theme);
        if let Some(p) = &self.live {
            p.draw(fb, theme);
            for o in &self.options {
                o.draw(fb, theme);
            }
        }
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.button.set_focused(stop.is_some());
        if stop.is_none() {
            self.live = None;
        }
        stop.map(|_| self.button.rect)
    }
    fn holds_pointer(&self) -> bool {
        self.live.is_some()
    }
    fn takes_tab(&self) -> bool {
        self.live.is_some()
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        if let Some(p) = &mut self.live {
            if p.update(input) == PopoverEvent::Closed {
                self.closed("Closed by a press outside it; that press went no further");
                return Reply { redraw: true, pressed: None };
            }
            let mut reply = Reply::default();
            for i in 0..self.options.len() {
                let event = self.options[i].update(input);
                reply.redraw |= self.options[i].last_update_redraw();
                if let WidgetEvent::Toggled(on) = event {
                    self.toggled(i, on);
                }
            }
            return reply;
        }
        let clicked = self.button.update(input) == WidgetEvent::Clicked;
        let mut redraw = self.button.last_update_redraw();
        if clicked {
            self.open(Theme::active());
            redraw = true;
        }
        let pressed = (input.mouse_pressed && self.button.rect.contains(input.mouse_x, input.mouse_y)).then_some(0);
        Reply { redraw, pressed }
    }
    fn secondary(&mut self, x: i32, y: i32) -> Reply {
        let closes = self.live.as_ref().is_some_and(|p| !p.rect().contains(x, y));
        if closes {
            self.closed("Closed by a press outside it; that press went no further");
        }
        Reply { redraw: closes, pressed: None }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let Some(p) = &mut self.live else {
            if self.button.key(key) != WidgetEvent::Clicked {
                return false;
            }
            self.open(Theme::active());
            self.at = 0;
            self.show_focus(Some(0));
            return true;
        };
        if p.key(key) == PopoverEvent::Closed {
            self.closed("Closed with Escape");
            return true;
        }
        let last = self.options.len() - 1;
        let next = match key.key {
            Key::Tab if key.shift => self.at.checked_sub(1).unwrap_or(last),
            Key::Tab => if self.at == last { 0 } else { self.at + 1 },
            _ => {
                let WidgetEvent::Toggled(on) = self.options[self.at].key(key) else { return false };
                self.toggled(self.at, on);
                return true;
            }
        };
        self.at = next;
        self.show_focus(Some(next));
        true
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = Vec::new();
        for s in &self.states {
            out.extend(page::nodes_of([(s.caption, &s.control)], parent, clip, theme));
            let key = page::key(parent, s.caption);
            out.extend(page::nodes_of([("popover", &s.popover)], &key, clip, theme));
        }
        out.extend(page::nodes_of([("Try it", &self.button)], parent, clip, theme));
        if let Some(p) = &self.live {
            let key = page::key(parent, "Try it");
            out.extend(page::nodes_of([("popover", p)], &key, clip, theme));
            let options = OPTIONS.into_iter().zip(self.options.iter());
            out.extend(page::nodes_of(options, &format!("{key}/popover"), clip, theme));
        }
        out
    }
}
