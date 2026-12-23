//! A push button: a plain one, the window's default, or a destructive one.
//!
//! ```text
//! Button::new(rect, "Save").kind(Kind::Default)  // the label may be owned text
//! button.preferred_width(theme)                  // the width its label asks for
//! button.update(&InputState) -> WidgetEvent      // Clicked on a release inside after a press inside
//! button.key(&KeyInput) -> WidgetEvent           // Clicked on Space or Return while focused
//! ```
//!
//! A press that is dragged off shows the button released, and does not act if it ends there. A
//! label too long for the button is shortened with an ellipsis. An app that keeps its own
//! button state draws with `draw_button`.

use alloc::string::String;
use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, WidgetEvent};
use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;
use crate::widget::{self, Press};

/// What a button does when pressed, which sets how it is drawn and, in a dialog, which keys
/// press it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The dialog's Return; drawn in the accent.
    Default,
    /// The dialog's Escape.
    Cancel,
    /// Loses or destroys something; drawn in red, and not Return's.
    Destructive,
    Plain,
}

/// How a button is drawn now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ButtonState {
    pub hovered: bool,
    pub pressed: bool,
    /// Draw the look's focus ring round it.
    pub focused: bool,
    pub enabled: bool,
}

/// A clickable button with a text label.
pub struct Button {
    enabled: bool,
    focused: bool,
    redraw: bool,
    pub rect: Rect,
    label: String,
    kind: Kind,
    press: Press,
}

impl Button {
    pub fn new(rect: Rect, label: impl AsRef<[u8]>) -> Self {
        Self {
            enabled: true,
            focused: false,
            redraw: false,
            rect,
            label: widget::name(label.as_ref()),
            kind: Kind::Plain,
            press: Press::default(),
        }
    }
    pub fn kind(mut self, kind: Kind) -> Self {
        self.set_kind(kind);
        self
    }
    pub fn set_kind(&mut self, kind: Kind) {
        self.kind = kind;
    }
    /// The button's kind.
    pub fn is(&self, kind: Kind) -> bool {
        self.kind == kind
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    pub fn set_label(&mut self, label: impl AsRef<[u8]>) {
        self.label = widget::name(label.as_ref());
    }
    /// The width that shows the whole label with the look's space beside it, and no less than
    /// the look's narrowest button.
    pub fn preferred_width(&self, theme: &Theme) -> i32 {
        let d = theme.dialog;
        (text::text_width(self.label.as_bytes(), theme) + 2 * d.button_pad).max(d.button_min)
    }

    /// Process input and return `WidgetEvent::Clicked` on click.
    pub fn update(&mut self, input: &InputState) -> WidgetEvent {
        self.redraw = false;
        if !self.enabled {
            return WidgetEvent::None;
        }
        let before = self.press;
        let clicked = self.press.update(self.rect.contains(input.mouse_x, input.mouse_y), input);
        self.redraw = !before.looks_like(&self.press);
        if clicked { WidgetEvent::Clicked } else { WidgetEvent::None }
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

    /// Draw the button with theme-appropriate colors.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let state = ButtonState {
            hovered: self.press.hovered(),
            pressed: self.press.pressed(),
            focused: self.focused && self.enabled,
            enabled: self.enabled,
        };
        draw_button(fb, self.rect, &self.label, self.kind, state, theme);
    }

    /// Convenience: update and return true if clicked.
    pub fn clicked(&mut self, input: &InputState) -> bool {
        self.update(input) == WidgetEvent::Clicked
    }
}

/// A button labelled `label` at `r`: the default in the accent, a destructive one in red, and
/// the others in the look's button colour inside its hairline. A disabled default keeps a dim
/// accent, and the others go flat.
pub fn draw_button(fb: &mut FrameBuf, r: Rect, label: &str, kind: Kind, state: ButtonState, theme: &Theme) {
    let (c, d) = (theme.controls, theme.dialog);
    let square = theme.radius <= 0;
    if state.focused && !square {
        widget::draw_ring(fb, &r, theme.radius, theme);
    }
    let pick = |idle: Color, hover: Color, active: Color| if state.pressed { active } else if state.hovered { hover } else { idle };
    // The fill, the hairline round it, and the label.
    let (fill, edge, ink) = match kind {
        Kind::Default if state.enabled => (pick(theme.accent, d.default_hover, d.default_active), None, theme.text_active),
        Kind::Default => (c.disabled_on, None, theme.text_secondary),
        Kind::Destructive if state.enabled => (pick(d.danger, d.danger_hover, d.danger_active), None, d.danger_text),
        _ if !state.enabled => (if square { theme.widget_bg } else { c.button_disabled }, Some(c.disabled_edge), theme.text_secondary),
        // The square look's button has the contract's colours (docs/gui/breengel.md, 14.3).
        _ if square => (pick(theme.widget_bg, theme.widget_bg_hover, theme.widget_bg_active), Some(theme.border), theme.text_primary),
        _ => (pick(c.button, c.button_hover, c.button_active), Some(theme.border), theme.text_primary),
    };
    if square {
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, fill);
        if edge.is_some() {
            widget::draw_widget_border(fb, &r, theme.border);
        }
    } else {
        let line = if edge.is_some() { theme.border_width.min(1) } else { 0 };
        if let Some(edge) = edge {
            shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, theme.radius, edge);
        }
        shapes::rounded_rect(fb, r.x + line, r.y + line, r.w - 2 * line, r.h - 2 * line, theme.radius - line, fill);
    }
    draw_button_label(fb, r, label, ink, theme);
    if state.focused && square {
        widget::draw_focus_ring(fb, &r, theme);
    }
}

/// The label in the middle of `r`, shortened clear of its edges.
fn draw_button_label(fb: &mut FrameBuf, r: Rect, label: &str, ink: Color, theme: &Theme) {
    let side = theme.space.m.min(r.w / 8);
    let inner = Rect::new(r.x + side, r.y, r.w - 2 * side, r.h);
    if theme.radius <= 0 {
        text::draw_text_centered(fb, label.as_bytes(), &inner, ink, theme);
    } else {
        text::draw_label(fb, label.as_bytes(), &inner, theme.text.body, ink, theme);
    }
}

impl super::Widget for Button {
    type Event = crate::WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Button::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { Button::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::{Flag, Role};
        let mut n = super::node(key, parent, Role::Button, &self.label, self.rect, clip);
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        super::flag(&mut n, Flag::Selected, self.kind == Kind::Default);
        self.press.flags(&mut n);
        n
    }
}
