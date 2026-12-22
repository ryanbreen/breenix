//! The login screen's pixels and UI tree, in the look of the desktop's other windows
//! (libbui's Theme: its panel and control colours, radius, spacing, and type sizes).
//! A secret field draws one bullet per character and its tree node reports only its
//! length.
use crate::model::{Focus, Model, Screen};
use breengel::tree::{Flag, Node, Role, Tree};
use breengel::{CachedFont, Window};
use libbui::text::ScaledText;
use libbui::Theme;
use libgfx::bitmap_font;
use libgfx::color::Color;
use libgfx::smooth;
use libgfx::surface::{Rect as Clip, Surface};
use libgfx::ttf_font;
use serde_json::{json, Value};

pub const WIN_W: u32 = 520;
pub const WIN_H: u32 = 440;
/// Account rows shown at once.
const VISIBLE: usize = 5;

/// What a click on an area does.
#[derive(Clone, Copy)]
pub enum Target {
    Account(usize),
    Control(Focus),
}

#[derive(Clone, Copy)]
pub struct Hit {
    pub target: Target,
    pub rect: [i32; 4],
}

pub fn contains(r: [i32; 4], x: i32, y: i32) -> bool {
    x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]
}

/// A frame's text, drawn after its shapes, each run clipped to its area.
#[derive(Default)]
struct Text {
    runs: Vec<(String, i32, i32, f32, Color, [i32; 4])>,
}

impl Text {
    fn push(&mut self, text: impl Into<String>, x: i32, y: i32, t: &ScaledText, color: Color, clip: [i32; 4]) {
        self.runs.push((text.into(), x, y, t.size, color, clip));
    }
    fn finish(self, fb: &mut Surface, font: Option<&mut CachedFont>) {
        if let Some(font) = font {
            let runs: Vec<ttf_font::TextRun<'_>> = self.runs.iter()
                .map(|(text, x, y, size, fg, c)| ttf_font::TextRun { bytes: text.as_bytes(), x: *x, y: *y, size: *size, fg: *fg, clip: Clip::new(c[0], c[1], c[2], c[3]) })
                .collect();
            ttf_font::draw_runs(fb, font, &runs);
        } else {
            let (_, raster) = libbui::text::scaled_font(16.0, fb.ui_scale());
            for (text, x, y, _, fg, c) in self.runs {
                fb.push_clip(Clip::new(c[0], c[1], c[2], c[3]));
                bitmap_font::draw_text_at(fb, text.as_bytes(), x.max(0) as usize, y.max(0) as usize, fg, raster);
                fb.pop_clip();
            }
        }
    }
}

/// The look's type sizes at the window's scale.
struct Painter {
    heading: ScaledText,
    body: ScaledText,
    small: ScaledText,
}

impl Painter {
    fn px(&self, n: i32) -> i32 {
        self.body.px(n)
    }
    fn middle(&self, h: i32, t: &ScaledText) -> i32 {
        (h - t.line_h) / 2
    }
}

fn measure(font: &mut Option<CachedFont>, text: &str, t: &ScaledText) -> i32 {
    match font {
        Some(font) => ttf_font::text_width_bytes(font, text.as_bytes(), t.size),
        None => text.chars().count() as i32 * t.cell_w,
    }
}

/// A control's box: `fill` inside a hairline of the border colour, or of the focus
/// ring while the control has the focus.
fn control(fb: &mut Surface, p: &Painter, r: [i32; 4], fill: Color, focused: bool) {
    let theme = Theme::active();
    let (radius, line) = (p.px(theme.radius), p.px(theme.border_width));
    smooth::rounded_rect(fb, r[0], r[1], r[2], r[3], radius, if focused { theme.focus_ring } else { theme.border });
    smooth::rounded_rect(fb, r[0] + line, r[1] + line, r[2] - 2 * line, r[3] - 2 * line, (radius - line).max(0), fill);
}

/// The heading and the button's label for a screen.
fn words(model: &Model) -> (String, &'static str) {
    match model.screen {
        Screen::Login => ("Log In".to_owned(), "Log In"),
        Screen::Setup => (format!("Choose a password for {}", model.box_name), "Set Password"),
        Screen::Renew => ("Choose a new password".to_owned(), "Change Password"),
    }
}

/// The secret fields a screen shows, with their labels.
pub fn fields(model: &Model) -> Vec<(Focus, &'static str, usize)> {
    match model.screen {
        Screen::Login => vec![(Focus::Password, "Password", model.password.chars())],
        Screen::Setup | Screen::Renew => vec![(Focus::New, "New password", model.new.chars()), (Focus::Confirm, "Confirm", model.confirm.chars())],
    }
}

/// Draw the window and return what each area does when clicked.
pub fn render(fb: &mut Surface, model: &Model, scale: u32, font: &mut Option<CachedFont>) -> Vec<Hit> {
    let theme = Theme::active();
    let (sp, ch, rh) = (theme.space, theme.control_height, theme.row_height);
    let sizes = theme.text;
    let at = |size| ScaledText::new(font.as_ref(), size, scale);
    let p = Painter { heading: at(sizes.heading), body: at(sizes.body), small: at(sizes.small) };
    let (w, h) = (fb.width() as i32, fb.height() as i32);
    let all = [0, 0, w, h];
    let mut hits = Vec::new();
    let mut text = Text::default();
    fb.clear(theme.panel_bg);
    let left = p.px(sp.xl);
    let inner = w - 2 * left;
    let row = p.px(rh);
    let mut y = p.px(sp.l);
    let (heading, confirm) = words(model);
    text.push(heading, left, y + p.middle(row, &p.heading), &p.heading, theme.text_primary, all);
    y += row;
    if let Some(notice) = &model.notice {
        text.push(notice.clone(), left, y + p.middle(row, &p.small), &p.small, theme.text_secondary, all);
        y += row;
    }
    if model.screen == Screen::Login {
        let shown = model.accounts.len().clamp(1, VISIBLE) as i32;
        let list = [left, y + p.px(sp.s), inner, row * shown + p.px(2 * sp.xs)];
        control(fb, &p, list, theme.widget_bg, model.focus == Focus::Accounts);
        let first = model.selected.saturating_sub(VISIBLE - 1);
        for (index, account) in model.accounts.iter().enumerate().skip(first).take(VISIBLE) {
            let r = [list[0], list[1] + p.px(sp.xs) + (index - first) as i32 * row, list[2], row];
            let chosen = index == model.selected;
            if chosen {
                smooth::rounded_rect(fb, r[0] + p.px(sp.xs), r[1], r[2] - p.px(2 * sp.xs), r[3], p.px(theme.radius), theme.accent);
            }
            let (major, minor) = if chosen { (theme.text_active, theme.text_active) } else { (theme.text_primary, theme.text_secondary) };
            let name_x = r[0] + p.px(theme.row_inset);
            text.push(account.full_name.clone(), name_x, r[1] + p.middle(r[3], &p.body), &p.body, major, r);
            if account.full_name != account.login {
                let login_x = name_x + measure(font, &account.full_name, &p.body) + p.px(sp.m);
                text.push(account.login.clone(), login_x, r[1] + p.middle(r[3], &p.small), &p.small, minor, r);
            }
            hits.push(Hit { target: Target::Account(index), rect: r });
        }
        if model.accounts.is_empty() {
            text.push("No accounts can log in here", list[0] + p.px(theme.row_inset), list[1] + p.middle(row, &p.small), &p.small, theme.text_secondary, list);
        }
        y = list[1] + list[3] + p.px(sp.l);
    } else {
        y += p.px(sp.s);
    }
    let field_h = p.px(ch);
    let label_w = fields(model).iter().map(|(_, label, _)| measure(font, label, &p.small)).max().unwrap_or(0) + p.px(sp.l);
    for (focus, label, length) in fields(model) {
        let r = [left + label_w, y, inner - label_w, field_h];
        text.push(label, left, y + p.middle(field_h, &p.small), &p.small, theme.text_secondary, all);
        control(fb, &p, r, theme.widget_bg, model.focus == focus);
        let inside = [r[0] + p.px(sp.s), r[1], r[2] - p.px(2 * sp.s), r[3]];
        text.push("\u{2022}".repeat(length), r[0] + p.px(sp.m), y + p.middle(field_h, &p.body), &p.body, theme.text_primary, inside);
        hits.push(Hit { target: Target::Control(focus), rect: r });
        y += field_h + p.px(sp.m);
    }
    let message = model.message.unwrap_or(if model.pending { "Checking\u{2026}" } else { "" });
    text.push(message, left, y + p.middle(row, &p.body), &p.body, theme.text_primary, all);
    y += row + p.px(sp.s);
    let label_w = measure(font, confirm, &p.body);
    let bw = label_w + p.px(2 * sp.xl);
    let button = [w - left - bw, y.min(h - p.px(sp.l) - field_h), bw, field_h];
    control(fb, &p, button, theme.widget_bg, model.focus == Focus::Submit);
    let color = if model.pending || model.accepted { theme.text_secondary } else { theme.text_primary };
    text.push(confirm, button[0] + (bw - label_w) / 2, button[1] + p.middle(field_h, &p.body), &p.body, color, button);
    hits.push(Hit { target: Target::Control(Focus::Submit), rect: button });
    text.finish(fb, font.as_mut());
    hits
}

fn node(key: &str, parent: Option<&str>, role: Role, name: &str, value: Value, bounds: [i64; 4], flags: Vec<Flag>) -> Node {
    Node { key: key.into(), parent: parent.map(Into::into), role, name: name.into(), value, bounds, clip: bounds, flags }
}

fn screen_key(screen: Screen) -> &'static str {
    match screen {
        Screen::Login => "login",
        Screen::Setup => "setup",
        Screen::Renew => "renew",
    }
}

/// The UI tree. A secret field reports its length and not its text.
pub fn publish(win: &mut Window, model: &Model, hits: &[Hit]) {
    let all = [0, 0, i64::from(win.width()), i64::from(win.height())];
    let bounds = |find: &dyn Fn(&Target) -> bool| {
        hits.iter().find(|h| find(&h.target)).map_or(all, |h| [h.rect[0] as i64, h.rect[1] as i64, h.rect[2] as i64, h.rect[3] as i64])
    };
    let visible = vec![Flag::Enabled, Flag::Visible];
    let accounts: Vec<Value> = model.accounts.iter().map(|a| json!({"login": a.login, "name": a.full_name, "uid": a.uid})).collect();
    let root = json!({
        "screen": screen_key(model.screen),
        "accounts": accounts,
        "selected": model.account().map(|a| a.login.clone()),
        "box": model.box_login,
        "focus": model.focus.key(),
        "message": model.message,
        "notice": model.notice,
        "pending": model.pending,
        "accepted": model.accepted,
    });
    let mut children = Vec::new();
    if model.screen == Screen::Login {
        let mut flags = visible.clone();
        if model.focus == Focus::Accounts {
            flags.push(Flag::Focused);
        }
        children.push(node("accounts", Some("greeter"), Role::List, "Accounts", json!({"selected": model.selected}), all, flags));
    }
    for (focus, label, length) in fields(model) {
        let mut flags = vec![Flag::Enabled, Flag::Visible, Flag::Editable];
        if model.focus == focus {
            flags.push(Flag::Focused);
        }
        let r = bounds(&|t| matches!(t, Target::Control(f) if *f == focus));
        children.push(node(focus.key(), Some("greeter"), Role::Textfield, label, json!({"secret": true, "length": length}), r, flags));
    }
    let mut flags = vec![Flag::Visible];
    if !model.pending && !model.accepted {
        flags.push(Flag::Enabled);
    }
    if model.focus == Focus::Submit {
        flags.push(Flag::Focused);
    }
    let r = bounds(&|t| matches!(t, Target::Control(Focus::Submit)));
    children.push(node("submit", Some("greeter"), Role::Button, words(model).1, json!({}), r, flags));
    win.set_tree(Tree { root: node("greeter", None, Role::Window, "Log In", root, all, visible), children });
}
