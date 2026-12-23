//! A switch: a setting that takes effect as soon as it is turned on or off.
//!
//! ```text
//! Switch::new(rect, "Wi-Fi")                  // the label may be owned text
//! switch.on = true
//! switch.update(&InputState) -> WidgetEvent   // Toggled(on) on a release inside after a press inside
//! switch.key(&KeyInput) -> WidgetEvent        // Toggled(on) on Space while focused
//! Switch::size(theme) -> (w, h)               // the switch itself, without a label
//! ```
//!
//! The switch stands at the right side of its rectangle with its label at the left, as in a row
//! of settings. In a rectangle only as wide as the switch the label is not drawn, for a row
//! that draws its own; the tree names the switch by it either way.

use alloc::string::String;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, WidgetEvent};
use crate::rect::Rect;
use crate::text::{self, Align};
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};
use crate::widget::{self, Press};

pub struct Switch {
    rect: Rect,
    label: String,
    pub on: bool,
    enabled: bool,
    focused: bool,
    redraw: bool,
    press: Press,
}

impl Switch {
    pub fn new(rect: Rect, label: impl AsRef<[u8]>) -> Self {
        Self {
            rect,
            label: widget::name(label.as_ref()),
            on: false,
            enabled: true,
            focused: false,
            redraw: false,
            press: Press::default(),
        }
    }
    /// The size of the switch itself.
    pub fn size(theme: &Theme) -> (i32, i32) {
        (theme.controls.switch_width, theme.controls.switch_height)
    }
    pub fn label(&self) -> &str {
        &self.label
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
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.press = Press::default();
        }
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    fn toggle(&mut self) -> WidgetEvent {
        self.on = !self.on;
        self.redraw = true;
        WidgetEvent::Toggled(self.on)
    }

    pub fn update(&mut self, input: &InputState) -> WidgetEvent {
        self.redraw = false;
        if !self.enabled {
            return WidgetEvent::None;
        }
        let before = self.press;
        let clicked = self.press.update(self.rect.contains(input.mouse_x, input.mouse_y), input);
        self.redraw = !before.looks_like(&self.press);
        if clicked { self.toggle() } else { WidgetEvent::None }
    }

    pub fn key(&mut self, input: &crate::KeyInput<'_>) -> WidgetEvent {
        self.redraw = false;
        let plain = !input.primary() && !input.alt;
        if self.enabled && self.focused && plain && input.key == crate::Key::Space {
            self.toggle()
        } else {
            WidgetEvent::None
        }
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let (c, d) = (theme.controls, theme.dialog);
        let (w, h) = Self::size(theme);
        let track = Rect::new(self.rect.right() - w, self.rect.y + (self.rect.h - h) / 2, w, h);
        if self.focused && self.enabled {
            widget::draw_ring(fb, &track, h / 2, theme);
        }
        let (over, down) = (self.press.hovered(), self.press.pressed());
        let fill = match (self.enabled, self.on) {
            (true, true) => if down { d.default_active } else if over { d.default_hover } else { theme.accent },
            (true, false) => if down { c.off_active } else if over { c.off_hover } else { c.off },
            (false, true) => c.disabled_on,
            (false, false) => c.disabled_off,
        };
        shapes::rounded_rect(fb, track.x, track.y, w, h, h / 2, fill);
        let inset = 2 * theme.border_width.min(1);
        let knob = h - 2 * inset;
        let x = if self.on { track.right() - inset - knob } else { track.x + inset };
        shapes::rounded_rect(fb, x, track.y + inset, knob, knob, knob / 2, if self.enabled { c.knob } else { c.disabled_knob });
        let room = Rect::new(self.rect.x, self.rect.y, track.x - theme.space.m - self.rect.x, self.rect.h);
        if room.w > 0 {
            let ink = if self.enabled { theme.text_primary } else { theme.text_secondary };
            text::draw_in(fb, &self.label, &room, Align::Left, theme.text.body, ink, theme);
        }
    }
}

impl widget::Widget for Switch {
    type Event = WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Switch::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { Switch::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = widget::node(key, parent, Role::Switch, &self.label, self.rect, clip);
        n.value = self.on.into();
        widget::flag(&mut n, Flag::Enabled, self.enabled);
        widget::flag(&mut n, Flag::Focused, self.focused);
        widget::flag(&mut n, Flag::Checked, self.on);
        self.press.flags(&mut n);
        n
    }
}
