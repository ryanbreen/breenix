//! A settings form: sections of labelled rows on `group` cards. The form lays itself out,
//! scrolls when it is taller than its place, moves the keyboard from row to row in the order
//! they are drawn, and reports itself. An app describes it, and is told what the user did.
//!
//! ```
#![doc = concat!("use ", env!("CARGO_CRATE_NAME"), "::{Key, KeyInput, Rect, widget::form::{Form, FormEvent, Row, Section}};")]
//!
//! let rows = |login: bool| vec![
//!     Section::new("Desktop")
//!         .row(Row::choice("wallpaper", "Wallpaper", ["Dusk", "Dawn"], 0))
//!         .row(Row::switch("login", "Open at login", login))
//!         .note("Changes show at once."),
//! ];
//! let mut form = Form::new(Rect::new(0, 0, 480, 320));
//! form.set_sections(rows(false));
//! form.key(&KeyInput::new(Key::Tab));
//! form.key(&KeyInput::new(Key::Tab));
//! assert_eq!(form.key(&KeyInput::new(Key::Space)), FormEvent::Toggled("login".into(), true));
//! form.set_sections(rows(true)); // Whenever what it shows changes; the focus stays.
//! assert_eq!(form.focused(), Some("login"));
//! ```
//!
//! A row is named by its key, which is unique in the form. `set_sections` keeps the focus, the
//! scroll, a press in progress, and what is typed in a field for each row whose key is still
//! there, so an app can call it as often as its state changes. A field that becomes a password
//! field, or stops being one, starts again without the old text.
//!
//! A section is a caption, a card, buttons under the card, and a note. The card holds rows, or
//! one list to select from, which Tab reaches as one stop. A row with content of its own
//! (`Row::custom`) and a list's rows can be drawn by the app, in `draw_with`.
//!
//! In a dialog (`Dialog::with_form`) a form is `plain`: it has no cards, and its controls line
//! up in a column right of the labels.

use alloc::{format, string::String, vec::Vec};
use core::ops::RangeInclusive;

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use super::button::Button;
use super::checkbox::Checkbox;
use super::choice::{Choice, ChoiceEvent};
use super::file_browser::icons::mix;
use super::list::ListItem;
use super::scroll_view::ScrollView;
use super::stepper::Stepper;
use super::switch::Switch;
use super::text_field::{TextEvent, TextField};
use super::{group, Widget};
use crate::text::{self, Align};
use crate::tree::{Flag, Node, Role};
use crate::{InputState, Key, KeyInput, Rect, Theme, WidgetEvent};

/// The widest a form's cards are; a wider form keeps them in its middle.
const WIDEST: i32 = 640;
const NOWHERE: Rect = Rect { x: 0, y: 0, w: 0, h: 0 };

/// What the user did, with the key of the row it was done to.
#[derive(Clone, Debug, PartialEq)]
pub enum FormEvent {
    None,
    /// A button was pressed.
    Pressed(String),
    /// A switch or a check box was turned on or off.
    Toggled(String, bool),
    /// A field's text changed, or Return was pressed in it.
    Changed(String),
    Submitted(String),
    /// A stepper went to this number.
    Stepped(String, i32),
    /// This option of a choice was picked.
    Chose(String, usize),
    /// The selection of a list moved to this row.
    Selected(String, usize),
}

enum Control {
    Value,
    /// Drawn by the app, this many units high.
    Custom(i32),
    Button(Button),
    Switch(Switch),
    Check(Checkbox),
    Field(TextField),
    Stepper(Stepper),
    Choice(Choice),
}

impl Control {
    /// This control, as described again, with the input state of the one it replaces.
    fn after(self, old: Control) -> Control {
        match (old, self) {
            (Control::Button(mut old), Control::Button(new)) => {
                old.set_label(new.label());
                Control::Button(old)
            }
            (Control::Switch(mut old), Control::Switch(new)) if old.label() == new.label() => {
                old.on = new.on;
                Control::Switch(old)
            }
            (Control::Check(mut old), Control::Check(new)) => {
                old.checked = new.checked;
                Control::Check(old)
            }
            // One plain and one secret: the new field, empty of what the old one held.
            (Control::Field(old), Control::Field(new)) if old.secret_bytes().is_some() == new.secret_bytes().is_some() => {
                Control::Field(old)
            }
            (Control::Stepper(old), Control::Stepper(new)) => Control::Stepper(new.after(old)),
            (Control::Choice(mut old), Control::Choice(new)) if old.options() == new.options() => {
                old.choose(new.chosen());
                Control::Choice(old)
            }
            (_, new) => new,
        }
    }
}

/// One row: a label, a value or a control, or both.
pub struct Row {
    key: String,
    label: String,
    value: String,
    control: Control,
    enabled: bool,
    /// Where the row and its control are in the form's content.
    rect: Rect,
    at: Rect,
}

impl Row {
    fn new(key: &str, label: &str, control: Control) -> Self {
        Self { key: key.into(), label: label.into(), value: String::new(), control, enabled: true, rect: NOWHERE, at: NOWHERE }
    }
    /// A label with text at the right.
    pub fn value(key: &str, label: &str, value: &str) -> Self {
        Self::new(key, label, Control::Value).showing(value)
    }
    /// A label with the button `press` at the right.
    pub fn button(key: &str, label: &str, press: &str) -> Self {
        Self::new(key, label, Control::Button(Button::new(NOWHERE, press)))
    }
    pub fn switch(key: &str, label: &str, on: bool) -> Self {
        let mut switch = Switch::new(NOWHERE, label);
        switch.on = on;
        Self::new(key, label, Control::Switch(switch))
    }
    /// A check box, for a setting that takes effect when its dialog is answered.
    pub fn check(key: &str, label: &str, on: bool) -> Self {
        let mut check = Checkbox::new(NOWHERE, label);
        check.checked = on;
        Self::new(key, label, Control::Check(check))
    }
    /// A text field of at most `max_chars`. The form keeps its text: `Form::text`.
    pub fn field(key: &str, label: &str, max_chars: usize) -> Self {
        // Wide while it takes its first text, so that does not scroll; `layout` places it.
        let wide = Rect::new(0, 0, i32::MAX / 4, 0);
        Self::new(key, label, Control::Field(TextField::new(wide, max_chars).name(label)))
    }
    /// A password field, whose text stays in one wiped buffer: `Form::bytes`.
    pub fn secret(key: &str, label: &str) -> Self {
        let field = TextField::new(NOWHERE, crate::secret_field::MAX_SECRET).name(label).secret();
        Self::new(key, label, Control::Field(field))
    }
    pub fn stepper(key: &str, label: &str, value: i32, range: RangeInclusive<i32>) -> Self {
        Self::new(key, label, Control::Stepper(Stepper::new(NOWHERE, label, value, range)))
    }
    pub fn choice<S: AsRef<str>>(key: &str, label: &str, options: impl IntoIterator<Item = S>, chosen: usize) -> Self {
        Self::new(key, label, Control::Choice(Choice::new(NOWHERE, label, options, chosen)))
    }
    /// A row `height` units high that the app draws.
    pub fn custom(key: &str, height: i32) -> Self {
        Self::new(key, "", Control::Custom(height))
    }

    /// Show `value` left of the row's control, and in place of a stepper's number.
    pub fn showing(mut self, value: &str) -> Self {
        self.value = value.into();
        self
    }
    /// The text a field starts with.
    pub fn filled(mut self, text: &str) -> Self {
        if let Control::Field(field) = &mut self.control {
            field.set_focused(true);
            field.insert_str(text);
            field.set_focused(false);
        }
        self
    }
    /// Quiet text an empty field shows.
    pub fn placeholder(mut self, text: &str) -> Self {
        self.control = match self.control {
            Control::Field(field) => Control::Field(field.placeholder(text)),
            other => other,
        };
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Whether Tab stops here.
    fn stops(&self) -> bool {
        self.enabled && !matches!(self.control, Control::Value | Control::Custom(_))
    }
    /// The control's size on a card whose rows have `room` for their content.
    fn control_size(&self, room: i32, theme: &Theme) -> (i32, i32) {
        let most = room * 3 / 5;
        let h = theme.control_height;
        match &self.control {
            Control::Value | Control::Custom(_) => (0, 0),
            Control::Button(b) => ((text::text_width(b.label().as_bytes(), theme) + 2 * theme.space.l).min(most), h),
            Control::Switch(_) => Switch::size(theme),
            Control::Check(_) => (room, h),
            Control::Field(_) => (theme.field_width.max(room * 2 / 5).min(most), h),
            Control::Stepper(_) if !self.value.is_empty() => Stepper::size(theme),
            Control::Stepper(s) => {
                let (w, h) = Stepper::size(theme);
                (w + theme.space.m + s.number_width(theme), h)
            }
            Control::Choice(c) => (c.preferred_width(theme).min(most), h),
        }
    }
    /// Whether a point in the window is on the control.
    fn hit(&self, x: i32, y: i32) -> bool {
        match &self.control {
            Control::Value | Control::Custom(_) => false,
            Control::Button(b) => b.rect.contains(x, y),
            Control::Switch(s) => s.rect().contains(x, y),
            Control::Check(c) => c.rect.contains(x, y),
            Control::Field(f) => f.rect.contains(x, y),
            Control::Stepper(s) => s.rect().contains(x, y),
            Control::Choice(c) => c.rect().contains(x, y),
        }
    }
    /// Whether the label is drawn by the form, not by the control.
    fn has_label(&self) -> bool {
        !self.label.is_empty() && !matches!(self.control, Control::Check(_))
    }
    fn place(&mut self, rect: Rect, window: Rect) {
        match &mut self.control {
            Control::Value | Control::Custom(_) => {}
            Control::Button(b) => b.rect = rect,
            Control::Switch(s) => s.set_rect(rect),
            Control::Check(c) => c.rect = rect,
            Control::Field(f) => f.set_rect(rect),
            Control::Stepper(s) => s.set_rect(rect),
            Control::Choice(c) => {
                c.set_window(window);
                c.set_rect(rect);
            }
        }
    }
    fn set_theme(&mut self, theme: &Theme) {
        match &mut self.control {
            Control::Field(f) => f.set_theme(theme),
            Control::Stepper(s) => s.set_theme(theme),
            Control::Choice(c) => c.set_theme(theme),
            _ => {}
        }
    }
    fn set_state(&mut self, enabled: bool, focused: bool) {
        match &mut self.control {
            Control::Value | Control::Custom(_) => {}
            Control::Button(b) => { b.set_enabled(enabled); b.set_focused(focused); }
            Control::Switch(s) => { s.set_enabled(enabled); s.set_focused(focused); }
            Control::Check(c) => { c.set_enabled(enabled); c.set_focused(focused); }
            Control::Field(f) => { f.set_enabled(enabled); f.set_focused(focused); }
            Control::Stepper(s) => { s.set_enabled(enabled); s.set_focused(focused); }
            Control::Choice(c) => { c.set_enabled(enabled); c.set_focused(focused); }
        }
    }
    /// What a control's answer says about this row.
    fn widget_event(&self, event: WidgetEvent) -> FormEvent {
        let key = self.key.clone();
        match event {
            WidgetEvent::None => FormEvent::None,
            WidgetEvent::Clicked => FormEvent::Pressed(key),
            WidgetEvent::Toggled(on) => FormEvent::Toggled(key, on),
            WidgetEvent::ValueChanged(value) => FormEvent::Stepped(key, value as i32),
        }
    }
    fn choice_event(&self, event: ChoiceEvent) -> FormEvent {
        match event {
            ChoiceEvent::None => FormEvent::None,
            ChoiceEvent::Chose(i) => FormEvent::Chose(self.key.clone(), i),
        }
    }
    /// The pointer: the event, and whether the control looks different.
    fn update(&mut self, input: &InputState) -> (FormEvent, bool) {
        match &mut self.control {
            Control::Value | Control::Custom(_) => (FormEvent::None, false),
            Control::Button(b) => { let (e, r) = (b.update(input), b.last_update_redraw()); (self.widget_event(e), r) }
            Control::Switch(s) => { let (e, r) = (s.update(input), s.last_update_redraw()); (self.widget_event(e), r) }
            Control::Check(c) => { let (e, r) = (c.update(input), c.last_update_redraw()); (self.widget_event(e), r) }
            Control::Stepper(s) => { let (e, r) = (s.update(input), s.last_update_redraw()); (self.widget_event(e), r) }
            Control::Choice(c) => { let (e, r) = (c.update(input), c.last_update_redraw()); (self.choice_event(e), r) }
            Control::Field(f) => { f.update(input); (FormEvent::None, f.last_update_redraw()) }
        }
    }
    fn key(&mut self, input: &KeyInput<'_>) -> (FormEvent, bool) {
        match &mut self.control {
            Control::Value | Control::Custom(_) => (FormEvent::None, false),
            Control::Button(b) => { let (e, r) = (b.key(input), b.last_update_redraw()); (self.widget_event(e), r) }
            Control::Switch(s) => { let (e, r) = (s.key(input), s.last_update_redraw()); (self.widget_event(e), r) }
            Control::Check(c) => { let (e, r) = (c.key(input), c.last_update_redraw()); (self.widget_event(e), r) }
            Control::Stepper(s) => { let (e, r) = (s.key(input), s.last_update_redraw()); (self.widget_event(e), r) }
            Control::Choice(c) => { let (e, r) = (c.key(input), c.last_update_redraw()); (self.choice_event(e), r) }
            Control::Field(f) => {
                let (event, redraw) = (f.key(input), f.last_update_redraw());
                let event = match event {
                    TextEvent::None => FormEvent::None,
                    TextEvent::Changed => FormEvent::Changed(self.key.clone()),
                    TextEvent::Submitted => FormEvent::Submitted(self.key.clone()),
                };
                (event, redraw)
            }
        }
    }
    fn draw_control(&self, fb: &mut FrameBuf, theme: &Theme) {
        match &self.control {
            Control::Value | Control::Custom(_) => {}
            Control::Button(b) => b.draw(fb, theme),
            Control::Switch(s) => s.draw(fb, theme),
            Control::Check(c) => c.draw(fb, theme),
            Control::Field(f) => f.draw(fb, theme),
            Control::Stepper(s) => s.draw(fb, theme),
            Control::Choice(c) => c.draw(fb, theme),
        }
    }
    fn control_nodes(&self, key: &str, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        match &self.control {
            Control::Value | Control::Custom(_) => Vec::new(),
            Control::Button(b) => b.tree_nodes(key, Some(parent), clip, theme),
            Control::Switch(s) => s.tree_nodes(key, Some(parent), clip, theme),
            Control::Check(c) => c.tree_nodes(key, Some(parent), clip, theme),
            Control::Field(f) => f.tree_nodes(key, Some(parent), clip, theme),
            Control::Stepper(s) => s.tree_nodes(key, Some(parent), clip, theme),
            Control::Choice(c) => alloc::vec![c.tree_node(key, Some(parent), clip)],
        }
    }
}

/// A list on a section's card: one stop, whose selection the arrow keys move.
struct Items {
    key: String,
    name: String,
    items: Vec<ListItem>,
    selected: Option<usize>,
    hover: Option<usize>,
    /// A row's height, where it is not the look's.
    height: Option<i32>,
    empty: String,
}

/// A caption, a card of rows, buttons under it, and a note.
pub struct Section {
    caption: String,
    rows: Vec<Row>,
    list: Option<Items>,
    buttons: Vec<Row>,
    note: String,
    bare: bool,
    /// Where they are in the form's content.
    caption_at: Rect,
    card: Rect,
    heights: Vec<i32>,
    note_lines: Vec<(String, Rect)>,
    top: i32,
}

impl Section {
    /// A section under `caption`, which may be empty.
    pub fn new(caption: &str) -> Self {
        Self {
            caption: caption.into(), rows: Vec::new(), list: None, buttons: Vec::new(), note: String::new(), bare: false,
            caption_at: NOWHERE, card: NOWHERE, heights: Vec::new(), note_lines: Vec::new(), top: 0,
        }
    }
    pub fn row(mut self, row: Row) -> Self {
        self.rows.push(row);
        self
    }
    pub fn rows(mut self, rows: impl IntoIterator<Item = Row>) -> Self {
        self.rows.extend(rows);
        self
    }
    /// A list to select from in place of rows. `name` is what it lists, for the UI tree.
    pub fn list(mut self, key: &str, name: &str, items: Vec<ListItem>, selected: Option<usize>) -> Self {
        self.list = Some(Items { key: key.into(), name: name.into(), items, selected, hover: None, height: None, empty: String::new() });
        self
    }
    /// Make the list's rows `height` units high.
    pub fn item_height(mut self, height: i32) -> Self {
        self.list.iter_mut().for_each(|l| l.height = Some(height));
        self
    }
    /// What an empty list says.
    pub fn empty_message(mut self, message: &str) -> Self {
        self.list.iter_mut().for_each(|l| l.empty = message.into());
        self
    }
    /// Add a button under the card, after those before it.
    pub fn button(mut self, key: &str, label: &str, enabled: bool) -> Self {
        self.buttons.push(Row::button(key, "", label).enabled(enabled));
        self
    }
    /// A quiet explanation under the card and its buttons.
    pub fn note(mut self, note: &str) -> Self {
        self.note = note.into();
        self
    }
    /// Draw no card behind the rows, as for a page's title.
    pub fn bare(mut self) -> Self {
        self.bare = true;
        self
    }
    fn all(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().chain(&self.buttons)
    }
    fn all_mut(&mut self) -> impl Iterator<Item = &mut Row> {
        self.rows.iter_mut().chain(&mut self.buttons)
    }
    /// The place of list row `i` in the content.
    fn item_rect(&self, i: usize) -> Rect {
        group::row_rect(&self.card, &self.heights, i)
    }
}

/// Content for the app to draw: a custom row, or row `item` of the list `key`.
#[derive(Clone, Copy, Debug)]
pub struct Part<'a> {
    pub key: &'a str,
    pub item: Option<usize>,
    pub rect: Rect,
    /// The row is the list's selected one, drawn on its highlight.
    pub selected: bool,
}

/// The quiet ink on a selected row, where the look's secondary text would fade into the
/// highlight.
pub fn selected_quiet(theme: &Theme) -> Color {
    mix(theme.text_primary, theme.selected_focus, 40)
}

pub struct Form {
    rect: Rect,
    /// What an open choice's menu stays inside, where it is not the form.
    window: Option<Rect>,
    view: ScrollView,
    sections: Vec<Section>,
    plain: bool,
    height: i32,
    /// The key of the stop with the keyboard.
    focus: Option<String>,
    /// Whether a focus ring shows on it: once a key has moved the focus, or a dialog opened there.
    ring: bool,
    enabled: bool,
    redraw: bool,
    /// The last pointer input, for rows that scroll under a still pointer.
    pointer: Option<InputState>,
    theme: Theme,
}

impl Form {
    pub fn new(rect: Rect) -> Self {
        Self {
            rect, window: None, view: ScrollView::new(rect), sections: Vec::new(), plain: false, height: 0, focus: None,
            ring: false, enabled: true, redraw: false, pointer: None, theme: *Theme::active(),
        }
    }
    /// Draw no cards, and line the controls up in a column right of the labels, as in a dialog.
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }
    pub fn set_rect(&mut self, rect: Rect) {
        self.rect = rect;
        self.layout();
    }
    /// The part of the window a choice's menu may cover: the form's own unless set.
    pub fn set_window(&mut self, window: Rect) {
        self.window = Some(window);
        self.place();
    }
    /// The look to lay out for, or the active one again after a change of font.
    pub fn set_theme(&mut self, theme: &Theme) {
        self.theme = *theme;
        self.layout();
    }
    /// While a form is disabled it keeps its focus and takes no input.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.apply_focus();
    }
    /// Whether the last call that took input changed the drawing.
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    /// Show these sections. A row whose key was shown before goes on from where it was.
    pub fn set_sections(&mut self, sections: Vec<Section>) {
        let mut old: Vec<Row> = Vec::new();
        let mut hovers: Vec<(String, Option<usize>)> = Vec::new();
        for section in core::mem::replace(&mut self.sections, sections) {
            old.extend(section.rows);
            old.extend(section.buttons);
            hovers.extend(section.list.map(|list| (list.key, list.hover)));
        }
        for section in &mut self.sections {
            for row in section.all_mut() {
                let Some(i) = old.iter().position(|o| o.key == row.key) else { continue };
                let control = core::mem::replace(&mut row.control, Control::Value);
                row.control = control.after(old.swap_remove(i).control);
            }
            if let Some(list) = &mut section.list {
                let hover = hovers.iter().find(|(key, _)| *key == list.key).and_then(|(_, hover)| *hover);
                list.hover = hover.filter(|&i| i < list.items.len());
            }
        }
        if self.focus.as_ref().is_some_and(|key| !self.stops().contains(&key.as_str())) {
            self.focus = None;
        }
        self.layout();
        self.apply_focus();
    }

    // ---- Rows ----

    fn rows(&self) -> impl Iterator<Item = &Row> {
        self.sections.iter().flat_map(Section::all)
    }
    fn rows_mut(&mut self) -> impl Iterator<Item = &mut Row> {
        self.sections.iter_mut().flat_map(Section::all_mut)
    }
    fn field(&self, key: &str) -> Option<&TextField> {
        self.rows().find(|row| row.key == key).and_then(|row| match &row.control {
            Control::Field(field) => Some(field),
            _ => None,
        })
    }
    /// The text in field `key`; a secret's is empty here.
    pub fn text(&self, key: &str) -> &str {
        self.field(key).map_or("", TextField::text)
    }
    /// The bytes in field `key`, borrowed; a secret's are in its wiped buffer. A choice's are
    /// the option it shows.
    pub fn bytes(&self, key: &str) -> &[u8] {
        self.rows().find(|row| row.key == key).map_or(&[], |row| match &row.control {
            Control::Field(f) => f.secret_bytes().unwrap_or(f.text().as_bytes()),
            Control::Choice(c) => c.text().as_bytes(),
            _ => &[],
        })
    }
    /// How many characters are in field `key`.
    pub fn chars(&self, key: &str) -> usize {
        self.field(key).map_or(0, TextField::len)
    }
    /// Whether switch or check box `key` is on.
    pub fn is_on(&self, key: &str) -> bool {
        self.rows().find(|row| row.key == key).is_some_and(|row| match &row.control {
            Control::Switch(switch) => switch.on,
            Control::Check(check) => check.checked,
            _ => false,
        })
    }
    /// The keys of the password fields, first to last.
    pub fn secrets(&self) -> impl Iterator<Item = &str> {
        self.rows().filter(|r| matches!(&r.control, Control::Field(f) if f.secret_bytes().is_some())).map(|r| r.key.as_str())
    }
    /// Wipe the password fields.
    pub fn clear_secrets(&mut self) {
        for row in self.rows_mut() {
            if let Control::Field(field) = &mut row.control {
                if field.secret_bytes().is_some() {
                    field.clear();
                }
            }
        }
    }

    // ---- Focus ----

    /// The stops Tab visits, in the order they are drawn.
    pub fn stops(&self) -> Vec<&str> {
        let mut stops = Vec::new();
        for section in &self.sections {
            stops.extend(section.list.iter().filter(|l| !l.items.is_empty()).map(|l| l.key.as_str()));
            stops.extend(section.all().filter(|row| row.stops()).map(|row| row.key.as_str()));
        }
        stops
    }
    /// The stop that has the keyboard.
    pub fn focused(&self) -> Option<&str> {
        self.focus.as_deref()
    }
    /// Give the keyboard to stop `key` and bring it into view, or take the keyboard away.
    pub fn focus(&mut self, key: Option<&str>) {
        self.focus = key.filter(|key| self.stops().contains(key)).map(Into::into);
        self.apply_focus();
        self.reveal();
    }
    /// Give the keyboard to the first stop, and show that it has it: no press or key of the
    /// person's put it there.
    pub fn focus_first(&mut self) {
        self.ring = true;
        let first = self.stops().first().map(|key| String::from(*key));
        self.focus(first.as_deref());
    }
    /// Move the keyboard to the next stop, or the one before; from no stop, to the first or
    /// the last. False past either end, where the form gives the keyboard up.
    pub fn step(&mut self, forward: bool) -> bool {
        let stops = self.stops();
        let at = self.focused().and_then(|key| stops.iter().position(|s| *s == key));
        let to = match (at, forward) {
            (Some(i), true) => i + 1,
            (Some(i), false) => i.wrapping_sub(1),
            (None, true) => 0,
            (None, false) => stops.len().wrapping_sub(1),
        };
        let key = stops.get(to).map(|s| String::from(*s));
        self.ring = true;
        self.focus(key.as_deref());
        self.redraw = true;
        key.is_some()
    }
    fn apply_focus(&mut self) {
        let (focus, ring, enabled) = (self.focus.clone(), self.ring, self.enabled);
        for row in self.rows_mut() {
            let on = focus.as_ref() == Some(&row.key);
            // A field shows its caret however it was reached; the others show a key's focus.
            let shows = on && (ring || matches!(row.control, Control::Field(_)));
            let enabled = enabled && row.enabled;
            row.set_state(enabled, shows);
        }
    }
    /// Scroll to the stop with the keyboard. The first stop brings what is above it into view,
    /// and the last what is below it.
    fn reveal(&mut self) {
        let Some(key) = self.focused() else { return };
        let stops = self.stops();
        let (first, last) = (stops.first() == Some(&key), stops.last() == Some(&key));
        let mut part = NOWHERE;
        for section in &self.sections {
            if let Some(list) = section.list.as_ref().filter(|l| l.key == key) {
                part = section.item_rect(list.selected.unwrap_or(0));
            }
            if let Some(row) = section.all().find(|row| row.key == key) {
                part = row.rect;
            }
            // A section's first row comes into view with its caption.
            if part.h > 0 {
                if part.y == section.card.y {
                    part = Rect::new(part.x, section.top, part.w, part.bottom() - section.top);
                }
                break;
            }
        }
        let room = self.theme.space.m;
        let view = self.view.view().h;
        let mut top = part.y - room;
        let mut bottom = part.bottom() + room;
        if first && bottom <= view {
            top = 0;
        }
        if last && self.height - top <= view {
            bottom = self.height;
        }
        self.view.reveal(Rect::new(0, top, 0, bottom - top));
        self.place();
    }

    // ---- Layout ----

    /// The space left of the rows, right of them (where the scroll bar goes), and above them.
    fn margins(&self) -> (i32, i32, i32) {
        let sp = self.theme.space;
        if self.plain { (sp.s, sp.xl, sp.s) } else { (sp.xxl, sp.xxl, sp.xl) }
    }
    /// The form's whole height, scrolled or not.
    pub fn content_height(&self) -> i32 {
        self.height
    }
    /// The labels' column in a plain form.
    fn label_column(&self) -> i32 {
        let theme = &self.theme;
        let widest = self.rows().filter(|r| r.has_label()).map(|r| text::text_width(r.label.as_bytes(), theme)).max();
        widest.map_or(0, |w| w + theme.space.l)
    }
    /// The width of a plain form that shows its labels whole beside fields of the look's width.
    pub fn preferred_width(&self) -> i32 {
        let (left, right, _) = self.margins();
        self.label_column() + self.theme.field_width + left + right
    }

    fn layout(&mut self) {
        let theme = self.theme;
        let (g, sp) = (theme.group, theme.space);
        let (left, right, top) = self.margins();
        let room = (self.rect.w - left - right).max(0);
        let (w, column) = if self.plain { (room, self.label_column().min(room / 2)) } else { (room.min(WIDEST), 0) };
        let x = left + (room - w) / 2;
        let small_h = text::line_height_at(theme.text.small, &theme);
        let row_h = g.row_height.max(text::line_height_at(theme.text.body, &theme) + 2 * sp.s);
        // A row whose control has an edge of its own keeps it clear of the next row's.
        let boxed_h = row_h.max(theme.control_height + 2 * (sp.s + sp.xs));
        let plain = self.plain;
        let inset = if plain { 0 } else { g.pad };
        let mut y = top;
        for (i, section) in self.sections.iter_mut().enumerate() {
            if i > 0 {
                y += if plain { sp.m + sp.xs } else if section.caption.is_empty() { g.gap } else { g.gap + sp.s };
            }
            section.top = y;
            section.caption_at = NOWHERE;
            if !section.caption.is_empty() {
                section.caption_at = Rect::new(x + inset, y, (w - 2 * inset).max(0), small_h);
                y += small_h + sp.s;
            }
            let card_top = y;
            section.heights.clear();
            let between = if plain { sp.m + sp.xs } else { 0 };
            let rows = section.rows.len();
            for (n, row) in section.rows.iter_mut().enumerate() {
                row.set_theme(&theme);
                let h = match row.control { Control::Custom(h) => h, _ if plain => theme.control_height,
                    Control::Button(_) | Control::Field(_) | Control::Stepper(_) | Control::Choice(_) => boxed_h, _ => row_h };
                row.rect = Rect::new(x, y, w, h);
                let pad = if plain || section.bare { 0 } else { g.pad };
                let inner = Rect::new(x + pad, y, (w - 2 * pad).max(0), h);
                let (cw, ch) = row.control_size(inner.w, &theme);
                row.at = if plain {
                    let from = inner.x + if row.label.is_empty() { 0 } else { column };
                    let fills = matches!(row.control, Control::Field(_) | Control::Check(_));
                    let most = (inner.right() - from).max(0);
                    Rect::new(from, y + (h - ch) / 2, if fills { most } else { cw.min(most) }, ch)
                } else {
                    Rect::new(inner.right() - cw, y + (h - ch) / 2, cw, ch)
                };
                section.heights.push(h);
                y += h + if n + 1 < rows { between } else { 0 };
            }
            if let Some(list) = &section.list {
                let h = list.height.unwrap_or(row_h);
                section.heights = alloc::vec![h; list.items.len().max(1)];
                y += section.heights.iter().sum::<i32>();
            }
            section.card = Rect::new(x, card_top, w, y - card_top);
            if !section.buttons.is_empty() {
                y += if y > card_top { sp.m } else { 0 };
                let mut bx = x;
                for button in &mut section.buttons {
                    let (bw, bh) = button.control_size(w * 5 / 3, &theme);
                    if bx > x && bx + bw > x + w {
                        bx = x;
                        y += bh + sp.m;
                    }
                    button.at = Rect::new(bx, y, bw, bh);
                    button.rect = button.at;
                    bx += bw + sp.m;
                }
                y += theme.control_height;
            }
            section.note_lines.clear();
            if !section.note.is_empty() {
                y += sp.m - sp.xs;
                let width = (w - 2 * inset).max(0);
                for line in text::wrap(&section.note, width, theme.text.small, &theme) {
                    section.note_lines.push((line, Rect::new(x + inset, y, width, small_h)));
                    y += small_h;
                }
            }
        }
        self.height = y + top;
        self.view.set_rect(self.rect);
        self.view.set_content(0, self.height);
        self.place();
        crate::layout::layout_changed();
    }
    /// Give the controls their places in the window, after the layout or the scroll changed.
    fn place(&mut self) {
        let (view, window) = (self.view, self.window.unwrap_or(self.rect));
        for row in self.rows_mut() {
            row.place(view.place(row.at), window);
        }
    }
    /// The label's and the value's boxes on a row, in the window.
    fn text_boxes(&self, section: &Section, row: &Row) -> (Rect, Rect) {
        let theme = &self.theme;
        let r = self.view.place(row.rect);
        let at = self.view.place(row.at);
        let pad = if self.plain || section.bare { 0 } else { theme.group.pad };
        if self.plain {
            return (Rect::new(r.x, r.y, (at.x - r.x - theme.space.m).max(0), r.h), NOWHERE);
        }
        let x = r.x + pad;
        let end = if row.at.w > 0 { at.x - theme.space.l } else { r.right() - pad };
        let room = (end - x).max(0);
        let want = text::text_width(row.label.as_bytes(), theme) + 1;
        if row.value.is_empty() {
            return (Rect::new(x, r.y, room, r.h), NOWHERE);
        }
        // A long value is shortened before its label is; the label keeps half at least.
        let label = want.min((room / 2).max(room - theme.space.xl - text::text_width(row.value.as_bytes(), theme) - 1));
        let from = x + label + theme.space.xl;
        (Rect::new(x, r.y, label, r.h), Rect::new(from, r.y, (end - from).max(0), r.h))
    }

    // ---- Input ----

    /// Whether a choice's menu is open. The app then sends the form its pointer and keys first.
    pub fn holds_pointer(&self) -> bool {
        self.rows().any(|row| matches!(&row.control, Control::Choice(c) if c.is_open()))
    }
    /// The rows moved under a still pointer: mark what is under it now. With the button held, the
    /// next move does.
    fn follow_pointer(&mut self) {
        if let Some(at) = self.pointer.filter(|at| !at.mouse_down) {
            self.update(&InputState { mouse_pressed: false, mouse_released: false, ..at });
            self.redraw = true;
        }
    }
    /// The key of the list row the pointer is on.
    fn item_at(&self, x: i32, y: i32) -> Option<(&str, usize)> {
        if !self.view.view().contains(x, y) {
            return None;
        }
        self.sections.iter().find_map(|section| {
            let list = section.list.as_ref()?;
            let i = (0..list.items.len()).find(|&i| self.view.place(section.item_rect(i)).contains(x, y))?;
            Some((list.key.as_str(), i))
        })
    }

    /// The pointer. A press on a control or a list gives it the keyboard.
    pub fn update(&mut self, input: &InputState) -> FormEvent {
        self.redraw = false;
        self.pointer = Some(*input);
        if !self.enabled {
            return FormEvent::None;
        }
        let open = |row: &&mut Row| matches!(&row.control, Control::Choice(c) if c.is_open());
        let menu = self.rows_mut().find(open).map(|row| row.update(input));
        if let Some((event, redraw)) = menu {
            self.redraw = redraw;
            return event;
        }
        let before = self.view.offset();
        let took = self.view.update(input);
        self.redraw = self.view.last_update_redraw();
        if self.view.offset() != before {
            self.place();
        }
        let (x, y) = (input.mouse_x, input.mouse_y);
        let inside = !took && self.view.view().contains(x, y);
        // What is scrolled out of view is not under the pointer.
        let mut outside = *input;
        (outside.mouse_x, outside.mouse_y) = (i32::MIN / 2, i32::MIN / 2);

        let mut event = FormEvent::None;
        let mut pressed = None;
        let mut redraw = false;
        for row in self.rows_mut().filter(|row| row.stops()) {
            // A drag that began in a field goes on selecting past the view's edge.
            let field = matches!(row.control, Control::Field(_));
            let seen = if inside || (field && !input.mouse_pressed) { input } else { &outside };
            let (answer, looks) = row.update(seen);
            redraw |= looks;
            if answer != FormEvent::None {
                event = answer;
            }
            if input.mouse_pressed && inside && row.hit(x, y) {
                pressed = Some(row.key.clone());
            }
        }
        let on = if inside { self.item_at(x, y).map(|(key, i)| (String::from(key), i)) } else { None };
        // A button held from elsewhere passes over without marking rows.
        let hover = on.clone().filter(|_| !input.mouse_down);
        for list in self.sections.iter_mut().filter_map(|s| s.list.as_mut()) {
            let now = hover.as_ref().filter(|(key, _)| *key == list.key).map(|(_, i)| *i);
            redraw |= now != list.hover;
            list.hover = now;
            if let Some((_, i)) = on.as_ref().filter(|(key, _)| input.mouse_pressed && *key == list.key) {
                pressed = Some(list.key.clone());
                redraw = true;
                if list.selected != Some(*i) {
                    list.selected = Some(*i);
                    event = FormEvent::Selected(list.key.clone(), *i);
                }
            }
        }
        if input.mouse_pressed {
            if let Some(key) = pressed {
                self.focus = Some(key);
                self.ring = false;
                redraw = true;
            }
            self.apply_focus();
        }
        self.redraw |= redraw;
        event
    }

    /// A key. Tab and Shift Tab go round the stops: an app with more stops calls `step`, and a
    /// form that gave the keyboard up takes Tab as its first stop. The keys that a stop does
    /// not take scroll the form.
    pub fn key(&mut self, input: &KeyInput<'_>) -> FormEvent {
        self.redraw = false;
        if !self.enabled {
            return FormEvent::None;
        }
        let open = self.holds_pointer();
        if !open && input.key == Key::Tab && !input.primary() && !input.alt {
            if !self.step(!input.shift) {
                self.step(!input.shift);
            }
            return FormEvent::None;
        }
        let focus = self.focus.clone();
        let mut takes_arrows = false;
        let answer = self.rows_mut().find(|row| Some(&row.key) == focus.as_ref()).map(|row| {
            takes_arrows = matches!(row.control, Control::Stepper(_) | Control::Choice(_) | Control::Field(_));
            row.set_state(true, true);
            row.key(input)
        });
        if let Some((event, redraw)) = answer {
            self.apply_focus();
            self.redraw = redraw;
            if open || event != FormEvent::None {
                return event;
            }
        } else if let Some(event) = self.list_key(input) {
            return event;
        }
        let scrolls = matches!(input.key, Key::PageUp | Key::PageDown)
            || !takes_arrows && matches!(input.key, Key::Up | Key::Down | Key::Home | Key::End);
        if scrolls && self.view.key(input) {
            self.redraw = true;
            self.place();
        }
        FormEvent::None
    }
    /// The focused list's keys, if one has the keyboard and `input` is one of them.
    fn list_key(&mut self, input: &KeyInput<'_>) -> Option<FormEvent> {
        let focus = self.focus.as_ref()?;
        let list = self.sections.iter_mut().filter_map(|s| s.list.as_mut()).find(|l| l.key == *focus)?;
        let last = list.items.len().checked_sub(1)?;
        if input.primary() || input.alt {
            return None;
        }
        let to = match (input.key, list.selected) {
            (Key::Home, _) | (Key::Down, None) => 0,
            (Key::End, _) | (Key::Up, None) => last,
            (Key::Down, Some(i)) => (i + 1).min(last),
            (Key::Up, Some(i)) => i.saturating_sub(1),
            _ => return None,
        };
        let moved = list.selected != Some(to);
        list.selected = Some(to);
        let event = if moved { FormEvent::Selected(list.key.clone(), to) } else { FormEvent::None };
        self.redraw = moved;
        self.reveal();
        Some(event)
    }
    /// The wheel: `dy` steps up. Returns whether the drawing changed.
    pub fn wheel(&mut self, dx: i32, dy: i32) -> bool {
        for row in self.rows_mut() {
            if let Control::Choice(choice) = &mut row.control {
                if choice.is_open() {
                    choice.wheel(dy);
                    return true;
                }
            }
        }
        let moved = self.view.wheel(dx, dy);
        if moved {
            self.place();
            self.follow_pointer();
        }
        moved
    }
    /// While the scroll bar's track is held, how many milliseconds later to call `tick`; each
    /// wait is given once.
    pub fn wake(&mut self) -> Option<u64> {
        self.view.wake()
    }
    /// Scroll on toward a press held on the track. Returns whether the form moved.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        let moved = self.view.tick(now_ms);
        if moved {
            self.place();
            self.follow_pointer();
        }
        moved
    }
    /// Close an open menu, and forget a press that is held, so its release is ignored:
    /// for a window that lost the keyboard, or rows about to stand for something else.
    pub fn cancel_press(&mut self) {
        for row in self.rows_mut() {
            row.set_state(false, false);
        }
        self.apply_focus();
    }

    // ---- Drawing ----

    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        self.draw_with(fb, theme, |_, _| false);
    }
    /// Draw the form, with `content` drawing the custom rows and, where it returns true, a
    /// list's rows.
    pub fn draw_with(&self, fb: &mut FrameBuf, theme: &Theme, mut content: impl FnMut(&mut FrameBuf, Part<'_>) -> bool) {
        let view = self.view.view();
        let shows = |r: &Rect| r.bottom() > view.y && r.y < view.bottom();
        self.view.draw_with(fb, theme, |fb| {
            for section in &self.sections {
                let caption = self.view.place(section.caption_at);
                if shows(&caption) {
                    text::draw_in(fb, &section.caption, &caption, Align::Left, theme.text.small, theme.text_secondary, theme);
                }
                let card = self.view.place(section.card);
                if !self.plain && !section.bare && card.h > 0 && shows(&card) {
                    group::draw_group(fb, &card, theme);
                    group::draw_rules(fb, &card, &section.heights, theme);
                }
                if let Some(list) = &section.list {
                    self.draw_list(fb, section, list, theme, &mut content);
                }
                for row in &section.rows {
                    let r = self.view.place(row.rect);
                    if !shows(&r) {
                        continue;
                    }
                    if let Control::Custom(_) = row.control {
                        content(fb, Part { key: &row.key, item: None, rect: r, selected: false });
                        continue;
                    }
                    let (label, value) = self.text_boxes(section, row);
                    let ink = if self.enabled && row.enabled { theme.text_primary } else { theme.text_secondary };
                    if row.has_label() {
                        text::draw_in(fb, &row.label, &label, Align::Left, theme.text.body, ink, theme);
                    }
                    text::draw_in(fb, &row.value, &value, Align::Right, theme.text.body, theme.text_secondary, theme);
                    row.draw_control(fb, theme);
                }
                section.buttons.iter().for_each(|b| b.draw_control(fb, theme));
                for (line, at) in &section.note_lines {
                    let at = self.view.place(*at);
                    text::draw_in(fb, line, &at, Align::Left, theme.text.small, theme.text_secondary, theme);
                }
            }
        });
        for row in self.rows() {
            if let Control::Choice(choice) = &row.control {
                choice.draw_menu(fb, theme);
            }
        }
    }
    fn draw_list(&self, fb: &mut FrameBuf, section: &Section, list: &Items, theme: &Theme,
        content: &mut impl FnMut(&mut FrameBuf, Part<'_>) -> bool) {
        let (g, sp) = (theme.group, theme.space);
        let view = self.view.view();
        let inner = |r: Rect| Rect::new(r.x + g.pad, r.y, (r.w - 2 * g.pad).max(0), r.h);
        if list.items.is_empty() {
            let r = inner(self.view.place(section.card));
            text::draw_in(fb, &list.empty, &r, Align::Left, theme.text.body, theme.text_secondary, theme);
        }
        let focused = self.focus.as_ref() == Some(&list.key) && self.enabled;
        for (i, item) in list.items.iter().enumerate() {
            let r = self.view.place(section.item_rect(i));
            if r.bottom() <= view.y || r.y >= view.bottom() {
                continue;
            }
            // The highlight stands inside the card's hairline and the rules.
            let band = Rect::new(r.x + sp.s, r.y + sp.s, r.w - 2 * sp.s, r.h - 2 * sp.s + theme.border_width);
            if list.selected == Some(i) {
                let fill = if focused { theme.selected_focus } else { theme.selected_soft };
                super::rows::fill_round(fb, band, theme.radius, fill);
            } else if list.hover == Some(i) {
                super::rows::fill_round(fb, band, theme.radius, mix(g.back, theme.text_primary, 14));
            }
            if content(fb, Part { key: &list.key, item: Some(i), rect: r, selected: list.selected == Some(i) }) {
                continue;
            }
            let r = inner(r);
            let name_w = text::text_width(item.name.as_bytes(), theme).min(r.w);
            let quiet = if list.selected == Some(i) { selected_quiet(theme) } else { theme.text_secondary };
            text::draw_in(fb, &item.name, &r, Align::Left, theme.text.body, theme.text_primary, theme);
            let detail = Rect::new(r.x + name_w + sp.xl, r.y, (r.w - name_w - sp.xl).max(0), r.h);
            text::draw_in(fb, &item.detail, &detail, Align::Right, theme.text.body, quiet, theme);
        }
    }

    /// The form under `key`, with what shows of it: `<key>/<row's key>` for each row and stop.
    pub fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut root = super::node(key, parent, Role::Canvas, "", self.rect, clip);
        super::flag(&mut root, Flag::Enabled, self.enabled);
        root.value = serde_json::json!({ "focus": self.focus, "height": self.height, "offset": self.view.offset().1 });
        let mut nodes = alloc::vec![root];
        let (window, clip) = (clip, self.view.view().intersection(clip));
        let text = |key: String, role, name: &str, at: Rect| super::node(&key, Some(&nodes[0].key), role, name, at, clip);
        let mut parts = Vec::new();
        for (i, section) in self.sections.iter().enumerate() {
            if !section.caption.is_empty() {
                parts.push(text(format!("{key}/caption{i}"), Role::Label, &section.caption, self.view.place(section.caption_at)));
            }
            if let Some(list) = &section.list {
                let at = format!("{key}/{}", list.key);
                let mut n = text(at.clone(), Role::List, &list.name, self.view.place(section.card));
                n.value = serde_json::json!({ "count": list.items.len(), "selected": list.selected.and_then(|i| list.items.get(i)).map(|i| i.key.as_str()) });
                super::flag(&mut n, Flag::Focused, self.focus.as_ref() == Some(&list.key));
                parts.push(n);
                for (i, item) in list.items.iter().enumerate() {
                    let mut n = text(format!("{at}/{}", item.key), Role::Listitem, &item.name, self.view.place(section.item_rect(i)));
                    n.parent = Some(at.clone());
                    if !item.detail.is_empty() {
                        n.value = item.detail.as_str().into();
                    }
                    super::flag(&mut n, Flag::Selected, list.selected == Some(i));
                    super::flag(&mut n, Flag::Hovered, list.hover == Some(i));
                    parts.push(n);
                }
            }
            for row in section.all() {
                let at = format!("{key}/{}", row.key);
                if matches!(row.control, Control::Value | Control::Button(_)) && !row.label.is_empty() {
                    // A button has its own name, so its row's label is a node beside it.
                    let name = if matches!(row.control, Control::Value) { at.clone() } else { format!("{at}/label") };
                    let mut n = text(name, Role::Text, &row.label, self.view.place(row.rect));
                    n.value = row.value.as_str().into();
                    parts.push(n);
                }
                let mut control = row.control_nodes(&at, key, clip, theme);
                if let Some(n) = control.first_mut() {
                    // The focus is reported before a key has made it show.
                    super::flag(n, Flag::Focused, self.focus.as_ref() == Some(&row.key));
                    if matches!(row.control, Control::Stepper(_)) && !row.value.is_empty() {
                        n.value = row.value.as_str().into();
                    }
                }
                parts.append(&mut control);
                if let Control::Choice(choice) = &row.control {
                    // Its menu may reach past the form.
                    parts.extend(choice.menu_nodes(&at, window, theme));
                }
            }
            if let Some((_, first)) = section.note_lines.first() {
                let at = Rect::new(first.x, first.y, first.w, first.h * section.note_lines.len() as i32);
                parts.push(text(format!("{key}/note{i}"), Role::Text, &section.note, self.view.place(at)));
            }
        }
        parts.retain(|n| n.flags.contains(&Flag::Visible));
        nodes.append(&mut parts);
        nodes.extend(self.view.bar_nodes(key, window, theme));
        nodes
    }
}
