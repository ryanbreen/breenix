//! A stepper: a whole number between two ends, with a button to lower it and one to raise it.
//!
//! ```text
//! Stepper::new(rect, "Copies", 1, 1..=9)       // the name may be owned text
//! stepper.update(&InputState) -> WidgetEvent   // ValueChanged on a release inside the half pressed
//! stepper.key(&KeyInput) -> WidgetEvent        // Up and Right raise it, Down and Left lower it
//! Stepper::size(theme) -> (w, h)               // the two buttons, without the number
//! ```
//!
//! The number is drawn left of the buttons, in what the rectangle leaves it. The half that has
//! no step left is drawn as a disabled button is.

use alloc::string::{String, ToString};
use core::ops::RangeInclusive;
use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, Key, KeyInput, WidgetEvent};
use crate::rect::Rect;
use crate::text::{self, Align};
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};
use crate::widget::{self, Press};

pub struct Stepper {
    rect: Rect,
    name: String,
    value: i32,
    range: RangeInclusive<i32>,
    enabled: bool,
    focused: bool,
    redraw: bool,
    /// The half that lowers the number, and the half that raises it.
    press: [Press; 2],
    theme: Theme,
}

impl Stepper {
    pub fn new(rect: Rect, name: impl AsRef<[u8]>, value: i32, range: RangeInclusive<i32>) -> Self {
        let value = value.min(*range.end()).max(*range.start());
        Self {
            rect, name: widget::name(name.as_ref()), value, range, enabled: true, focused: false, redraw: false,
            press: [Press::default(); 2], theme: *Theme::active(),
        }
    }
    /// The size of the two buttons.
    pub fn size(theme: &Theme) -> (i32, i32) {
        (2 * (theme.control_height + theme.space.s), theme.control_height)
    }
    /// The width that shows the longest number the stepper can reach.
    pub fn number_width(&self, theme: &Theme) -> i32 {
        let width = |n: &i32| text::text_width(n.to_string().as_bytes(), theme) + 1;
        width(self.range.start()).max(width(self.range.end()))
    }
    /// This stepper, with the press `old` was in the middle of.
    pub(super) fn after(mut self, old: Self) -> Self {
        self.press = old.press;
        self
    }
    pub fn value(&self) -> i32 {
        self.value
    }
    /// Show another number, kept between the ends.
    pub fn set_value(&mut self, value: i32) {
        self.value = value.min(*self.range.end()).max(*self.range.start());
    }
    pub fn rect(&self) -> Rect {
        self.rect
    }
    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            crate::layout::layout_changed();
        }
    }
    /// The look the buttons are laid out for: the active one unless set.
    pub fn set_theme(&mut self, theme: &Theme) {
        self.theme = *theme;
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.press = [Press::default(); 2];
        }
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    /// The two buttons as one box, at the right side of the rectangle.
    fn buttons(&self) -> Rect {
        let (w, h) = Self::size(&self.theme);
        let w = w.min(self.rect.w);
        Rect::new(self.rect.right() - w, self.rect.y + (self.rect.h - h) / 2, w, h)
    }
    fn half(&self, up: bool) -> Rect {
        let b = self.buttons();
        let left = b.w / 2;
        if up { Rect::new(b.x + left, b.y, b.w - left, b.h) } else { Rect::new(b.x, b.y, left, b.h) }
    }
    /// Whether the number can go that way.
    fn can(&self, up: bool) -> bool {
        self.enabled && self.value != if up { *self.range.end() } else { *self.range.start() }
    }
    fn step(&mut self, up: bool) -> WidgetEvent {
        if !self.can(up) {
            return WidgetEvent::None;
        }
        self.value += if up { 1 } else { -1 };
        self.redraw = true;
        WidgetEvent::ValueChanged(self.value as f32)
    }

    pub fn update(&mut self, input: &InputState) -> WidgetEvent {
        self.redraw = false;
        if !self.enabled {
            return WidgetEvent::None;
        }
        let mut event = WidgetEvent::None;
        for (i, up) in [false, true].into_iter().enumerate() {
            let before = self.press[i];
            let inside = self.half(up).contains(input.mouse_x, input.mouse_y);
            let acts = self.press[i].update(inside, input);
            let looks = !before.looks_like(&self.press[i]);
            if acts && event == WidgetEvent::None {
                event = self.step(up);
            }
            self.redraw |= looks;
        }
        event
    }
    pub fn key(&mut self, input: &KeyInput<'_>) -> WidgetEvent {
        self.redraw = false;
        if !self.focused || input.primary() || input.alt {
            return WidgetEvent::None;
        }
        match input.key {
            Key::Up | Key::Right => self.step(true),
            Key::Down | Key::Left => self.step(false),
            _ => WidgetEvent::None,
        }
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let (b, c) = (self.buttons(), theme.controls);
        let ink = |enabled: bool| if enabled { theme.text_primary } else { theme.text_secondary };
        let number = Rect::new(self.rect.x, self.rect.y, (b.x - theme.space.m - self.rect.x).max(0), self.rect.h);
        text::draw_in(fb, &self.value.to_string(), &number, Align::Right, theme.text.body, ink(self.enabled), theme);

        let line = theme.border_width.min(1);
        let square = theme.radius <= 0;
        if self.focused && self.enabled && !square {
            widget::draw_ring(fb, &b, theme.radius, theme);
        }
        let edge = if self.enabled { theme.border } else { c.disabled_edge };
        let round = |fb: &mut FrameBuf, r: Rect, radius: i32, color: Color| super::rows::fill_round(fb, r, radius, color);
        round(fb, b, theme.radius, edge);
        let inner = Rect::new(b.x + line, b.y + line, b.w - 2 * line, b.h - 2 * line);
        for (i, up) in [false, true].into_iter().enumerate() {
            let (half, press) = (self.half(up), self.press[i]);
            let can = self.can(up);
            let fill = if !can { c.button_disabled } else if press.pressed() { c.button_active }
                else if press.hovered() { c.button_hover } else { c.button };
            // Each half is the whole box's fill, kept to its side, so its outer corners are round.
            shapes::push_clip(fb, libgfx::surface::Rect::new(half.x, half.y, half.w, half.h));
            round(fb, inner, (theme.radius - line).max(0), fill);
            fb.pop_clip();
            draw_sign(fb, half, up, ink(can), theme);
        }
        shapes::fill_rect(fb, self.half(true).x, inner.y, line, inner.h, edge);
        if self.focused && self.enabled && square {
            widget::draw_focus_ring(fb, &b, theme);
        }
    }
}

/// A minus, or a plus, in the middle of `r`.
fn draw_sign(fb: &mut FrameBuf, r: Rect, plus: bool, ink: Color, theme: &Theme) {
    let s = fb.ui_scale() as i32;
    // The bar and the stroke have the parity of the box, so both arms are centred on it.
    let even = |n: i32, of: i32| n + (n + of) % 2;
    let (w, h) = (r.w * s, r.h * s);
    let weight = even((3 * s / 2).max(1), h);
    let reach = even(theme.check_size * s * 9 / 14, h);
    let (x, y) = (r.x * s + (w - reach) / 2, r.y * s + (h - weight) / 2);
    libgfx::shapes::fill_rect(fb, x, y, reach, weight, ink);
    if plus {
        let (x, y) = (r.x * s + (w - reach) / 2 + (reach - weight) / 2, r.y * s + (h - reach) / 2);
        libgfx::shapes::fill_rect(fb, x, y, weight, reach, ink);
    }
}

impl super::Widget for Stepper {
    type Event = WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Stepper::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> WidgetEvent { Stepper::update(self, input) }
    /// A slider, which is the control that tells a number between two ends.
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::Slider, &self.name, self.rect, clip);
        n.value = self.value.into();
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> alloc::vec::Vec<Node> {
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        for (i, (up, part)) in [(false, "less"), (true, "more")].into_iter().enumerate() {
            let name = if up { "More" } else { "Less" };
            let mut n = super::node(&alloc::format!("{key}/{part}"), Some(key), Role::Button, name, self.half(up), clip);
            super::flag(&mut n, Flag::Enabled, self.can(up));
            self.press[i].flags(&mut n);
            nodes.push(n);
        }
        nodes
    }
}
