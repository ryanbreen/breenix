//! Horizontal tab bar widget for multi-view applications.

use alloc::vec::Vec;
use libgfx::surface::Surface as FrameBuf;
use crate::drawing as shapes;

use crate::input::{InputState, WidgetEvent};
use crate::rect::Rect;
use crate::text;
use crate::theme::{Strip, Theme};

/// A horizontal tab bar with clickable tab labels.
///
/// Tracks which tab is selected and returns `WidgetEvent::ValueChanged(index)`
/// when the user clicks a different tab.
pub struct TabBar {
    bitmap_font: bool,
    /// The body size of the look laid out with, which input and drawing measure tabs by.
    text_size: f32,
    enabled: bool,
    focused: bool,
    redraw: bool,
    rect: Rect,
    labels: Vec<&'static [u8]>,
    selected: usize,
    scroll: usize,
    hovered: Option<usize>,
    /// The sizes of a strip of pills, and whether the tabs are one.
    strip: Strip,
    pills: bool,
}

impl TabBar {
    /// Create a tab bar occupying `rect` with the given tab labels.
    pub fn new(rect: Rect, labels: Vec<&'static [u8]>, theme: &Theme) -> Self {
        Self {
            bitmap_font: theme.use_bitmap_font,
            text_size: theme.text.body,
            enabled: true,
            focused: false,
            redraw: false,
            rect,
            labels,
            selected: 0,
            scroll: 0,
            hovered: None,
            strip: theme.strip,
            pills: false,
        }
    }

    /// Draw the tabs as a slim strip whose selected tab is a rounded pill, from the left.
    /// The theme's `strip` holds its sizes and colours.
    pub fn with_pills(mut self) -> Self {
        self.pills = true;
        self
    }

    /// The index of the currently selected tab.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Programmatically select a tab. Returns false if index is out of range.
    pub fn set_selected(&mut self, index: usize) -> bool {
        if index < self.labels.len() {
            self.selected = index;
            true
        } else {
            false
        }
    }

    /// Update the tab bar's bounding rectangle (e.g. after a window resize).
    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            crate::layout::layout_changed();
        }
    }

    /// Number of tabs.
    pub fn count(&self) -> usize {
        self.labels.len()
    }

    /// Add a tab with the given label. Returns the new tab's index.
    pub fn add_tab(&mut self, label: &'static [u8]) -> usize {
        crate::layout::layout_changed();
        self.labels.push(label);
        self.labels.len() - 1
    }

    /// Remove a tab by index. Adjusts selected index if needed.
    pub fn remove_tab(&mut self, index: usize) {
        if index >= self.labels.len() {
            return;
        }
        crate::layout::layout_changed();
        self.labels.remove(index);
        if self.selected >= self.labels.len() && !self.labels.is_empty() {
            self.selected = self.labels.len() - 1;
        }
    }

    /// The content area below the tab bar (everything except the tab row).
    pub fn content_rect(&self, full_rect: &Rect) -> Rect {
        Rect::new(
            full_rect.x,
            full_rect.y + self.rect.h,
            full_rect.w,
            full_rect.h - self.rect.h,
        )
    }

    /// Set layout metrics before input, including before the first draw.
    pub fn layout(&mut self, theme: &Theme) {
        if self.bitmap_font != theme.use_bitmap_font || self.text_size != theme.text.body {
            self.bitmap_font = theme.use_bitmap_font;
            self.text_size = theme.text.body;
            crate::layout::layout_changed();
            self.redraw = true;
        }
    }

    fn min_width(&self, index: usize) -> i32 {
        let mut theme = Theme::current();
        theme.use_bitmap_font = self.bitmap_font;
        theme.text.body = self.text_size;
        text::text_width(self.labels[index], &theme).saturating_add(16)
    }
    fn overflowing(&self) -> bool {
        self.labels
            .iter()
            .enumerate()
            .any(|(i, _)| self.min_width(i) > self.rect.w / self.labels.len().max(1) as i32)
    }
    pub fn scroll_by(&mut self, tabs: i32) {
        let next =
            (self.scroll as i64 + tabs as i64).clamp(0, self.labels.len().saturating_sub(1) as i64);
        if self.scroll != next as usize {
            self.scroll = next as usize;
            crate::layout::layout_changed();
        }
    }
    fn tab_rect(&self, index: usize) -> Rect {
        if !self.overflowing() {
            let count = self.labels.len().max(1) as i32;
            if self.pills {
                let w = ((self.rect.w - 2 * self.strip.margin) / count).clamp(0, self.strip.width);
                return Rect::new(self.rect.x + self.strip.margin + index as i32 * w, self.rect.y, w, self.rect.h);
            }
            let w = self.rect.w / count;
            return Rect::new(self.rect.x + index as i32 * w, self.rect.y, w, self.rect.h);
        }
        let start: i32 = (0..index).map(|i| self.min_width(i)).sum();
        let offset: i32 = (0..self.scroll.min(self.labels.len()))
            .map(|i| self.min_width(i))
            .sum();
        Rect::new(
            self.rect.x + start - offset,
            self.rect.y,
            self.min_width(index),
            self.rect.h,
        )
    }

    fn hit_test(&self, px: i32, py: i32) -> Option<usize> {
        if !self.rect.contains(px, py) {
            return None;
        }
        for i in 0..self.labels.len() {
            if self.tab_rect(i).contains(px, py) {
                return Some(i);
            }
        }
        None
    }

    /// Process input. Returns `ValueChanged(new_index)` if a different tab was clicked.
    pub fn update(&mut self, input: &InputState) -> WidgetEvent {
        self.redraw = false;
        if !self.enabled {
            return WidgetEvent::None;
        }
        let before = (self.hovered, self.selected);
        let result = self.update_inner(input);
        self.redraw = before != (self.hovered, self.selected);
        result
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }
    /// A key for the bar when it has the keyboard: Left and Right choose the tab beside the
    /// selected one, Home and End the first and last, and the chosen tab scrolls into view.
    /// Returns `ValueChanged(index)` when the selection moved.
    pub fn key(&mut self, input: &crate::KeyInput<'_>) -> WidgetEvent {
        use crate::Key;
        self.redraw = false;
        if !self.enabled || !self.focused || self.labels.is_empty() || input.primary() || input.alt {
            return WidgetEvent::None;
        }
        let last = self.labels.len() - 1;
        let to = match input.key {
            Key::Left => self.selected.saturating_sub(1),
            Key::Right => (self.selected + 1).min(last),
            Key::Home => 0,
            Key::End => last,
            _ => return WidgetEvent::None,
        };
        if to == self.selected {
            return WidgetEvent::None;
        }
        self.selected = to;
        self.show(to);
        self.redraw = true;
        WidgetEvent::ValueChanged(to as f32)
    }
    /// Scroll overflowing tabs so tab `index` is whole in the bar, or as near as it fits.
    fn show(&mut self, index: usize) {
        if !self.overflowing() {
            return;
        }
        let before = self.scroll;
        self.scroll = self.scroll.min(index);
        while self.scroll < index {
            let t = self.tab_rect(index);
            if t.x + t.w <= self.rect.x + self.rect.w {
                break;
            }
            self.scroll += 1;
        }
        if self.scroll != before {
            crate::layout::layout_changed();
        }
    }
    fn update_inner(&mut self, input: &InputState) -> WidgetEvent {
        self.hovered = self.hit_test(input.mouse_x, input.mouse_y);

        if input.mouse_released {
            if let Some(idx) = self.hovered {
                if idx != self.selected {
                    self.selected = idx;
                    return WidgetEvent::ValueChanged(idx as f32);
                }
            }
        }

        WidgetEvent::None
    }

    /// Draw the tab bar.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        // Drawing and input share the font selected by layout().
        let mut theme = *theme;
        theme.use_bitmap_font = self.bitmap_font;
        theme.text.body = self.text_size;
        let theme = &theme;
        crate::drawing::push_clip(fb, libgfx::surface::Rect::new(self.rect.x, self.rect.y, self.rect.w, self.rect.h));
        // Background
        shapes::fill_rect(
            fb,
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            if self.pills { theme.strip.back } else { theme.panel_bg },
        );

        for (i, label) in self.labels.iter().enumerate() {
            let r = self.tab_rect(i);
            if r.x + r.w <= self.rect.x || r.x >= self.rect.x + self.rect.w {
                continue;
            }
            let is_selected = i == self.selected;
            let is_hovered = self.hovered == Some(i);

            if self.pills {
                let strip = &theme.strip;
                let fill = if is_selected { Some(strip.active) }
                    else if is_hovered { Some(strip.hover) } else { None };
                if let Some(fill) = fill {
                    let h = r.h - 2 * self.strip.rise;
                    shapes::rounded_rect(fb, r.x + self.strip.side, r.y + self.strip.rise, r.w - 2 * self.strip.side, h, h / 2, fill);
                }
                let color = if self.enabled && is_selected { strip.text_active } else { strip.text };
                let inner = Rect::new(r.x + self.strip.side + theme.space.m, r.y, r.w - 2 * (self.strip.side + theme.space.m), r.h);
                text::draw_label(fb, label, &inner, self.strip.text_size, color, theme);
                continue;
            }

            // Tab background
            let bg = if is_selected {
                theme.widget_bg_active
            } else if is_hovered {
                theme.widget_bg_hover
            } else {
                theme.widget_bg
            };
            shapes::fill_rect(fb, r.x, r.y, r.w, r.h, bg);

            // Bottom highlight for selected tab
            if is_selected {
                shapes::fill_rect(fb, r.x, r.y + r.h - 2, r.w, 2, theme.accent);
            }

            // Separator between tabs
            if i > 0 {
                shapes::fill_rect(fb, r.x, r.y + 2, 1, r.h - 4, theme.separator);
            }

            // Label
            let text_color = if !self.enabled {
                theme.text_secondary
            } else if is_selected {
                theme.text_active
            } else {
                theme.text_secondary
            };
            text::draw_text_centered(fb, label, &r, text_color, theme);
        }
        fb.pop_clip();
        if self.focused && self.enabled {
            crate::widget::draw_focus_ring(fb, &self.rect, theme);
        }
    }
}

impl super::Widget for TabBar {
    type Event = crate::WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { TabBar::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { TabBar::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::Role;
        let mut n = super::node(key, parent, Role::Tablist, "", self.rect, clip);
        n.value = self.selected.into();
        super::flag(&mut n, crate::tree::Flag::Enabled, self.enabled);
        super::flag(&mut n, crate::tree::Flag::Focused, self.focused);
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> Vec<crate::tree::Node> {
        use crate::tree::{Role, Flag};
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        let clip = self.rect.intersection(clip);
        for (i, label) in self.labels.iter().enumerate() {
            let mut n = super::node(&alloc::format!("{key}/{i}"), Some(key), Role::Tab,
                &super::name(label), self.tab_rect(i), clip);
            super::flag(&mut n, Flag::Enabled, self.enabled);
            super::flag(&mut n, Flag::Selected, i == self.selected);
            super::flag(&mut n, Flag::Focused, self.focused && i == self.selected);
            nodes.push(n);
        }
        nodes
    }

}
