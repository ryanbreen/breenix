//! Single-line Unicode scalar editing with selection and horizontal scrolling.
use crate::input::{Key, KeyInput};
use crate::shortcut::{self, standard};
use crate::{text, widget};
use crate::{InputState, Rect, Theme, WidgetEvent};
use alloc::string::String;
use alloc::vec::Vec;

/// How many edits Command Z can take back.
const UNDO_DEPTH: usize = 100;

/// What Command X, C, or V asks of the clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardRequest {
    Copy,
    Cut,
    Paste,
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
use libgfx::surface::Surface as FrameBuf;
use crate::drawing as shapes;

pub struct TextField {
    pub rect: Rect,
    text: String,
    cursor: usize,
    anchor: usize,
    max_chars: usize,
    scroll: usize,
    focused: bool,
    enabled: bool,
    redraw: bool,
    /// What places the caret, scrolls, and maps a click to a character: the theme the field is
    /// drawn with, whose font sets the glyphs' advances.
    theme: Theme,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    last_edit: Edit,
}
impl TextField {
    /// A field measured with the look this process draws with.
    pub fn new(rect: Rect, max_chars: usize) -> Self {
        Self {
            rect,
            text: String::new(),
            cursor: 0,
            anchor: 0,
            max_chars,
            scroll: 0,
            focused: false,
            enabled: true,
            redraw: false,
            theme: *Theme::active(),
            undo: Vec::new(),
            redo: Vec::new(),
            last_edit: Edit::Other,
        }
    }
    /// Move the field to `rect`, keeping its text, caret, selection, and focus.
    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            crate::layout::layout_changed();
            self.remeasure();
        }
    }
    /// Measure with `theme`, the one a scene draws this field with when it is not the
    /// process's look, as a fixture scene's is not.
    pub fn set_theme(&mut self, theme: &Theme) {
        self.theme = *theme;
        self.remeasure();
    }
    pub fn is_focused(&self) -> bool {
        self.focused
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    pub fn scroll_offset(&self) -> usize {
        self.scroll
    }
    pub fn cursor_x(&self) -> i32 {
        self.rect.x + 4 + self.width_between(&self.theme, self.scroll, self.cursor)
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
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
        let len = self.text.chars().count();
        self.anchor = start.min(len);
        self.cursor = end.min(len);
        self.reveal();
        self.redraw = true;
    }
    fn byte(&self, index: usize) -> usize {
        self.text
            .char_indices()
            .nth(index)
            .map_or(self.text.len(), |(i, _)| i)
    }
    pub fn selected_text(&self) -> &str {
        self.selection()
            .map_or("", |(a, b)| &self.text[self.byte(a)..self.byte(b)])
    }
    fn width_between(&self, theme: &Theme, first:usize, end:usize)->i32 {
        text::text_width(self.text[self.byte(first)..self.byte(end)].as_bytes(), theme)
    }
    /// Scroll as little as brings the caret into view.
    fn reveal(&mut self) {
        self.scroll_from(self.scroll);
    }
    /// The text's width or the box's changed: scroll back over the start of the text as far as
    /// its end stays in view, then to the caret.
    fn remeasure(&mut self) {
        let len = self.text.chars().count();
        let mut from = self.scroll.min(len);
        while from > 0 && self.width_between(&self.theme, from - 1, len) <= (self.rect.w - 8).max(0) { from -= 1; }
        self.scroll_from(from);
    }
    /// Scroll to `first`, or as little past or before it as brings the caret into view.
    fn scroll_from(&mut self, first: usize) {
        let before = self.scroll;
        self.scroll = first.min(self.cursor);
        while self.scroll < self.cursor && self.width_between(&self.theme,self.scroll,self.cursor) >= (self.rect.w-8).max(0) {self.scroll+=1;}
        if before != self.scroll { crate::layout::layout_changed(); }
    }
    /// Refuse the entire insertion if its resulting scalar count exceeds the limit.
    pub fn insert_str(&mut self, value: &str) -> bool {
        self.redraw = false;
        if !self.enabled {
            return false;
        }
        let (a, b) = self.selection().unwrap_or((self.cursor, self.cursor));
        let count = value.chars().count();
        if self.text.chars().count() - (b - a) + count > self.max_chars {
            return false;
        }
        if a == b && value.is_empty() {
            return true;
        }
        let range = self.byte(a)..self.byte(b);
        self.text.replace_range(range, value);
        self.cursor = a + count;
        self.anchor = self.cursor;
        self.reveal();
        self.redraw = true;
        true
    }
    /// What a key press asks of the desktop clipboard, if anything: Command X, C, or V with
    /// this field focused. The caller does the clipboard's part, as breengel's
    /// `text_field_key` does: copy `selected_text`, then `cut_selection` for Cut;
    /// `paste` the clipboard's text for Paste.
    pub fn clipboard_request(&self, input: &KeyInput<'_>) -> Option<ClipboardRequest> {
        if !self.focused || !self.enabled {
            return None;
        }
        if standard::COPY.matches(input) {
            Some(ClipboardRequest::Copy)
        } else if standard::CUT.matches(input) {
            Some(ClipboardRequest::Cut)
        } else if standard::PASTE.matches(input) {
            Some(ClipboardRequest::Paste)
        } else {
            None
        }
    }
    /// Delete the selection as one undoable edit.
    pub fn cut_selection(&mut self) {
        if self.selection().is_some() {
            self.remember(Edit::Other);
            self.insert_str("");
        }
    }
    /// Paste `value` over the selection as one undoable edit, on one line.
    pub fn paste(&mut self, value: &str) -> bool {
        let line: String = value.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
        let line = line.trim_end_matches(' ');
        self.remember(Edit::Other);
        let pasted = self.insert_str(line);
        if !pasted {
            self.undo.pop();
        }
        pasted
    }
    /// Remember the text before an edit, so Command Z can bring it back. Typing a run of
    /// characters (or deleting one by one) is one step, as on a Mac.
    fn remember(&mut self, edit: Edit) {
        if edit != Edit::Other && edit == self.last_edit {
            return;
        }
        self.last_edit = edit;
        if self.undo.len() == UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.undo.push(Snapshot { text: self.text.clone(), cursor: self.cursor, anchor: self.anchor });
        self.redo.clear();
    }
    fn restore(&mut self, undo: bool) {
        let (from, to) = if undo { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some(snapshot) = from.pop() else { return };
        to.push(Snapshot { text: core::mem::replace(&mut self.text, snapshot.text), cursor: self.cursor, anchor: self.anchor });
        self.cursor = snapshot.cursor;
        self.anchor = snapshot.anchor;
        self.last_edit = Edit::Other;
        self.redraw = true;
    }
    /// Where Option Left or Right lands from `from`: the start of this or the previous
    /// word, or the end of this or the next one.
    fn word_stop(&self, from: usize, forward: bool) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut at = from;
        if forward {
            while at < chars.len() && !word(chars[at]) { at += 1; }
            while at < chars.len() && word(chars[at]) { at += 1; }
        } else {
            while at > 0 && !word(chars[at - 1]) { at -= 1; }
            while at > 0 && word(chars[at - 1]) { at -= 1; }
        }
        at
    }
    pub fn key(&mut self, input: &KeyInput<'_>) -> WidgetEvent {
        self.redraw = false;
        if !self.focused || !self.enabled {
            return WidgetEvent::None;
        }
        let old = (self.cursor, self.anchor, self.scroll);
        let len = self.text.chars().count();
        // Command is the Mac's line key and Option its word key; Control works as Command.
        let line = input.logo || input.ctrl;
        let word = input.alt && !line;
        if standard::UNDO.matches(input) || standard::REDO.matches(input) {
            self.restore(standard::UNDO.matches(input));
        } else if standard::SELECT_ALL.matches(input) {
            self.anchor = 0;
            self.cursor = len;
        } else {
            match input.key {
                Key::Char if shortcut::types_text(input) && !input.alt => {
                    self.remember(Edit::Typing);
                    self.insert_str(input.text);
                }
                Key::Space if shortcut::types_text(input) && !input.alt => {
                    self.remember(Edit::Typing);
                    self.insert_str(" ");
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
                    if self.selection().is_some() {
                        self.remember(if line || word { Edit::Other } else { Edit::Deleting });
                        self.insert_str("");
                    }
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
        self.redraw |= old != (self.cursor, self.anchor, self.scroll);
        WidgetEvent::None
    }
    pub fn update(&mut self, input: &InputState) -> WidgetEvent {
        self.redraw = false;
        if self.enabled && input.mouse_pressed {
            let focused = self.rect.contains(input.mouse_x, input.mouse_y);
            self.redraw = focused != self.focused;
            self.focused = focused;
            if focused {
                let mut col=0;
                let local=(input.mouse_x-self.rect.x-4).max(0);
                while self.scroll+col<self.text.chars().count() && self.width_between(&self.theme,self.scroll,self.scroll+col+1)<=local {col+=1;}
                let cursor = (self.scroll + col).min(self.text.chars().count());
                self.redraw |= self.cursor != cursor || self.anchor != cursor;
                self.cursor = cursor;
                self.anchor = cursor;
                self.last_edit = Edit::Other;
                self.reveal();
            }
        }
        WidgetEvent::None
    }
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let square = theme.radius <= 0;
        widget::draw_frame(fb, &self.rect, theme, theme.widget_bg, self.focused && self.enabled && !square);
        let th = text::text_height(theme);
        let y = self.rect.y + (self.rect.h - th) / 2;
        crate::drawing::push_clip(fb, libgfx::surface::Rect::new(self.rect.x+4,self.rect.y+1,(self.rect.w-8).max(0),(self.rect.h-2).max(0)));
        for (i,ch) in self.text.chars().enumerate().skip(self.scroll) {
            let x = self.rect.x + 4 + self.width_between(theme,self.scroll,i);
            let width=self.width_between(theme,self.scroll,i+1)-self.width_between(theme,self.scroll,i);
            if x+width>self.rect.x+self.rect.w-4 {break;}
            if self.selection().is_some_and(|(a,b)|i>=a && i<b) { shapes::fill_rect(fb,x,y,width,th,theme.accent); }
            let mut buf=[0;4];
            text::draw_text(fb,ch.encode_utf8(&mut buf).as_bytes(),x,y,
                if self.enabled {theme.text_primary}else{theme.text_secondary},theme);
        }
        fb.pop_clip();
        if self.focused && self.enabled {
            shapes::fill_rect(fb, self.rect.x + 4 + self.width_between(theme, self.scroll, self.cursor), y, 1, th, theme.text_primary);
            if square {
                widget::draw_focus_ring(fb, &self.rect, theme);
            }
        }
    }
}

impl super::Widget for TextField {
    type Event = crate::WidgetEvent;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { TextField::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { TextField::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::Role;
        let mut n = super::node(key, parent, Role::Textfield, "", self.rect, clip);
        n.value = self.text.clone().into();
        super::flag(&mut n, crate::tree::Flag::Enabled, self.enabled);
        super::flag(&mut n, crate::tree::Flag::Focused, self.focused);
        super::flag(&mut n, crate::tree::Flag::Editable, self.enabled);
        super::flag(&mut n, crate::tree::Flag::Selected, self.selection().is_some());
        n
    }
}
