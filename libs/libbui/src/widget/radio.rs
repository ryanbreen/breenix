//! Radio buttons: a column of options of which one is chosen.
//!
//! ```text
//! RadioGroup::new(rect, "Appearance", ["Light", "Dark"])  // names the group; labels may be owned
//! group.height(theme)                          // the height its options take
//! group.select(Some(1)); group.selected()
//! group.set_option_enabled(1, false)
//! group.update(&InputState) -> RadioEvent      // Selected(i) on a release inside after a press inside
//! group.key(&KeyInput) -> RadioEvent           // arrows move the choice; Space takes the first
//! ```
//!
//! The group is one stop for Tab. Up and Left, and Down and Right, choose the option before or
//! after, skipping disabled ones and wrapping. Options are the look's row height apart, and
//! their labels end in an ellipsis at the group's right side. `update` and `key` report a
//! choice only when it changes.
//!
//! Tree: a `canvas` with the group's name and the chosen index, and a `radio` child `key/i` for
//! each option.

use alloc::{format, string::String, vec::Vec};
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, Key, KeyInput};
use crate::rect::Rect;
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};
use crate::widget::{self, Press, Widget};

/// What an event did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioEvent {
    None,
    /// This option is now the chosen one.
    Selected(usize),
}

struct Choice {
    label: String,
    enabled: bool,
    press: Press,
}

pub struct RadioGroup {
    rect: Rect,
    name: String,
    choices: Vec<Choice>,
    selected: Option<usize>,
    enabled: bool,
    focused: bool,
    redraw: bool,
}

impl RadioGroup {
    /// A group called `name` (for the tree; it is not drawn) with an option for each label.
    /// It starts without a choice.
    pub fn new<L: AsRef<[u8]>>(rect: Rect, name: &str, labels: impl IntoIterator<Item = L>) -> Self {
        let choices = labels.into_iter()
            .map(|l| Choice { label: widget::name(l.as_ref()), enabled: true, press: Press::default() }).collect();
        Self { rect, name: name.into(), choices, selected: None, enabled: true, focused: false, redraw: false }
    }
    pub fn rect(&self) -> Rect {
        self.rect
    }
    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            crate::layout::layout_changed();
        }
    }
    /// The height the options take together.
    pub fn height(&self, theme: &Theme) -> i32 {
        self.choices.len() as i32 * theme.row_height
    }
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }
    /// Choose option `index`, or clear the choice.
    pub fn select(&mut self, index: Option<usize>) {
        self.selected = index.filter(|i| *i < self.choices.len());
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            for c in &mut self.choices { c.press = Press::default(); }
        }
    }
    pub fn set_option_enabled(&mut self, index: usize, enabled: bool) {
        if let Some(c) = self.choices.get_mut(index) {
            c.enabled = enabled;
            if !enabled { c.press = Press::default(); }
        }
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    /// Where option `index` is.
    pub fn option_rect(&self, index: usize) -> Rect {
        // The rows follow the active look, as the pointer's do.
        let h = Theme::active().row_height;
        Rect::new(self.rect.x, self.rect.y + index as i32 * h, self.rect.w, h)
    }

    /// The option the focus ring is on: the chosen one, or the first that can be.
    fn focus_at(&self) -> Option<usize> {
        self.selected.or_else(|| self.choices.iter().position(|c| c.enabled))
    }

    fn choose(&mut self, index: usize) -> RadioEvent {
        if self.selected == Some(index) {
            return RadioEvent::None;
        }
        self.selected = Some(index);
        self.redraw = true;
        RadioEvent::Selected(index)
    }

    pub fn update(&mut self, input: &InputState) -> RadioEvent {
        self.redraw = false;
        if !self.enabled {
            return RadioEvent::None;
        }
        let mut chosen = None;
        for i in 0..self.choices.len() {
            let inside = self.option_rect(i).contains(input.mouse_x, input.mouse_y);
            let c = &mut self.choices[i];
            if !c.enabled { continue; }
            let before = c.press;
            if c.press.update(inside, input) { chosen = Some(i); }
            self.redraw |= !before.looks_like(&c.press);
        }
        chosen.map_or(RadioEvent::None, |i| self.choose(i))
    }

    pub fn key(&mut self, input: &KeyInput<'_>) -> RadioEvent {
        self.redraw = false;
        let n = self.choices.len();
        if !self.enabled || !self.focused || n == 0 || input.primary() || input.alt {
            return RadioEvent::None;
        }
        let back = match input.key {
            Key::Up | Key::Left => true,
            Key::Down | Key::Right => false,
            Key::Space => return self.focus_at().filter(|i| self.choices[*i].enabled).map_or(RadioEvent::None, |i| self.choose(i)),
            _ => return RadioEvent::None,
        };
        let from = self.selected.unwrap_or(if back { 0 } else { n - 1 });
        (1..=n).map(|step| if back { (from + n - step) % n } else { (from + step) % n })
            .find(|i| self.choices[*i].enabled)
            .map_or(RadioEvent::None, |i| self.choose(i))
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let size = theme.check_size;
        for (i, c) in self.choices.iter().enumerate() {
            let row = self.option_rect(i);
            let disc = Rect::new(row.x, row.y + (row.h - size) / 2, size, size);
            let enabled = self.enabled && c.enabled;
            if self.focused && enabled && self.focus_at() == Some(i) {
                widget::draw_ring(fb, &disc, size / 2, theme);
            }
            let on = self.selected == Some(i);
            let mark = widget::draw_choice_box(fb, &disc, size / 2, on, &c.press, enabled, theme);
            if on {
                let dot = (size * 3 / 7) & !1;
                shapes::rounded_rect(fb, disc.x + (size - dot) / 2, disc.y + (size - dot) / 2, dot, dot, dot / 2, mark);
            }
            widget::draw_choice_label(fb, &c.label, &row, disc.right(), enabled, theme);
        }
    }
}

impl Widget for RadioGroup {
    type Event = RadioEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { RadioGroup::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { RadioGroup::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::Canvas, &self.name, self.rect, clip);
        n.value = serde_json::json!(self.selected);
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> Vec<Node> {
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        for (i, c) in self.choices.iter().enumerate() {
            let mut n = super::node(&format!("{key}/{i}"), Some(key), Role::Radio, &c.label, self.option_rect(i), clip);
            if !n.flags.contains(&Flag::Visible) { continue; }
            let on = self.selected == Some(i);
            n.value = on.into();
            super::flag(&mut n, Flag::Enabled, self.enabled && c.enabled);
            super::flag(&mut n, Flag::Checked, on);
            super::flag(&mut n, Flag::Focused, self.focused && self.focus_at() == Some(i));
            c.press.flags(&mut n);
            nodes.push(n);
        }
        nodes
    }
}
