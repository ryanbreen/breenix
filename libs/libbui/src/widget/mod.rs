pub mod button;
pub mod checkbox;
pub mod choice;
pub mod context_menu;
pub mod dialog;
pub mod file_browser;
pub mod file_picker;
pub mod form;
pub mod group;
pub mod icon_button;
pub mod label;
pub mod list;
pub mod menu_bar;
pub mod menu_panel;
mod placement;
pub mod popover;
pub mod progress;
pub mod radio;
pub mod rows;
pub mod scroll_bar;
pub mod scroll_view;
pub mod shortcut_label;
pub mod slider;
pub mod split_pane;
pub mod status_line;
pub mod stepper;
pub mod switch;
pub mod tab_bar;
pub mod text_field;
pub mod tooltip;

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;
use crate::drawing as shapes;

use crate::input::InputState;
use crate::rect::Rect;
use crate::theme::Theme;

/// Optional trait for uniform widget handling.
pub trait Widget {
    type Event;
    fn rect(&self) -> Rect;
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme);
    fn update(&mut self, input: &InputState) -> Self::Event;

    /// Report this widget using the caller's stable key and effective ancestor clip.
    /// Custom widgets default to a canvas and can override their semantic state.
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        node(key, parent, crate::tree::Role::Canvas, "", self.rect(), clip)
    }

    /// Preorder nodes, including a compound widget's semantic children.
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> alloc::vec::Vec<crate::tree::Node> {
        alloc::vec![self.tree_node(key, parent, clip)]
    }
}

pub(crate) fn name(bytes: &[u8]) -> alloc::string::String {
    alloc::string::String::from_utf8_lossy(bytes).into_owned()
}

pub(crate) fn node(key: &str, parent: Option<&str>, role: crate::tree::Role, name: &str, bounds: Rect, ancestor_clip: Rect) -> crate::tree::Node {
    use crate::tree::Flag;
    let clip = bounds.intersection(ancestor_clip);
    let mut flags = alloc::vec![Flag::Enabled];
    if clip.w > 0 && clip.h > 0 { flags.push(Flag::Visible); }
    crate::tree::Node {
        key: key.into(), parent: parent.map(Into::into), role, name: name.into(),
        value: serde_json::Value::Null, bounds: bounds.as_tree_rect(), clip: clip.as_tree_rect(), flags,
    }
}

pub(crate) fn flag(node: &mut crate::tree::Node, flag: crate::tree::Flag, set: bool) {
    node.flags.retain(|f| *f != flag);
    if set { node.flags.push(flag); }
}

/// The left button over one control, which acts on a release inside it after a press inside it.
/// A press that is dragged off does not act, and a press that began elsewhere does not light
/// the control up when it is dragged over it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Press {
    hovered: bool,
    held: bool,
}

impl Press {
    /// Follow `input`, whose pointer is `inside` the control or not: true when it acts now.
    pub(crate) fn update(&mut self, inside: bool, input: &InputState) -> bool {
        if input.mouse_pressed {
            self.held = inside;
        }
        let acts = input.mouse_released && self.held && inside;
        // A missed release (the window lost the pointer) ends the press too.
        self.held &= input.mouse_down && !input.mouse_released;
        self.hovered = inside && (self.held || !input.mouse_down);
        acts
    }
    pub(crate) fn hovered(&self) -> bool {
        self.hovered
    }
    /// Held down with the pointer still over the control.
    pub(crate) fn pressed(&self) -> bool {
        self.held && self.hovered
    }
    /// Whether the control is drawn the same for both.
    pub(crate) fn looks_like(&self, other: &Self) -> bool {
        (self.hovered, self.pressed()) == (other.hovered, other.pressed())
    }
    pub(crate) fn flags(&self, node: &mut crate::tree::Node) {
        flag(node, crate::tree::Flag::Pressed, self.pressed());
        flag(node, crate::tree::Flag::Hovered, self.hovered);
    }
}

/// Draw a filled background for a widget, selecting color based on hover/pressed state.
pub fn draw_widget_bg(fb: &mut FrameBuf, rect: &Rect, theme: &Theme, hovered: bool, pressed: bool) {
    let bg = if pressed {
        theme.widget_bg_active
    } else if hovered {
        theme.widget_bg_hover
    } else {
        theme.widget_bg
    };
    shapes::fill_rect(fb, rect.x, rect.y, rect.w, rect.h, bg);
}

/// Draw a border around a widget rectangle.
pub fn draw_widget_border(fb: &mut FrameBuf, rect: &Rect, color: Color) {
    shapes::draw_rect(fb, rect.x, rect.y, rect.w, rect.h, color);
}

/// Draw a control's box: `fill` inside a one-unit hairline in the look's border colour, or in
/// its accent while the control has the focus. A look with square corners draws the focus as
/// the perimeter outside the box (`draw_focus_ring`) instead.
pub fn draw_frame(fb: &mut FrameBuf, rect: &Rect, theme: &Theme, fill: Color, focused: bool) {
    let r = theme.radius;
    if r <= 0 {
        shapes::fill_rect(fb, rect.x, rect.y, rect.w, rect.h, fill);
        draw_widget_border(fb, rect, theme.border);
        if focused {
            draw_focus_ring(fb, rect, theme);
        }
        return;
    }
    let edge = if focused { theme.focus_ring } else { theme.border };
    let line = theme.border_width;
    shapes::rounded_rect(fb, rect.x, rect.y, rect.w, rect.h, r, edge);
    shapes::rounded_rect(fb, rect.x + line, rect.y + line, rect.w - 2 * line, rect.h - 2 * line, (r - line).max(0), fill);
}

/// Fill a selected row or item: the accent, with the look's corners inset from `rect`'s sides
/// when it has them.
pub fn draw_selection(fb: &mut FrameBuf, rect: &Rect, theme: &Theme) {
    if theme.radius <= 0 {
        shapes::fill_rect(fb, rect.x, rect.y, rect.w, rect.h, theme.accent);
    } else {
        let inset = theme.space.xs;
        shapes::rounded_rect(fb, rect.x + inset, rect.y + inset / 2, rect.w - 2 * inset, rect.h - inset, theme.radius, theme.accent);
    }
}

/// Draw a check box's or a radio button's box at `r`, with corners of `radius`: the accent when
/// it is `on`. Returns the colour of the mark on it.
pub(crate) fn draw_choice_box(fb: &mut FrameBuf, r: &Rect, radius: i32, on: bool, press: &Press, enabled: bool, theme: &Theme) -> Color {
    let (c, d) = (theme.controls, theme.dialog);
    let (over, down) = (press.hovered(), press.pressed());
    if on {
        let fill = if !enabled { c.disabled_on } else if down { d.default_active } else if over { d.default_hover } else { theme.accent };
        shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, fill);
    } else {
        let (edge, fill) = if !enabled {
            (c.disabled_edge, c.button_disabled)
        } else {
            (c.box_edge, if down { c.off_active } else if over { c.button_hover } else { theme.widget_bg })
        };
        let line = theme.border_width.min(1);
        shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, edge);
        shapes::rounded_rect(fb, r.x + line, r.y + line, r.w - 2 * line, r.h - 2 * line, radius - line, fill);
    }
    if enabled { theme.text_active } else { c.disabled_knob }
}

/// Draw a check box's or a radio button's label right of its box, which ends at `after`.
pub(crate) fn draw_choice_label(fb: &mut FrameBuf, label: &str, row: &Rect, after: i32, enabled: bool, theme: &Theme) {
    let x = after + theme.space.m;
    let ink = if enabled { theme.text_primary } else { theme.text_secondary };
    let room = Rect::new(x, row.y, row.right() - x, row.h);
    crate::text::draw_in(fb, label, &room, crate::text::Align::Left, theme.text.body, ink, theme);
}

/// Draw the look's focus ring (`group::draw_focus_ring`) round a control at `rect`, in logical
/// units, whose corners have `radius`.
pub(crate) fn draw_ring(fb: &mut FrameBuf, rect: &Rect, radius: i32, theme: &Theme) {
    let s = fb.ui_scale() as i32;
    group::draw_focus_ring(fb, &Rect::new(rect.x * s, rect.y * s, rect.w * s, rect.h * s), radius * s, s, theme);
}

/// Draw the contract focus perimeter, two pixels outside the widget bounds, which a look with
/// square corners has in place of the ring.
pub fn draw_focus_ring(fb: &mut FrameBuf, rect: &Rect, theme: &Theme) {
    shapes::draw_rect(
        fb,
        rect.x - 2,
        rect.y - 2,
        rect.w + 4,
        rect.h + 4,
        theme.focus_ring,
    );
}
