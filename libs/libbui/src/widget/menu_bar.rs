//! Menu bar widget with pull-down menus. Its sizes come from the look and the line height of
//! its text (`menu_metrics.rs`, ruling DEV-645); each drop-down is a `MenuPanel`
//! (`menu_panel.rs`), the floating panel the context menu uses too.

use alloc::vec::Vec;
use libgfx::surface::Surface as FrameBuf;
use crate::drawing as shapes;

use crate::input::InputState;
use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;

use super::menu_panel::{fill_highlight, MenuPanel};
pub use super::menu_panel::{MenuAction, MenuEvent, MenuItem, NO_ACTION};

#[path = "menu_metrics.rs"]
mod metrics;
pub use metrics::{bar_height, line_height, Metrics};

// ── Menu ─────────────────────────────────────────────────────────────────────

/// A top-level menu (label + list of items).
pub struct Menu {
    pub label: &'static [u8],
    pub items: Vec<MenuItem>,
}

// ── Internal state machine ────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuState {
    /// No dropdown open, mouse is not over any header.
    Closed,
    /// No dropdown open, mouse is hovering a header (click-to-open mode).
    Idle,
    /// A dropdown is open.
    Open,
}

// ── MenuBar ───────────────────────────────────────────────────────────────────

/// Horizontal menu bar with pull-down menus. The bar is as tall as the look makes it
/// (`bar_height`), whatever height its rectangle is given. `update` and `key` return
/// `MenuEvent::Activated` for a chosen item and otherwise the empty variant; a bar does not
/// return `Closed`.
pub struct MenuBar {
    layout_theme: Theme,
    rect: Rect,
    /// The window's client, which the panels and their shadows stay inside (`set_area`).
    area: Option<Rect>,
    labels: Vec<&'static [u8]>,
    panels: Vec<MenuPanel>,
    state: MenuState,
    /// Which top-level menu is currently open (only valid when state == Open).
    open_index: Option<usize>,
    /// The heading under the pointer while no menu is open.
    hover_top: Option<usize>,
    /// Pre-computed bounding rects of each top-level label button.
    top_rects: Vec<Rect>,
    /// After a press opens a menu, the release that follows activates an item only if the
    /// pointer was dragged onto one; a release on the heading leaves the menu open.
    click_mode: bool,
    /// An arrow strip took the last press, and holds the pointer until the button comes up.
    strip_pressed: bool,
    redraw: bool,
}

impl MenuBar {
    /// Construct a new `MenuBar` at `rect`'s position and width.
    ///
    /// `top_rects` are approximated immediately using 6 px per character so
    /// the widget is usable before `layout()` is called with a real theme.
    pub fn new(rect: Rect, menus: Vec<Menu>) -> Self {
        let layout_theme = Theme::current();
        let rect = Rect::new(rect.x, rect.y, rect.w, bar_height(&layout_theme));
        let labels: Vec<&'static [u8]> = menus.iter().map(|menu| menu.label).collect();
        let top_rects = Self::compute_top_rects_approx(&rect, &labels, &layout_theme);
        let mut bar = Self {
            layout_theme,
            rect,
            area: None,
            labels,
            panels: menus.into_iter().map(|menu| MenuPanel::new(menu.items)).collect(),
            state: MenuState::Closed,
            open_index: None,
            hover_top: None,
            top_rects,
            click_mode: false,
            strip_pressed: false,
            redraw: false,
        };
        bar.place_panels();
        bar
    }

    /// Recompute top-level label rects using actual font metrics from `theme`.
    /// Call this once after construction (and after any font change).
    pub fn layout(&mut self, theme: &Theme) {
        self.layout_theme = *theme;
        crate::layout::layout_changed();
        self.rect.h = bar_height(theme);
        self.top_rects = Self::compute_top_rects_exact(&self.rect, &self.labels, theme);
        self.place_panels();
    }

    /// Update the bar's position and width (e.g. after a window resize).
    pub fn set_rect(&mut self, rect: Rect) {
        let rect = Rect::new(rect.x, rect.y, rect.w, bar_height(&self.layout_theme));
        if self.rect != rect { crate::layout::layout_changed(); }
        self.rect = rect;
        self.top_rects = Self::compute_top_rects_approx(&rect, &self.labels, &self.layout_theme);
        self.place_panels();
    }

    /// Keep each panel, its shadow included, inside `area`, the window's client. Until an app
    /// sets one, a panel keeps within the bar's width and may reach any distance down.
    pub fn set_area(&mut self, area: Rect) {
        if self.area != Some(area) {
            crate::layout::layout_changed();
            self.area = Some(area);
            self.place_panels();
        }
    }

    /// The bar strip's height, which content below it starts from.
    pub fn height(&self) -> i32 {
        self.rect.h
    }

    /// Returns `true` if a dropdown is currently visible.
    pub fn is_open(&self) -> bool {
        self.state == MenuState::Open
    }

    /// The open menu's panel, if one is open.
    pub fn open_panel(&self) -> Option<Rect> {
        let index = self.open_index.filter(|_| self.is_open())?;
        Some(self.panels[index].rect())
    }

    /// Force-close any open dropdown.
    pub fn close(&mut self) {
        if self.is_open() { crate::layout::layout_changed(); }
        if let Some(i) = self.open_index {
            self.panels[i].set_hovered(None, &self.layout_theme);
        }
        self.state = MenuState::Closed;
        self.open_index = None;
        self.click_mode = false;
        self.strip_pressed = false;
    }

    /// Open menu `idx` from its top, with no item highlighted.
    fn open(&mut self, idx: usize, theme: &Theme) {
        if let Some(old) = self.open_index {
            self.panels[old].set_hovered(None, theme);
        }
        self.panels[idx].set_hovered(None, theme);
        self.panels[idx].scroll_by(i32::MIN, theme);
        self.open_index = Some(idx);
    }

    /// Set the enabled state of the item with the given action ID.
    pub fn set_enabled(&mut self, action: MenuAction, enabled: bool) {
        for panel in &mut self.panels {
            if panel.set_enabled(action, enabled) {
                return;
            }
        }
    }

    /// Set the checked state of the item with the given action ID.
    pub fn set_checked(&mut self, action: MenuAction, checked: bool) {
        for panel in &mut self.panels {
            if panel.set_checked(action, checked) {
                break;
            }
        }
        // A first check mark adds the check-mark column.
        self.place_panels();
    }

    /// The enabled item whose shortcut `input` is (Command or Control as the primary key).
    pub fn match_key(&self, input: &crate::KeyInput<'_>) -> Option<MenuAction> {
        self.match_key_with(input, crate::shortcut::Primary::CommandOrControl)
    }

    /// The enabled item whose shortcut `input` is under `policy`.
    pub fn match_key_with(&self, input: &crate::KeyInput<'_>, policy: crate::shortcut::Primary) -> Option<MenuAction> {
        self.panels
            .iter()
            .flat_map(|panel| panel.items().iter())
            .find(|item| item.selectable() && item.shortcut.matches_with(input, policy))
            .map(|item| item.action)
    }

    /// Whether the last `update` or `key` changed what the bar draws.
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    /// The open menu's highlighted item.
    pub fn highlighted(&self) -> Option<usize> {
        self.panels[self.open_index.filter(|_| self.is_open())?].hovered()
    }

    /// A key while a menu is open: Up, Down, Home, End, and a letter move the highlight
    /// (`MenuPanel::key`), Return and Space choose, Left and Right open the neighbouring
    /// menu, and Escape closes.
    pub fn key(&mut self, input: &crate::KeyInput<'_>) -> MenuEvent {
        self.redraw = false;
        let Some(menu) = self.open_index.filter(|_| self.is_open()) else {
            return MenuEvent::None;
        };
        let theme = self.layout_theme;
        match input.key {
            crate::Key::Escape => {
                self.close();
                self.redraw = true;
            }
            crate::Key::Left | crate::Key::Right => {
                let n = self.panels.len();
                let next = if input.key == crate::Key::Left { (menu + n - 1) % n } else { (menu + 1) % n };
                if next != menu {
                    let keyboard = self.panels[menu].hovered().is_some();
                    self.open(next, &theme);
                    if keyboard {
                        let first = self.panels[next].items().iter().position(MenuItem::selectable);
                        self.panels[next].set_hovered(first, &theme);
                    }
                    crate::layout::layout_changed();
                    self.redraw = true;
                }
            }
            _ => {
                let before = self.panels[menu].hovered();
                if let Some(i) = self.panels[menu].key(input, &theme) {
                    self.redraw = true;
                    return self.activate_item(menu, i);
                }
                self.redraw = before != self.panels[menu].hovered();
            }
        }
        MenuEvent::None
    }

    pub fn update(&mut self, input: &InputState, theme: &Theme) -> MenuEvent {
        let view = |bar: &Self| bar.open_index.filter(|_| bar.is_open()).map(|i| bar.panels[i].view_state());
        let before = (self.state, self.open_index, view(self), self.hover_top);
        let event = self.update_inner(input, theme);
        let after = (self.state, self.open_index, view(self), self.hover_top);
        self.redraw = before != after;
        if (before.0, before.1) != (after.0, after.1) { crate::layout::layout_changed(); }
        event
    }

    fn update_inner(&mut self, input: &InputState, theme: &Theme) -> MenuEvent {
        let mx = input.mouse_x;
        let my = input.mouse_y;

        match self.state {
            // ── Closed / Idle ─────────────────────────────────────────────
            MenuState::Closed | MenuState::Idle => {
                let top_hit = self.hit_top(mx, my);
                self.hover_top = top_hit;
                self.state = if top_hit.is_some() {
                    MenuState::Idle
                } else {
                    MenuState::Closed
                };

                if input.mouse_pressed {
                    if let Some(idx) = top_hit {
                        self.open(idx, theme);
                        self.state = MenuState::Open;
                        self.hover_top = None;
                        self.click_mode = true;
                    }
                }
            }

            // ── Open ─────────────────────────────────────────────────────
            MenuState::Open => {
                let menu_idx = match self.open_index {
                    Some(i) => i,
                    None => {
                        self.close();
                        return MenuEvent::None;
                    }
                };

                // A press on an arrow strip only scrolls: until its release, wherever that is,
                // the pointer reaches no row or heading (DEV-655). A new press ends a hold
                // whose release the bar didn't see.
                if self.strip_pressed && !input.mouse_pressed {
                    self.strip_pressed = !input.mouse_released;
                    return MenuEvent::None;
                }
                self.strip_pressed = false;

                let top_hit = self.hit_top(mx, my);
                // Hover tracking inside the dropdown.
                let item_hit = self.panels[menu_idx].pointer(mx, my, theme);

                if let Some(new_idx) = top_hit {
                    // Moving or pressing over another heading switches to its menu.
                    if new_idx != menu_idx {
                        self.open(new_idx, theme);
                        return MenuEvent::None;
                    }
                    // Pressing the open menu's heading closes it. The release that follows
                    // finds the bar closed, and only a press opens a menu.
                    if input.mouse_pressed {
                        self.close();
                        return MenuEvent::None;
                    }
                }

                // A press anywhere but a heading or the panel closes the menu.
                let over_dd = self.panels[menu_idx].rect().contains(mx, my);
                if input.mouse_pressed && !over_dd {
                    self.close();
                    return MenuEvent::None;
                }
                // A press on an arrow strip scrolls one row, while rows are hidden that way.
                if input.mouse_pressed && self.panels[menu_idx].press_strip(mx, my, theme) {
                    self.strip_pressed = true;
                    self.click_mode = false;
                    return MenuEvent::None;
                }

                // Activate item on release (after click_mode settles).
                if input.mouse_released {
                    // In click_mode the first release just arms the widget
                    // (unless the cursor moved onto a real item already).
                    if self.click_mode {
                        self.click_mode = false;
                        // If released on an item immediately, activate it.
                        if let Some(item_idx) = item_hit {
                            return self.activate_item(menu_idx, item_idx);
                        }
                        // Released on a header or outside: stay open.
                        return MenuEvent::None;
                    }

                    if let Some(item_idx) = item_hit {
                        return self.activate_item(menu_idx, item_idx);
                    }

                    // Released outside: close.
                    if top_hit.is_none() && !over_dd {
                        self.close();
                    }
                }
            }
        }

        MenuEvent::None
    }

    /// Draw the menu bar and any open dropdown.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let m = Metrics::of(theme);
        // ── Bar strip ─────────────────────────────────────────────────────
        shapes::fill_rect(fb, self.rect.x, self.rect.y, self.rect.w, self.rect.h, theme.panel_bg);
        // A hairline along its foot.
        let line = theme.border_width;
        // The hairline that parts a window's strips everywhere else, or the square look's border.
        let foot = if theme.radius > 0 { theme.separator } else { theme.border };
        shapes::fill_rect(fb, self.rect.x, self.rect.bottom() - line, self.rect.w, line, foot);

        // ── Top-level labels ──────────────────────────────────────────────
        // Headings past a narrow bar's end are cut off there, as `hit_top` stops there.
        let th = text::text_height(theme);
        shapes::push_clip(fb, libgfx::surface::Rect::new(self.rect.x, self.rect.y, self.rect.w, self.rect.h));
        for (i, (label, r)) in self.labels.iter().zip(&self.top_rects).enumerate() {
            let is_open = self.open_index == Some(i) && self.state == MenuState::Open;
            let is_hover = self.state == MenuState::Idle && self.hover_top == Some(i);

            if is_open || is_hover {
                let bg = if is_open { theme.widget_bg_active } else { theme.widget_bg_hover };
                let pill = Rect::new(r.x + m.inset, r.y + m.inset_y, r.w - 2 * m.inset, r.h - 2 * m.inset_y);
                fill_highlight(fb, &pill, theme, bg);
            }

            let text_color = if is_open {
                theme.text_active
            } else {
                theme.text_primary
            };
            text::draw_text(fb, label, r.x + m.pad_x, r.y + (r.h - th) / 2, text_color, theme);
        }
        fb.pop_clip();

        // ── Dropdown ──────────────────────────────────────────────────────
        if let Some(panel) = self.open_index.filter(|_| self.is_open()).and_then(|i| self.panels.get(i)) {
            panel.draw(fb, theme);
        }
    }

    // ── Private helpers ───────────────────────────────────────────────────────

    fn compute_top_rects_approx(rect: &Rect, labels: &[&[u8]], theme: &Theme) -> Vec<Rect> {
        Self::compute_top_rects(rect, labels, theme, |label| label.len() as i32 * 6)
    }

    fn compute_top_rects_exact(rect: &Rect, labels: &[&[u8]], theme: &Theme) -> Vec<Rect> {
        Self::compute_top_rects(rect, labels, theme, |label| text::text_width(label, theme))
    }

    fn compute_top_rects(rect: &Rect, labels: &[&[u8]], theme: &Theme, width: impl Fn(&[u8]) -> i32) -> Vec<Rect> {
        let m = Metrics::of(theme);
        let mut x = rect.x + m.margin;
        labels.iter().map(|label| {
            let w = width(label) + m.pad_x * 2;
            let r = Rect::new(x, rect.y, w, m.bar);
            x += w;
            r
        }).collect()
    }

    /// Place each drop-down a little below its heading at full size where the area has room
    /// (`set_area`; without one, the bar's width). Otherwise it moves left, narrows, its rows
    /// tighten (to a line each at the least), and it closes the gap under the bar, each only as
    /// far as it must for the panel and its shadow to stay inside the area. Its top stays at or
    /// below the bar's foot, so a still click on a heading lands on the heading rather than a
    /// row. When rows of a line each are too many for the room under the bar, they scroll
    /// between arrow strips at the panel's top and foot.
    fn place_panels(&mut self) {
        let theme = self.layout_theme;
        let m = Metrics::of(&theme);
        let area = self.area.unwrap_or(Rect::new(self.rect.x, self.rect.y, self.rect.w, 1 << 20));
        // How far the shadow reaches past each side of a panel.
        let reach = super::group::floating_reach(&Rect::new(0, 0, 0, 0), &theme);
        let (left, right) = (area.x - reach.x, area.right() - reach.right());
        let bottom = area.bottom() - reach.bottom();
        let (foot, below) = (self.rect.bottom(), self.rect.bottom() + m.margin);
        for (i, panel) in self.panels.iter_mut().enumerate() {
            let (w, _) = panel.size(&theme);
            let w = w.min(right - left).max(0);
            let anchor = self.top_rects.get(i).unwrap_or(&self.rect);
            let x = anchor.x.min(right - w).max(left);
            let (y, h) = match (panel.fit_height(bottom - below, &theme), panel.fit_height(bottom - foot, &theme)) {
                (Some(h), _) => (below, h),
                (None, Some(h)) => ((bottom - h).max(foot), h),
                // A client too short for even one row still shows one, past its foot.
                (None, None) => (foot, (bottom - foot).max(MenuPanel::least_height(&theme))),
            };
            panel.set_rect(Rect::new(x, y, w, h), &theme);
        }
    }

    // The widget draws the popup and its shadow as well as the strip, so its tree clip covers the
    // strip, the popup, and the shadow.
    fn tree_bounds(&self) -> Rect {
        let Some(popup) = self.open_panel() else { return self.rect; };
        let popup = super::group::floating_reach(&popup, &self.layout_theme);
        let x = self.rect.x.min(popup.x);
        let y = self.rect.y.min(popup.y);
        Rect::new(x, y, self.rect.right().max(popup.right()) - x,
            self.rect.bottom().max(popup.bottom()) - y)
    }

    /// The heading under (px, py): each heading tests its own rectangle.
    fn hit_top(&self, px: i32, py: i32) -> Option<usize> {
        if !self.rect.contains(px, py) {
            return None;
        }
        self.top_rects.iter().position(|r| r.contains(px, py))
    }

    /// Activate item at `item_idx` inside the menu at `menu_idx`. Closes the
    /// dropdown and returns the appropriate `MenuEvent`.
    fn activate_item(&mut self, menu_idx: usize, item_idx: usize) -> MenuEvent {
        let item = &self.panels[menu_idx].items()[item_idx];
        if !item.selectable() {
            return MenuEvent::None;
        }
        let action = item.action;
        self.close();
        if action != NO_ACTION {
            MenuEvent::Activated(action)
        } else {
            MenuEvent::None
        }
    }
}

impl super::Widget for MenuBar {
    type Event = MenuEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { MenuBar::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event {
        let theme = self.layout_theme;
        self.update(input, &theme)
    }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::Role;
        let mut n = super::node(key, parent, Role::Menubar, "", self.tree_bounds(), clip);
        super::flag(&mut n, crate::tree::Flag::Expanded, self.is_open());
        n
    }
    /// The bar, a `menu` per heading (its panel's bounds while open), and its `menuitem`s,
    /// whose value is the item's action.
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, theme: &Theme) -> Vec<crate::tree::Node> {
        use crate::tree::{Role, Flag};
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        // Dropdowns escape the menubar strip, but remain clipped by its ancestors.
        for (i, (label, panel)) in self.labels.iter().zip(&self.panels).enumerate() {
            let menu_key = alloc::format!("{key}/{i}");
            let open = self.open_index == Some(i) && self.is_open();
            let bounds = if open { panel.rect() } else { self.top_rects[i] };
            let mut n = super::node(&menu_key, Some(key), Role::Menu, &super::name(label), bounds, clip);
            super::flag(&mut n, Flag::Expanded, open);
            super::flag(&mut n, Flag::Hovered, self.state == MenuState::Idle && self.hover_top == Some(i));
            nodes.push(n);
            nodes.extend(panel.item_nodes(&menu_key, clip, open, theme, |item| item.action.into()));
        }
        nodes
    }
}
