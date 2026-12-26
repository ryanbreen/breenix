//! A modal dialog (ruling DEV-650): a bold title, a line of explanation, optional text fields,
//! and a row of buttons, on a floating panel centred over its window, which it dims. While a
//! dialog is open its app routes the keyboard and the pointer to it alone, so the window behind
//! takes no input.
//!
//! Buttons sit at the right in the order they are added, Cancel to the left of the default.
//! The default is drawn in the accent and a destructive button in red; `Kind` keeps the two
//! apart, so a destructive button cannot be the default. Return presses the default, Escape the Cancel button, Tab and Shift
//! Tab move the focus through the fields and buttons, Space presses the focused button, and a
//! button may carry a Command shortcut (Don't Save's is Command D).
//!
//! A dialog that asks for more than a line or two hosts a `Form` (`Dialog::with_form`), whose
//! rows Tab goes through before the buttons, and which scrolls when the window is too short, so
//! the buttons stay in sight. The app reads the form when the dialog is answered.
//!
//! The layout rule (ruling DEV-657(5)): a dialog or card is as tall as its content, stands in
//! the middle of its window or the screen, and has one accent button, at the bottom right or
//! the full width. `Dialog` follows it. A card with content of its own, such as the login
//! screen's, stacks its rows in a `Column` and draws with `draw_panel` and `draw_button`.

use alloc::{format, string::String, vec::Vec};
use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, Key, KeyInput};
use crate::rect::Rect;
use crate::shortcut::Shortcut;
use crate::text;
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};
pub use crate::widget::button::{draw_button, ButtonState, Kind};
use crate::widget::{self, button::Button, form::Form, text_field::TextField, Widget};

/// The answer a dialog gives: the id of the button pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogEvent {
    None,
    Chose(u32),
}

/// The answers of the unsaved-changes dialog (`Dialog::unsaved_changes`).
pub mod unsaved {
    pub const DONT_SAVE: u32 = 0;
    pub const CANCEL: u32 = 1;
    pub const SAVE: u32 = 2;
}

/// The answers of the replace question (`Dialog::replace_existing`).
pub mod replace {
    pub const REPLACE: u32 = 0;
    pub const CANCEL: u32 = 1;
    pub const KEEP_BOTH: u32 = 2;
}

struct Choice {
    id: u32,
    button: Button,
    /// A letter that, with Command (or Control), presses this button.
    key: Shortcut,
}

struct Field {
    label: String,
    field: TextField,
    /// Where its label is drawn.
    label_y: i32,
}

/// The dialog's sizes in logical units, from the look.
struct Metrics {
    title: f32,
    body: f32,
    small: f32,
    title_line: i32,
    body_line: i32,
    small_line: i32,
}

impl Metrics {
    fn of(theme: &Theme) -> Self {
        let t = theme.text;
        Self {
            title: t.heading,
            body: t.body,
            small: t.small,
            title_line: text::line_height_at(t.heading, theme),
            body_line: text::line_height_at(t.body, theme),
            small_line: text::line_height_at(t.small, theme),
        }
    }
}

pub struct Dialog {
    title: String,
    message: String,
    error: Option<String>,
    /// What the app does with the last answer, while it does it (`set_busy`).
    busy: Option<String>,
    fields: Vec<Field>,
    form: Option<Form>,
    choices: Vec<Choice>,
    /// Fields first, then the form as one, then buttons, in the order they are added.
    focus: usize,
    window: Rect,
    panel: Rect,
    title_lines: Vec<(String, i32)>,
    message_lines: Vec<(String, i32)>,
    error_lines: Vec<(String, i32)>,
    theme: Theme,
    redraw: bool,
    /// Whether the focus ring shows: once Tab has moved the focus, as a keyboard user expects.
    ring: bool,
}

/// A `w` by `h` panel in the middle of `parent`; one taller than `parent` starts at its top.
pub fn centered(parent: Rect, w: i32, h: i32) -> Rect {
    Rect::new(parent.x + (parent.w - w) / 2, parent.y + ((parent.h - h) / 2).max(0), w, h)
}

/// A card's rows from the top down. The card ends one padding below its last row, so it is as
/// tall as its content whatever the screen's height.
pub struct Column {
    width: i32,
    pad: i32,
    /// Where the next row starts, below the card's top.
    y: i32,
    gap: i32,
    rows: Vec<(i32, i32)>,
}

impl Column {
    /// A card `width` wide with `pad` between its sides and its rows.
    pub fn new(width: i32, pad: i32) -> Self {
        Self { width, pad, y: pad, gap: 0, rows: Vec::new() }
    }

    /// Leave `space` above the next row. After the last row it is dropped.
    pub fn gap(&mut self, space: i32) {
        self.gap += space;
    }

    /// Add a row `height` tall and return its index in what `place` returns.
    pub fn row(&mut self, height: i32) -> usize {
        self.y += core::mem::take(&mut self.gap);
        self.rows.push((self.y, height));
        self.y += height;
        self.rows.len() - 1
    }

    /// The card in the middle of `parent`, and its rows there.
    pub fn place(self, parent: Rect) -> (Rect, Vec<Rect>) {
        let panel = centered(parent, self.width, self.y + self.pad);
        let rows = self.rows.iter()
            .map(|&(y, h)| Rect::new(panel.x + self.pad, panel.y + y, panel.w - 2 * self.pad, h)).collect();
        (panel, rows)
    }
}

impl Dialog {
    /// A dialog asking `title`, explained by `message` (which may be empty).
    pub fn new(title: &str, message: &str) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            error: None,
            busy: None,
            fields: Vec::new(),
            form: None,
            choices: Vec::new(),
            focus: 0,
            window: Rect::new(0, 0, 0, 0),
            panel: Rect::new(0, 0, 0, 0),
            title_lines: Vec::new(),
            message_lines: Vec::new(),
            error_lines: Vec::new(),
            theme: *Theme::active(),
            redraw: true,
            ring: false,
        }
    }

    /// The question an app asks before it closes, replaces, or quits over unsaved work:
    /// `Save changes to "name"?`, or `Save this <thing>?` when the work has no name yet, with
    /// Don't Save (Command D), Cancel, and Save, whose ids are in `unsaved`.
    pub fn unsaved_changes(name: Option<&str>, thing: &str) -> Self {
        let title = match name {
            Some(name) => format!("Save changes to \u{201c}{name}\u{201d}?"),
            None => format!("Save this {thing}?"),
        };
        Self::new(&title, "Your changes will be lost if you don\u{2019}t save them.")
            .button(unsaved::DONT_SAVE, "Don\u{2019}t Save", Kind::Destructive)
            .shortcut(unsaved::DONT_SAVE, b'd')
            .button(unsaved::CANCEL, "Cancel", Kind::Cancel)
            .button(unsaved::SAVE, "Save", Kind::Default)
    }

    /// The question a save asks before it writes over the file `name`: Replace, which is
    /// destructive, Cancel, and Keep Both, the default, which saves under the next free name.
    /// Return and Escape both leave the file there alone. The ids are in `replace`.
    pub fn replace_existing(name: &str) -> Self {
        Self::new(
            &format!("\u{201c}{name}\u{201d} already exists. Do you want to replace it?"),
            "Keep Both leaves it as it is and saves yours under a new name.",
        )
        .button(replace::REPLACE, "Replace", Kind::Destructive)
        .button(replace::CANCEL, "Cancel", Kind::Cancel)
        .button(replace::KEEP_BOTH, "Keep Both", Kind::Default)
    }

    /// Say `message` below the question instead.
    pub fn message(mut self, message: &str) -> Self {
        self.message = message.into();
        self
    }

    /// Add a button to the right of those before it. A second default demotes the first to a
    /// plain button.
    pub fn button(mut self, id: u32, label: &str, kind: Kind) -> Self {
        if kind == Kind::Default {
            for c in self.choices.iter_mut().filter(|c| c.button.is(Kind::Default)) {
                c.button.set_kind(Kind::Plain);
            }
        }
        self.choices.push(Choice { id, button: Button::new(Rect::new(0, 0, 0, 0), label).kind(kind), key: Shortcut::NONE });
        self
    }

    /// Press button `id` with Command (or Control) and the letter `key`.
    pub fn shortcut(mut self, id: u32, key: u8) -> Self {
        if let Some(c) = self.choices.iter_mut().find(|c| c.id == id) {
            c.key = Shortcut::cmd(key.to_ascii_lowercase());
        }
        self
    }

    /// Add a text field labelled `label`, holding `initial`, of at most `max_chars`.
    pub fn field(mut self, label: &str, initial: &str, max_chars: usize) -> Self {
        // Wide while it takes its text, so it does not scroll; `layout` gives it its place.
        let mut field = TextField::new(Rect::new(0, 0, i32::MAX / 4, 0), max_chars);
        field.set_focused(true);
        field.insert_str(initial);
        field.set_focused(false);
        self.fields.push(Field { label: label.into(), field, label_y: 0 });
        self
    }

    /// Ask with `form`, whose rows stand between the message and the buttons without a card.
    pub fn with_form(mut self, form: Form) -> Self {
        self.form = Some(form.plain());
        self
    }

    /// Measure and place everything with `theme`, centred over `window`, and focus the first
    /// field, or the default button in a dialog without fields.
    pub fn open(mut self, window: Rect, theme: &Theme) -> Self {
        self.theme = *theme;
        for f in &mut self.fields {
            f.field.set_theme(theme);
        }
        let mut in_form = false;
        if let Some(form) = &mut self.form {
            form.set_theme(theme);
            in_form = !form.stops().is_empty();
            if self.fields.is_empty() {
                form.focus_first();
            }
        }
        self.focus = if self.fields.is_empty() && !in_form {
            self.first_choice() + self.choices.iter().position(|c| c.button.is(Kind::Default)).unwrap_or(0)
        } else {
            0
        };
        self.layout(window);
        self.apply_focus();
        self
    }

    /// Place the panel over `window` again, as when the window is resized.
    pub fn layout(&mut self, window: Rect) {
        let theme = self.theme;
        let (d, sp, m) = (theme.dialog, theme.space, Metrics::of(&theme));
        self.window = window;
        let gap = sp.m;
        let most = (d.width - 2 * d.pad).min(window.w - 2 * (d.pad + sp.xl)).max(0);
        // The buttons share the widest one's width while the row fits the widest panel.
        let mut widths: Vec<i32> = self.choices.iter().map(|c| c.button.preferred_width(&theme)).collect();
        let row = |widths: &[i32]| widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1).max(0);
        let widest = widths.iter().copied().max().unwrap_or(0);
        let even = alloc::vec![widest; widths.len()];
        if row(&even) <= most {
            widths = even;
        }
        let buttons = row(&widths);
        let least = (d.min_width - 2 * d.pad).min(most);
        let wanted = [
            text::text_width_at(self.title.as_bytes(), m.title, &theme) + 1,
            text::text_width_at(self.message.as_bytes(), m.body, &theme),
            buttons,
            if self.fields.is_empty() { 0 } else { theme.field_width },
            self.form.as_ref().map_or(0, |form| form.preferred_width() - sp.s - sp.xl),
        ];
        let mut content = wanted.into_iter().max().unwrap_or(0).clamp(least, most).max(buttons.min(most));
        // A message that wraps is balanced: the narrowest width that keeps its line count, so
        // its last line is not a lone word. The panel narrows with it, down to what else needs.
        let lines = text::wrap(&self.message, content, m.body, &theme);
        let mut measure = content;
        if lines.len() > 1 {
            while measure > least && text::wrap(&self.message, measure - 4, m.body, &theme).len() == lines.len() {
                measure -= 4;
            }
            let longest = text::wrap(&self.message, measure, m.body, &theme).iter()
                .map(|l| text::text_width_at(l.as_bytes(), m.body, &theme)).max().unwrap_or(0);
            content = [wanted[0], wanted[2], wanted[3], wanted[4], longest].into_iter().max().unwrap_or(0).clamp(least, content);
        }
        let x0 = centered(window, content + 2 * d.pad, 0).x + d.pad;

        // Lay out from the panel's top at 0, then move everything down to centre it.
        let mut y = d.pad;
        self.title_lines = text::wrap(&self.title, content, m.title, &theme).into_iter().map(|l| { let at = y; y += m.title_line; (l, at) }).collect();
        if !self.message.is_empty() {
            y += sp.s + sp.xs;
            self.message_lines = text::wrap(&self.message, measure.min(content), m.body, &theme).into_iter().map(|l| { let at = y; y += m.body_line; (l, at) }).collect();
        } else {
            self.message_lines.clear();
        }
        for (i, f) in self.fields.iter_mut().enumerate() {
            y += if i == 0 { sp.l + sp.xs } else { sp.m + sp.xs };
            f.label_y = y;
            y += m.small_line + sp.s;
            f.field.rect = Rect::new(x0, y, content, theme.control_height);
            // The text may be in a new font, or the box narrower: keep the caret in view.
            f.field.set_theme(&theme);
            y += theme.control_height;
        }
        let error = self.error.as_ref().map_or(0, |e| sp.m + m.small_line * text::wrap(e, content, m.small, &theme).len() as i32);
        if let Some(form) = &mut self.form {
            // The form's margins, which hold its focus rings and its scroll bar, lie in the
            // dialog's own. A form with no room for its rows scrolls them.
            y += sp.l - sp.s;
            let below = error + sp.xl + sp.s + d.button_height + d.pad;
            form.set_window(window);
            form.set_rect(Rect::new(x0 - sp.s, y, content + sp.s + sp.xl, 0));
            let (whole, room) = (form.content_height(), window.h - 2 * sp.m - y - below);
            let h = if whole - sp.s <= room { whole } else { whole.min(room.max(2 * theme.control_height)) };
            form.set_rect(Rect::new(x0 - sp.s, y, content + sp.s + sp.xl, h));
            y += if h < whole { h } else { h - sp.s };
        }
        self.error_lines = match &self.error {
            Some(e) => {
                y += sp.m;
                text::wrap(e, content, m.small, &theme).into_iter().map(|l| { let at = y; y += m.small_line; (l, at) }).collect()
            }
            None => Vec::new(),
        };
        y += sp.xl + sp.s;
        let mut x = x0 + content - buttons;
        for (c, w) in self.choices.iter_mut().zip(&widths) {
            c.button.rect = Rect::new(x, y, *w, d.button_height);
            x += w + gap;
        }
        if !self.choices.is_empty() {
            y += d.button_height;
        }
        self.panel = centered(window, content + 2 * d.pad, y + d.pad);
        let top = self.panel.y;
        for line in self.title_lines.iter_mut().chain(&mut self.message_lines).chain(&mut self.error_lines) {
            line.1 += top;
        }
        for f in &mut self.fields {
            f.label_y += top;
            f.field.rect.y += top;
        }
        for c in &mut self.choices {
            c.button.rect.y += top;
        }
        if let Some(form) = &mut self.form {
            let r = form.rect();
            form.set_rect(Rect::new(r.x, r.y + top, r.w, r.h));
        }
        self.redraw = true;
    }

    /// Show why the last answer failed (a save that could not finish), or clear it.
    pub fn set_error(&mut self, error: Option<&str>) {
        self.error = error.map(Into::into);
        self.layout(self.window);
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Say what is being done with the last answer, or that it is done. While a dialog is busy
    /// it takes no input.
    pub fn set_busy(&mut self, busy: Option<&str>) {
        self.busy = busy.map(Into::into);
        let enabled = busy.is_none();
        for f in &mut self.fields {
            f.field.set_enabled(enabled);
        }
        for c in &mut self.choices {
            c.button.set_enabled(enabled);
        }
        if let Some(form) = &mut self.form {
            form.set_enabled(enabled);
        }
        self.redraw = true;
    }

    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    /// The form from `with_form`.
    pub fn form(&self) -> Option<&Form> {
        self.form.as_ref()
    }

    pub fn form_mut(&mut self) -> Option<&mut Form> {
        self.form.as_mut()
    }

    /// Give the keyboard to the form's row `key`, as to the one to put right after an error.
    pub fn focus_row(&mut self, key: &str) {
        if let Some(form) = &mut self.form {
            form.focus(Some(key));
            if form.focused().is_some() {
                self.focus = self.fields.len();
                self.apply_focus();
            }
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// The text in field `index`.
    pub fn text(&self, index: usize) -> &str {
        self.fields.get(index).map_or("", |f| f.field.text())
    }

    /// The panel, in the window's logical units.
    pub fn panel(&self) -> Rect {
        self.panel
    }

    /// The id of the button with the focus, if a button has it.
    pub fn focused_button(&self) -> Option<u32> {
        self.focus.checked_sub(self.first_choice()).and_then(|i| self.choices.get(i)).map(|c| c.id)
    }

    /// The field with the keyboard focus.
    pub fn focused_field_mut(&mut self) -> Option<&mut TextField> {
        self.fields.get_mut(self.focus).map(|f| &mut f.field)
    }

    /// Where button `id` is, for a pointer.
    pub fn button_rect(&self, id: u32) -> Option<Rect> {
        self.choices.iter().find(|c| c.id == id).map(|c| c.button.rect)
    }

    /// Whether the last event changed what the dialog shows.
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    /// The place of the first button among the stops.
    fn first_choice(&self) -> usize {
        self.fields.len() + usize::from(self.form.is_some())
    }

    fn stops(&self) -> usize {
        self.first_choice() + self.choices.len()
    }

    /// The form, while the focus is in it.
    fn focused_form(&mut self) -> Option<&mut Form> {
        self.form.as_mut().filter(|_| self.focus == self.fields.len())
    }

    /// Move the focus to the next stop or the one before, going through the form's own.
    fn step(&mut self, forward: bool) {
        let n = self.stops();
        // At most each stop once, for a form without any.
        for _ in 0..n {
            if self.focused_form().is_some_and(|form| form.step(forward)) {
                break;
            }
            self.focus = if forward { (self.focus + 1) % n } else { (self.focus + n - 1) % n };
            if self.focused_form().is_none() {
                break;
            }
        }
        self.ring = true;
        self.apply_focus();
        self.redraw = true;
    }

    fn apply_focus(&mut self) {
        let focus = self.focus;
        for (i, f) in self.fields.iter_mut().enumerate() {
            f.field.set_focused(i == focus);
        }
        let (first, ring) = (self.first_choice(), self.ring);
        if self.focused_form().is_none() {
            self.form.iter_mut().for_each(|form| form.focus(None));
        }
        for (i, c) in self.choices.iter_mut().enumerate() {
            c.button.set_focused(ring && first + i == focus);
        }
    }

    fn id_of(&self, kind: Kind) -> Option<u32> {
        self.choices.iter().find(|c| c.button.is(kind)).map(|c| c.id)
    }

    /// Handle a key; the app sends its keys here while the dialog is open.
    pub fn key(&mut self, input: &KeyInput<'_>) -> DialogEvent {
        self.redraw = false;
        if self.is_busy() {
            return DialogEvent::None;
        }
        if let Some(form) = self.form.as_mut().filter(|form| form.holds_pointer()) {
            form.key(input);
            self.redraw = form.last_update_redraw();
            return DialogEvent::None;
        }
        match input.key {
            Key::Escape => return self.id_of(Kind::Cancel).or(self.id_of(Kind::Default)).map_or(DialogEvent::None, DialogEvent::Chose),
            Key::Enter => return self.id_of(Kind::Default).map_or(DialogEvent::None, DialogEvent::Chose),
            Key::Tab => {
                self.step(!input.shift);
                return DialogEvent::None;
            }
            _ => {}
        }
        // Command or Control with a letter is a shortcut, not typed text: a button's, or else
        // the focused field's (Command A, X, C, V, Z, and the line keys).
        if input.primary() {
            if let Some(c) = self.choices.iter().find(|c| c.key.matches(input)) {
                return DialogEvent::Chose(c.id);
            }
            if self.focus >= self.first_choice() {
                return DialogEvent::None;
            }
        }
        if let Some(form) = self.focused_form() {
            form.key(input);
            self.redraw = form.last_update_redraw();
            return DialogEvent::None;
        }
        if let Some(field) = self.fields.get_mut(self.focus) {
            field.field.key(input);
            self.redraw = field.field.last_update_redraw();
            return DialogEvent::None;
        }
        if input.key == Key::Space {
            if let Some(id) = self.focused_button() {
                return DialogEvent::Chose(id);
            }
        }
        DialogEvent::None
    }

    /// Handle the pointer: buttons hover, press, and answer on release over themselves; a
    /// press in a field focuses it, and a drag from there selects. Presses elsewhere are dropped.
    pub fn update(&mut self, input: &InputState) -> DialogEvent {
        self.redraw = false;
        // A window too short for its dialog cuts it off: what is past its edge is not there to
        // be pressed, though the window hears of a release there.
        let mut input = *input;
        if !self.window.contains(input.mouse_x, input.mouse_y) && !input.mouse_down {
            (input.mouse_x, input.mouse_y) = (i32::MIN / 2, i32::MIN / 2);
        }
        let input = &input;
        if let Some(form) = &mut self.form {
            let open = form.holds_pointer();
            form.update(input);
            self.redraw = form.last_update_redraw();
            if open {
                return DialogEvent::None;
            }
            let pressed = input.mouse_pressed && self.busy.is_none() && form.rect().contains(input.mouse_x, input.mouse_y);
            if pressed && form.focused().is_some() {
                self.focus = self.fields.len();
            }
        }
        let mut answer = DialogEvent::None;
        let first = self.first_choice();
        for (i, c) in self.choices.iter_mut().enumerate() {
            if c.button.clicked(input) {
                answer = DialogEvent::Chose(c.id);
            }
            if input.mouse_pressed && c.button.rect.contains(input.mouse_x, input.mouse_y) {
                self.focus = first + i;
            }
            self.redraw |= c.button.last_update_redraw();
        }
        for (i, f) in self.fields.iter_mut().enumerate() {
            if input.mouse_pressed {
                if !f.field.rect.contains(input.mouse_x, input.mouse_y) { continue; }
                self.focus = i;
                self.redraw = true;
            }
            f.field.update(input);
            self.redraw |= f.field.last_update_redraw();
        }
        if input.mouse_pressed {
            self.apply_focus();
        }
        answer
    }

    /// Dim the window, then draw the panel over it.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let (d, m) = (theme.dialog, Metrics::of(theme));
        draw_backdrop(fb, self.window, theme);
        draw_panel(fb, self.panel, theme);
        for (line, y) in &self.title_lines {
            text::draw_text_medium_at(fb, line.as_bytes(), self.panel.x + d.pad, *y, m.title, theme.text_primary, theme);
        }
        for (line, y) in &self.message_lines {
            text::draw_text_at(fb, line.as_bytes(), self.panel.x + d.pad, *y, m.body, theme.text_secondary, theme);
        }
        for f in &self.fields {
            text::draw_text_at(fb, f.label.as_bytes(), f.field.rect.x, f.label_y, m.small, theme.text_secondary, theme);
            f.field.draw(fb, theme);
        }
        for (line, y) in &self.error_lines {
            text::draw_text_at(fb, line.as_bytes(), self.panel.x + d.pad, *y, m.small, d.error_text, theme);
        }
        for c in &self.choices {
            c.button.draw(fb, theme);
        }
        if let (Some(busy), Some(r)) = (&self.busy, self.choices.first().map(|c| c.button.rect)) {
            let x = self.panel.x + d.pad;
            let room = Rect::new(x, r.y, (r.x - theme.space.m - x).max(0), r.h);
            text::draw_in(fb, busy, &room, text::Align::Left, m.small, theme.text_secondary, theme);
        }
        // Last, for the menu a choice in it has open.
        if let Some(form) = &self.form {
            form.draw(fb, theme);
        }
    }

    /// The dialog, its text, fields, and buttons, keyed under `key`.
    pub fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect) -> Vec<Node> {
        let mut out = Vec::new();
        out.push(widget::node(key, parent, Role::Dialog, &self.title, self.panel, clip));
        let mut message = widget::node(&format!("{key}.message"), Some(key), Role::Text, &self.message, self.panel, clip);
        message.value = self.error.clone().map_or(serde_json::Value::Null, Into::into);
        out.push(message);
        for (i, f) in self.fields.iter().enumerate() {
            let mut nodes = Widget::tree_nodes(&f.field, &format!("{key}.field{i}"), Some(key), clip, &self.theme);
            nodes[0].name = f.label.clone();
            out.append(&mut nodes);
        }
        if let Some(form) = &self.form {
            out.extend(form.tree_nodes(&format!("{key}.form"), Some(key), clip, &self.theme));
        }
        let focused = self.focused_button();
        for c in &self.choices {
            let mut n = c.button.tree_node(&format!("{key}.button{}", c.id), Some(key), clip);
            // The focus is reported before Tab has made it show.
            widget::flag(&mut n, Flag::Focused, focused == Some(c.id));
            out.push(n);
        }
        out
    }
}

/// Dim `window`, which a dialog over it keeps from taking input. An app that draws its own
/// dialog content (the login screen's card) uses
/// this, `draw_panel`, and `draw_button`, so it looks like `Dialog`.
pub fn draw_backdrop(fb: &mut FrameBuf, window: Rect, theme: &Theme) {
    let d = theme.dialog;
    shapes::shade(fb, window.x, window.y, window.w, window.h, d.dim_color, d.dim);
}

/// The look's floating panel at `p`: a soft shadow, the group's fill and corners inside a
/// hairline of the look's border colour. A look with square controls draws it square.
pub fn draw_panel(fb: &mut FrameBuf, p: Rect, theme: &Theme) {
    let d = theme.dialog;
    let line = theme.border_width;
    let radius = if theme.radius > 0 { theme.group.radius } else { 0 };
    // Eight rounded layers of `d.shadow`, each a unit wider and lower than the one inside
    // it: darkest at the panel's edge, fading outwards, deeper below than above. The panel
    // covers their middle, which they leave out.
    let hole = Rect::new(p.x + radius, p.y + radius, p.w - 2 * radius, p.h - 2 * radius);
    for spread in (1..=8).rev() {
        let r = if radius > 0 { radius + spread } else { 0 };
        let drop = (3 * spread + 2) / 4;
        shapes::shade_rounded(fb, p.x - spread, p.y - spread + drop, p.w + 2 * spread, p.h + 2 * spread, r, hole, Color::rgb(0, 0, 0), d.shadow);
    }
    let shape = |fb: &mut FrameBuf, x: i32, y: i32, w: i32, h: i32, r: i32, c: Color| {
        if r > 0 { shapes::rounded_rect(fb, x, y, w, h, r, c) } else { shapes::fill_rect(fb, x, y, w, h, c) }
    };
    shape(fb, p.x, p.y, p.w, p.h, radius, theme.border);
    shape(fb, p.x + line, p.y + line, p.w - 2 * line, p.h - 2 * line, (radius - line).max(0), theme.group.back);
}
