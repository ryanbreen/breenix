//! Icon buttons and tooltips: libbui::widget::icon_button and libbui::widget::tooltip.
use libbui::shortcut::Shortcut;
use libbui::tree::Node;
use libbui::widget::file_browser::icons::{self, Icon, Palette};
use libbui::widget::icon_button::{Drawing, IconButton};
use libbui::widget::tooltip::{Hint, Tooltip};
use libbui::{InputState, Key, KeyInput, Rect, Theme, WidgetEvent};
use libgfx::color::Color;
use libgfx::surface::Surface;

use crate::page::{self, hover, press, Layout, Reply};

const SIDE: i32 = 28;

fn glyph(fb: &mut Surface, icon: Icon, r: Rect, ink: Color) {
    let palette = Palette { mark: ink, place: ink, ..Palette::of(Theme::active()) };
    icons::draw(fb, icon, r.x, r.y, r.w, &palette);
}

/// The live row, of which the last is disabled.
fn live() -> [IconButton; 5] {
    let icons: [(&str, u8, Drawing); 5] = [
        ("Go back", b'[', |fb, r, ink| glyph(fb, Icon::Back, r, ink)),
        ("Go forward", b']', |fb, r, ink| glyph(fb, Icon::Forward, r, ink)),
        ("New folder", b'n', |fb, r, ink| glyph(fb, Icon::NewFolder, r, ink)),
        ("Show information", b'i', |fb, r, ink| glyph(fb, Icon::Info, r, ink)),
        ("Move to Trash", 0, |fb, r, ink| glyph(fb, Icon::Trash, r, ink)),
    ];
    let mut out = icons.map(|(name, key, icon)| {
        let shortcut = if key == 0 { Shortcut::NONE } else { Shortcut::cmd(key) };
        IconButton::new(Rect::new(0, 0, 0, 0), name, icon).shortcut(shortcut)
    });
    out[4].set_enabled(false);
    out
}

pub struct Page {
    states: Vec<(&'static str, IconButton)>,
    tips: Vec<(&'static str, Rect, IconButton, Tooltip)>,
    live: [IconButton; 5],
    tooltip: Tooltip,
    /// The live button chosen last, which stays selected.
    chosen: usize,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        Self {
            states: Vec::new(), tips: Vec::new(), live: live(), tooltip: Tooltip::new(Rect::new(0, 0, 0, 0)),
            chosen: 2, report: String::new(),
        }
    }
    fn choose(&mut self, i: usize, how: &str) {
        self.chosen = i;
        for (n, b) in self.live.iter_mut().enumerate() {
            b.set_selected(n == i);
        }
        self.report = format!("{how} \u{201c}{}\u{201d}", self.live[i].name());
    }
}

/// A tooltip for `hint` that already shows.
fn shown(room: Rect, hint: Hint<'_>) -> Tooltip {
    let mut tip = Tooltip::new(room);
    tip.update(&hover(hint.control), [hint]);
    tip.tick(u64::MAX);
    tip
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Icon buttons, tooltips"
    }
    fn about(&self) -> &'static str {
        "Small buttons for a toolbar or a tool palette. Rest the pointer on one to see its name and shortcut."
    }
    fn lay(&mut self, l: &mut Layout) {
        l.states();
        self.states.clear();
        for (selected, captions) in [
            (false, ["Normal", "Hover", "Pressed", "Focused", "Disabled"]),
            (true, ["Selected", "Selected, hover", "Selected, pressed", "Selected, focused", "Selected, disabled"]),
        ] {
            for (state, caption) in captions.into_iter().enumerate() {
                let mut b = IconButton::new(l.cell(caption, SIDE.max(80), SIDE), "Show information", |fb, r, ink| glyph(fb, Icon::Info, r, ink));
                b.rect.w = SIDE;
                b.set_selected(selected);
                match state {
                    1 => { b.update(&hover(b.rect)); }
                    2 => { b.update(&press(b.rect)); }
                    3 => b.set_focused(true),
                    4 => b.set_enabled(false),
                    _ => {}
                }
                self.states.push((caption, b));
            }
            l.new_row();
        }
        self.tips.clear();
        for (caption, name, shortcut, x, y) in [
            ("Name and shortcut", "Save", Shortcut::cmd_shift(b's'), 80, 12),
            ("A key alone", "Brush", Shortcut::key(b'b'), 80, 12),
            ("Near the right and bottom edges", "Show information", Shortcut::NONE, 164, 60),
            ("Text too long for its room", "A much longer sample name than most buttons have", Shortcut::cmd(b'i'), 80, 12),
        ] {
            let room = l.cell(caption, 200, 96);
            let mut b = IconButton::new(Rect::new(room.x + x, room.y + y, SIDE, SIDE), name, |fb, r, ink| glyph(fb, Icon::Info, r, ink)).shortcut(shortcut);
            b.update(&hover(b.rect));
            let tip = shown(room, b.hint());
            self.tips.push((caption, room, b, tip));
        }
        let area = l.try_it(SIDE + 24);
        for (i, b) in self.live.iter_mut().enumerate() {
            b.set_rect(Rect::new(area.x + i as i32 * (SIDE + 4), area.y, SIDE, SIDE));
            b.set_selected(i == self.chosen);
        }
        self.tooltip.set_rect(l.view());
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, b) in &self.states {
            b.draw(fb, theme);
        }
        for (_, room, b, tip) in &self.tips {
            page::round(fb, *room, theme.radius, theme.border);
            page::round(fb, room.inset(theme.border_width), (theme.radius - theme.border_width).max(0), theme.panel_bg);
            b.draw(fb, theme);
            tip.draw(fb, theme);
        }
        for b in &self.live {
            b.draw(fb, theme);
        }
        self.tooltip.draw(fb, theme);
    }
    fn stops(&self) -> usize {
        self.live.len() - 1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        for (i, b) in self.live.iter_mut().enumerate() {
            b.set_focused(stop == Some(i));
        }
        stop.map(|i| self.live[i].rect)
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        self.tooltip.update(input, self.live.iter().map(IconButton::hint));
        reply.redraw = self.tooltip.last_update_redraw();
        for i in 0..self.live.len() {
            let b = &mut self.live[i];
            let clicked = b.update(input) == WidgetEvent::Clicked;
            reply.redraw |= b.last_update_redraw();
            if input.mouse_pressed && b.touched().1 {
                reply.pressed = Some(i);
            }
            if clicked {
                self.choose(i, "Clicked");
                reply.redraw = true;
            }
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let hidden = self.tooltip.hide();
        let Some(i) = (0..self.live.len()).find(|&i| self.live[i].key(key) == WidgetEvent::Clicked) else { return hidden };
        self.choose(i, if key.key == Key::Space { "Space on" } else { "Return on" });
        true
    }
    fn wake(&mut self) -> Option<u64> {
        self.tooltip.wake()
    }
    fn tick(&mut self, now_ms: u64) -> bool {
        self.tooltip.tick(now_ms)
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        for (caption, _, b, tip) in &self.tips {
            let key = page::key(parent, caption);
            out.extend(page::nodes_of([(*caption, b)], parent, clip, theme));
            out.extend(tip.tree_nodes(&format!("{key}/tooltip"), Some(&key), clip, theme));
        }
        out.extend(page::nodes_of(self.live.iter().map(|b| (b.name(), b)), parent, clip, theme));
        out.extend(self.tooltip.tree_nodes(&page::key(parent, "Tooltip"), Some(parent), clip, theme));
        out
    }
}
