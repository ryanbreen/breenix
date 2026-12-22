//! A progress bar: a known fraction, an unknown total, or coloured segments, with an optional
//! title, detail line, and Cancel button.
//!
//! # Interface
//!
//! ```text
//! ProgressBar::new(rect).title("Copying 3 items").detail("1.2 MB of 4 MB").cancellable(true)
//! bar.set(Progress::Fraction(0.3))          // clamped to 0..=1; NaN is 0
//! bar.set(Progress::Unknown); bar.step()    // the block moves only on `step`, never by itself
//! bar.set(Progress::Segments(vec![(0.5, pass), (0.1, fail)]))  // fractions of the whole track
//! bar.set_title(..) / set_detail(..)        // owned text; `None` hides the line
//! bar.update(&InputState) -> ProgressEvent  // None or Cancel
//! bar.key(&KeyInput) -> ProgressEvent       // Space or Return press Cancel while it is focused
//! bar.reset()                               // Cancel is live again
//! bar.height()                              // the height its lines take
//! ```
//!
//! Layout, top to bottom inside `rect`: the title (body type), the track (`TRACK` units tall,
//! rounded, accent fill) with Cancel at its right, and the detail line (secondary type). The
//! layout follows the active look (`Theme::active`); `draw`'s theme gives the colours and type.
//! Cancel acts on a release inside it after a press inside it, or on Space or Return while
//! focused. It reports `Cancel` once and then shows disabled until `reset`. Only Cancel takes
//! the keyboard focus. Nothing animates: the app redraws when it changes the progress.
//!
//! Tree: a `progressbar` named by the title, value `{fraction, detail}` (`fraction` is null for
//! an unknown total and the segments' sum otherwise), and Cancel as a child `button`.

use alloc::{borrow::Cow, format, string::String, vec::Vec};
use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, Key, KeyInput, WidgetEvent};
use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};
use super::{button::Button, Widget};

/// The track's height in logical units.
pub const TRACK: i32 = 6;
/// The unknown total's block crosses the track in this many steps, then comes back.
const SWEEP: u32 = 24;

/// What the bar shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    /// Done out of the whole, 0 to 1.
    Fraction(f32),
    /// An unknown total: a block that moves each time the app calls `step`.
    Unknown,
    /// Consecutive parts of the track from the left, each a fraction of the whole and its colour.
    Segments(Vec<(f32, Color)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressEvent {
    None,
    /// Cancel was chosen. Reported once until `reset`.
    Cancel,
}

pub struct ProgressBar {
    rect: Rect,
    title: Option<String>,
    detail: Option<String>,
    progress: Progress,
    steps: u32,
    cancellable: bool,
    cancelled: bool,
    enabled: bool,
    focused: bool,
    /// Cancel, laid out (zero-sized without one).
    cancel: Button,
    track: Rect,
    detail_y: i32,
}

/// A fraction made safe to draw: NaN is 0, and the result is within 0..=1.
fn clamp01(f: f32) -> f32 {
    if f.is_nan() { 0.0 } else { f.clamp(0.0, 1.0) }
}

/// `text` shortened with an ellipsis at a character boundary so it fits `width` logical units at
/// em `size`.
pub(crate) fn fit<'a>(text: &'a str, width: i32, size: f32, theme: &Theme) -> Cow<'a, str> {
    let measure = |s: &str| text::text_width_at(s.as_bytes(), size, theme);
    if text.is_empty() || measure(text) <= width { return Cow::Borrowed(text); }
    // The bitmap font has no ellipsis glyph.
    let mark = if theme.use_bitmap_font { "..." } else { "\u{2026}" };
    let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    // The most whole characters that fit with the mark after them.
    let (mut lo, mut hi) = (0usize, ends.len() - 1);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure(&format!("{}{mark}", text[..ends[mid]].trim_end())) <= width { lo = mid; } else { hi = mid - 1; }
    }
    if lo == 0 { return Cow::Borrowed(if measure(mark) <= width { mark } else { "" }); }
    Cow::Owned(format!("{}{mark}", text[..ends[lo]].trim_end()))
}

impl ProgressBar {
    pub fn new(rect: Rect) -> Self {
        let mut bar = Self {
            rect,
            title: None,
            detail: None,
            progress: Progress::Fraction(0.0),
            steps: 0,
            cancellable: false,
            cancelled: false,
            enabled: true,
            focused: false,
            cancel: Button::new(Rect::new(0, 0, 0, 0), b"Cancel"),
            track: rect,
            detail_y: rect.y,
        };
        bar.relayout();
        bar
    }
    pub fn title(mut self, title: impl Into<String>) -> Self { self.set_title(Some(title.into())); self }
    pub fn detail(mut self, detail: impl Into<String>) -> Self { self.set_detail(Some(detail.into())); self }
    pub fn cancellable(mut self, cancellable: bool) -> Self {
        self.cancellable = cancellable;
        self.relayout();
        self
    }

    pub fn set_title(&mut self, title: Option<String>) {
        let moved = title.is_some() != self.title.is_some();
        self.title = title;
        if moved { self.relayout(); }
    }
    pub fn set_detail(&mut self, detail: Option<String>) { self.detail = detail; }
    pub fn set(&mut self, progress: Progress) { self.progress = progress; }
    pub fn progress(&self) -> &Progress { &self.progress }
    /// Move the unknown total's block one step.
    pub fn step(&mut self) { self.steps = self.steps.wrapping_add(1); }
    pub fn rect(&self) -> Rect { self.rect }
    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            self.relayout();
            crate::layout::layout_changed();
        }
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.sync();
    }
    /// Only Cancel takes the focus; a bar without a live Cancel shows none.
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        self.sync();
    }
    /// Whether the bar can take the keyboard focus now.
    pub fn focusable(&self) -> bool { self.cancellable && self.enabled && !self.cancelled }
    pub fn is_cancelled(&self) -> bool { self.cancelled }
    /// Make Cancel live again after it was chosen.
    pub fn reset(&mut self) {
        self.cancelled = false;
        self.sync();
    }

    /// The done fraction the tree reports: `None` for an unknown total.
    pub fn fraction(&self) -> Option<f32> {
        match &self.progress {
            Progress::Fraction(f) => Some(clamp01(*f)),
            Progress::Unknown => None,
            Progress::Segments(parts) => Some(parts.iter().fold(0.0, |done, (f, _)| clamp01(done + clamp01(*f)))),
        }
    }

    fn title_h(theme: &Theme) -> i32 { text::text_height(theme) + theme.space.m }
    fn detail_h(theme: &Theme) -> i32 { theme.space.s + text::text_height(theme) }
    fn row_h(&self, theme: &Theme) -> i32 { if self.cancellable { theme.control_height } else { TRACK } }

    /// The height the bar's lines take: title, track (or Cancel), and detail.
    pub fn height(&self) -> i32 {
        let theme = Theme::active();
        self.row_h(theme)
            + if self.title.is_some() { Self::title_h(theme) } else { 0 }
            + if self.detail.is_some() { Self::detail_h(theme) } else { 0 }
    }

    /// The track's rectangle.
    pub fn track(&self) -> Rect { self.track }

    fn relayout(&mut self) {
        let theme = Theme::active();
        let row_y = self.rect.y + if self.title.is_some() { Self::title_h(theme) } else { 0 };
        let (cancel, gap) = if self.cancellable {
            let w = (text::text_width(b"Cancel", theme) + 2 * theme.space.l).max(72).min(self.rect.w.max(0));
            (Rect::new(self.rect.right() - w, row_y, w, theme.control_height), theme.space.m)
        } else {
            (Rect::new(self.rect.right(), row_y, 0, 0), 0)
        };
        self.cancel.rect = cancel;
        let row_h = self.row_h(theme);
        self.track = Rect::new(self.rect.x, row_y + (row_h - TRACK) / 2, (cancel.x - gap - self.rect.x).max(0), TRACK);
        self.detail_y = row_y + row_h + theme.space.s;
        self.sync();
    }

    fn sync(&mut self) {
        self.cancel.set_enabled(self.enabled && !self.cancelled);
        self.cancel.set_focused(self.focused && self.focusable());
    }

    pub fn update(&mut self, input: &InputState) -> ProgressEvent {
        if !self.focusable() { return ProgressEvent::None; }
        match self.cancel.update(input) {
            WidgetEvent::Clicked => self.choose(),
            _ => ProgressEvent::None,
        }
    }

    pub fn key(&mut self, input: &KeyInput<'_>) -> ProgressEvent {
        if self.focused && self.focusable() && matches!(input.key, Key::Space | Key::Enter) {
            return self.choose();
        }
        ProgressEvent::None
    }

    fn choose(&mut self) -> ProgressEvent {
        self.cancelled = true;
        self.sync();
        ProgressEvent::Cancel
    }

    /// The filled spans, left to right, in logical x: `(from, to, colour)`.
    fn fills(&self, theme: &Theme) -> Vec<(i32, i32, Color)> {
        let track = self.track;
        let at = |f: f32| track.x + (f * track.w as f32 + 0.5) as i32;
        match &self.progress {
            Progress::Fraction(f) => alloc::vec![(track.x, at(clamp01(*f)), theme.accent)],
            Progress::Unknown => {
                let block = (track.w / 4).max(track.h).min(track.w);
                let phase = self.steps % (2 * SWEEP);
                let along = if phase <= SWEEP { phase } else { 2 * SWEEP - phase };
                let x = track.x + ((track.w - block) as i64 * along as i64 / SWEEP as i64) as i32;
                alloc::vec![(x, x + block, theme.accent)]
            }
            Progress::Segments(parts) => {
                let mut done = 0.0f32;
                let mut out = Vec::new();
                for (f, color) in parts {
                    let next = clamp01(done + clamp01(*f));
                    out.push((at(done), at(next), *color));
                    done = next;
                }
                out
            }
        }
    }

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let track = self.track;
        if let Some(title) = &self.title {
            let line = fit(title, self.rect.w, theme.text.body, theme);
            let color = if self.enabled { theme.text_primary } else { theme.text_secondary };
            text::draw_text_at(fb, line.as_bytes(), self.rect.x, self.rect.y, theme.text.body, color, theme);
        }
        let r = TRACK / 2;
        shapes::rounded_rect(fb, track.x, track.y, track.w, track.h, r, theme.separator);
        let fills = self.fills(theme);
        // One rounded run from the first fill's start to the last fill's end, each colour
        // clipped to its own span: rounded outer ends, square joins between colours.
        let from = fills.iter().map(|f| f.0).min().unwrap_or(track.x);
        let to = fills.iter().map(|f| f.1).max().unwrap_or(track.x);
        for &(a, b, color) in &fills {
            if b <= a { continue; }
            let color = if self.enabled { color } else { theme.text_secondary };
            shapes::push_clip(fb, libgfx::surface::Rect::new(a, track.y, b - a, track.h));
            shapes::rounded_rect(fb, from, track.y, to - from, track.h, r, color);
            fb.pop_clip();
        }
        if self.cancellable {
            self.cancel.draw(fb, theme);
        }
        if let Some(detail) = &self.detail {
            let line = fit(detail, self.rect.w, theme.text.small, theme);
            text::draw_text_at(fb, line.as_bytes(), self.rect.x, self.detail_y, theme.text.small, theme.text_secondary, theme);
        }
    }
}

impl Widget for ProgressBar {
    type Event = ProgressEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { ProgressBar::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { ProgressBar::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::Progressbar, self.title.as_deref().unwrap_or(""), self.rect, clip);
        n.value = serde_json::json!({"fraction": self.fraction(), "detail": self.detail});
        super::flag(&mut n, Flag::Enabled, self.enabled);
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> Vec<Node> {
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        if self.cancellable {
            nodes.push(self.cancel.tree_node(&format!("{key}/cancel"), Some(key), self.rect.intersection(clip)));
        }
        nodes
    }
}
