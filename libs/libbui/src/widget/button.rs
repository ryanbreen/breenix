use libgfx::surface::Surface as FrameBuf;

use crate::input::{InputState, WidgetEvent};
use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;
use crate::widget;

/// A clickable button with a text label.
pub struct Button {
    enabled: bool,
    focused: bool,
    redraw: bool,
    pub rect: Rect,
    pub label: &'static [u8],
    hovered: bool,
    pressed: bool,
}

impl Button {
    pub fn new(rect: Rect, label: &'static [u8]) -> Self {
        Self {
            enabled: true,
            focused: false,
            redraw: false,
            rect,
            label,
            hovered: false,
            pressed: false,
        }
    }

    /// Process input and return `WidgetEvent::Clicked` on click.
    pub fn update(&mut self, input: &InputState) -> WidgetEvent {
        self.redraw = false;
        if !self.enabled {
            return WidgetEvent::None;
        }
        let before = (self.hovered, self.pressed);
        let result = self.update_inner(input);
        self.redraw = before != (self.hovered, self.pressed);
        result
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.pressed = false;
            self.hovered = false;
        }
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }
    /// A key for the button: Space or Return clicks it when it has the keyboard.
    pub fn key(&mut self, input: &crate::KeyInput<'_>) -> WidgetEvent {
        self.redraw = false;
        let plain = !input.primary() && !input.alt;
        if self.enabled && self.focused && plain && matches!(input.key, crate::Key::Space | crate::Key::Enter) {
            WidgetEvent::Clicked
        } else {
            WidgetEvent::None
        }
    }
    fn update_inner(&mut self, input: &InputState) -> WidgetEvent {
        self.hovered = self.rect.contains(input.mouse_x, input.mouse_y);

        if self.hovered && input.mouse_pressed {
            self.pressed = true;
        }

        if input.mouse_released {
            if self.pressed && self.hovered {
                self.pressed = false;
                return WidgetEvent::Clicked;
            }
            self.pressed = false;
        }

        WidgetEvent::None
    }

    /// Draw the button with theme-appropriate colors.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let fill = if self.pressed {
            theme.widget_bg_active
        } else if self.hovered {
            theme.widget_bg_hover
        } else {
            theme.widget_bg
        };
        let square = theme.radius <= 0;
        widget::draw_frame(fb, &self.rect, theme, fill, self.focused && self.enabled && !square);
        // A label too long for the button is shortened clear of its edges.
        let side = theme.space.s.min(self.rect.w / 4);
        text::draw_text_centered(
            fb,
            self.label,
            &Rect::new(self.rect.x + side, self.rect.y, self.rect.w - 2 * side, self.rect.h),
            if self.enabled {
                theme.text_primary
            } else {
                theme.text_secondary
            },
            theme,
        );
        // Square corners keep the focus perimeter outside the box, drawn over the label.
        if self.focused && self.enabled && square {
            crate::widget::draw_focus_ring(fb, &self.rect, theme);
        }
    }

    /// Convenience: update and return true if clicked.
    pub fn clicked(&mut self, input: &InputState) -> bool {
        self.update(input) == WidgetEvent::Clicked
    }
}

impl super::Widget for Button {
    type Event = crate::WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Button::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { Button::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::Role;
        let mut n = super::node(key, parent, Role::Button, &super::name(self.label), self.rect, clip);
        super::flag(&mut n, crate::tree::Flag::Enabled, self.enabled);
        super::flag(&mut n, crate::tree::Flag::Focused, self.focused);
        super::flag(&mut n, crate::tree::Flag::Pressed, self.pressed);
        super::flag(&mut n, crate::tree::Flag::Hovered, self.hovered);
        n
    }
}
