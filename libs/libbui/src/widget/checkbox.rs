use libgfx::surface::Surface as FrameBuf;
use crate::drawing as shapes;

use crate::input::{InputState, WidgetEvent};
use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;

/// A toggleable checkbox with a label.
pub struct Checkbox {
    enabled: bool,
    focused: bool,
    redraw: bool,
    pub rect: Rect,
    pub label: &'static [u8],
    pub checked: bool,
    hovered: bool,
    pressed: bool,
}

impl Checkbox {
    pub fn new(rect: Rect, label: &'static [u8]) -> Self {
        Self {
            enabled: true,
            focused: false,
            redraw: false,
            rect,
            label,
            checked: false,
            hovered: false,
            pressed: false,
        }
    }

    /// Process input and return `WidgetEvent::Toggled(checked)` on click.
    pub fn update(&mut self, input: &InputState) -> WidgetEvent {
        self.redraw = false;
        if !self.enabled {
            return WidgetEvent::None;
        }
        let before = (self.checked, self.hovered, self.pressed);
        let result = self.update_inner(input);
        self.redraw = before != (self.checked, self.hovered, self.pressed);
        result
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.hovered = false;
            self.pressed = false;
        }
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }
    pub fn key(&mut self, input: &crate::KeyInput<'_>) -> WidgetEvent {
        self.redraw = self.enabled && self.focused && input.key == crate::Key::Space;
        if self.redraw {
            self.checked = !self.checked;
            WidgetEvent::Toggled(self.checked)
        } else {
            WidgetEvent::None
        }
    }
    fn update_inner(&mut self, input: &InputState) -> WidgetEvent {
        self.hovered = self.rect.contains(input.mouse_x, input.mouse_y);

        if input.mouse_released { self.pressed = false; }
        if self.hovered && input.mouse_pressed {
            self.pressed = true;
            self.checked = !self.checked;
            return WidgetEvent::Toggled(self.checked);
        }

        WidgetEvent::None
    }

    /// Draw the checkbox box and label.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let size = theme.check_size;
        let box_y = self.rect.y + (self.rect.h - size) / 2;
        let box_x = self.rect.x;
        let square = theme.radius <= 0;

        // Box background
        let bg = if self.hovered {
            theme.widget_bg_hover
        } else {
            theme.widget_bg
        };
        let boxed = Rect::new(box_x, box_y, size, size);
        if square {
            shapes::fill_rect(fb, box_x, box_y, size, size, bg);
        } else {
            // A ticked box is the accent; the focused one is ringed in it.
            let fill = if self.checked { theme.accent } else { bg };
            crate::widget::draw_frame(fb, &boxed, theme, fill, self.focused && self.enabled);
        }

        if self.checked {
            if square {
                shapes::fill_rect(fb, box_x, box_y, size, size, theme.accent);
            }
            // Checkmark: two lines forming a check shape, laid out on a 14-unit box.
            let at = |n: i32| n * size / 14;
            let mark = if square { theme.text_primary } else { theme.text_active };
            shapes::draw_line(fb, box_x + at(3), box_y + at(7), box_x + at(5), box_y + at(10), mark);
            shapes::draw_line(fb, box_x + at(5), box_y + at(10), box_x + at(11), box_y + at(3), mark);
        }

        // Border
        if square {
            shapes::draw_rect(fb, box_x, box_y, size, size, theme.border);
        }

        // Label text to the right
        let text_x = box_x + size + if square { theme.spacing } else { theme.space.m };
        let th = text::text_height(theme);
        let text_y = self.rect.y + (self.rect.h - th) / 2;
        let label = alloc::string::String::from_utf8_lossy(self.label);
        let label = text::fit(&label, self.rect.right() - text_x, theme.text.body, theme);
        text::draw_text(
            fb,
            label.as_bytes(),
            text_x,
            text_y,
            if self.enabled {
                theme.text_primary
            } else {
                theme.text_secondary
            },
            theme,
        );
        if self.focused && self.enabled && square {
            crate::widget::draw_focus_ring(fb, &self.rect, theme);
        }
    }
}

impl super::Widget for Checkbox {
    type Event = crate::WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Checkbox::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { Checkbox::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::Role;
        let mut n = super::node(key, parent, Role::Checkbox, &super::name(self.label), self.rect, clip);
        n.value = self.checked.into();
        super::flag(&mut n, crate::tree::Flag::Pressed, self.pressed);
        super::flag(&mut n, crate::tree::Flag::Enabled, self.enabled);
        super::flag(&mut n, crate::tree::Flag::Focused, self.focused);
        super::flag(&mut n, crate::tree::Flag::Checked, self.checked);
        super::flag(&mut n, crate::tree::Flag::Hovered, self.hovered);
        n
    }
}
