//! A choice: one of a few named options, picked from a drop-down menu.
//!
//! ```text
//! Choice::new(rect, "Wallpaper", ["Dusk", "Dawn"], 0)
//! choice.set_window(rect)                     // what the open menu stays inside
//! choice.update(&InputState) -> ChoiceEvent   // Chose(i) for an option other than the one shown
//! choice.key(&KeyInput) -> ChoiceEvent        // Space, Return, Up, or Down opens it while focused
//! choice.is_open()                            // it then takes the pointer and the keys first
//! choice.draw_menu(fb, theme)                 // over the rest of the window, last
//! ```
//!
//! The control is a button that shows the option chosen, with a mark that says it opens. Its
//! menu is a `ContextMenu`, so it closes on Escape and on a press outside it.

use alloc::string::String;
use alloc::vec::Vec;
use libgfx::surface::Surface as FrameBuf;

use super::context_menu::ContextMenu;
use super::menu_panel::{self, MenuEvent, MenuItem, MenuPanel};
use crate::input::{InputState, Key, KeyInput};
use crate::rect::Rect;
use crate::shortcut::Shortcut;
use crate::text::{self, Align};
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};
use crate::widget::{self, button::{draw_button, ButtonState, Kind}, Press, Widget};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceEvent {
    None,
    Chose(usize),
}

pub struct Choice {
    rect: Rect,
    window: Rect,
    name: String,
    options: Vec<String>,
    chosen: usize,
    menu: Option<ContextMenu>,
    press: Press,
    enabled: bool,
    focused: bool,
    redraw: bool,
    theme: Theme,
}

impl Choice {
    /// `name` is what the choice is of, for the UI tree.
    pub fn new<S: AsRef<str>>(rect: Rect, name: &str, options: impl IntoIterator<Item = S>, chosen: usize) -> Self {
        Self {
            rect, window: rect, name: name.into(), options: options.into_iter().map(|o| o.as_ref().into()).collect(), chosen,
            menu: None, press: Press::default(), enabled: true, focused: false, redraw: false, theme: *Theme::active(),
        }
    }
    pub fn chosen(&self) -> usize {
        self.chosen
    }
    /// The option shown.
    pub fn text(&self) -> &str {
        self.options.get(self.chosen).map_or("", |o| o)
    }
    pub fn options(&self) -> &[String] {
        &self.options
    }
    /// Show option `i`.
    pub fn choose(&mut self, i: usize) {
        self.chosen = i;
    }
    pub fn rect(&self) -> Rect {
        self.rect
    }
    /// Move the control. An open menu closes, since it hangs from where the control was.
    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            self.menu = None;
            crate::layout::layout_changed();
        }
    }
    /// The part of the window the menu stays inside.
    pub fn set_window(&mut self, window: Rect) {
        self.window = window;
    }
    /// The look the menu is laid out for: the active one unless set.
    pub fn set_theme(&mut self, theme: &Theme) {
        self.theme = *theme;
    }
    /// The width that shows the longest option whole, in the control and in its menu.
    pub fn preferred_width(&self, theme: &Theme) -> i32 {
        let widest = self.options.iter().map(|o| text::text_width(o.as_bytes(), theme)).max().unwrap_or(0);
        (widest + theme.space.l + Self::mark_width(theme)).max(MenuPanel::new(self.items()).content_width(theme))
    }
    /// The menu's items. A menu takes action 0 as no answer (`menu_panel::NO_ACTION`), so option
    /// 0 is action 1.
    fn items(&self) -> Vec<MenuItem> {
        self.options.iter().enumerate()
            .map(|(i, o)| MenuItem::checkable(o.clone().into_bytes(), i as u16 + 1, Shortcut::NONE, i == self.chosen)).collect()
    }
    /// The room the mark takes at the control's right.
    fn mark_width(theme: &Theme) -> i32 {
        theme.check_size + 2 * theme.space.m
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.press = Press::default();
            self.menu = None;
        }
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }
    /// Whether the menu shows. The pointer and the keys are then the choice's.
    pub fn is_open(&self) -> bool {
        self.menu.is_some()
    }

    fn open(&mut self) {
        // Its shadow stays clear of the control.
        let gap = self.theme.space.s + self.theme.space.xs;
        let mut menu = ContextMenu::open_under(self.items(), self.rect, gap, self.window, &self.theme);
        menu.highlight(self.chosen);
        self.menu = Some(menu);
        self.redraw = true;
    }
    fn answer(&mut self, event: MenuEvent) -> ChoiceEvent {
        match event {
            MenuEvent::None => return ChoiceEvent::None,
            MenuEvent::Closed => {}
            MenuEvent::Activated(action) => {
                self.menu = None;
                let to = usize::from(action).saturating_sub(1);
                if to != self.chosen {
                    self.chosen = to;
                    return ChoiceEvent::Chose(to);
                }
            }
        }
        self.menu = None;
        ChoiceEvent::None
    }

    pub fn update(&mut self, input: &InputState) -> ChoiceEvent {
        if let Some(menu) = &mut self.menu {
            let event = menu.update(input);
            self.redraw = menu.last_update_redraw();
            return self.answer(event);
        }
        self.redraw = false;
        if !self.enabled {
            return ChoiceEvent::None;
        }
        let before = self.press;
        let acts = self.press.update(self.rect.contains(input.mouse_x, input.mouse_y), input);
        self.redraw = !before.looks_like(&self.press);
        if acts {
            self.press = Press::default();
            self.open();
        }
        ChoiceEvent::None
    }
    pub fn key(&mut self, input: &KeyInput<'_>) -> ChoiceEvent {
        if let Some(menu) = &mut self.menu {
            let event = menu.key(input);
            self.redraw = menu.last_update_redraw();
            return self.answer(event);
        }
        self.redraw = false;
        let plain = !input.primary() && !input.alt;
        if self.enabled && self.focused && plain && matches!(input.key, Key::Space | Key::Enter | Key::Up | Key::Down) {
            self.open();
        }
        ChoiceEvent::None
    }
    /// The wheel over an open menu, positive up.
    pub fn wheel(&mut self, steps: i32) {
        if let Some(menu) = &mut self.menu {
            menu.scroll_by(steps.saturating_neg());
        }
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let r = self.rect;
        let state = ButtonState {
            hovered: self.press.hovered(),
            pressed: self.press.pressed() || self.is_open(),
            // The open menu shows where the keyboard is.
            focused: self.focused && self.enabled && !self.is_open(),
            enabled: self.enabled,
        };
        draw_button(fb, r, "", Kind::Plain, state, theme);
        let mark = Rect::new(r.right() - theme.space.m - theme.check_size, r.y, theme.check_size, r.h);
        let x = r.x + theme.space.l;
        let room = Rect::new(x, r.y, (mark.x - theme.space.s - x).max(0), r.h);
        let ink = if self.enabled { theme.text_primary } else { theme.text_secondary };
        text::draw_in(fb, self.text(), &room, Align::Left, theme.text.body, ink, theme);
        menu_panel::draw_arrow(fb, mark, false, theme);
    }
    /// Draw the open menu, over what else the window shows.
    pub fn draw_menu(&self, fb: &mut FrameBuf, theme: &Theme) {
        if let Some(menu) = &self.menu {
            menu.draw(fb, theme);
        }
    }
    /// The open menu and its items, under the choice's node `key`.
    pub fn menu_nodes(&self, key: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let nodes = |menu: &ContextMenu| menu.tree_nodes(&alloc::format!("{key}/menu"), Some(key), self.window.intersection(clip), theme);
        self.menu.as_ref().map_or_else(Vec::new, nodes)
    }
}

impl Widget for Choice {
    type Event = ChoiceEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { Choice::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> ChoiceEvent { Choice::update(self, input) }
    /// A button whose value is the option shown, expanded while its menu is open.
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = widget::node(key, parent, Role::Button, &self.name, self.rect, clip);
        n.value = self.text().into();
        widget::flag(&mut n, Flag::Enabled, self.enabled);
        widget::flag(&mut n, Flag::Focused, self.focused);
        self.press.flags(&mut n);
        widget::flag(&mut n, Flag::Expanded, self.is_open());
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        nodes.extend(self.menu_nodes(key, clip, theme));
        nodes
    }
}
