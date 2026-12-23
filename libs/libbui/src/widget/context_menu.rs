//! A context menu: a `MenuPanel` (`menu_panel.rs`) that opens at a point, such as where the
//! right button was pressed.
//!
//! ```ignore
//! use libbui::widget::context_menu::ContextMenu;
//! use libbui::widget::menu_panel::{MenuEvent, MenuItem};
//!
//! // Open it on the right button's press (breengel's `Event::MouseButton` with
//! // `buttons::RIGHT` pressed), at the pointer, inside the window's content. `Shortcut::NONE`
//! // is the constant for an item without one (claim-lint:ok: libs/libbui/src/shortcut.rs):
//! let items = vec![
//!     MenuItem::new(b"Open", OPEN, Shortcut::cmd(b'o')),
//!     MenuItem::new(format!("Rename \"{name}\"").into_bytes(), RENAME, Shortcut::NONE),
//!     MenuItem::separator(),
//!     MenuItem::checkable(b"Show Hidden Files", HIDDEN, Shortcut::cmd_shift(b'.'), shown),
//!     MenuItem::disabled(b"Paste", PASTE, Shortcut::cmd(b'v')),
//! ];
//! menu = Some(ContextMenu::open(items, (x, y), content, theme));
//!
//! // While it is open, pointer events and keys go to it, not to the window beneath.
//! // `MenuEvent::None` is the variant for an input that chose no item and left the menu open
//! // (claim-lint:ok: libs/libbui/src/widget/menu_panel.rs):
//! if let Some(m) = &mut menu {
//!     // `InputState` has one button. Build it from whichever button is held, so the right
//!     // button that opened the menu and a later left click both reach it:
//!     let held = |b: u32| (b != 0) as u32;
//!     let input = InputState::from_raw(x, y, held(buttons), held(prev_buttons), now);
//!     match m.update(&input) {                    // or m.key(&key_input)
//!         MenuEvent::Activated(action) => { menu = None; app.action(action); }
//!         MenuEvent::Closed => menu = None,       // the press that closed it is used up too
//!         MenuEvent::None => {}
//!     }
//!     if m.last_update_redraw() { /* draw again */ }
//! }
//! // Draw it last, over the window's content: `m.draw(fb, theme)`. Report it in the UI tree
//! // with `m.tree_nodes(key, parent, clip, theme)`.
//! ```
//!
//! Behavior:
//! - It opens with its top-left corner at the point. Near `within`'s right or bottom edge it
//!   opens to the left of or above the point instead, then moves as little as it must to stay
//!   inside. A menu taller than `within` tightens its rows toward one line each, and past that
//!   scrolls, with arrow strips at the ends: a press on a strip scrolls one row, and its
//!   release chooses no item (a wheel can call `scroll_by`, which clears the highlight when
//!   the rows move, so Return chooses no row that left the pointer).
//! - Releasing the opening press without moving leaves the menu open. Dragging onto an item
//!   and releasing there chooses it; dragging off the menu and releasing there closes it.
//! - Afterwards a click on an item chooses it. A press outside closes it and returns `Closed`
//!   for that press, which the app does not pass on. Escape closes it.
//! - Keys: Up and Down skip separators and disabled items and wrap; Home and End; Return and
//!   Space choose the highlighted item; a letter jumps to the next item starting with it.
//! - Tree: a `menu` node with a `menuitem` per item (enabled, checked, hovered, visible), the
//!   shortcut's text (`Cmd+Shift+S`) as each item's value.

use alloc::vec::Vec;
use libgfx::surface::Surface as FrameBuf;

use super::menu_panel::{max_width, MenuEvent, MenuItem, MenuPanel, NO_ACTION};
use super::placement::{along, room};
use crate::input::{InputState, Key, KeyInput};
use crate::rect::Rect;
use crate::theme::Theme;

/// How far the pointer must move from where the menu opened, in logical units on either axis,
/// before a release chooses or closes.
const MOVE_SLOP: i32 = 4;

pub struct ContextMenu {
    panel: MenuPanel,
    theme: Theme,
    at: (i32, i32),
    open: bool,
    /// The press that opened the menu is still held.
    opening: bool,
    /// The pointer has left `at` since that press.
    moved: bool,
    /// A press after opening landed inside the panel and is held.
    pressed_inside: bool,
    /// A press on an arrow strip is held: it scrolled, and its release chooses no item.
    strip_pressed: bool,
    redraw: bool,
}

impl ContextMenu {
    /// Open `items` with the panel's corner at `at`, inside `within` (both logical units).
    pub fn open(items: Vec<MenuItem>, at: (i32, i32), within: Rect, theme: &Theme) -> Self {
        let mut panel = MenuPanel::new(items);
        panel.set_rect(place(&panel, at, within, theme), theme);
        crate::layout::layout_changed();
        crate::pointer::cover(true);
        Self { panel, theme: *theme, at, open: true, opening: true, moved: false, pressed_inside: false, strip_pressed: false, redraw: true }
    }

    /// Open `items` under `control`, `gap` below it, or above it where only that has the room:
    /// as wide as the control, so their sides line up. Items that need more run on to the left.
    pub fn open_under(items: Vec<MenuItem>, control: Rect, gap: i32, within: Rect, theme: &Theme) -> Self {
        let mut menu = Self::open(items, (control.x, control.bottom() + gap), within, theme);
        let room = room(within, theme);
        let (w, h) = (control.w.max(menu.panel.content_width(theme)).min(max_width(theme).max(control.w)).min(room.w), menu.panel.rect().h);
        let x = along(control.right() - w, control.right() - w, w, room.x, room.right());
        let y = along(control.bottom() + gap, control.y - gap, h, room.y, room.bottom());
        menu.panel.set_rect(Rect::new(x, y, w, h), theme);
        menu
    }

    /// The panel's rectangle (without its shadow).
    pub fn rect(&self) -> Rect {
        self.panel.rect()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The highlighted item's index.
    pub fn highlighted(&self) -> Option<usize> {
        self.panel.hovered()
    }

    /// Highlight item `i`, as a menu that opens on its present choice does.
    pub fn highlight(&mut self, i: usize) {
        self.panel.set_hovered(Some(i), &self.theme);
    }

    /// Whether the last `update` or `key` changed what the menu draws.
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    /// Scroll a menu taller than its room by `rows` rows (negative is up).
    pub fn scroll_by(&mut self, rows: i32) {
        let theme = self.theme;
        self.panel.scroll_by(rows, &theme);
        self.redraw = true;
    }

    /// Pointer input, built from whichever button is held (see the module's notes).
    pub fn update(&mut self, input: &InputState) -> MenuEvent {
        let before = self.panel.view_state();
        let event = self.update_inner(input);
        self.redraw = self.redraw_after(before, event);
        event
    }

    fn update_inner(&mut self, input: &InputState) -> MenuEvent {
        if !self.open {
            return MenuEvent::None;
        }
        // A press on an arrow strip only scrolls: until its release, wherever that is, the
        // pointer reaches no row (DEV-655). A new press ends a hold whose release went unseen.
        if self.strip_pressed && !input.mouse_pressed {
            self.strip_pressed = !input.mouse_released;
            return MenuEvent::None;
        }
        self.strip_pressed = false;
        let theme = self.theme;
        let (x, y) = (input.mouse_x, input.mouse_y);
        let hit = self.panel.pointer(x, y, &theme);
        let inside = self.panel.rect().contains(x, y);
        if self.opening {
            if (x - self.at.0).abs() > MOVE_SLOP || (y - self.at.1).abs() > MOVE_SLOP {
                self.moved = true;
            }
            if input.mouse_released {
                self.opening = false;
                if self.moved {
                    if let Some(i) = hit {
                        return self.choose(i);
                    }
                    if !inside {
                        return self.close();
                    }
                }
            } else if !input.mouse_down {
                // The button was up before the menu saw it held (a menu opened from the
                // keyboard, or an app that missed the release).
                self.opening = false;
            }
            return MenuEvent::None;
        }
        if input.mouse_pressed {
            if !inside {
                return self.close();
            }
            if self.panel.press_strip(x, y, &theme) {
                self.strip_pressed = true;
                return MenuEvent::None;
            }
            self.pressed_inside = true;
        }
        if input.mouse_released && core::mem::take(&mut self.pressed_inside) {
            if let Some(i) = hit {
                return self.choose(i);
            }
        }
        MenuEvent::None
    }

    /// A key while the menu is open. The menu takes the keys while it is open.
    pub fn key(&mut self, input: &KeyInput<'_>) -> MenuEvent {
        if !self.open {
            self.redraw = false;
            return MenuEvent::None;
        }
        let theme = self.theme;
        let before = self.panel.view_state();
        let event = match input.key {
            Key::Escape => self.close(),
            _ => match self.panel.key(input, &theme) {
                Some(i) => self.choose(i),
                None => MenuEvent::None,
            },
        };
        self.redraw = self.redraw_after(before, event);
        event
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        if self.open {
            self.panel.draw(fb, theme);
        }
    }

    fn redraw_after(&self, before: (Option<usize>, usize), event: MenuEvent) -> bool {
        event != MenuEvent::None || before != self.panel.view_state()
    }

    fn choose(&mut self, i: usize) -> MenuEvent {
        let item = &self.panel.items()[i];
        if !item.selectable() {
            return MenuEvent::None;
        }
        let action = item.action;
        self.close();
        if action == NO_ACTION { MenuEvent::Closed } else { MenuEvent::Activated(action) }
    }

    fn close(&mut self) -> MenuEvent {
        self.open = false;
        crate::layout::layout_changed();
        crate::pointer::cover(false);
        MenuEvent::Closed
    }
}

/// An app may also close a menu by dropping it.
impl Drop for ContextMenu {
    fn drop(&mut self) {
        if self.open {
            crate::pointer::cover(false);
        }
    }
}

/// The panel's rectangle for a menu opened at `at` inside `within`, its shadow included. A
/// menu taller than the room tightens its rows, then scrolls (`MenuPanel`).
fn place(panel: &MenuPanel, at: (i32, i32), within: Rect, theme: &Theme) -> Rect {
    let room = room(within, theme);
    let (w, _) = panel.size(theme);
    let h = panel.fit_height(room.h, theme).unwrap_or(room.h.max(MenuPanel::least_height(theme)));
    let w = w.min(room.w);
    Rect::new(along(at.0, at.0, w, room.x, room.right()), along(at.1, at.1, h, room.y, room.bottom()), w, h)
}

impl super::Widget for ContextMenu {
    type Event = MenuEvent;
    fn rect(&self) -> Rect { self.panel.rect() }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { ContextMenu::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { ContextMenu::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        let mut n = super::node(key, parent, crate::tree::Role::Menu, "", self.panel.rect(), clip);
        super::flag(&mut n, crate::tree::Flag::Expanded, self.open);
        if !self.open {
            super::flag(&mut n, crate::tree::Flag::Visible, false);
        }
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, theme: &Theme) -> Vec<crate::tree::Node> {
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        nodes.extend(self.panel.item_nodes(key, clip, self.open, theme, MenuPanel::shortcut_value));
        nodes
    }
}
