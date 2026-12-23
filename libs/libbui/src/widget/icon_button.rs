//! An icon button: a small button that shows a drawing instead of a label, for a toolbar or a
//! tool palette. One can stay selected, such as the tool in use.
//!
//! ```text
//! IconButton::new(rect, "Brush", draw_brush).shortcut(Shortcut::key(b'b'))
//! button.update(&InputState) -> WidgetEvent  // Clicked on a release inside after a press inside
//! button.key(&KeyInput) -> WidgetEvent       // Clicked on Space or Return while focused
//! button.set_selected(true)                  // the app says which one is
//! tooltip.update(&input, buttons.iter().map(IconButton::hint))
//! ```
//!
//! The name is what a `Tooltip` shows, with the shortcut, and what the UI tree reports. The app
//! matches the shortcut itself, as it does for its other keys.

use alloc::string::String;

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use super::file_browser::icons::mix;
use super::rows::fill_round;
use super::tooltip::Hint;
use super::{Press, Widget};
use crate::shortcut::Shortcut;
use crate::tree::{Flag, Node, Role};
use crate::{InputState, Key, KeyInput, Rect, Theme, WidgetEvent};

/// Draws an icon in one colour in a square, in logical units.
pub type Drawing = fn(&mut FrameBuf, Rect, Color);

/// The icon's square, in a button large enough for it.
const ICON: i32 = 16;

#[derive(Clone, Debug)]
pub struct IconButton {
    pub rect: Rect,
    name: String,
    shortcut: Shortcut,
    icon: Drawing,
    selected: bool,
    enabled: bool,
    focused: bool,
    press: Press,
    redraw: bool,
}

impl IconButton {
    pub fn new(rect: Rect, name: impl Into<String>, icon: Drawing) -> Self {
        Self {
            rect, name: name.into(), shortcut: Shortcut::NONE, icon, selected: false, enabled: true,
            focused: false, press: Press::default(), redraw: false,
        }
    }
    /// The key that does the same, for the tooltip.
    pub fn shortcut(mut self, shortcut: Shortcut) -> Self {
        self.shortcut = shortcut;
        self
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    /// What a `Tooltip` shows for it.
    pub fn hint(&self) -> Hint<'_> {
        Hint { control: self.rect, text: &self.name, shortcut: self.shortcut }
    }
    pub fn set_rect(&mut self, rect: Rect) {
        self.rect = rect;
    }
    pub fn set_selected(&mut self, selected: bool) {
        self.selected = selected;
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
    /// Whether the pointer is over it, and whether it is held down there.
    pub fn touched(&self) -> (bool, bool) {
        (self.press.hovered(), self.press.pressed())
    }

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
    /// A key for the button: Space or Return clicks it when it has the keyboard.
    pub fn key(&mut self, input: &KeyInput<'_>) -> WidgetEvent {
        self.redraw = false;
        let plain = !input.primary() && !input.alt;
        let clicks = self.enabled && self.focused && plain && matches!(input.key, Key::Space | Key::Enter);
        if clicks { WidgetEvent::Clicked } else { WidgetEvent::None }
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    /// Draw the button. At rest only its icon shows; a selected one is the accent, as other
    /// controls that are on are.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let (r, c, d) = (self.rect, theme.controls, theme.dialog);
        if self.focused && self.enabled {
            if theme.radius > 0 { super::draw_ring(fb, &r, theme.radius, theme) } else { super::draw_focus_ring(fb, &r, theme) }
        }
        let fill = match (self.enabled, self.selected, self.touched()) {
            (false, true, _) => Some(c.disabled_on),
            (false, false, _) => None,
            (_, true, (_, true)) => Some(d.default_active),
            (_, true, (true, _)) => Some(d.default_hover),
            (_, true, _) => Some(theme.accent),
            (_, _, (_, true)) => Some(c.button_active),
            (_, _, (true, _)) => Some(c.button),
            _ => None,
        };
        if let Some(fill) = fill {
            fill_round(fb, r, theme.radius, fill);
        }
        let ink = match (self.enabled, self.selected) {
            (true, true) => theme.text_active,
            (true, false) => mix(theme.text_primary, theme.panel_bg, 40),
            (false, _) => mix(theme.text_secondary, theme.panel_bg, 130),
        };
        let side = ICON.min(r.w).min(r.h);
        (self.icon)(fb, Rect::new(r.x + (r.w - side) / 2, r.y + (r.h - side) / 2, side, side), ink);
    }
}

impl Widget for IconButton {
    type Event = WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { IconButton::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> WidgetEvent { IconButton::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::Button, &self.name, self.rect, clip);
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        super::flag(&mut n, Flag::Selected, self.selected);
        self.press.flags(&mut n);
        n
    }
}
