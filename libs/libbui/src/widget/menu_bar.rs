//! Menu bar widget with pull-down menus. Its sizes come from the look and the line height of
//! its text (`menu_metrics.rs`, ruling DEV-645); its panels float as the look's sheets do.

use alloc::vec::Vec;
use libgfx::surface::Surface as FrameBuf;
use crate::drawing as shapes;

use crate::input::InputState;
use crate::rect::Rect;
use crate::shortcut::Shortcut;
use crate::text;
use crate::theme::Theme;

#[path = "menu_metrics.rs"]
mod metrics;
pub use metrics::{bar_height, line_height, Metrics};

// ── Public action type ────────────────────────────────────────────────────────

/// Opaque action ID returned when a menu item is activated.
pub type MenuAction = u16;

/// Sentinel for "no action" (separators and placeholders).
pub const NO_ACTION: MenuAction = 0;

// ── MenuItem ─────────────────────────────────────────────────────────────────

/// A single entry in a dropdown menu.
#[derive(Clone, Copy)]
pub struct MenuItem {
    pub label: &'static [u8],
    pub action: MenuAction,
    pub shortcut: Shortcut,
    pub enabled: bool,
    /// The item can carry a check mark; its menu then keeps a column for the marks.
    pub checkable: bool,
    pub checked: bool,
    pub separator: bool,
}

impl MenuItem {
    /// Normal, enabled menu item.
    pub const fn new(label: &'static [u8], action: MenuAction, shortcut: Shortcut) -> Self {
        Self { label, action, shortcut, enabled: true, checkable: false, checked: false, separator: false }
    }

    /// Disabled (greyed-out) menu item.
    pub const fn disabled(label: &'static [u8], action: MenuAction, shortcut: Shortcut) -> Self {
        Self { label, action, shortcut, enabled: false, checkable: false, checked: false, separator: false }
    }

    /// Horizontal separator line.
    pub const fn separator() -> Self {
        Self {
            label: b"",
            action: NO_ACTION,
            shortcut: Shortcut::NONE,
            enabled: false,
            checkable: false,
            checked: false,
            separator: true,
        }
    }

    /// Checkable item (shows a tick when `checked == true`).
    pub const fn checkable(
        label: &'static [u8],
        action: MenuAction,
        shortcut: Shortcut,
        checked: bool,
    ) -> Self {
        Self { label, action, shortcut, enabled: true, checkable: true, checked, separator: false }
    }
}

// ── Menu ─────────────────────────────────────────────────────────────────────

/// A top-level menu (label + list of items).
pub struct Menu {
    pub label: &'static [u8],
    pub items: Vec<MenuItem>,
}

impl Menu {
    fn has_checks(&self) -> bool {
        self.items.iter().any(|item| item.checkable || item.checked)
    }
}

// ── MenuEvent ─────────────────────────────────────────────────────────────────

/// Events returned by `MenuBar::update`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuEvent {
    /// Nothing happened this frame.
    None,
    /// A menu item was activated; payload is the item's `action` ID.
    Activated(MenuAction),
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
/// (`bar_height`), whatever height its rectangle is given.
pub struct MenuBar {
    layout_theme: Theme,
    rect: Rect,
    /// The window's client, which the panels and their shadows stay inside (`set_area`).
    area: Option<Rect>,
    menus: Vec<Menu>,
    state: MenuState,
    /// Which top-level menu is currently open (only valid when state == Open).
    open_index: Option<usize>,
    /// Which dropdown item is hovered (index into the open menu's items).
    hover_item: Option<usize>,
    /// Pre-computed bounding rects of each top-level label button.
    top_rects: Vec<Rect>,
    /// After a press opens a menu, the release that follows activates an item only if the
    /// pointer was dragged onto one; a release on the heading leaves the menu open.
    click_mode: bool,
    /// The first item the open menu shows, when its rows are too many for the room under the bar.
    scroll: usize,
    /// An arrow strip took the last press, and holds the pointer until the button comes up.
    strip_pressed: bool,
    redraw: bool,
}

/// A menu's panel as laid out in its area.
#[derive(Clone, Copy)]
struct Panel {
    rect: Rect,
    /// The height of an item row.
    row: i32,
    /// The first item shown, and the last item that can be first.
    first: usize,
    last_first: usize,
    /// The arrow strips at the panel's top and bottom of a menu that scrolls, or 0.
    strip: i32,
}

impl MenuBar {
    /// Construct a new `MenuBar` at `rect`'s position and width.
    ///
    /// `top_rects` are approximated immediately using 6 px per character so
    /// the widget is usable before `layout()` is called with a real theme.
    pub fn new(rect: Rect, menus: Vec<Menu>) -> Self {
        let layout_theme = Theme::current();
        let rect = Rect::new(rect.x, rect.y, rect.w, bar_height(&layout_theme));
        let top_rects = Self::compute_top_rects_approx(&rect, &menus, &layout_theme);
        Self {
            layout_theme,
            rect,
            area: None,
            menus,
            state: MenuState::Closed,
            open_index: None,
            hover_item: None,
            top_rects,
            click_mode: false,
            scroll: 0,
            strip_pressed: false,
            redraw: false,
        }
    }

    /// Recompute top-level label rects using actual font metrics from `theme`.
    /// Call this once after construction (and after any font change).
    pub fn layout(&mut self, theme: &Theme) {
        self.layout_theme = *theme;
        crate::layout::layout_changed();
        self.rect.h = bar_height(theme);
        self.top_rects = Self::compute_top_rects_exact(&self.rect, &self.menus, theme);
    }

    /// Update the bar's position and width (e.g. after a window resize).
    pub fn set_rect(&mut self, rect: Rect) {
        let rect = Rect::new(rect.x, rect.y, rect.w, bar_height(&self.layout_theme));
        if self.rect != rect { crate::layout::layout_changed(); }
        self.rect = rect;
        self.top_rects = Self::compute_top_rects_approx(&rect, &self.menus, &self.layout_theme);
    }

    /// Keep each panel, its shadow included, inside `area`, the window's client. Until an app
    /// sets one, a panel keeps within the bar's width and may reach any distance down.
    pub fn set_area(&mut self, area: Rect) {
        if self.area != Some(area) { crate::layout::layout_changed(); }
        self.area = Some(area);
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
        Some(self.dropdown_rect(index, &self.layout_theme))
    }

    /// Force-close any open dropdown.
    pub fn close(&mut self) {
        if self.is_open() { crate::layout::layout_changed(); }
        self.state = MenuState::Closed;
        self.open_index = None;
        self.hover_item = None;
        self.click_mode = false;
        self.scroll = 0;
        self.strip_pressed = false;
    }

    /// Set the enabled state of the item with the given action ID.
    pub fn set_enabled(&mut self, action: MenuAction, enabled: bool) {
        for menu in &mut self.menus {
            for item in &mut menu.items {
                if item.action == action {
                    item.enabled = enabled;
                    return;
                }
            }
        }
    }

    /// Set the checked state of the item with the given action ID.
    pub fn set_checked(&mut self, action: MenuAction, checked: bool) {
        for menu in &mut self.menus {
            for item in &mut menu.items {
                if item.action == action {
                    item.checked = checked;
                    return;
                }
            }
        }
    }

    /// The enabled item whose shortcut `input` is (Command or Control as the primary key).
    pub fn match_key(&self, input: &crate::KeyInput<'_>) -> Option<MenuAction> {
        self.match_key_with(input, crate::shortcut::Primary::CommandOrControl)
    }

    /// The enabled item whose shortcut `input` is under `policy`.
    pub fn match_key_with(&self, input: &crate::KeyInput<'_>, policy: crate::shortcut::Primary) -> Option<MenuAction> {
        self.menus
            .iter()
            .flat_map(|menu| menu.items.iter())
            .find(|item| item.enabled && !item.separator && item.shortcut.matches_with(input, policy))
            .map(|item| item.action)
    }

    /// Process mouse input.  Call every frame.
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }
    pub fn highlighted(&self) -> Option<usize> {
        self.hover_item
    }
    pub fn key(&mut self, input: &crate::KeyInput<'_>) -> MenuEvent {
        self.redraw = false;
        let Some(menu) = self.open_index else {
            return MenuEvent::None;
        };
        if !self.is_open() {
            return MenuEvent::None;
        }
        match input.key {
            crate::Key::Escape => {
                self.close();
                self.redraw = true;
            }
            crate::Key::Enter => {
                if let Some(i) = self.hover_item {
                    self.redraw = true;
                    return self.activate_item(menu, i);
                }
            }
            crate::Key::Up | crate::Key::Down => {
                let n = self.menus[menu].items.len();
                for step in 1..=n {
                    let i = match self.hover_item {
                        Some(i) if input.key == crate::Key::Up => (i + n - step) % n,
                        Some(i) => (i + step) % n,
                        None if input.key == crate::Key::Up => n - step,
                        None => step - 1,
                    };
                    let item = &self.menus[menu].items[i];
                    if item.enabled && !item.separator {
                        self.redraw = self.hover_item != Some(i);
                        self.hover_item = Some(i);
                        self.reveal(menu, i);
                        break;
                    }
                }
            }
            _ => {}
        }
        MenuEvent::None
    }
    pub fn update(&mut self, input: &InputState, theme: &Theme) -> MenuEvent {
        let before = (self.state, self.open_index, self.hover_item, self.scroll);
        let event = self.update_inner(input, theme);
        self.redraw = before != (self.state, self.open_index, self.hover_item, self.scroll);
        if (before.0, before.1, before.3) != (self.state, self.open_index, self.scroll) { crate::layout::layout_changed(); }
        event
    }

    /// Scroll the open menu at `menu` so that its item `i` shows.
    fn reveal(&mut self, menu: usize, i: usize) {
        let theme = self.layout_theme;
        let m = Metrics::of(&theme);
        let before = self.scroll;
        loop {
            let p = self.dropdown_geometry(menu, &theme);
            if i < p.first {
                self.scroll = i;
            } else if p.first < p.last_first && self.item_rows(menu, p, m).nth(i).is_some_and(|(_, _, row)| row.h == 0) {
                self.scroll = p.first + 1;
                continue;
            }
            if self.scroll != before {
                self.redraw = true;
                crate::layout::layout_changed();
            }
            return;
        }
    }

    /// The first item the open menu `menu` shows after a press at (`px`, `py`) on an arrow strip:
    /// one row up from its top strip, one down from its foot's, or the same with no row hidden
    /// that way. A press off the strips gives no item.
    fn strip_hit(&self, menu: usize, px: i32, py: i32, theme: &Theme) -> Option<usize> {
        let p = self.dropdown_geometry(menu, theme);
        if p.strip == 0 || !p.rect.contains(px, py) {
            return None;
        }
        if py < p.rect.y + p.strip {
            Some(p.first.saturating_sub(1))
        } else if py >= p.rect.bottom() - p.strip {
            Some((p.first + 1).min(p.last_first))
        } else {
            None
        }
    }
    fn update_inner(&mut self, input: &InputState, theme: &Theme) -> MenuEvent {
        let mx = input.mouse_x;
        let my = input.mouse_y;

        match self.state {
            // ── Closed / Idle ─────────────────────────────────────────────
            MenuState::Closed | MenuState::Idle => {
                let top_hit = self.hit_top(mx, my);
                self.state = if top_hit.is_some() {
                    MenuState::Idle
                } else {
                    MenuState::Closed
                };

                if input.mouse_pressed {
                    if let Some(idx) = top_hit {
                        self.open_index = Some(idx);
                        self.hover_item = None;
                        self.state = MenuState::Open;
                        self.click_mode = true;
                        self.scroll = 0;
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
                // the pointer reaches no row or heading. A new press ends a hold whose release
                // the bar didn't see.
                if self.strip_pressed && !input.mouse_pressed {
                    self.strip_pressed = !input.mouse_released;
                    return MenuEvent::None;
                }
                self.strip_pressed = false;

                let top_hit = self.hit_top(mx, my);
                let item_hit = self.hit_dropdown_item(menu_idx, mx, my, theme);

                // Hover tracking inside the dropdown.
                self.hover_item = item_hit;

                if let Some(new_idx) = top_hit {
                    // Moving or pressing over another heading switches to its menu.
                    if new_idx != menu_idx {
                        self.open_index = Some(new_idx);
                        self.hover_item = None;
                        self.scroll = 0;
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
                let over_dd = self.dropdown_rect(menu_idx, theme).contains(mx, my);
                if input.mouse_pressed && !over_dd {
                    self.close();
                    return MenuEvent::None;
                }
                // A press on an arrow strip scrolls one row, while rows are hidden that way.
                if input.mouse_pressed {
                    if let Some(first) = self.strip_hit(menu_idx, mx, my, theme) {
                        self.scroll = first;
                        self.strip_pressed = true;
                        self.hover_item = None;
                        return MenuEvent::None;
                    }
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
        shapes::fill_rect(fb, self.rect.x, self.rect.bottom() - line, self.rect.w, line, theme.border);

        // ── Top-level labels ──────────────────────────────────────────────
        let th = text::text_height(theme);
        for (i, menu) in self.menus.iter().enumerate() {
            if i >= self.top_rects.len() {
                break;
            }
            let r = &self.top_rects[i];
            let is_open = self.open_index == Some(i) && self.state == MenuState::Open;
            let is_hover = self.state == MenuState::Idle
                && self.hit_top(r.x + r.w / 2, r.y + r.h / 2) == Some(i);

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
            text::draw_text(fb, menu.label, r.x + m.pad_x, r.y + (r.h - th) / 2, text_color, theme);
        }

        // ── Dropdown ──────────────────────────────────────────────────────
        if self.state == MenuState::Open {
            if let Some(menu_idx) = self.open_index {
                if menu_idx < self.menus.len() {
                    self.draw_dropdown(fb, menu_idx, theme);
                }
            }
        }
    }

    // ── Private helpers ───────────────────────────────────────────────────────

    fn compute_top_rects_approx(rect: &Rect, menus: &[Menu], theme: &Theme) -> Vec<Rect> {
        let m = Metrics::of(theme);
        let mut x = rect.x + m.margin;
        let mut rects = Vec::with_capacity(menus.len());
        for menu in menus {
            let label_w = menu.label.len() as i32 * 6;
            let w = label_w + m.pad_x * 2;
            rects.push(Rect::new(x, rect.y, w, m.bar));
            x += w;
        }
        rects
    }

    fn compute_top_rects_exact(rect: &Rect, menus: &[Menu], theme: &Theme) -> Vec<Rect> {
        let m = Metrics::of(theme);
        let mut x = rect.x + m.margin;
        let mut rects = Vec::with_capacity(menus.len());
        for menu in menus {
            let label_w = text::text_width(menu.label, theme);
            let w = label_w + m.pad_x * 2;
            rects.push(Rect::new(x, rect.y, w, m.bar));
            x += w;
        }
        rects
    }

    /// Where an item's label starts inside its panel: under its heading's label, or past the
    /// check-mark column in a menu that has one.
    fn label_offset(menu: &Menu, m: &Metrics) -> i32 {
        m.pad_x + if menu.has_checks() { m.check } else { 0 }
    }

    /// Compute the required width of the dropdown for the given menu.
    fn compute_dropdown_width(&self, menu_index: usize, theme: &Theme) -> i32 {
        let m = Metrics::of(theme);
        let menu = &self.menus[menu_index];
        let mut max_w = m.min_width;
        for item in &menu.items {
            if item.separator {
                continue;
            }
            let mut row_w = Self::label_offset(menu, &m) + text::text_width(item.label, theme) + m.pad_x;
            if item.shortcut.is_some() {
                let mut buf = [0u8; 24];
                let n = item.shortcut.format(&mut buf);
                row_w += m.shortcut_gap + text::text_width(&buf[..n], theme);
            }
            max_w = max_w.max(row_w);
        }
        max_w
    }

    /// Bounding rect of the dropdown panel for the given menu.
    fn dropdown_rect(&self, menu_index: usize, theme: &Theme) -> Rect {
        self.dropdown_geometry(menu_index, theme).rect
    }

    /// The panel of the menu at `menu_index`. It stands a little below its heading at full size
    /// where the area has room. Otherwise it moves left, narrows, its rows tighten (to a line each
    /// at the least), and it closes the gap under the bar, each only as far as it must for the
    /// panel and its shadow to stay inside the area. Its top stays at or below the bar's foot, so
    /// a still click on a heading lands on the heading rather than a row. When rows of a line each
    /// are too many for the room under the bar, they scroll between arrow strips at the panel's
    /// top and foot.
    fn dropdown_geometry(&self, menu_index: usize, theme: &Theme) -> Panel {
        let m = Metrics::of(theme);
        let menu = &self.menus[menu_index];
        let area = self.area.unwrap_or(Rect::new(self.rect.x, self.rect.y, self.rect.w, 1 << 20));
        // How far the shadow reaches past each side of a panel.
        let reach = super::group::floating_reach(&Rect::new(0, 0, 0, 0), theme);
        let (left, right) = (area.x - reach.x, area.right() - reach.right());
        let bottom = area.bottom() - reach.bottom();

        let w = self.compute_dropdown_width(menu_index, theme).min(right - left).max(0);
        let anchor = self.top_rects.get(menu_index).unwrap_or(&self.rect);
        let x = anchor.x.min(right - w).max(left);

        let items = menu.items.iter().filter(|it| !it.separator).count() as i32;
        let separators = menu.items.len() as i32 - items;
        let fixed = 2 * m.pad_y + separators * m.separator;
        let below = self.rect.bottom() + m.margin;
        let mut row = m.row;
        if items > 0 && below + fixed + items * row > bottom {
            row = ((bottom - below - fixed) / items).clamp(m.line, m.row);
        }
        let h = fixed + items * row;
        // The most room a panel under the bar has.
        let room = bottom - self.rect.bottom();
        if h <= room {
            let y = below.min(bottom - h).max(self.rect.bottom());
            return Panel { rect: Rect::new(x, y, w, h), row, first: 0, last_first: 0, strip: 0 };
        }

        // Rows of a line each scroll between the strips, the panel filling the room under the
        // bar. A client too short for even one row still shows one, past its foot.
        let (row, strip) = (m.line, m.pad_y.max((m.line + 1) / 2));
        let h = room.max(2 * strip + m.line);
        let view = h - 2 * strip;
        // The last item that can be first: the rows from it to the menu's end fit the view.
        let mut last_first = menu.items.len();
        let mut used = 0;
        while last_first > 0 {
            let item = &menu.items[last_first - 1];
            used += if item.separator { m.separator } else { row };
            if used > view { break; }
            last_first -= 1;
        }
        let last_first = last_first.min(menu.items.len().saturating_sub(1));
        let first = if self.open_index == Some(menu_index) { self.scroll.min(last_first) } else { 0 };
        Panel { rect: Rect::new(x, self.rect.bottom(), w, h), row, first, last_first, strip }
    }

    /// The rows of the menu at `menu_index` inside its panel `p`, one per item. A row that the
    /// panel scrolls out of view has no height.
    fn item_rows<'a>(&'a self, menu_index: usize, p: Panel, m: Metrics) -> impl Iterator<Item = (usize, &'a MenuItem, Rect)> + 'a {
        let edge = if p.strip > 0 { p.strip } else { m.pad_y };
        let (top, end) = (p.rect.y + edge, p.rect.bottom() - edge);
        let (mut y, mut full) = (top, false);
        self.menus[menu_index].items.iter().enumerate().map(move |(i, item)| {
            let h = if item.separator { m.separator } else { p.row };
            if i < p.first {
                return (i, item, Rect::new(p.rect.x, top, p.rect.w, 0));
            }
            full = full || (p.strip > 0 && y + h > end);
            if full {
                return (i, item, Rect::new(p.rect.x, end, p.rect.w, 0));
            }
            let row = Rect::new(p.rect.x, y, p.rect.w, h);
            y += h;
            (i, item, row)
        })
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

    /// Return the top-level menu index that the point (px, py) hits, or None.
    fn hit_top(&self, px: i32, py: i32) -> Option<usize> {
        if !self.rect.contains(px, py) {
            return None;
        }
        self.top_rects.iter().position(|r| r.contains(px, py))
    }

    /// Return the dropdown item index hit by (px, py), or None.
    fn hit_dropdown_item(
        &self,
        menu_index: usize,
        px: i32,
        py: i32,
        theme: &Theme,
    ) -> Option<usize> {
        let geometry = self.dropdown_geometry(menu_index, theme);
        if !geometry.rect.contains(px, py) {
            return None;
        }
        self.item_rows(menu_index, geometry, Metrics::of(theme))
            .find(|(_, _, row)| row.contains(px, py))
            .filter(|(_, item, _)| item.enabled && !item.separator)
            .map(|(i, _, _)| i)
    }

    /// Activate item at `item_idx` inside the menu at `menu_idx`. Closes the
    /// dropdown and returns the appropriate `MenuEvent`.
    fn activate_item(&mut self, menu_idx: usize, item_idx: usize) -> MenuEvent {
        let item = &self.menus[menu_idx].items[item_idx];
        if !item.enabled || item.separator {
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

    /// Draw the open dropdown panel.
    fn draw_dropdown(&self, fb: &mut FrameBuf, menu_idx: usize, theme: &Theme) {
        let m = Metrics::of(theme);
        let geometry = self.dropdown_geometry(menu_idx, theme);
        let dd = geometry.rect;
        let menu = &self.menus[menu_idx];
        super::group::draw_floating(fb, &dd, theme);

        let th = text::text_height(theme);
        let label_x = dd.x + Self::label_offset(menu, &m);
        // A scrolling menu's arrows, where rows are hidden that way.
        if geometry.strip > 0 {
            let size = (geometry.strip / 3).max(2);
            let cx = dd.x + dd.w / 2;
            if geometry.first > 0 {
                draw_arrow(fb, cx, dd.y + (geometry.strip - size) / 2, size, false, theme.text_secondary);
            }
            if geometry.first < geometry.last_first {
                draw_arrow(fb, cx, dd.bottom() - geometry.strip + (geometry.strip - size) / 2, size, true, theme.text_secondary);
            }
        }
        for (i, item, row) in self.item_rows(menu_idx, geometry, m) {
            if row.h == 0 {
                continue;
            }
            if item.separator {
                let line = theme.border_width;
                shapes::fill_rect(fb, dd.x + m.pad_x, row.y + (row.h - line) / 2, dd.w - 2 * m.pad_x, line, theme.separator);
                continue;
            }

            let is_hover = self.hover_item == Some(i) && item.enabled;
            if is_hover {
                let highlight = Rect::new(row.x + m.inset, row.y, row.w - 2 * m.inset, row.h);
                fill_highlight(fb, &highlight, theme, theme.accent);
            }

            let (text_color, shortcut_color) = if !item.enabled {
                (theme.text_secondary, theme.text_secondary)
            } else if is_hover {
                (theme.text_active, theme.text_active)
            } else {
                (theme.text_primary, theme.text_secondary)
            };
            let ty = row.y + (row.h - th) / 2;

            // The check mark, centred in its column.
            if item.checked {
                let cx = dd.x + m.pad_x + (m.check - text::text_width(b"*", theme)) / 2;
                text::draw_text(fb, b"*", cx, ty, text_color, theme);
            }

            text::draw_text(fb, item.label, label_x, ty, text_color, theme);

            // Shortcut, right-aligned on the same side padding as the label's. A panel narrowed
            // to fit its window leaves out a shortcut that would run into its label.
            if item.shortcut.is_some() {
                let mut buf = [0u8; 24];
                let n = item.shortcut.format(&mut buf);
                let sc_slice = &buf[..n];
                let sc_x = dd.right() - m.pad_x - text::text_width(sc_slice, theme);
                if sc_x >= label_x + text::text_width(item.label, theme) + m.shortcut_gap {
                    text::draw_text(fb, sc_slice, sc_x, ty, shortcut_color, theme);
                }
            }
        }
    }
}

/// A triangle `size` rows tall centred on `cx`, its top row at `y`, pointing down or up.
fn draw_arrow(fb: &mut FrameBuf, cx: i32, y: i32, size: i32, down: bool, color: libgfx::color::Color) {
    for k in 0..size {
        let half = if down { size - 1 - k } else { k };
        shapes::fill_rect(fb, cx - half, y + k, 2 * half + 1, 1, color);
    }
}

/// A highlight with the look's corners, or square in a look without them.
fn fill_highlight(fb: &mut FrameBuf, r: &Rect, theme: &Theme, color: libgfx::color::Color) {
    if theme.radius > 0 {
        shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, theme.radius, color);
    } else {
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, color);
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
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, theme: &Theme) -> Vec<crate::tree::Node> {
        use crate::tree::{Role, Flag};
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        let m = Metrics::of(theme);
        // Dropdowns escape the menubar strip, but remain clipped by its ancestors.
        for (i, menu) in self.menus.iter().enumerate() {
            let menu_key = alloc::format!("{key}/{i}");
            let open = self.open_index == Some(i) && self.is_open();
            let geometry = self.dropdown_geometry(i, theme);
            let dropdown = geometry.rect;
            let bounds = if open { dropdown } else { self.top_rects[i] };
            let mut n = super::node(&menu_key, Some(key), Role::Menu, &super::name(menu.label), bounds, clip);
            super::flag(&mut n, Flag::Expanded, open);
            nodes.push(n);
            let child_clip = dropdown.intersection(clip);
            for (j, item, row) in self.item_rows(i, geometry, m) {
                if item.separator {
                    continue;
                }
                let mut n = super::node(&alloc::format!("{menu_key}/{j}"), Some(&menu_key),
                    Role::Menuitem, &super::name(item.label), row, child_clip);
                let visible = open && n.clip[2] > 0 && n.clip[3] > 0;
                super::flag(&mut n, Flag::Visible, visible);
                super::flag(&mut n, Flag::Enabled, item.enabled);
                super::flag(&mut n, Flag::Checked, item.checked);
                n.value = item.action.into();
                nodes.push(n);
            }
        }
        nodes
    }

}
