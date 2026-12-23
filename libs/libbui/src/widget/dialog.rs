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
use crate::widget::{self, group, text_field::TextField};

/// What a button does when pressed, which sets how it is drawn and which keys press it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Pressed by Return; drawn in the accent.
    Default,
    /// Pressed by Escape.
    Cancel,
    /// Loses or destroys something; drawn in red, and not Return's.
    Destructive,
    Plain,
}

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
}

struct Choice {
    id: u32,
    label: String,
    kind: Kind,
    /// A letter that, with Command (or Control), presses this button.
    key: Shortcut,
    rect: Rect,
    hovered: bool,
    pressed: bool,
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
    fields: Vec<Field>,
    choices: Vec<Choice>,
    /// Fields first, then buttons, in the order they are added.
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

/// `text` broken at spaces into lines no wider than `width` at logical em `size`; a word wider
/// than that stands on its own line.
pub fn wrap(text: &str, width: i32, size: f32, theme: &Theme) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ').filter(|w| !w.is_empty()) {
            let joined = if line.is_empty() { String::from(word) } else { format!("{line} {word}") };
            if !line.is_empty() && text::text_width_at(joined.as_bytes(), size, theme) > width {
                lines.push(core::mem::replace(&mut line, String::from(word)));
            } else {
                line = joined;
            }
        }
        lines.push(line);
    }
    lines
}

impl Dialog {
    /// A dialog asking `title`, explained by `message` (which may be empty).
    pub fn new(title: &str, message: &str) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            error: None,
            fields: Vec::new(),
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
    /// destructive, and Cancel, the default, so Return and Escape both keep the file. The ids
    /// are in `replace`.
    pub fn replace_existing(name: &str) -> Self {
        Self::new(
            &format!("\u{201c}{name}\u{201d} already exists. Do you want to replace it?"),
            "Replacing it overwrites what it holds now.",
        )
        .button(replace::REPLACE, "Replace", Kind::Destructive)
        .button(replace::CANCEL, "Cancel", Kind::Default)
    }

    /// Add a button to the right of those before it. A second default demotes the first to a
    /// plain button.
    pub fn button(mut self, id: u32, label: &str, kind: Kind) -> Self {
        if kind == Kind::Default {
            for c in self.choices.iter_mut().filter(|c| c.kind == Kind::Default) {
                c.kind = Kind::Plain;
            }
        }
        self.choices.push(Choice { id, label: label.into(), kind, key: Shortcut::NONE, rect: Rect::new(0, 0, 0, 0), hovered: false, pressed: false });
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

    /// Measure and place everything with `theme`, centred over `window`, and focus the first
    /// field, or the default button in a dialog without fields.
    pub fn open(mut self, window: Rect, theme: &Theme) -> Self {
        self.theme = *theme;
        for f in &mut self.fields {
            f.field.set_theme(theme);
        }
        self.focus = if self.fields.is_empty() {
            self.fields.len() + self.choices.iter().position(|c| c.kind == Kind::Default).unwrap_or(0)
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
        let mut widths: Vec<i32> = self
            .choices
            .iter()
            .map(|c| (text::text_width_at(c.label.as_bytes(), m.body, &theme) + 2 * d.button_pad).max(d.button_min))
            .collect();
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
        ];
        let mut content = wanted.into_iter().max().unwrap_or(0).clamp(least, most).max(buttons.min(most));
        // A message that wraps is balanced: the narrowest width that keeps its line count, so
        // its last line is not a lone word. The panel narrows with it, down to what else needs.
        let lines = wrap(&self.message, content, m.body, &theme);
        let mut measure = content;
        if lines.len() > 1 {
            while measure > least && wrap(&self.message, measure - 4, m.body, &theme).len() == lines.len() {
                measure -= 4;
            }
            let longest = wrap(&self.message, measure, m.body, &theme).iter()
                .map(|l| text::text_width_at(l.as_bytes(), m.body, &theme)).max().unwrap_or(0);
            content = [wanted[0], wanted[2], wanted[3], longest].into_iter().max().unwrap_or(0).clamp(least, content);
        }
        let x0 = centered(window, content + 2 * d.pad, 0).x + d.pad;

        // Lay out from the panel's top at 0, then move everything down to centre it.
        let mut y = d.pad;
        self.title_lines = wrap(&self.title, content, m.title, &theme).into_iter().map(|l| { let at = y; y += m.title_line; (l, at) }).collect();
        if !self.message.is_empty() {
            y += sp.s + sp.xs;
            self.message_lines = wrap(&self.message, measure.min(content), m.body, &theme).into_iter().map(|l| { let at = y; y += m.body_line; (l, at) }).collect();
        } else {
            self.message_lines.clear();
        }
        for (i, f) in self.fields.iter_mut().enumerate() {
            y += if i == 0 { sp.l + sp.xs } else { sp.m + sp.xs };
            f.label_y = y;
            y += m.small_line + sp.s;
            f.field.rect = Rect::new(x0, y, content, theme.control_height);
            y += theme.control_height;
        }
        self.error_lines = match &self.error {
            Some(e) => {
                y += sp.m;
                wrap(e, content, m.small, &theme).into_iter().map(|l| { let at = y; y += m.small_line; (l, at) }).collect()
            }
            None => Vec::new(),
        };
        y += sp.xl + sp.s;
        let mut x = x0 + content - buttons;
        for (c, w) in self.choices.iter_mut().zip(&widths) {
            c.rect = Rect::new(x, y, *w, d.button_height);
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
            c.rect.y += top;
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
        self.focus.checked_sub(self.fields.len()).and_then(|i| self.choices.get(i)).map(|c| c.id)
    }

    /// The field with the keyboard focus, for an app's clipboard work (`breengel::dialog_key`).
    pub fn focused_field_mut(&mut self) -> Option<&mut TextField> {
        self.fields.get_mut(self.focus).map(|f| &mut f.field)
    }

    /// Where button `id` is, for a pointer.
    pub fn button_rect(&self, id: u32) -> Option<Rect> {
        self.choices.iter().find(|c| c.id == id).map(|c| c.rect)
    }

    /// Whether the last event changed what the dialog shows.
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    fn stops(&self) -> usize {
        self.fields.len() + self.choices.len()
    }

    fn apply_focus(&mut self) {
        let focus = self.focus;
        for (i, f) in self.fields.iter_mut().enumerate() {
            f.field.set_focused(i == focus);
        }
    }

    fn id_of(&self, kind: Kind) -> Option<u32> {
        self.choices.iter().find(|c| c.kind == kind).map(|c| c.id)
    }

    /// Handle a key; the app sends its keys here while the dialog is open.
    pub fn key(&mut self, input: &KeyInput<'_>) -> DialogEvent {
        self.redraw = false;
        match input.key {
            Key::Escape => return self.id_of(Kind::Cancel).or(self.id_of(Kind::Default)).map_or(DialogEvent::None, DialogEvent::Chose),
            Key::Enter => return self.id_of(Kind::Default).map_or(DialogEvent::None, DialogEvent::Chose),
            Key::Tab => {
                let n = self.stops();
                if n > 0 {
                    self.focus = if input.shift { (self.focus + n - 1) % n } else { (self.focus + 1) % n };
                    self.apply_focus();
                    self.ring = true;
                    self.redraw = true;
                }
                return DialogEvent::None;
            }
            _ => {}
        }
        // Command or Control with a letter is a shortcut, not typed text: a button's, or else
        // the focused field's (Command A, Z, and the line keys).
        if input.primary() {
            if let Some(c) = self.choices.iter().find(|c| c.key.matches(input)) {
                return DialogEvent::Chose(c.id);
            }
            if self.focus >= self.fields.len() {
                return DialogEvent::None;
            }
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
    /// press in a field focuses it. Presses elsewhere are dropped.
    pub fn update(&mut self, input: &InputState) -> DialogEvent {
        self.redraw = false;
        let mut answer = DialogEvent::None;
        let fields = self.fields.len();
        for (i, c) in self.choices.iter_mut().enumerate() {
            let before = (c.hovered, c.pressed);
            c.hovered = c.rect.contains(input.mouse_x, input.mouse_y);
            if c.hovered && input.mouse_pressed {
                c.pressed = true;
                self.focus = fields + i;
            }
            if input.mouse_released {
                if c.pressed && c.hovered {
                    answer = DialogEvent::Chose(c.id);
                }
                c.pressed = false;
            }
            self.redraw |= before != (c.hovered, c.pressed);
        }
        if input.mouse_pressed {
            if let Some(i) = self.fields.iter().position(|f| f.field.rect.contains(input.mouse_x, input.mouse_y)) {
                self.focus = i;
                self.fields[i].field.update(input);
                self.redraw = true;
            }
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
        let focused = self.focused_button().filter(|_| self.ring);
        for c in &self.choices {
            let state = ButtonState { hovered: c.hovered, pressed: c.pressed, focused: focused == Some(c.id), enabled: true };
            draw_button(fb, c.rect, &c.label, c.kind, state, theme);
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
            let mut n = super::Widget::tree_node(&f.field, &format!("{key}.field{i}"), Some(key), clip);
            n.name = f.label.clone();
            out.push(n);
        }
        let focused = self.focused_button();
        for c in &self.choices {
            let mut n = widget::node(&format!("{key}.button{}", c.id), Some(key), Role::Button, &c.label, c.rect, clip);
            widget::flag(&mut n, Flag::Focused, focused == Some(c.id));
            widget::flag(&mut n, Flag::Pressed, c.pressed);
            widget::flag(&mut n, Flag::Hovered, c.hovered);
            widget::flag(&mut n, Flag::Selected, c.kind == Kind::Default);
            out.push(n);
        }
        out
    }
}

/// How a button is drawn now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ButtonState {
    pub hovered: bool,
    pub pressed: bool,
    /// Draw the look's focus ring round it.
    pub focused: bool,
    pub enabled: bool,
}

/// Dim `window`, which a dialog over it keeps from taking input. An app that draws its own
/// dialog content (Preferences' sheets, whose secret fields stay in their own buffers) uses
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

/// A dialog button labelled `label` at `r`: the default in the accent, a destructive one in
/// red, and the others framed like the look's buttons. A disabled one is drawn plain, its
/// label quiet.
pub fn draw_button(fb: &mut FrameBuf, r: Rect, label: &str, kind: Kind, state: ButtonState, theme: &Theme) {
    let d = theme.dialog;
    let radius = theme.radius.max(0);
    if state.focused && radius > 0 {
        let s = fb.ui_scale() as i32;
        let device = Rect::new(r.x * s, r.y * s, r.w * s, r.h * s);
        group::draw_focus_ring(fb, &device, radius * s, s, theme.group.back, theme);
    }
    let kind = if state.enabled { kind } else { Kind::Plain };
    let (pressed, hovered) = (state.pressed && state.enabled, state.hovered && state.enabled);
    let (fill, ink) = match kind {
        Kind::Default => (if pressed { d.default_active } else if hovered { d.default_hover } else { theme.accent }, theme.text_active),
        Kind::Destructive => (if pressed { d.danger_active } else if hovered { d.danger_hover } else { d.danger }, d.danger_text),
        Kind::Cancel | Kind::Plain => (
            if pressed { theme.widget_bg_active } else if hovered { theme.widget_bg_hover } else { theme.widget_bg },
            if state.enabled { theme.text_primary } else { theme.text_secondary },
        ),
    };
    if matches!(kind, Kind::Cancel | Kind::Plain) {
        widget::draw_frame(fb, &r, theme, fill, false);
    } else if radius > 0 {
        shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, fill);
    } else {
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, fill);
    }
    text::draw_label(fb, label.as_bytes(), &r, theme.text.body, ink, theme);
    if state.focused && radius <= 0 {
        widget::draw_focus_ring(fb, &r, theme);
    }
}
