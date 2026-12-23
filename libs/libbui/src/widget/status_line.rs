//! A status line: one line that says how the last thing went, and otherwise a hint or what the
//! app is doing now.
//!
//! ```ignore
//! let mut status = StatusLine::new(rect);
//! status.set_rest("3 fonts");                              // shown while there is no message
//! status.show(StatusKind::Success, "Saved", now_ms);       // ends on its own
//! status.show(StatusKind::Error, "Disk full", now_ms);     // stays until replaced or cleared
//! // After each event, start the timer it asks for, and pass the timer on:
//! if let Some(delay_ms) = status.wake() { ui.timer(STATUS, delay_ms, 0); }
//! let changed = status.tick(now_ms);
//! ```
//!
//! A note and a success end after `LIFE_MS`. A success has a check mark, and an error an
//! exclamation mark, so neither depends on its color. A line too long for its box is shortened;
//! the UI tree has the whole text.

use alloc::string::String;

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use super::group;
use crate::text::{self, Align};
use crate::theme::Hue;
use crate::tree::{Node, Role};
use crate::{InputState, Rect, Theme, WidgetEvent};

/// How long a note or a success shows.
pub const LIFE_MS: u64 = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKind {
    /// Something to know.
    Note,
    /// What the user asked for is done.
    Success,
    /// What the user asked for did not happen.
    Error,
}

#[derive(Clone, Debug)]
struct Message {
    kind: StatusKind,
    text: String,
    /// When it ends. An error has no end.
    until_ms: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct StatusLine {
    rect: Rect,
    align: Align,
    rest: String,
    message: Option<Message>,
    /// Whether the app has a timer running that `wake` asked for.
    waiting: bool,
    now_ms: u64,
}

impl StatusLine {
    pub fn new(rect: Rect) -> Self {
        Self { rect, align: Align::Left, rest: String::new(), message: None, waiting: false, now_ms: 0 }
    }
    /// Which side of its box the line is on; the left unless set.
    pub fn aligned(mut self, align: Align) -> Self {
        self.align = align;
        self
    }
    /// The height of its text and mark.
    pub fn height(theme: &Theme) -> i32 {
        text::line_height_at(theme.text.small, theme).max(theme.check_size)
    }
    /// The width at which its text is not shortened.
    pub fn width(&self, theme: &Theme) -> i32 {
        self.lead(theme) + text::text_width_at(self.text().as_bytes(), theme.text.small, theme)
    }
    /// The mark's hue, if what it says now has a mark.
    fn mark(&self) -> Option<Hue> {
        match self.message()?.0 {
            StatusKind::Note => None,
            StatusKind::Success => Some(Hue::Green),
            StatusKind::Error => Some(Hue::Red),
        }
    }
    /// What the mark and the space after it take.
    fn lead(&self, theme: &Theme) -> i32 {
        if self.mark().is_some() { theme.check_size + theme.space.s } else { 0 }
    }
    pub fn rect(&self) -> Rect {
        self.rect
    }
    pub fn set_rect(&mut self, rect: Rect) {
        self.rect = rect;
    }

    /// What it says while there is no message; it can be empty.
    pub fn set_rest(&mut self, text: impl Into<String>) {
        self.rest = text.into();
    }
    /// Say `text`, in place of any message before it.
    pub fn show(&mut self, kind: StatusKind, text: impl Into<String>, now_ms: u64) {
        let until_ms = (kind != StatusKind::Error).then_some(now_ms + LIFE_MS);
        self.message = Some(Message { kind, text: text.into(), until_ms });
        (self.waiting, self.now_ms) = (false, now_ms);
    }
    /// Go back to the resting line.
    pub fn clear(&mut self) {
        self.message = None;
    }
    /// The message, and what it is, while there is one.
    pub fn message(&self) -> Option<(StatusKind, &str)> {
        self.message.as_ref().map(|m| (m.kind, m.text.as_str()))
    }
    /// What the line says now.
    pub fn text(&self) -> &str {
        self.message.as_ref().map_or(&self.rest, |m| &m.text)
    }

    /// While a message is to end, how many milliseconds later to call `tick`; each wait is
    /// given once.
    pub fn wake(&mut self) -> Option<u64> {
        let until = self.message.as_ref()?.until_ms.filter(|_| !self.waiting)?;
        self.waiting = true;
        Some(until.saturating_sub(self.now_ms).max(1))
    }
    /// The wait is over. Returns whether the message ended.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        (self.waiting, self.now_ms) = (false, now_ms);
        let ended = self.message.as_ref().and_then(|m| m.until_ms).is_some_and(|until| now_ms >= until);
        if ended {
            self.message = None;
        }
        ended
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let kind = self.message.as_ref().map(|m| m.kind);
        let ink = if kind == Some(StatusKind::Error) { theme.dialog.error_text } else { theme.text_secondary };
        let (mark, lead) = (self.mark(), self.lead(theme));
        let size = theme.text.small;
        let room = (self.rect.w - lead).max(0);
        let line = text::fit(self.text(), room, size, theme);
        if line.is_empty() {
            return;
        }
        // The mark and the text move together, so the text is placed here and drawn at the left.
        let slack = room - text::text_width_at(line.as_bytes(), size, theme);
        let x = self.rect.x + match self.align {
            Align::Left => 0,
            Align::Center => slack / 2,
            Align::Right => slack,
        };
        if let Some(hue) = mark {
            let side = theme.check_size;
            let at = Rect::new(x, self.rect.y + (self.rect.h - side) / 2, side, side);
            draw_mark(fb, &at, hue == Hue::Green, group::hue(theme, hue), theme.tiles.glyph);
        }
        text::draw_label_at(fb, line.as_bytes(), x + lead, &self.rect, size, ink, theme);
    }
}

/// A check mark or an exclamation mark on a disc that fills `at`.
fn draw_mark(fb: &mut FrameBuf, at: &Rect, good: bool, back: Color, ink: Color) {
    let s = fb.ui_scale() as i32;
    let (x, y, side) = (at.x * s, at.y * s, at.w * s);
    libgfx::smooth::rounded_rect(fb, x, y, side, side, side / 2, back);
    if good {
        return group::draw_check(fb, x, y, side, ink);
    }
    // The stroke has the parity of the disc, so it is centred on it.
    let stroke = (side / 7).max(2);
    let stroke = stroke + (stroke + side) % 2;
    let left = x + (side - stroke) / 2;
    libgfx::smooth::rounded_rect(fb, left, y + side * 3 / 14, stroke, side * 5 / 14, stroke / 2, ink);
    libgfx::smooth::rounded_rect(fb, left, y + side * 11 / 14 - stroke / 2, stroke, stroke, stroke / 2, ink);
}

impl super::Widget for StatusLine {
    type Event = WidgetEvent;
    fn rect(&self) -> Rect {
        self.rect
    }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        StatusLine::draw(self, fb, theme);
    }
    fn update(&mut self, _: &InputState) -> WidgetEvent {
        WidgetEvent::None
    }
    /// Its text, and as the value what kind of message it is (null for the resting line).
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::Status, self.text(), self.rect, clip);
        if let Some((kind, _)) = self.message() {
            n.value = match kind {
                StatusKind::Note => "note",
                StatusKind::Success => "success",
                StatusKind::Error => "error",
            }
            .into();
        }
        n
    }
}
