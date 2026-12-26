//! A horizontal slider over a range of values.
//!
//! ```text
//! Slider::new(rect, 0.0, 100.0).named("Volume")   // the name is for the tree
//! slider.set_step(5.0)                            // without a step it stops anywhere
//! slider.value = 0.4                              // from 0 to 1; mapped_value() is 40.0
//! slider.update(&InputState) -> WidgetEvent       // ValueChanged(mapped) as the thumb moves
//! slider.key(&KeyInput) -> WidgetEvent            // the same, by keyboard while focused
//! ```
//!
//! A press on the thumb takes hold of it where it was pressed, so it stays still until the
//! pointer moves; a press elsewhere brings the thumb there. A drag stops on each step, and at the
//! maximum when the range is not a whole number of steps. Left and Down take a step down, Right
//! and Up a step up, Page Down and Page Up about a tenth of the range, and Home and End go to the
//! ends.
//!
//! Tree: the value is `{value, min, max}`.

use alloc::string::String;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, Key, WidgetEvent};
use crate::rect::Rect;
use crate::theme::Theme;
use crate::widget::{self, Press};

/// The thumb's middle travels from this far inside the slider's left side to as far inside its
/// right (docs/gui/breengel.md, section 14.3).
const INSET: i32 = 6;
/// The rail's height, and the thumb's radius in a look with square corners.
const RAIL: i32 = 4;
const SQUARE_THUMB: i32 = 6;

/// A thumb held by the pointer.
#[derive(Clone, Copy)]
struct Hold {
    /// How far right of the thumb's middle it was pressed.
    offset: f32,
    /// Where the pointer last was: only a move moves the value.
    x: i32,
}

/// A horizontal slider with a normalized 0.0–1.0 internal value.
#[derive(Clone)]
pub struct Slider {
    enabled: bool,
    focused: bool,
    redraw: bool,
    pub rect: Rect,
    name: String,
    /// Normalized value in 0.0–1.0.
    pub value: f32,
    pub min_val: f32,
    pub max_val: f32,
    hold: Option<Hold>,
    press: Press,
    step: Option<f32>,
}

impl Slider {
    pub fn new(rect: Rect, min_val: f32, max_val: f32) -> Self {
        Self {
            enabled: true,
            focused: false,
            redraw: false,
            rect,
            name: String::new(),
            value: 0.0,
            min_val,
            max_val,
            hold: None,
            press: Press::default(),
            step: None,
        }
    }
    /// Name the slider in the tree.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Process input and return `WidgetEvent::ValueChanged(mapped)` when the value changes.
    pub fn update(&mut self, input: &InputState) -> WidgetEvent {
        self.redraw = false;
        if !self.enabled {
            return WidgetEvent::None;
        }
        let before = (self.value.to_bits(), self.hold.is_some(), self.press.hovered());
        self.press.update(self.rect.contains(input.mouse_x, input.mouse_y), input);
        let result = self.drag(input);
        self.redraw = before != (self.value.to_bits(), self.hold.is_some(), self.press.hovered());
        result
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.hold = None;
            self.press = Press::default();
        }
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }
    /// Stop only at the minimum plus a whole number of steps, and at the maximum.
    pub fn set_step(&mut self, step: f32) {
        if step.is_finite() && step > 0.0 {
            self.step = Some(step);
        }
    }
    /// What an arrow key moves by: the step, or without one a unit, but at most a twentieth of
    /// the range.
    fn key_step(&self) -> f32 {
        self.step.unwrap_or_else(|| ((self.max_val - self.min_val) / 20.0).min(1.0))
    }

    pub fn key(&mut self, input: &crate::KeyInput<'_>) -> WidgetEvent {
        self.redraw = false;
        if !self.enabled || !self.focused || self.max_val <= self.min_val || input.primary() || input.alt {
            return WidgetEvent::None;
        }
        let (range, step) = (self.max_val - self.min_val, self.key_step());
        let page = step * ((range / 10.0 / step + 0.5) as i32).max(1) as f32;
        let now = self.mapped_value();
        let to = match input.key {
            Key::Left | Key::Down => now - step,
            Key::Right | Key::Up => now + step,
            Key::PageDown => now - page,
            Key::PageUp => now + page,
            Key::Home => self.min_val,
            Key::End => self.max_val,
            _ => return WidgetEvent::None,
        };
        let to = to.clamp(self.min_val, self.max_val);
        let value = (to - self.min_val) / range;
        if self.value == value {
            return WidgetEvent::None;
        }
        self.value = value;
        self.redraw = true;
        WidgetEvent::ValueChanged(to)
    }

    /// The left end of the thumb's travel, and its length.
    fn travel(&self) -> (i32, i32) {
        (self.rect.x + INSET, self.rect.w - 2 * INSET)
    }

    fn drag(&mut self, input: &InputState) -> WidgetEvent {
        let (left, length) = self.travel();
        let x = input.mouse_x;
        if input.mouse_pressed && self.rect.contains(x, input.mouse_y) {
            let away = x as f32 - (left as f32 + self.value * length as f32);
            let on_thumb = away.abs() <= Theme::active().controls.thumb as f32 / 2.0;
            self.hold = Some(if on_thumb { Hold { offset: away, x } } else { Hold { offset: 0.0, x: i32::MIN } });
        }
        if input.mouse_released || !input.mouse_down {
            self.hold = None;
        }
        let Some(hold) = self.hold.as_mut().filter(|h| h.x != x && length > 0) else { return WidgetEvent::None };
        hold.x = x;
        let at = ((x as f32 - hold.offset - left as f32) / length as f32).clamp(0.0, 1.0);
        let value = self.stop(at);
        if value == self.value {
            return WidgetEvent::None;
        }
        self.value = value;
        WidgetEvent::ValueChanged(self.mapped_value())
    }

    /// The stop nearest `at`, both from 0 to 1.
    fn stop(&self, at: f32) -> f32 {
        let range = self.max_val - self.min_val;
        let Some(step) = self.step.filter(|_| range > 0.0) else { return at };
        // Each stop comes from its count alone, so it is the same number from either side.
        let count = (at * range / step) as i64;
        let to = |count: i64| (count as f32 * step / range).min(1.0);
        let (below, above) = (to(count), to(count + 1));
        if at - below < above - at { below } else { above }
    }

    /// Draw the slider rail, fill, and thumb.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        if theme.radius <= 0 {
            return self.draw_square(fb, theme);
        }
        let c = theme.controls;
        let s = fb.ui_scale() as i32;
        let r = self.rect;
        let (left, length) = self.travel();
        // The middle in device pixels, finer than logical units at scale 2.
        let middle = left * s + (self.value.clamp(0.0, 1.0) * (length.max(0) * s) as f32 + 0.5) as i32;
        let size = c.thumb.min(r.h);
        let thumb = Rect::new(middle - size * s / 2, (r.y * 2 + r.h - size) * s / 2, size * s, size * s);
        let rail_y = (r.y * 2 + r.h - RAIL) * s / 2;
        let bar = |fb: &mut FrameBuf, from: i32, to: i32, color| {
            libgfx::smooth::rounded_rect(fb, from, rail_y, to - from, RAIL * s, RAIL * s / 2, color);
        };
        // The rail stops at the thumb, or at the focus ring, so the ring's gap stays clear.
        let ringed = self.focused && self.enabled;
        let clear = if ringed { theme.focus_gap * s + theme.focus_width * s / 2 } else { -size * s / 2 };
        let (full, on) = if self.enabled { (c.off, theme.accent) } else { (c.disabled_off, c.disabled_on) };
        for (from, to, color) in [(r.x * s, thumb.x - clear, on), (thumb.right() + clear, r.right() * s, full)] {
            if to <= from { continue; }
            fb.push_clip(libgfx::surface::Rect::new(from, rail_y, to - from, RAIL * s));
            bar(fb, r.x * s, r.right() * s, color);
            fb.pop_clip();
        }
        if ringed {
            super::group::draw_focus_ring(fb, &thumb, size * s / 2, s, theme);
        }
        let disc = |fb: &mut FrameBuf, inset: i32, color| {
            let d = thumb.w - 2 * inset;
            libgfx::smooth::rounded_rect(fb, thumb.x + inset, thumb.y + inset, d, d, d / 2, color);
        };
        let knob = if !self.enabled {
            c.disabled_knob
        } else if self.hold.is_some() {
            c.knob_active
        } else if self.press.hovered() {
            c.knob_hover
        } else {
            c.knob
        };
        disc(fb, 0, if self.enabled { c.knob_edge } else { c.disabled_off });
        disc(fb, (theme.border_width * s / 2).max(1), knob);
    }

    /// The slider a look with square corners has.
    fn draw_square(&self, fb: &mut FrameBuf, theme: &Theme) {
        let (x, length) = self.travel();
        let y = self.rect.y + (self.rect.h - RAIL) / 2;
        shapes::fill_rect(fb, x, y, length, RAIL, theme.widget_bg);
        shapes::draw_rect(fb, x, y, length, RAIL, theme.border);
        let filled = (self.value * length as f32) as i32;
        if filled > 0 {
            shapes::fill_rect(fb, x, y, filled, RAIL, theme.accent);
        }
        let (cx, cy) = (x + filled, self.rect.y + self.rect.h / 2);
        shapes::fill_circle(fb, cx, cy, SQUARE_THUMB, theme.widget_bg_hover);
        shapes::draw_circle(fb, cx, cy, SQUARE_THUMB, theme.border);
        if self.focused && self.enabled {
            widget::draw_focus_ring(fb, &self.rect, theme);
        }
    }

    /// Get the value mapped to the `min_val..max_val` range.
    pub fn mapped_value(&self) -> f32 {
        self.min_val + self.value * (self.max_val - self.min_val)
    }

    /// Get the mapped value as an integer.
    pub fn int_value(&self) -> i32 {
        self.mapped_value() as i32
    }
}

impl super::Widget for Slider {
    type Event = crate::WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Slider::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { Slider::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::{Flag, Role};
        let mut n = super::node(key, parent, Role::Slider, &self.name, self.rect, clip);
        n.value = serde_json::json!({"value": self.mapped_value(), "min": self.min_val, "max": self.max_val});
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        super::flag(&mut n, Flag::Pressed, self.hold.is_some());
        super::flag(&mut n, Flag::Hovered, self.press.hovered());
        n
    }
}
