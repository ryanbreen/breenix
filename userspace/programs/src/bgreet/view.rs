//! The login screen's pixels (ruling DEV-657): the splash's field and mark, the time, and one
//! card in the middle. The card stacks its rows in libbui's `Column`, so it is as tall as what
//! it holds and ends one padding below its last control.
//!
//! It draws with libbui and libgfx alone, in logical units, so a host program can render it.
//! A secret field draws one dot for each character. While its characters are shown, they are
//! drawn one at a time from the field's own buffer, without a copy in a string.
use crate::model::{Focus, Model, Screen, Tone, STARTING};
use crate::protocol::Listed;
use libbui::text::{draw_label_at, draw_text_medium_at, line_height_at, text_width_at, wrap};
use libbui::widget::dialog::{draw_button, draw_panel, ButtonState, Column, Kind};
use libbui::widget::group;
use libbui::{Rect, Theme};
use libgfx::color::Color;
use libgfx::smooth;
use libgfx::surface::Surface;

/// The splash's field, which this screen continues.
pub const FIELD: Color = Color::rgb(15, 20, 35);
/// Text on the field: the splash's wordmark, dimmed.
const ON_FIELD: Color = Color::rgb(150, 160, 185);
/// A form's labels and hints, brighter than the look's secondary text so that they read on the
/// card.
const LABEL: Color = Color::rgb(186, 191, 205);
const CAPS: Color = Color::rgb(240, 180, 80);

const CARD_W: i32 = 368;
const CARD_PAD: i32 = 32;
const FIELD_H: i32 = 34;
const BUTTON_H: i32 = 36;
const LINE_H: i32 = 16;
const AVATAR: i32 = 64;
const PERSON_H: i32 = 48;
const PERSON_AVATAR: i32 = 32;
/// The row that shows the test fixtures' accounts, and each of those.
const OTHERS_H: i32 = 30;
/// The people, and the fixtures, shown at once; more scroll.
const SHOWN: usize = 5;
/// The mark (the splash's badge and wordmark), its place, and the least space under it.
pub const MARK_W: i32 = 176;
pub const MARK_H: i32 = 104;
const MARK_Y: i32 = 28;
const MARK_GAP: i32 = 16;

/// What a click on an area does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Account(usize),
    Control(Focus),
    /// The track beside a list, above or below its thumb: choose this account, a page away.
    Page(usize),
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub target: Target,
    pub rect: Rect,
}

/// What the pointer is over, and what it went down on.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Pointer {
    pub over: Option<Target>,
    pub down: Option<Target>,
}

/// The title, the sentence under it, and the accent button's label.
pub fn words(model: &Model) -> (&'static str, &'static str, &'static str) {
    match model.screen {
        Screen::People => ("Log In", "Choose your account.", "Continue"),
        Screen::Password => ("", "", "Log In"),
        Screen::Setup => (
            "Create your password",
            "This account has no password yet, so choose the one you will log in with.",
            "Set Password and Log In",
        ),
        Screen::Renew => (
            "Create a new password",
            "The password for this account has expired, so it needs a new one.",
            "Set Password and Log In",
        ),
    }
}

/// The accent button's label now: what it does, or what is happening.
pub fn submit_label(model: &Model) -> &'static str {
    match model.screen {
        _ if model.accepted => STARTING,
        Screen::Setup | Screen::Renew if model.pending => "Setting your password\u{2026}",
        _ if model.pending => "Checking\u{2026}",
        _ => words(model).2,
    }
}

/// The quiet button's label.
pub fn back_label(model: &Model) -> &'static str {
    if model.screen == Screen::Renew { "Cancel" } else { "Choose another account" }
}

/// The secret fields a screen shows, with their labels.
pub fn fields(model: &Model) -> &'static [(Focus, &'static str)] {
    match model.screen {
        Screen::People => &[],
        Screen::Password => &[(Focus::Password, "Password")],
        Screen::Setup | Screen::Renew => &[(Focus::New, "New password"), (Focus::Confirm, "Confirm password")],
    }
}

/// `text`, cut to `width` with an ellipsis.
fn fit(text: &str, width: i32, size: f32, theme: &Theme) -> String {
    if text_width_at(text.as_bytes(), size, theme) <= width {
        return text.into();
    }
    let mut cut: Vec<char> = text.chars().collect();
    while cut.pop().is_some() {
        let short = cut.iter().collect::<String>().trim_end().to_owned() + "\u{2026}";
        if text_width_at(short.as_bytes(), size, theme) <= width {
            return short;
        }
    }
    String::new()
}

/// `text` in lines of about equal length, no wider than `width`.
fn balanced(text: &str, width: i32, size: f32, theme: &Theme) -> Vec<String> {
    let lines = wrap(text, width, size, theme);
    let mut narrow = width;
    while lines.len() > 1 && narrow > width / 2 {
        let next = wrap(text, narrow - 8, size, theme);
        if next.len() > lines.len() {
            break;
        }
        narrow -= 8;
    }
    wrap(text, narrow, size, theme)
}

/// Where a line stands across its row.
#[derive(Clone, Copy)]
enum Align {
    Left,
    Middle,
    Right,
}

struct Pen<'a> {
    fb: &'a mut Surface,
    theme: &'a Theme,
}

impl Pen<'_> {
    /// One line in `r`, its capitals in the middle of the row.
    fn label(&mut self, text: &str, r: Rect, align: Align, size: f32, color: Color) {
        let free = r.w - text_width_at(text.as_bytes(), size, self.theme);
        let x = r.x + match align {
            Align::Left => 0,
            Align::Middle => free / 2,
            Align::Right => free,
        };
        draw_label_at(self.fb, text.as_bytes(), x, &r, size, color, self.theme);
    }

    /// A line in the look's title weight, in the middle of `r`.
    fn title(&mut self, text: &str, r: Rect, size: f32) {
        let text = fit(text, r.w, size, self.theme);
        let x = r.x + (r.w - text_width_at(text.as_bytes(), size, self.theme)) / 2;
        let y = r.y + (r.h - line_height_at(size, self.theme)) / 2;
        draw_text_medium_at(self.fb, text.as_bytes(), x, y, size, self.theme.text_primary, self.theme);
    }

    fn round(&mut self, r: Rect, radius: i32, color: Color) {
        let s = self.fb.ui_scale() as i32;
        smooth::rounded_rect(self.fb, r.x * s, r.y * s, r.w * s, r.h * s, radius * s, color);
    }

    /// An account's round avatar with its initials, as Preferences draws it.
    fn avatar(&mut self, name: &str, login: &str, r: Rect, size: f32) {
        self.round(r, r.w / 2, group::hue(self.theme, group::avatar_hue(login.as_bytes())));
        self.label(&group::initials(name, login), r, Align::Middle, size, self.theme.tiles.glyph);
    }
}

fn tone(tone: Tone, theme: &Theme) -> Color {
    match tone {
        Tone::Quiet => LABEL,
        Tone::Good => theme.dialog.good_text,
        Tone::Bad => theme.dialog.error_text,
    }
}

/// The part of a form's first field that shows and hides the characters of each.
fn reveal_part(field: Rect) -> Rect {
    Rect::new(field.right() - 52, field.y + 5, 46, field.h - 10)
}

/// A secret field: its well, its dots or characters, the caret, and the show button.
fn secret(pen: &mut Pen, model: &Model, focus: Focus, r: Rect, pointer: Pointer) {
    let theme = pen.theme;
    let focused = model.focus == focus && !model.busy();
    let bad = model.hint(focus).is_some_and(|(_, tone)| tone == Tone::Bad);
    let edge = if bad { theme.dialog.error_text } else if focused { theme.focus_ring } else { theme.border };
    // A field with the keyboard in it has a rim twice as wide, drawn outwards, so its text
    // stays where it was.
    let out = i32::from(focused);
    pen.round(Rect::new(r.x - out, r.y - out, r.w + 2 * out, r.h + 2 * out), theme.radius + 2 + out, edge);
    pen.round(Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2), theme.radius + 1, theme.sidebar.back);

    let part = Some(reveal_part(r)).filter(|_| focus == fields(model)[0].0);
    let text = Rect::new(r.x + 12, r.y, part.map_or(r.right(), |p| p.x) - r.x - 18, r.h);
    let ink = if model.busy() { theme.text_secondary } else { theme.text_primary };
    let length = model.shown(focus);
    let mut end = text.x;
    if model.reveal && !model.busy() {
        let typed = model.secret(focus).map_or("", |s| std::str::from_utf8(s.bytes()).unwrap_or(""));
        let size = theme.text.heading;
        // Each character's bytes, borrowed from the field.
        let part = |at: usize, c: char| &typed.as_bytes()[at..at + c.len_utf8()];
        let width = |at: usize, c: char| text_width_at(part(at, c), size, theme);
        // The end of a long entry is what is being typed, so the start gives way.
        let (mut from, mut room) = (typed.len(), text.w);
        for (at, c) in typed.char_indices().rev() {
            room -= width(at, c);
            if room < 0 {
                break;
            }
            from = at;
        }
        for (at, c) in typed.char_indices().filter(|&(at, _)| at >= from) {
            draw_label_at(pen.fb, part(at, c), end, &r, size, ink, theme);
            end += width(at, c);
        }
    } else {
        const DOT: i32 = 7;
        const STEP: i32 = 11;
        for _ in 0..length.min((text.w / STEP) as usize) {
            pen.round(Rect::new(end, r.y + (r.h - DOT) / 2, DOT, DOT), DOT / 2 + 1, ink);
            end += STEP;
        }
    }
    if focused {
        pen.round(Rect::new(end, r.y + 9, 1, r.h - 18), 0, theme.text_primary);
    }

    let Some(part) = part else { return };
    let target = Target::Control(Focus::Reveal);
    if model.focus == Focus::Reveal {
        pen.round(part, theme.radius, theme.focus_ring);
        pen.round(Rect::new(part.x + 1, part.y + 1, part.w - 2, part.h - 2), theme.radius - 1, theme.sidebar.back);
    } else if pointer.over == Some(target) && !model.busy() {
        pen.round(part, theme.radius, theme.widget_bg_hover);
    }
    let word = if model.reveal { "Hide" } else { "Show" };
    pen.label(word, part, Align::Middle, theme.text.small, if model.busy() { theme.text_secondary } else { theme.badge.accent_text });
}

/// The login name, when it says more than the full name does.
fn login_line(account: &Listed) -> Option<&str> {
    Some(account.login.as_str()).filter(|login| !account.full_name.eq_ignore_ascii_case(login))
}

/// One account in the list. A fixture's row is short and has no avatar.
fn person(pen: &mut Pen, account: &Listed, r: Rect, fixture: bool, chosen: bool, focused: bool, over: bool) {
    let theme = pen.theme;
    if chosen {
        pen.round(r, theme.group.radius, if focused { theme.selected_focus } else { theme.selected_soft });
    } else if over {
        pen.round(r, theme.group.radius, theme.widget_bg_hover);
    }
    let d = PERSON_AVATAR;
    if !fixture {
        pen.avatar(&account.full_name, &account.login, Rect::new(r.x + 10, r.y + (r.h - d) / 2, d, d), theme.text.body);
    }
    let x = r.x + 10 + d + 12;
    let wide = r.right() - 10 - x;
    let size = if fixture { theme.text.body } else { theme.text.heading };
    let login = login_line(account);
    if fixture {
        let login_w = login.map_or(0, |l| text_width_at(l.as_bytes(), theme.text.small, theme));
        let name = fit(&account.full_name, wide - login_w - 8, size, theme);
        pen.label(&name, Rect::new(x, r.y, wide, r.h), Align::Left, size, theme.text_primary);
        pen.label(login.unwrap_or(""), Rect::new(x, r.y, wide, r.h), Align::Right, theme.text.small, LABEL);
        return;
    }
    let name = fit(&account.full_name, wide, size, theme);
    let Some(login) = login else {
        pen.label(&name, Rect::new(x, r.y, wide, r.h), Align::Left, size, theme.text_primary);
        return;
    };
    pen.label(&name, Rect::new(x, r.y + 7, wide, 18), Align::Left, size, theme.text_primary);
    pen.label(login, Rect::new(x, r.y + 25, wide, 16), Align::Left, theme.text.small, LABEL);
}

/// Where the card's rows go: what each holds, in order.
enum Row<'a> {
    Avatar(&'a str, &'a str),
    /// A line in the title weight, and its size.
    Title(&'a str, f32),
    Text(String),
    Notice(&'a str),
    Person(usize),
    Others,
    /// A field's label, with the Caps Lock warning at its end.
    Label(Focus, &'static str),
    Secret(Focus),
    Hint(Focus),
    Submit,
    Back,
}

/// The people, and the fixtures, that the list shows: up to `SHOWN` of each, with the
/// selected one among them.
fn windows(model: &Model) -> [std::ops::Range<usize>; 2] {
    let window = |start: usize, end: usize| {
        let at = model.selected.clamp(start, end.max(start + 1) - 1);
        let first = (at + 1).saturating_sub(SHOWN).max(start);
        first..end.min(first + SHOWN)
    };
    let end = if model.expanded { model.accounts.len() } else { model.people };
    [window(0, model.people), window(model.people, end)]
}

/// The card's rows and where they stand on a `screen`.
fn rows<'a>(model: &'a Model, screen: Rect, theme: &Theme) -> (Rect, Vec<(Row<'a>, Rect)>) {
    let mut card = Column::new(CARD_W, CARD_PAD);
    let mut held: Vec<Row<'a>> = Vec::new();
    let mut add = |card: &mut Column, gap: i32, height: i32, row: Row<'a>| {
        card.gap(gap);
        card.row(height);
        held.push(row);
    };
    let (title, sentence, _) = words(model);
    let (name, login) = match (model.screen, model.account()) {
        (Screen::Setup, _) | (_, None) => (model.box_name.as_str(), model.box_login.as_str()),
        (_, Some(a)) => (a.full_name.as_str(), a.login.as_str()),
    };
    match model.screen {
        Screen::People => add(&mut card, 0, 28, Row::Title(title, theme.text.display)),
        Screen::Password => {
            add(&mut card, 0, AVATAR, Row::Avatar(name, login));
            add(&mut card, 12, 28, Row::Title(name, theme.text.display));
            if !name.eq_ignore_ascii_case(login) {
                add(&mut card, 2, LINE_H, Row::Text(login.into()));
            }
        }
        Screen::Setup | Screen::Renew => {
            add(&mut card, 0, AVATAR, Row::Avatar(name, login));
            add(&mut card, 8, 20, Row::Title(name, theme.text.heading));
            add(&mut card, 12, 28, Row::Title(title, theme.text.display));
        }
    }
    for (i, line) in balanced(sentence, CARD_W - 2 * CARD_PAD, theme.text.body, theme).into_iter().enumerate() {
        if !line.is_empty() {
            add(&mut card, if i == 0 { 6 } else { 2 }, LINE_H, Row::Text(line));
        }
    }
    if let (Some(notice), Screen::People) = (&model.notice, model.screen) {
        add(&mut card, 12, 30, Row::Notice(notice));
    }
    if model.screen == Screen::People {
        let [people, others] = windows(model);
        for (i, index) in people.enumerate() {
            add(&mut card, if i == 0 { 20 } else { 4 }, PERSON_H, Row::Person(index));
        }
        if model.has_others() {
            add(&mut card, 4, OTHERS_H, Row::Others);
        }
        for index in others {
            add(&mut card, 2, OTHERS_H, Row::Person(index));
        }
        if model.accounts.is_empty() {
            add(&mut card, 20, LINE_H, Row::Text("No account can log in here.".into()));
        }
    }
    for (i, &(focus, label)) in fields(model).iter().enumerate() {
        add(&mut card, if i == 0 { 20 } else { 12 }, LINE_H, Row::Label(focus, label));
        add(&mut card, 5, FIELD_H, Row::Secret(focus));
        // The hint's line is there while it is empty, so the card keeps its size when it speaks.
        add(&mut card, 5, LINE_H, Row::Hint(focus));
    }
    if !model.accounts.is_empty() || model.screen == Screen::Setup {
        add(&mut card, if model.screen == Screen::People { 20 } else { 14 }, BUTTON_H, Row::Submit);
    }
    if model.has_back() {
        add(&mut card, 10, 24, Row::Back);
    }
    let (panel, places) = card.place(screen);
    (panel, held.into_iter().zip(places).collect())
}

/// Draw the screen and return what each area does when clicked. `mark` draws the splash's
/// badge and wordmark at a logical place, when there is room for them.
pub fn render(fb: &mut Surface, model: &Model, clock: &str, pointer: Pointer, mark: impl FnOnce(&mut Surface, i32, i32)) -> Vec<Hit> {
    let theme = Theme::active();
    let s = fb.ui_scale() as i32;
    let screen = Rect::new(0, 0, fb.width() as i32 / s, fb.height() as i32 / s);
    let (panel, rows) = rows(model, screen, theme);
    fb.clear(FIELD);
    // The mark keeps its place whatever the card holds.
    if panel.y >= MARK_Y + MARK_H + MARK_GAP {
        mark(fb, (screen.w - MARK_W) / 2, MARK_Y);
    }
    let mut hits = Vec::new();
    let mut pen = Pen { fb, theme };
    pen.label(clock, Rect::new(0, 8, screen.w - 16, 20), Align::Right, theme.text.heading, ON_FIELD);
    draw_panel(pen.fb, panel, theme);
    let live = !model.busy();
    let [people, others] = windows(model);
    for (shown, all) in [(people, 0..model.people), (others, model.people..model.accounts.len())] {
        let mut listed = rows.iter().filter(|(row, _)| matches!(row, Row::Person(i) if shown.contains(i))).map(|(_, r)| *r);
        if let (Some(first), true) = (listed.next(), shown.len() < all.len()) {
            // Beside the rows, a thumb for the part of the list they are.
            let last = listed.last().unwrap_or(first);
            let (tall, n) = (last.bottom() - first.y, all.len() as i32);
            let thumb = Rect::new(first.right() + 8, first.y + tall * (shown.start - all.start) as i32 / n, 4, tall * shown.len() as i32 / n);
            pen.round(Rect::new(thumb.x, first.y, thumb.w, tall), 2, theme.scroll_track);
            pen.round(thumb, 2, theme.scroll_thumb_active);
            // The whole margin beside the rows takes the press, above and below the thumb's middle.
            let (x, w, middle) = (first.right() + 1, CARD_PAD - 2, thumb.center_y());
            hits.push(Hit { target: Target::Page(shown.start.saturating_sub(SHOWN).max(all.start)), rect: Rect::new(x, first.y, w, middle - first.y) });
            hits.push(Hit { target: Target::Page((shown.end + SHOWN).min(all.end) - 1), rect: Rect::new(x, middle, w, last.bottom() - middle) });
        }
    }
    for (row, r) in rows {
        let mut hit = |target, rect| hits.push(Hit { target, rect });
        match row {
            Row::Avatar(name, login) => pen.avatar(name, login, Rect::new(r.center_x() - r.h / 2, r.y, r.h, r.h), theme.text.display + 2.0),
            Row::Title(text, size) => pen.title(text, r, size),
            Row::Text(text) => {
                let text = fit(&text, r.w, theme.text.body, theme);
                pen.label(&text, r, Align::Middle, theme.text.body, LABEL);
            }
            Row::Notice(text) => {
                pen.round(r, theme.radius + 2, theme.widget_bg_active);
                let text = fit(text, r.w - 16, theme.text.body, theme);
                pen.label(&text, r, Align::Middle, theme.text.body, theme.text_primary);
            }
            Row::Person(index) => {
                let target = Target::Account(index);
                person(&mut pen, &model.accounts[index], r, index >= model.people, index == model.selected, model.focus == Focus::Accounts, pointer.over == Some(target));
                hit(target, r);
            }
            Row::Others => {
                let target = Target::Control(Focus::Others);
                if model.focus == Focus::Others {
                    pen.round(r, theme.radius + 2, theme.selected_soft);
                } else if pointer.over == Some(target) {
                    pen.round(r, theme.radius + 2, theme.widget_bg_hover);
                }
                let sign = if model.expanded { "\u{25be}" } else { "\u{25b8}" };
                let inside = Rect::new(r.x + 10, r.y, r.w - 20, r.h);
                pen.label(sign, Rect::new(inside.x + 10, r.y, 12, r.h), Align::Middle, theme.text.body, LABEL);
                pen.label("Other accounts", Rect::new(inside.x + PERSON_AVATAR + 12, r.y, inside.w, r.h), Align::Left, theme.text.body, LABEL);
                pen.label(&(model.accounts.len() - model.people).to_string(), inside, Align::Right, theme.text.small, LABEL);
                hit(target, r);
            }
            Row::Label(focus, text) => {
                pen.label(text, r, Align::Left, theme.text.body, LABEL);
                if model.caps && model.focus == focus && live {
                    pen.label("Caps Lock is on", r, Align::Right, theme.text.small, CAPS);
                }
            }
            Row::Secret(focus) => {
                secret(&mut pen, model, focus, r, pointer);
                hit(Target::Control(focus), r);
                if focus == fields(model)[0].0 {
                    hit(Target::Control(Focus::Reveal), reveal_part(r));
                }
            }
            Row::Hint(focus) => {
                if let Some((text, how)) = model.hint(focus) {
                    let text = if how == Tone::Good { format!("\u{2713} {text}") } else { text.into() };
                    pen.label(&text, r, Align::Left, theme.text.small, tone(how, theme));
                }
            }
            Row::Submit => {
                let target = Target::Control(Focus::Submit);
                let over = pointer.over == Some(target);
                let state = ButtonState { hovered: over, pressed: over && pointer.down == Some(target), focused: model.focus == Focus::Submit, enabled: model.ready() };
                draw_button(pen.fb, r, submit_label(model), Kind::Default, state, theme);
                hit(target, r);
            }
            Row::Back => {
                let target = Target::Control(Focus::Back);
                let label = back_label(model);
                let w = text_width_at(label.as_bytes(), theme.text.body, theme) + 24;
                let r = Rect::new(r.center_x() - w / 2, r.y, w, r.h);
                if model.focus == Focus::Back {
                    pen.round(r, theme.radius, theme.focus_ring);
                    pen.round(Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2), theme.radius - 1, theme.group.back);
                } else if pointer.over == Some(target) && live {
                    pen.round(r, theme.radius, theme.widget_bg_hover);
                }
                pen.label(label, r, Align::Middle, theme.text.body, if live { theme.badge.accent_text } else { theme.text_secondary });
                hit(target, r);
            }
        }
    }
    hits
}

/// What is at logical (`x`, `y`): the last area drawn there.
pub fn at(hits: &[Hit], x: i32, y: i32) -> Option<Target> {
    hits.iter().rev().find(|h| h.rect.contains(x, y)).map(|h| h.target)
}
