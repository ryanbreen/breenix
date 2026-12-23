//! A tooltip: the name of the control under the pointer, and its shortcut, shown once the
//! pointer has rested on it for half a second.
//!
//! ```ignore
//! let mut tooltip = Tooltip::new(window);
//! // With each pointer event, the controls that have one (an `IconButton` gives its own):
//! tooltip.update(&input, buttons.iter().map(IconButton::hint));
//! // After each event, start the timer it asks for, and pass the timer on:
//! if let Some(delay_ms) = tooltip.wake() { ui.timer(TOOLTIP, delay_ms, 0); }
//! let changed = tooltip.tick(now_ms);
//! // Draw it last, over everything else:
//! tooltip.draw(fb, theme);
//! ```
//!
//! A press on the control hides it until the pointer has left. Call `hide` for a key, the wheel,
//! and when a menu or a dialog opens.

use alloc::string::String;
use alloc::vec::Vec;

use libgfx::surface::Surface as FrameBuf;

use super::placement::{beside, room, Side};
use super::rows::fill_round;
use super::shortcut_label;
use crate::shortcut::Shortcut;
use crate::tree::{Node, Role};
use crate::{text, InputState, Rect, Theme};

/// How long the pointer rests before the tooltip shows.
const REST_MS: u64 = 500;
/// The widest text, and the space between the control and the panel.
const WIDEST: i32 = 280;
const GAP: i32 = 6;

/// What a control's tooltip says, and where the control is.
#[derive(Clone, Copy, Debug)]
pub struct Hint<'a> {
    pub control: Rect,
    pub text: &'a str,
    pub shortcut: Shortcut,
}

/// The control the pointer is over.
#[derive(Clone, Debug)]
struct Target {
    control: Rect,
    text: String,
    shortcut: Shortcut,
    /// Where the pointer is on it, and since when.
    at: (i32, i32),
    since_ms: u64,
    /// It was pressed, or the tooltip was hidden: the tooltip stays away until the pointer leaves.
    spent: bool,
}

#[derive(Clone, Debug)]
pub struct Tooltip {
    within: Rect,
    target: Option<Target>,
    shown: bool,
    /// Whether the app has a timer running that `wake` asked for.
    waiting: bool,
    now_ms: u64,
    redraw: bool,
}

impl Tooltip {
    /// A tooltip that stays inside `within`, the window's client.
    pub fn new(within: Rect) -> Self {
        Self { within, target: None, shown: false, waiting: false, now_ms: 0, redraw: false }
    }

    /// Its place in a new layout. It hides, and `wake` no longer counts on a wait it asked for
    /// before: an app that showed another page meanwhile did not pass that one on.
    pub fn set_rect(&mut self, within: Rect) {
        self.within = within;
        self.waiting = false;
        self.hide();
    }

    /// The pointer, and the controls that have a tooltip.
    pub fn update<'a>(&mut self, input: &InputState, hints: impl IntoIterator<Item = Hint<'a>>) {
        let (at, before) = ((input.mouse_x, input.mouse_y), self.shown);
        self.now_ms = input.time_ms;
        let over = hints.into_iter().find(|h| h.control.contains(at.0, at.1));
        let Some(hint) = over else {
            (self.target, self.shown, self.redraw) = (None, false, before);
            return;
        };
        match &mut self.target {
            Some(t) if t.control == hint.control && t.text == hint.text => {
                if t.at != at {
                    (t.at, t.since_ms) = (at, input.time_ms);
                }
            }
            target => {
                self.shown = false;
                let (control, text, shortcut) = (hint.control, hint.text.into(), hint.shortcut);
                *target = Some(Target { control, text, shortcut, at, since_ms: input.time_ms, spent: false });
            }
        }
        if input.mouse_down || input.mouse_pressed || input.mouse_released {
            self.hide();
        }
        self.redraw = before && !self.shown;
    }

    /// Hide it until the pointer comes to another control. Returns whether it showed.
    pub fn hide(&mut self) -> bool {
        if let Some(t) = &mut self.target {
            t.spent = true;
        }
        self.redraw = core::mem::take(&mut self.shown);
        self.redraw
    }

    /// While the pointer rests on a control, how many milliseconds later to call `tick`; each
    /// wait is given once.
    pub fn wake(&mut self) -> Option<u64> {
        let t = self.target.as_ref().filter(|t| !t.spent)?;
        if self.shown || self.waiting {
            return None;
        }
        self.waiting = true;
        Some((t.since_ms + REST_MS).saturating_sub(self.now_ms).max(1))
    }

    /// The wait is over. Returns whether the tooltip now shows; if the pointer moved in the
    /// meantime, `wake` asks for the rest of the half second.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        (self.waiting, self.now_ms) = (false, now_ms);
        let due = self.target.as_ref().is_some_and(|t| !t.spent && now_ms >= t.since_ms + REST_MS);
        self.redraw = due && !self.shown;
        self.shown |= due;
        self.redraw
    }

    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    /// The panel while it shows, without its shadow.
    pub fn rect(&self, theme: &Theme) -> Option<Rect> {
        let t = self.target.as_ref().filter(|_| self.shown)?;
        let room = room(self.within, theme);
        let (pad_x, pad_y) = pad(theme);
        let mut width = text::text_width(t.text.as_bytes(), theme).min(WIDEST) + 2 * pad_x;
        if t.shortcut.is_some() {
            width += theme.space.l + shortcut_width(&t.shortcut, theme);
        }
        let size = (width.min(room.w), text::text_height(theme) + 2 * pad_y);
        Some(beside(t.control, Side::Below, GAP, size, room).0)
    }

    /// What it draws over while it shows.
    pub fn covers(&self, theme: &Theme) -> Option<Rect> {
        self.rect(theme).map(|r| super::group::floating_reach(&r, theme))
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let (Some(r), Some(t)) = (self.rect(theme), &self.target) else { return };
        let (line, rim, radius) = (theme.border_width, theme.space.xs, theme.radius);
        let grown = |by: i32| if radius > 0 { radius + by } else { 0 };
        fill_round(fb, Rect::new(r.x - rim, r.y - rim + line, r.w + 2 * rim, r.h + 2 * rim), grown(rim), theme.group.shadow);
        fill_round(fb, r, radius, theme.border);
        fill_round(fb, r.inset(line), grown(-line).max(0), theme.group.back);
        let (pad_x, pad_y) = pad(theme);
        let (y, mut right) = (r.y + pad_y, r.right() - pad_x);
        if t.shortcut.is_some() {
            // The key's column is as wide as the widest letter; end the letter itself at the pad.
            let slack = shortcut_label::width(&t.shortcut, theme) - shortcut_width(&t.shortcut, theme);
            shortcut_label::draw(fb, &t.shortcut, right + slack, y, theme.text_secondary, theme);
            right -= shortcut_width(&t.shortcut, theme) + theme.space.l;
        }
        let name = text::fit(&t.text, right - r.x - pad_x, theme.text.body, theme);
        text::draw_text(fb, name.as_bytes(), r.x + pad_x, y, theme.text_primary, theme);
    }

    /// Its node while it shows: the text, and the shortcut's (`Cmd+S`) as the value.
    pub fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, theme: &Theme) -> Vec<Node> {
        let (Some(r), Some(t)) = (self.rect(theme), &self.target) else { return Vec::new() };
        let mut n = super::node(key, parent, Role::Tooltip, &t.text, r, clip);
        if t.shortcut.is_some() {
            let mut buf = [0; 24];
            let len = t.shortcut.format(&mut buf);
            n.value = super::name(&buf[..len]).into();
        }
        alloc::vec![n]
    }
}

/// The space beside and above the text.
fn pad(theme: &Theme) -> (i32, i32) {
    (theme.space.m, theme.space.s + theme.border_width)
}

/// The width of the shortcut's symbols and its own letter.
fn shortcut_width(shortcut: &Shortcut, theme: &Theme) -> i32 {
    let letter = text::text_width(&[shortcut.key_label()], theme);
    shortcut_label::width(shortcut, theme) - shortcut_label::key_column(theme) + letter
}
