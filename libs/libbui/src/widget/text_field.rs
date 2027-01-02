//! One line of editable text: typing, selecting by mouse and by keyboard, the clipboard, and
//! undo. A field made `secret` shows dots and keeps its text in a buffer that is wiped.
//!
//! ```text
//! TextField::new(rect, 255).name("Name").placeholder("Untitled")
//! field.update(&input) -> TextEvent     // a press, a drag, a double-click
//! field.key(&input) -> TextEvent        // Changed, Submitted (Return), or no event
//! field.text(), field.secret_bytes()    // what is in it
//! ```
//!
//! Positions count characters (Unicode scalar values). Text wider than the field scrolls to
//! keep the caret in view.

use alloc::string::String;
use alloc::vec::Vec;

use libgfx::surface::{Rect as Clip, Surface as FrameBuf};

use crate::clipboard;
use crate::drawing as shapes;
use crate::input::{Key, KeyInput};
use crate::pointer;
use crate::secret_field::{wipe, SecretField};
use crate::shortcut::{self, standard};
use crate::text::{self, Align};
use crate::tree::{Flag, Node, Role};
use crate::widget::{self, rows::{DOUBLE_CLICK_MS, DOUBLE_CLICK_REACH}};
use crate::{InputState, Rect, Theme};

/// How many edits Command Z can take back.
const UNDO_DEPTH: usize = 100;

/// What a key did to the field's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextEvent {
    None,
    Changed,
    /// Return: the form takes the text as it is.
    Submitted,
}

/// The kind of the last edit, so a run of typing undoes as one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    Typing,
    Deleting,
    Other,
}

struct Snapshot {
    text: String,
    cursor: usize,
    anchor: usize,
}

enum Content {
    Plain(String),
    Secret(SecretField),
}

/// What a drag selects by: one click, two, or three.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Character,
    Word,
    Everything,
}

pub struct TextField {
    pub rect: Rect,
    content: Content,
    name: String,
    placeholder: String,
    cursor: usize,
    anchor: usize,
    max_chars: usize,
    scroll: usize,
    focused: bool,
    enabled: bool,
    error: bool,
    redraw: bool,
    edited: bool,
    /// The em of its text where it is not the look's body text.
    size: Option<f32>,
    /// What places the caret, scrolls, and maps a click to a character: the theme the field is
    /// drawn with, whose font sets the glyphs' advances.
    theme: Theme,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    last_edit: Edit,
    /// The last press: when, where, and what it selects by.
    press: Option<(u64, i32, i32, Unit)>,
    /// While the button is held: what the drag selects by, and the characters it began with.
    drag: Option<(Unit, usize, usize)>,
}

/// The field's characters as they are measured: where each starts, or a secret's dots.
struct Line<'a> {
    text: &'a str,
    starts: Vec<usize>,
    len: usize,
    /// From one dot of a secret to the next; 0 for text.
    step: i32,
    size: f32,
    theme: &'a Theme,
}

impl Line<'_> {
    fn part(&self, start: usize, end: usize) -> &str {
        let byte = |i: usize| self.starts.get(i).copied().unwrap_or(self.text.len());
        &self.text[byte(start)..byte(end)]
    }
    /// How wide characters `start..end` are, in logical units.
    fn width(&self, start: usize, end: usize) -> i32 {
        if self.step > 0 { return (end - start) as i32 * self.step; }
        text::text_width_at(self.part(start, end).as_bytes(), self.size, self.theme)
    }
    /// The same in device pixels at `scale`, where glyphs land between logical units.
    fn device_width(&self, start: usize, end: usize, scale: i32) -> i32 {
        if self.step > 0 || self.theme.use_bitmap_font { return self.width(start, end) * scale; }
        text::text_width_at(self.part(start, end).as_bytes(), self.size * scale as f32, self.theme)
    }
    /// The first of `from..to` for which `holds`, which stays true once it is; or `to`.
    fn first(from: usize, to: usize, holds: impl Fn(usize) -> bool) -> usize {
        let (mut low, mut high) = (from, to);
        while low < high {
            let middle = (low + high) / 2;
            if holds(middle) { high = middle } else { low = middle + 1 }
        }
        low
    }
}

impl TextField {
    /// A field of at most `max_chars` characters, measured with the look this process draws with.
    pub fn new(rect: Rect, max_chars: usize) -> Self {
        Self {
            rect,
            content: Content::Plain(String::new()),
            name: String::new(),
            placeholder: String::new(),
            cursor: 0,
            anchor: 0,
            max_chars,
            scroll: 0,
            focused: false,
            enabled: true,
            error: false,
            redraw: false,
            edited: false,
            size: None,
            theme: *Theme::active(),
            undo: Vec::new(),
            redo: Vec::new(),
            last_edit: Edit::Other,
            press: None,
            drag: None,
        }
    }
    /// For a password: dots on the screen, only a length in the UI tree, no copying, no undo,
    /// and the text in one buffer that is wiped (`secret_field`). Read it with `secret_bytes`.
    pub fn secret(mut self) -> Self {
        self.content = Content::Secret(SecretField::new());
        self
    }
    /// What the field is for, as the UI tree gives it.
    pub fn name(mut self, name: &str) -> Self {
        self.name = name.into();
        self
    }
    /// Quiet text an empty field shows.
    pub fn placeholder(mut self, placeholder: &str) -> Self {
        self.placeholder = placeholder.into();
        self
    }
    /// Draw the text at `size`, one of the look's `text` sizes, instead of its body size.
    pub fn text_size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self
    }
    /// Move the field to `rect`, keeping its text, caret, selection, and focus.
    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            self.remeasure();
            self.redraw = true;
        }
    }
    /// Lay out with the theme this field is drawn with.
    pub fn set_theme(&mut self, theme: &Theme) {
        self.theme = *theme;
        self.remeasure();
    }
    pub fn is_focused(&self) -> bool {
        self.focused
    }
    /// The text. It is empty for a secret field, whose text only `secret_bytes` gives.
    pub fn text(&self) -> &str {
        match &self.content {
            Content::Plain(text) => text,
            Content::Secret(_) => "",
        }
    }
    /// A secret field's text, borrowed from its buffer.
    pub fn secret_bytes(&self) -> Option<&[u8]> {
        match &self.content {
            Content::Plain(_) => None,
            Content::Secret(secret) => Some(secret.bytes()),
        }
    }
    /// How many characters are in it.
    pub fn len(&self) -> usize {
        match &self.content {
            Content::Plain(text) => text.chars().count(),
            Content::Secret(secret) => secret.chars(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Empty the field, with no way back: a secret is wiped, and undo forgets.
    pub fn clear(&mut self) {
        match &mut self.content {
            Content::Plain(text) => text.clear(),
            Content::Secret(secret) => secret.clear(),
        }
        (self.cursor, self.anchor, self.scroll) = (0, 0, 0);
        self.undo.clear();
        self.redo.clear();
        self.last_edit = Edit::Other;
        self.redraw = true;
    }
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    pub fn scroll_offset(&self) -> usize {
        self.scroll
    }
    pub fn cursor_x(&self) -> i32 {
        self.text_x() + self.line(&self.theme).width(self.scroll, self.cursor)
    }
    /// Losing the keyboard ends a drag.
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        if !focused { self.drag = None; }
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }
    /// Mark what is in the field as wrong. The form says why beside it.
    pub fn set_error(&mut self, error: bool) {
        self.redraw |= self.error != error;
        self.error = error;
    }
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }
    pub fn selection(&self) -> Option<(usize, usize)> {
        (self.cursor != self.anchor)
            .then_some((self.cursor.min(self.anchor), self.cursor.max(self.anchor)))
    }
    /// Select characters `start..end`, the caret at `end` (as a Save As name field selects the
    /// name without its extension).
    pub fn select(&mut self, start: usize, end: usize) {
        let len = self.len();
        self.anchor = start.min(len);
        self.cursor = end.min(len);
        self.last_edit = Edit::Other;
        self.reveal();
        self.redraw = true;
    }
    /// The text selected. It is empty for a secret field.
    pub fn selected_text(&self) -> &str {
        let text = self.text();
        let byte = |i: usize| text.char_indices().nth(i).map_or(text.len(), |(at, _)| at);
        self.selection().map_or("", |(a, b)| &text[byte(a)..byte(b)])
    }

    // ---- Measuring ----

    /// The em of the text: the look's body text or the field's own size, or as much smaller as
    /// makes a line of it fit a field too short for one.
    fn em(&self, theme: &Theme) -> f32 {
        let size = self.size.unwrap_or(theme.text.body);
        if theme.radius <= 0 { size } else { text::size_in(size, self.rect.h - 2 * theme.border_width, theme) }
    }
    /// The space between a side and the text in a field `h` tall.
    pub(crate) fn pad(theme: &Theme, h: i32) -> i32 {
        if theme.radius <= 0 { 4 } else { (theme.space.m - theme.space.xs).max(h / 4) }
    }
    fn text_x(&self) -> i32 {
        self.rect.x + Self::pad(&self.theme, self.rect.h)
    }
    fn room(&self) -> i32 {
        (self.rect.w - 2 * Self::pad(&self.theme, self.rect.h)).max(0)
    }
    /// A secret's dot, and the distance from one to the next.
    fn dot(&self, theme: &Theme) -> (i32, i32) {
        let em = text::em(self.em(theme));
        ((em * 0.5 + 0.5) as i32, (em * 0.75 + 0.5) as i32)
    }
    fn line<'a>(&'a self, theme: &'a Theme) -> Line<'a> {
        let (text, len, step) = match &self.content {
            Content::Plain(text) => (text.as_str(), 0, 0),
            Content::Secret(secret) => ("", secret.chars(), self.dot(theme).1),
        };
        let starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
        Line { text, len: len.max(starts.len()), starts, step, size: self.em(theme), theme }
    }
    /// Scroll as little as brings the caret into view.
    fn reveal(&mut self) {
        self.scroll_from(self.scroll);
    }
    /// The text's width or the box's changed: scroll back over the start of the text as far as
    /// its end stays in view, then to the caret.
    fn remeasure(&mut self) {
        let (line, room) = (self.line(&self.theme), self.room());
        let from = Line::first(0, self.scroll.min(line.len), |i| line.width(i, line.len) <= room);
        self.scroll_from(from);
    }
    /// Scroll to `first`, or as little past or before it as brings the caret into view.
    fn scroll_from(&mut self, first: usize) {
        let (line, room) = (self.line(&self.theme), self.room());
        let scroll = Line::first(first.min(self.cursor), self.cursor, |i| line.width(i, self.cursor) < room);
        if self.scroll != scroll {
            self.scroll = scroll;
            crate::layout::layout_changed();
        }
    }
    /// The character under logical `x`; or, `between` two, the boundary nearest to it. A
    /// pointer past a side of the field reaches text that is scrolled out there.
    fn at(&self, x: i32, between: bool) -> usize {
        let line = self.line(&self.theme);
        let x = x - self.text_x();
        let edge = |i: usize| if i < self.scroll { -line.width(i, self.scroll) } else { line.width(self.scroll, i) };
        Line::first(0, line.len, |i| x < if between { (edge(i) + edge(i + 1) + 1) / 2 } else { edge(i + 1) })
    }

    // ---- Editing ----

    fn fits(&self, text: &str) -> bool {
        let (a, b) = self.selection().unwrap_or((0, 0));
        self.len() - (b - a) + text.chars().count() <= self.max_chars
    }
    /// Put `value` in the place of the selection, as the app's own change and not an edit to
    /// undo. Refuse it whole if the text would pass the limit.
    pub fn insert_str(&mut self, value: &str) -> bool {
        self.redraw = false;
        if !self.enabled || !self.fits(value) {
            return false;
        }
        let (a, b) = self.selection().unwrap_or((self.cursor, self.cursor));
        if a == b && value.is_empty() {
            return true;
        }
        let rest = self.len() - b;
        match &mut self.content {
            Content::Plain(text) => {
                let byte = |i: usize| text.char_indices().nth(i).map_or(text.len(), |(at, _)| at);
                let range = byte(a)..byte(b);
                text.replace_range(range, value);
            }
            Content::Secret(secret) => {
                if !secret.replace(a, b, value) {
                    return false;
                }
            }
        }
        self.cursor = self.len() - rest;
        self.anchor = self.cursor;
        self.reveal();
        self.redraw = true;
        self.edited = true;
        true
    }
    /// One edit by the person at the keyboard, which Command Z takes back.
    fn edit(&mut self, edit: Edit, value: &str) -> bool {
        if !self.enabled || !self.fits(value) || (value.is_empty() && self.selection().is_none()) {
            return false;
        }
        self.remember(edit);
        self.insert_str(value)
    }
    /// Paste `value` over the selection as one undoable edit. The field is one line: newlines
    /// and other control characters are dropped, and a tab becomes a space.
    pub fn paste(&mut self, value: &str) -> bool {
        self.put(Edit::Other, value)
    }
    /// `value` over the selection, on one line. An empty line leaves the selection. A secret
    /// drops a tab too, so a tab alone is an empty line there.
    fn put(&mut self, edit: Edit, value: &str) -> bool {
        let keeps_tabs = matches!(self.content, Content::Plain(_));
        if value.chars().all(|c| c.is_control() && !(keeps_tabs && c == '\t')) {
            return false;
        }
        match self.content {
            // It drops them itself, with no copy to wipe.
            Content::Secret(_) => self.edit(edit, value),
            Content::Plain(_) => self.edit(edit, &one_line(value)),
        }
    }
    fn copy(&self) -> bool {
        let text = self.selected_text();
        !text.is_empty() && clipboard::connected().is_some_and(|c| c.set(text))
    }
    fn paste_from_clipboard(&mut self) {
        let Some(text) = clipboard::connected().and_then(|c| c.get()) else { return };
        self.paste(&text);
        if matches!(self.content, Content::Secret(_)) {
            wipe(&mut text.into_bytes());
        }
    }
    /// Remember the text before an edit, so Command Z can bring it back. Typing a run of
    /// characters (or deleting one by one) is one step, as on a Mac. A secret is not kept.
    fn remember(&mut self, edit: Edit) {
        let Content::Plain(text) = &self.content else { return };
        if edit != Edit::Other && edit == self.last_edit {
            return;
        }
        self.last_edit = edit;
        if self.undo.len() == UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.undo.push(Snapshot { text: text.clone(), cursor: self.cursor, anchor: self.anchor });
        self.redo.clear();
    }
    fn restore(&mut self, undo: bool) {
        let Content::Plain(text) = &mut self.content else { return };
        let (from, to) = if undo { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some(snapshot) = from.pop() else { return };
        self.edited = *text != snapshot.text;
        to.push(Snapshot { text: core::mem::replace(text, snapshot.text), cursor: self.cursor, anchor: self.anchor });
        self.cursor = snapshot.cursor;
        self.anchor = snapshot.anchor;
        self.last_edit = Edit::Other;
        self.redraw = true;
    }
    /// Where Option Left or Right lands from `from`: the start of this or the previous
    /// word, or the end of this or the next one. A secret does not show where its words are.
    fn word_stop(&self, from: usize, forward: bool) -> usize {
        let Content::Plain(text) = &self.content else { return if forward { self.len() } else { 0 } };
        let chars: Vec<char> = text.chars().collect();
        let mut at = from;
        if forward {
            while at < chars.len() && !in_word(chars[at]) { at += 1; }
            while at < chars.len() && in_word(chars[at]) { at += 1; }
        } else {
            while at > 0 && !in_word(chars[at - 1]) { at -= 1; }
            while at > 0 && in_word(chars[at - 1]) { at -= 1; }
        }
        at
    }
    /// What a double-click on character `at` selects: a word, a run of spaces, or one mark.
    fn word_at(&self, at: usize) -> (usize, usize) {
        let Content::Plain(text) = &self.content else { return (0, self.len()) };
        let chars: Vec<char> = text.chars().collect();
        let Some(&c) = chars.get(at.min(chars.len().saturating_sub(1))) else { return (0, 0) };
        let mut start = at.min(chars.len() - 1);
        let mut end = start + 1;
        let same = |other: char| (in_word(c) && in_word(other)) || (c.is_whitespace() && other.is_whitespace());
        while start > 0 && same(chars[start - 1]) { start -= 1; }
        while end < chars.len() && same(chars[end]) { end += 1; }
        (start, end)
    }

    // ---- Input ----

    /// Whether `input` is a Command chord this field acts on, for a form with chords of its own.
    pub fn takes_chord(&self, input: &KeyInput<'_>) -> bool {
        use standard::{COPY, CUT, PASTE, REDO, SELECT_ALL, UNDO};
        self.focused && self.enabled && input.primary()
            && (matches!(input.key, Key::Left | Key::Right | Key::Home | Key::End | Key::Backspace | Key::Delete)
                || [COPY, CUT, PASTE, REDO, SELECT_ALL, UNDO].iter().any(|chord| chord.matches(input)))
    }
    /// A key press while the field has the keyboard: typing, Command and Option with the arrows
    /// and Backspace, Command A, X, C, V, and Z, and Return.
    pub fn key(&mut self, input: &KeyInput<'_>) -> TextEvent {
        self.redraw = false;
        self.edited = false;
        if !self.focused || !self.enabled {
            return TextEvent::None;
        }
        if input.key == Key::Enter {
            return TextEvent::Submitted;
        }
        let old = (self.cursor, self.anchor, self.scroll);
        let len = self.len();
        // Command is the Mac's line key and Option its word key; Control works as Command.
        let line = input.logo || input.ctrl;
        let word = input.alt && !line;
        if standard::UNDO.matches(input) || standard::REDO.matches(input) {
            self.restore(standard::UNDO.matches(input));
        } else if standard::SELECT_ALL.matches(input) {
            self.anchor = 0;
            self.cursor = len;
            self.last_edit = Edit::Other;
        } else if standard::COPY.matches(input) {
            self.copy();
        } else if standard::CUT.matches(input) {
            // What the clipboard refused stays in the field.
            if self.copy() { self.edit(Edit::Other, ""); }
        } else if standard::PASTE.matches(input) {
            self.paste_from_clipboard();
        } else {
            match input.key {
                Key::Char if shortcut::types_text(input) && !input.alt => {
                    self.put(Edit::Typing, input.text);
                }
                Key::Space if shortcut::types_text(input) && !input.alt => {
                    self.edit(Edit::Typing, " ");
                }
                Key::Backspace | Key::Delete => {
                    let backward = input.key == Key::Backspace;
                    if self.selection().is_none() {
                        self.anchor = match (backward, line, word) {
                            (true, true, _) => 0,
                            (false, true, _) => len,
                            (_, false, true) => self.word_stop(self.cursor, !backward),
                            (true, false, false) => self.cursor.saturating_sub(1),
                            (false, false, false) => (self.cursor + 1).min(len),
                        };
                    }
                    self.edit(if line || word { Edit::Other } else { Edit::Deleting }, "");
                }
                Key::Left | Key::Right | Key::Home | Key::End => {
                    let collapse = !input.shift && self.selection().is_some() && !line && !word;
                    self.cursor = match input.key {
                        Key::Home => 0,
                        Key::End => len,
                        Key::Left if line => 0,
                        Key::Right if line => len,
                        Key::Left if collapse => self.cursor.min(self.anchor),
                        Key::Right if collapse => self.cursor.max(self.anchor),
                        Key::Left if word => self.word_stop(self.cursor, false),
                        Key::Right if word => self.word_stop(self.cursor, true),
                        Key::Left => self.cursor.saturating_sub(1),
                        _ => (self.cursor + 1).min(len),
                    };
                    if !input.shift {
                        self.anchor = self.cursor;
                    }
                    self.last_edit = Edit::Other;
                }
                _ => {}
            }
        }
        self.reveal();
        let moved = old != (self.cursor, self.anchor, self.scroll);
        // What was typed since a press parts it from the next one: a click, a word, and a click
        // are not a double-click, which would take the word.
        if moved || self.edited { self.press = None; }
        self.redraw |= moved;
        if self.edited { TextEvent::Changed } else { TextEvent::None }
    }
    /// The pointer: a press puts the caret under it, a drag selects, and a second and a third
    /// press select a word and the whole text. A press outside gives up the keyboard. A form keeps
    /// passing the moves while the button is held, so a drag can leave the field.
    pub fn update(&mut self, input: &InputState) -> TextEvent {
        self.redraw = false;
        if !self.enabled {
            return TextEvent::None;
        }
        let (x, y) = (input.mouse_x, input.mouse_y);
        // A press that began elsewhere keeps its own pointer on its way over the field.
        let held = input.mouse_down && !input.mouse_pressed;
        if self.drag.is_some() || !held && self.rect.contains(x, y) { pointer::want(pointer::Shape::Text); }
        let old = (self.cursor, self.anchor, self.scroll, self.focused);
        if input.mouse_pressed {
            self.focused = self.rect.contains(x, y);
            self.drag = None;
            if self.focused {
                let near = |&(ms, at, down, _): &(u64, i32, i32, Unit)| {
                    input.time_ms.checked_sub(ms).is_some_and(|since| since <= DOUBLE_CLICK_MS)
                        && (x - at).abs() <= DOUBLE_CLICK_REACH && (y - down).abs() <= DOUBLE_CLICK_REACH
                };
                let unit = match self.press.filter(near) {
                    Some((_, _, _, Unit::Character)) => Unit::Word,
                    Some((_, _, _, Unit::Word)) => Unit::Everything,
                    _ => Unit::Character,
                };
                self.press = Some((input.time_ms, x, y, unit));
                (self.anchor, self.cursor) = match unit {
                    Unit::Character => (self.at(x, true), self.at(x, true)),
                    Unit::Word => self.word_at(self.at(x, false)),
                    Unit::Everything => (0, self.len()),
                };
                self.drag = Some((unit, self.anchor, self.cursor));
                self.last_edit = Edit::Other;
                self.reveal();
            }
        } else if !input.mouse_down {
            self.drag = None;
        } else if let Some((unit, start, end)) = self.drag {
            // A press that is dragged is not half of a double-click.
            if self.press.is_some_and(|(_, at, down, _)| (x - at).abs().max((y - down).abs()) > DOUBLE_CLICK_REACH) {
                self.press = None;
            }
            match unit {
                Unit::Character => self.cursor = self.at(x, true),
                Unit::Word => {
                    // Whole words, from the first one's far side to the one under the pointer.
                    let (from, to) = self.word_at(self.at(x, false));
                    (self.anchor, self.cursor) = if from < start { (end, from) } else { (start, to.max(end)) };
                }
                Unit::Everything => {}
            }
            self.reveal();
        }
        self.redraw = old != (self.cursor, self.anchor, self.scroll, self.focused);
        TextEvent::None
    }

    // ---- Drawing ----

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        if theme.radius <= 0 {
            return self.draw_square(fb, theme);
        }
        let (r, c) = (self.rect, theme.controls);
        let focused = self.focused && self.enabled;
        let (edge, back, ink) = if self.enabled {
            let edge = if self.error { theme.dialog.error_text } else if focused { theme.focus_ring } else { theme.border };
            (edge, c.field, theme.text_primary)
        } else {
            (c.disabled_edge, c.button_disabled, theme.text_secondary)
        };
        // A tall field has rounder corners. The one with the keyboard has a rim twice as wide,
        // which grows outwards, so its text stays where it was.
        let radius = theme.radius.max(r.h / 6);
        let line = theme.border_width;
        let out = if focused { line } else { 0 };
        shapes::rounded_rect(fb, r.x - out, r.y - out, r.w + 2 * out, r.h + 2 * out, radius + out, edge);
        shapes::rounded_rect(fb, r.x + line, r.y + line, r.w - 2 * line, r.h - 2 * line, radius - line, back);

        let s = fb.ui_scale() as i32;
        let (pad, size) = (Self::pad(theme, r.h), self.em(theme));
        let text = self.line(theme);
        let left = (r.x + pad) * s;
        // Text cut off by a side ends there, a little nearer to it than text that fits.
        let gap = pad / 2;
        shapes::push_clip(fb, Clip::new(r.x + gap, r.y + line, (r.w - 2 * gap).max(0), (r.h - 2 * line).max(0)));
        let high = text::line_height_at(size, theme).min(r.h - 4 * line).max(0);
        let top = r.y * s + (r.h * s - high * s) / 2;
        let to = |i: usize| left + text.device_width(self.scroll, i.max(self.scroll), s);
        let last = Line::first(self.scroll, text.len, |i| to(i) > r.right() * s);
        if let Some((a, b)) = self.selection().filter(|_| focused) {
            let (a, b) = (to(a), to(b.min(last)));
            libgfx::shapes::fill_rect(fb, a, top, b - a, high * s, theme.selected_focus);
        }
        if text.len == 0 {
            let room = Rect::new(r.x + pad, r.y, r.w - 2 * pad, r.h);
            text::draw_in(fb, &self.placeholder, &room, Align::Left, size, c.field_hint, theme);
        } else if text.step > 0 {
            let (dot, step) = self.dot(theme);
            for i in 0..(last - self.scroll) as i32 {
                shapes::rounded_rect(fb, r.x + pad + i * step + (step - dot) / 2, r.y + (r.h - dot) / 2, dot, dot, dot / 2 + 1, ink);
            }
        } else {
            text::draw_label_at(fb, text.part(self.scroll, last).as_bytes(), r.x + pad, &r, size, ink, theme);
        }
        if focused && self.selection().is_none() {
            // Before the first character with a gap, after the last, or centred between two, clear
            // of both.
            let back = if self.cursor == 0 { 2 * s } else if self.cursor == text.len { 0 } else { s / 2 };
            libgfx::shapes::fill_rect(fb, to(self.cursor) - back, top, s, high * s, theme.text_primary);
        }
        fb.pop_clip();
    }

    /// The look with square corners: each character in its own cell, as the pinned pictures of
    /// the drawing tests have it.
    fn draw_square(&self, fb: &mut FrameBuf, theme: &Theme) {
        let r = &self.rect;
        widget::draw_frame(fb, r, theme, theme.widget_bg, false);
        let text = self.line(theme);
        let (x, th) = (r.x + Self::pad(theme, r.h), text::text_height(theme));
        let y = r.y + (r.h - th) / 2;
        let ink = if self.enabled { theme.text_primary } else { theme.text_secondary };
        shapes::push_clip(fb, Clip::new(x, r.y + 1, (r.w - 8).max(0), (r.h - 2).max(0)));
        for i in self.scroll..text.len {
            let (from, to) = (text.width(self.scroll, i), text.width(self.scroll, i + 1));
            if x + to > r.right() - 4 { break; }
            if self.selection().is_some_and(|(a, b)| i >= a && i < b) {
                shapes::fill_rect(fb, x + from, y, to - from, th, theme.accent);
            }
            if text.step > 0 {
                let dot = self.dot(theme).0;
                shapes::fill_rect(fb, x + from, r.y + (r.h - dot) / 2, dot, dot, ink);
            } else {
                text::draw_text_at(fb, text.part(i, i + 1).as_bytes(), x + from, y, text.size, ink, theme);
            }
        }
        if text.len == 0 {
            text::draw_text_at(fb, self.placeholder.as_bytes(), x, y, text.size, theme.controls.field_hint, theme);
        }
        fb.pop_clip();
        if self.enabled && self.error {
            widget::draw_widget_border(fb, r, theme.dialog.error_text);
        }
        if self.focused && self.enabled {
            shapes::fill_rect(fb, x + text.width(self.scroll, self.cursor), y, 1, th, theme.text_primary);
            widget::draw_focus_ring(fb, r, theme);
        }
    }
}

fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `text` for a field of one line: newlines and other control characters are dropped, and a
/// tab becomes a space.
fn one_line(text: &str) -> String {
    text.chars().map(|c| if c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).collect()
}

impl super::Widget for TextField {
    type Event = TextEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { TextField::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { TextField::update(self, input) }
    /// Its text is its value. A secret field gives only how long its text is.
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> Node {
        let mut n = super::node(key, parent, Role::Textfield, &self.name, self.rect, clip);
        n.value = match &self.content {
            Content::Plain(text) => text.as_str().into(),
            Content::Secret(secret) => libjson::json!({"secret": true, "length": secret.chars()}),
        };
        super::flag(&mut n, Flag::Enabled, self.enabled);
        super::flag(&mut n, Flag::Focused, self.focused);
        super::flag(&mut n, Flag::Editable, self.enabled);
        super::flag(&mut n, Flag::Selected, self.selection().is_some());
        super::flag(&mut n, Flag::Invalid, self.error);
        n
    }
    /// The field and, while it has the keyboard, its caret: where it is, and what is selected.
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _: &Theme) -> Vec<Node> {
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        if self.focused && self.enabled {
            let caret = Rect::new(self.cursor_x(), self.rect.y, 1, self.rect.h);
            let mut n = super::node(&alloc::format!("{key}/caret"), Some(key), Role::Text, "Caret", caret, self.rect.intersection(clip));
            n.value = libjson::json!({"at": self.cursor, "selection": self.selection().map(|(a, b)| [a, b])});
            nodes.push(n);
        }
        nodes
    }
}
