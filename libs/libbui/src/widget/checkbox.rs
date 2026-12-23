//! A check box with its label to the right: on, off, or mixed.
//!
//! ```text
//! Checkbox::new(rect, "Show hidden files")     // the label may be owned text
//! check.checked = true; check.set_mixed(true)  // mixed: some of what it stands for is on
//! check.update(&InputState) -> WidgetEvent     // Toggled(on) on a release inside after a press inside
//! check.key(&KeyInput) -> WidgetEvent          // Toggled(on) on Space while focused
//! ```
//!
//! A mixed box turns on when it is chosen. Its tree value is `true`, `false`, or `"mixed"`.

use alloc::string::String;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, WidgetEvent};
use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;
use crate::widget::{self, group, Press};

/// A toggleable checkbox with a label.
pub struct Checkbox {
    enabled: bool,
    focused: bool,
    redraw: bool,
    pub rect: Rect,
    label: String,
    pub checked: bool,
    mixed: bool,
    press: Press,
}

impl Checkbox {
    pub fn new(rect: Rect, label: impl AsRef<[u8]>) -> Self {
        Self {
            enabled: true,
            focused: false,
            redraw: false,
            rect,
            label: widget::name(label.as_ref()),
            checked: false,
            mixed: false,
            press: Press::default(),
        }
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    pub fn set_label(&mut self, label: impl AsRef<[u8]>) {
        self.label = widget::name(label.as_ref());
    }
    pub fn is_mixed(&self) -> bool {
        self.mixed
    }
    /// Show the box as neither on nor off, until it is chosen or this is called again.
    pub fn set_mixed(&mut self, mixed: bool) {
        self.mixed = mixed;
    }

    fn toggle(&mut self) -> WidgetEvent {
        self.checked = self.mixed || !self.checked;
        self.mixed = false;
        self.redraw = true;
        WidgetEvent::Toggled(self.checked)
    }

    /// Process input and return `WidgetEvent::Toggled(checked)` on click.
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
    pub fn key(&mut self, input: &crate::KeyInput<'_>) -> WidgetEvent {
        self.redraw = false;
        let plain = !input.primary() && !input.alt;
        if self.enabled && self.focused && plain && input.key == crate::Key::Space {
            self.toggle()
        } else {
            WidgetEvent::None
        }
    }

    /// Draw the checkbox box and label.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let size = theme.check_size;
        let boxed = Rect::new(self.rect.x, self.rect.y + (self.rect.h - size) / 2, size, size);
        if theme.radius <= 0 {
            return self.draw_square(fb, boxed, theme);
        }
        if self.focused && self.enabled {
            widget::draw_ring(fb, &boxed, theme.radius, theme);
        }
        let on = self.checked || self.mixed;
        let mark = widget::draw_choice_box(fb, &boxed, theme.radius, on, &self.press, self.enabled, theme);
        let s = fb.ui_scale() as i32;
        if self.mixed {
            let (w, h) = (size / 2 + 1, theme.border_width.max(2));
            shapes::rounded_rect(fb, boxed.x + (size - w) / 2, boxed.y + (size - h) / 2, w, h, h / 2, mark);
        } else if self.checked {
            group::draw_check(fb, boxed.x * s, boxed.y * s, size * s, mark);
        }
        widget::draw_choice_label(fb, &self.label, &self.rect, boxed.right(), self.enabled, theme);
    }

    /// The box a look with square corners has, whose mark is two plain lines laid out on a
    /// 14-unit box (docs/gui/breengel.md, section 14.3).
    fn draw_square(&self, fb: &mut FrameBuf, r: Rect, theme: &Theme) {
        let on = self.checked || self.mixed;
        let fill = if on { theme.accent } else if self.press.hovered() { theme.widget_bg_hover } else { theme.widget_bg };
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, fill);
        let at = |x: i32, y: i32| (r.x + x * r.w / 14, r.y + y * r.w / 14);
        let marks: &[[(i32, i32); 2]] = if self.mixed {
            &[[at(3, 7), at(11, 7)]]
        } else if self.checked {
            &[[at(3, 7), at(5, 10)], [at(5, 10), at(11, 3)]]
        } else {
            &[]
        };
        for [a, b] in marks {
            shapes::draw_line(fb, a.0, a.1, b.0, b.1, theme.text_primary);
        }
        shapes::draw_rect(fb, r.x, r.y, r.w, r.h, theme.border);
        let x = r.right() + theme.spacing;
        let y = self.rect.y + (self.rect.h - text::text_height(theme)) / 2;
        let label = text::fit(&self.label, self.rect.right() - x, theme.text.body, theme);
        let ink = if self.enabled { theme.text_primary } else { theme.text_secondary };
        text::draw_text(fb, label.as_bytes(), x, y, ink, theme);
        if self.focused && self.enabled {
            widget::draw_focus_ring(fb, &self.rect, theme);
        }
    }
}

impl super::Widget for Checkbox {
    type Event = crate::WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Checkbox::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { Checkbox::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::{Flag, Role};
        let mut n = super::node(key, parent, Role::Checkbox, &self.label, self.rect, clip);
        n.value = if self.mixed { "mixed".into() } else { self.checked.into() };
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        super::flag(&mut n, Flag::Checked, self.checked && !self.mixed);
        self.press.flags(&mut n);
        n
    }
}
