//! bprefs: Preferences, the desktop's settings app (docs/users/design.md,
//! "Preferences"). It runs as the user. A pane list on the left chooses the
//! pane on the right; each pane shows the live system state, read again after
//! a change, and a change that needs root goes through bprefs-helper with
//! the user's own password.
//!
//!   bprefs [--pane about|users|network]
//!
//! Keys: Tab and Shift+Tab move the focus, Up and Down choose a pane, an
//! account, or an interface, Enter presses the focused button or applies a
//! sheet, Space ticks a box, Escape closes a sheet, and Ctrl+Q quits.
#[path = "bprefs/about.rs"]
mod about;
#[path = "bprefs/app.rs"]
mod app;
#[path = "bprefs/helper_client.rs"]
mod helper_client;
#[path = "bprefs_helper/netconf.rs"]
mod netconf;
#[path = "bprefs/network.rs"]
mod network;
#[path = "bprefs_helper/rules.rs"]
mod rules;
#[path = "bprefs/secret_dialog.rs"]
mod secret_dialog;
#[path = "bprefs_helper/wire.rs"]
mod wire;

use app::{App, Button, Focus, Key, Loaded, Pane, Users, BUTTONS, NET_BUTTONS, PANES};
use breengel::tree::{Flag, Node, Role, Tree};
use breengel::{CachedFont, Event, Handled, Window};
use libbui::text::ScaledText;
use libbui::Theme;
use libgfx::bitmap_font;
use libgfx::color::Color;
use libgfx::shapes;
use libgfx::surface::{Rect as Clip, Surface};
use libgfx::ttf_font;
use serde_json::{json, Value};

const WIN_W: u32 = 760;
const WIN_H: u32 = 520;
const SIDEBAR_W: i32 = 180;
const ROW_H: i32 = 30;
const CONTENT_X: i32 = 200;
const VISIBLE_USERS: usize = 7;
const BUTTON_W: i32 = 160;
const BUTTON_H: i32 = 30;
const SHEET_W: i32 = 480;
const FIELD_H: i32 = 28;
/// Keys that only modify others.
const MODIFIER_KEYS: [u32; 8] = [29, 42, 54, 56, 97, 100, 125, 126];

/// Interfaces the network pane's list shows at once.
const VISIBLE_IFACES: usize = 3;
/// How often the network pane reads again while the DHCP client works.
const NETWORK_FOLLOW: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Clone, Copy)]
enum Target {
    Pane(Pane),
    User(usize),
    Iface(usize),
    Control(Focus),
}

#[derive(Clone, Copy)]
struct Hit {
    target: Target,
    rect: [i32; 4],
}

fn contains(r: [i32; 4], x: i32, y: i32) -> bool {
    x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]
}

fn display_mode() -> Result<(u32, u32, u32), String> {
    libbreenix::gpu::current_mode().map(|m| (m.width, m.height, m.scale)).map_err(|e| format!("display mode: {e}"))
}

fn load(uid: u32) -> (Loaded<about::About>, Loaded<Users>) {
    let about = match about::read(display_mode()) {
        Ok(about) => Loaded::Ready(about),
        Err(e) => Loaded::Failed(e),
    };
    let read = |path: &str| std::fs::read(path).map_err(|e| format!("{path}: {e}"));
    let users = match read("/etc/passwd").and_then(|p| Ok((p, read("/etc/group")?))) {
        Ok((passwd, group)) => Loaded::Ready(Users::new(uid, passwd, group)),
        Err(e) => Loaded::Failed(e),
    };
    (about, users)
}

fn load_network() -> Loaded<network::Network> {
    match network::read() {
        Ok(network) => Loaded::Ready(network),
        Err(e) => Loaded::Failed(e),
    }
}

/// A frame's text, drawn after its shapes, each run clipped to its area.
#[derive(Default)]
struct Text {
    runs: Vec<(String, i32, i32, Color, [i32; 4])>,
}

impl Text {
    fn push(&mut self, text: impl Into<String>, x: i32, y: i32, color: Color, clip: [i32; 4]) {
        self.runs.push((text.into(), x, y, color, clip));
    }
    fn finish(self, fb: &mut Surface, font: Option<&mut CachedFont>, size: f32) {
        if let Some(font) = font {
            let runs: Vec<ttf_font::TextRun<'_>> = self
                .runs
                .iter()
                .map(|(text, x, y, fg, c)| ttf_font::TextRun { bytes: text.as_bytes(), x: *x, y: *y, size, fg: *fg, clip: Clip::new(c[0], c[1], c[2], c[3]) })
                .collect();
            ttf_font::draw_runs(fb, font, &runs);
        } else {
            let (_, raster) = libbui::text::scaled_font(16.0, fb.ui_scale());
            for (text, x, y, fg, c) in self.runs {
                fb.push_clip(Clip::new(c[0], c[1], c[2], c[3]));
                bitmap_font::draw_text_at(fb, text.as_bytes(), x.max(0) as usize, y.max(0) as usize, fg, raster);
                fb.pop_clip();
            }
        }
    }
}

struct Painter<'a> {
    t: &'a ScaledText,
    w: i32,
    h: i32,
}

impl Painter<'_> {
    fn px(&self, n: i32) -> i32 {
        self.t.px(n)
    }
    fn rect(&self, x: i32, y: i32, w: i32, h: i32) -> [i32; 4] {
        [self.px(x), self.px(y), self.px(w), self.px(h)]
    }
    /// The text baseline offset that centres one line in a box of `h` device pixels.
    fn middle(&self, h: i32) -> i32 {
        (h - self.t.line_h) / 2
    }
}

fn fill(fb: &mut Surface, r: [i32; 4], color: Color) {
    shapes::fill_rect(fb, r[0], r[1], r[2], r[3], color);
}

fn outline(fb: &mut Surface, r: [i32; 4], color: Color) {
    shapes::draw_rect(fb, r[0], r[1], r[2], r[3], color);
}

fn ring(fb: &mut Surface, r: [i32; 4], p: &Painter<'_>) {
    let g = p.px(2);
    outline(fb, [r[0] - g, r[1] - g, r[2] + 2 * g, r[3] + 2 * g], Theme::active().focus_ring);
}

fn button(fb: &mut Surface, text: &mut Text, p: &Painter<'_>, r: [i32; 4], label: &str, enabled: bool, focused: bool) {
    let theme = Theme::active();
    fill(fb, r, theme.widget_bg);
    outline(fb, r, theme.border);
    if focused {
        ring(fb, r, p);
    }
    let color = if enabled { theme.text_primary } else { theme.text_secondary };
    text.push(label, r[0] + p.px(10), r[1] + p.middle(r[3]), color, r);
}

fn button_label(app: &App, b: Button) -> &'static str {
    match b {
        Button::ChangePassword => "Change Password\u{2026}",
        Button::AddUser => "Add User\u{2026}",
        Button::SetPassword => "Set Password\u{2026}",
        Button::Admin if app.selected_row().is_some_and(|r| r.admin) => "Make Standard\u{2026}",
        Button::Admin => "Make Administrator\u{2026}",
        Button::Remove => "Remove User\u{2026}",
        Button::UseDhcp => "Use DHCP\u{2026}",
        Button::SetStatic => "Static Address\u{2026}",
        Button::SetDns => "DNS Servers\u{2026}",
        Button::SetHostname => "Host Name\u{2026}",
    }
}

/// The distinct reasons the network pane's buttons are unavailable.
fn net_disabled_messages(app: &App) -> Vec<String> {
    let mut messages: Vec<String> = Vec::new();
    for why in NET_BUTTONS.iter().filter_map(|b| app.net_disabled(*b)) {
        let message = format!("{}.", capitalized(why.message()));
        if !messages.contains(&message) {
            messages.push(message);
        }
    }
    messages
}

/// How an interface is configured, for the list: its stanza's method, or,
/// without a stanza, how the kernel configured it at boot.
fn method_label(iface: &network::Iface, pnp: &network::Pnp) -> String {
    match (&iface.configured, pnp.dhcp) {
        (Some(c), _) if c.method == "dhcp" => "DHCP".into(),
        (Some(c), _) if c.method == "static" => "Static".into(),
        (Some(c), _) => c.method.clone(),
        (None, true) => "DHCP (boot)".into(),
        (None, false) => "Manual (boot)".into(),
    }
}

/// The network pane's lines above the interface list.
fn network_rows(n: &network::Network) -> Vec<(&'static str, String)> {
    let list = |v: &[String]| if v.is_empty() { "None".to_string() } else { v.join(", ") };
    let gateway = n.gateway.as_ref().map_or_else(|| "None".to_string(), |(gw, dev)| format!("{gw} on {dev}"));
    let client = n.client.as_ref().map_or_else(
        || if n.pnp.dhcp { "DHCP".to_string() } else { "Manual".to_string() },
        |c| match &c.address {
            Some(address) => format!("{} ({address})", c.state),
            None => c.state.clone(),
        },
    );
    vec![("Host name", n.hostname.clone()), ("DNS servers", list(&n.nameservers)), ("Gateway", gateway), ("DHCP client", client)]
}

fn network_top() -> i32 {
    48 + 4 * (ROW_H - 4) + 8
}

fn net_buttons_top() -> i32 {
    network_top() + ROW_H * VISIBLE_IFACES as i32 + 16
}

/// The distinct reasons the users pane's buttons are unavailable, as sentences.
fn disabled_messages(app: &App) -> Vec<String> {
    let mut messages: Vec<String> = Vec::new();
    for why in BUTTONS.iter().filter_map(|b| app.disabled(*b)) {
        let message = format!("{}.", capitalized(why.message()));
        if !messages.contains(&message) {
            messages.push(message);
        }
    }
    messages
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

fn button_rect(p: &Painter<'_>, i: usize, top: i32) -> [i32; 4] {
    let (col, row) = ((i % 3) as i32, (i / 3) as i32);
    p.rect(CONTENT_X + col * (BUTTON_W + 10), top + row * (BUTTON_H + 10), BUTTON_W, BUTTON_H)
}

fn users_top() -> i32 {
    84
}

fn buttons_top() -> i32 {
    users_top() + ROW_H * (VISIBLE_USERS as i32 + 1) + 16
}

fn about_rows(about: &about::About) -> Vec<(&'static str, String)> {
    let or_error = |r: &Result<String, String>| r.clone().unwrap_or_else(|e| format!("unavailable: {e}"));
    let devices = |r: &Result<Vec<String>, String>| match r {
        Ok(lines) => format!("{} found", lines.len()),
        Err(e) => format!("unavailable: {e}"),
    };
    vec![
        ("Kernel", about.kernel.clone()),
        ("Userland", or_error(&about.userland)),
        ("Machine", about.machine.to_string()),
        ("Processors", about.processors.as_ref().map(|n| n.to_string()).unwrap_or_else(|e| format!("unavailable: {e}"))),
        ("Memory", format!("{} kB", about.memory_kb)),
        ("Display", about.display.as_ref().map(|(w, h, s)| format!("{w} \u{00d7} {h}, scale {s}")).unwrap_or_else(|e| format!("unavailable: {e}"))),
        ("PCI devices", devices(&about.pci)),
        ("USB devices", devices(&about.usb)),
    ]
}

/// Draw the window and return what each area does when clicked.
fn render(fb: &mut Surface, app: &App, t: &ScaledText, font: &mut Option<CachedFont>) -> Vec<Hit> {
    let theme = Theme::active();
    let p = Painter { t, w: fb.width() as i32, h: fb.height() as i32 };
    let mut hits = Vec::new();
    let mut text = Text::default();
    fb.clear(theme.panel_bg);

    // The pane list.
    let sidebar = [0, 0, p.px(SIDEBAR_W), p.h];
    fill(fb, sidebar, theme.widget_bg);
    for (i, pane) in PANES.iter().enumerate() {
        let r = p.rect(8, 12 + i as i32 * ROW_H, SIDEBAR_W - 16, ROW_H - 4);
        let chosen = *pane == app.pane;
        if chosen {
            fill(fb, r, theme.accent);
        }
        let color = if chosen { theme.text_active } else { theme.text_primary };
        text.push(pane.title(), r[0] + p.px(10), r[1] + p.middle(r[3]), color, r);
        hits.push(Hit { target: Target::Pane(*pane), rect: r });
    }
    if app.focus == Focus::Panes && app.sheet.is_none() {
        ring(fb, p.rect(8, 12, SIDEBAR_W - 16, ROW_H * PANES.len() as i32 - 4), &p);
    }

    // The pane.
    let content = [p.px(CONTENT_X), 0, p.w - p.px(CONTENT_X + 16), p.h];
    text.push(app.pane.title(), p.px(CONTENT_X), p.px(16), theme.text_primary, content);
    let failed = |fb: &mut Surface, text: &mut Text, hits: &mut Vec<Hit>, error: &str| {
        text.push(error, p.px(CONTENT_X), p.px(56), theme.text_secondary, content);
        let r = p.rect(CONTENT_X, 90, 120, BUTTON_H);
        button(fb, text, &p, r, "Retry", true, app.focus == Focus::Retry && app.sheet.is_none());
        hits.push(Hit { target: Target::Control(Focus::Retry), rect: r });
    };
    match (app.pane, &app.about, &app.users) {
        (Pane::About, Loaded::Failed(e), _) | (Pane::Users, _, Loaded::Failed(e)) => failed(fb, &mut text, &mut hits, e),
        (Pane::About, Loaded::Ready(about), _) => {
            for (i, (label, value)) in about_rows(about).into_iter().enumerate() {
                let y = p.px(56 + i as i32 * (ROW_H - 4));
                text.push(label, p.px(CONTENT_X), y, theme.text_secondary, content);
                let value_x = p.px(CONTENT_X + 120);
                text.push(value, value_x, y, theme.text_primary, [value_x, 0, p.w - value_x - p.px(16), p.h]);
            }
        }
        (Pane::Users, _, Loaded::Ready(users)) => {
            let me = match (&users.me, users.me_admin) {
                (Some(me), admin) => format!("Signed in as {} ({})", String::from_utf8_lossy(&me.name), if admin { "Administrator" } else { "Standard" }),
                (None, _) => format!("Signed in as user ID {}", app.uid),
            };
            text.push(me, p.px(CONTENT_X), p.px(48), theme.text_secondary, content);
            let list = p.rect(CONTENT_X, users_top(), 3 * BUTTON_W + 20, ROW_H * VISIBLE_USERS as i32);
            fill(fb, list, theme.widget_bg);
            outline(fb, list, theme.border);
            if app.focus == Focus::Users && app.sheet.is_none() {
                ring(fb, list, &p);
            }
            let first = app.selected.saturating_sub(VISIBLE_USERS - 1);
            for (row_index, row) in users.rows.iter().enumerate().skip(first).take(VISIBLE_USERS) {
                let r = p.rect(CONTENT_X, users_top() + (row_index - first) as i32 * ROW_H, 3 * BUTTON_W + 20, ROW_H);
                if row_index == app.selected {
                    fill(fb, r, theme.widget_bg_active);
                }
                let y = r[1] + p.middle(r[3]);
                let name = if row.full_name.is_empty() { row.login.clone() } else { row.full_name.clone() };
                text.push(name, r[0] + p.px(8), y, theme.text_primary, [r[0], r[1], p.px(200), r[3]]);
                text.push(row.login.clone(), r[0] + p.px(216), y, theme.text_secondary, [r[0] + p.px(216), r[1], p.px(150), r[3]]);
                if row.admin {
                    text.push("Administrator", r[0] + p.px(372), y, theme.text_secondary, r);
                }
                hits.push(Hit { target: Target::User(row_index), rect: r });
            }
            if users.rows.is_empty() {
                text.push("No user accounts", list[0] + p.px(8), list[1] + p.px(6), theme.text_secondary, list);
            }
            for (i, b) in BUTTONS.iter().enumerate() {
                let r = button_rect(&p, i, buttons_top());
                let enabled = app.disabled(*b).is_none();
                button(fb, &mut text, &p, r, button_label(app, *b), enabled, app.focus == Focus::Button(*b) && app.sheet.is_none());
                if enabled {
                    hits.push(Hit { target: Target::Control(Focus::Button(*b)), rect: r });
                }
            }
            // Why the unavailable buttons are unavailable.
            let hint = disabled_messages(app).join(" ");
            text.push(hint, p.px(CONTENT_X), p.px(buttons_top() + 2 * (BUTTON_H + 10) + 4), theme.text_secondary, content);
        }
        (Pane::Network, _, _) => match &app.network {
            Loaded::Failed(e) => failed(fb, &mut text, &mut hits, e),
            Loaded::Ready(n) => {
                for (i, (label, value)) in network_rows(n).into_iter().enumerate() {
                    let y = p.px(48 + i as i32 * (ROW_H - 4));
                    text.push(label, p.px(CONTENT_X), y, theme.text_secondary, content);
                    let value_x = p.px(CONTENT_X + 120);
                    text.push(value, value_x, y, theme.text_primary, [value_x, 0, p.w - value_x - p.px(16), p.h]);
                }
                let list = p.rect(CONTENT_X, network_top(), 3 * BUTTON_W + 20, ROW_H * VISIBLE_IFACES as i32);
                fill(fb, list, theme.widget_bg);
                outline(fb, list, theme.border);
                if app.focus == Focus::Interfaces && app.sheet.is_none() {
                    ring(fb, list, &p);
                }
                let first = app.iface_selected.saturating_sub(VISIBLE_IFACES - 1);
                for (i, iface) in n.interfaces.iter().enumerate().skip(first).take(VISIBLE_IFACES) {
                    let r = p.rect(CONTENT_X, network_top() + (i - first) as i32 * ROW_H, 3 * BUTTON_W + 20, ROW_H);
                    if i == app.iface_selected {
                        fill(fb, r, theme.widget_bg_active);
                    }
                    let y = r[1] + p.middle(r[3]);
                    let name = if iface.up { iface.name.clone() } else { format!("{} (down)", iface.name) };
                    text.push(name, r[0] + p.px(8), y, theme.text_primary, [r[0], r[1], p.px(120), r[3]]);
                    let addresses = if iface.addresses.is_empty() { "No address".to_string() } else { iface.addresses.join(", ") };
                    text.push(addresses, r[0] + p.px(136), y, theme.text_primary, [r[0] + p.px(136), r[1], p.px(220), r[3]]);
                    text.push(method_label(iface, &n.pnp), r[0] + p.px(372), y, theme.text_secondary, r);
                    hits.push(Hit { target: Target::Iface(i), rect: r });
                }
                if n.interfaces.is_empty() {
                    text.push("No network interfaces", list[0] + p.px(8), list[1] + p.px(6), theme.text_secondary, list);
                }
                for (i, b) in NET_BUTTONS.iter().enumerate() {
                    let r = button_rect(&p, i, net_buttons_top());
                    let enabled = app.available(*b);
                    button(fb, &mut text, &p, r, button_label(app, *b), enabled, app.focus == Focus::Button(*b) && app.sheet.is_none());
                    if enabled {
                        hits.push(Hit { target: Target::Control(Focus::Button(*b)), rect: r });
                    }
                }
                let hint = net_disabled_messages(app).join(" ");
                text.push(hint, p.px(CONTENT_X), p.px(net_buttons_top() + 2 * (BUTTON_H + 10) + 4), theme.text_secondary, content);
            }
        },
    }
    text.push(app.status.clone(), p.px(CONTENT_X), p.h - p.px(32), theme.text_secondary, content);
    text.finish(fb, font.as_mut(), t.size);

    // A sheet covers the window; only its controls take clicks.
    let Some(sheet) = &app.sheet else { return hits };
    hits.clear();
    let mut text = Text::default();
    let rows = sheet.fields.len() as i32 + i32::from(sheet.admin.is_some());
    let sheet_h = 110 + rows * (FIELD_H + 12) + BUTTON_H + 24;
    let s = p.rect((WIN_W as i32 - SHEET_W) / 2, ((WIN_H as i32 - sheet_h) / 2).max(8), SHEET_W, sheet_h);
    fill(fb, s, theme.panel_bg);
    outline(fb, s, theme.border);
    let inner = |x: i32, y: i32, w: i32, h: i32| [s[0] + p.px(x), s[1] + p.px(y), p.px(w), p.px(h)];
    text.push(sheet.title.clone(), s[0] + p.px(16), s[1] + p.px(14), theme.text_primary, s);
    text.push(sheet.message.clone(), s[0] + p.px(16), s[1] + p.px(40), theme.text_secondary, s);
    let note = if sheet.pending { Some("Working\u{2026}".to_string()) } else { sheet.error.clone() };
    if let Some(note) = note {
        text.push(note, s[0] + p.px(16), s[1] + p.px(64), theme.text_primary, s);
    }
    for (i, field) in sheet.fields.iter().enumerate() {
        let y = 96 + i as i32 * (FIELD_H + 12);
        text.push(field.label, s[0] + p.px(16), s[1] + p.px(y) + p.middle(p.px(FIELD_H)), theme.text_secondary, s);
        let r = inner(170, y, SHEET_W - 186, FIELD_H);
        fill(fb, r, theme.widget_bg);
        outline(fb, r, theme.border);
        if app.focus == Focus::Field(i) {
            ring(fb, r, &p);
        }
        text.push(field.shown(), r[0] + p.px(6), r[1] + p.middle(r[3]), theme.text_primary, r);
        hits.push(Hit { target: Target::Control(Focus::Field(i)), rect: r });
    }
    if let Some(admin) = sheet.admin {
        let y = 96 + sheet.fields.len() as i32 * (FIELD_H + 12);
        let b = inner(170, y + (FIELD_H - 14) / 2, 14, 14);
        if admin {
            fill(fb, b, theme.accent);
            shapes::draw_line(fb, b[0] + p.px(3), b[1] + p.px(7), b[0] + p.px(5), b[1] + p.px(10), theme.text_primary);
            shapes::draw_line(fb, b[0] + p.px(5), b[1] + p.px(10), b[0] + p.px(11), b[1] + p.px(3), theme.text_primary);
        }
        outline(fb, b, theme.border);
        let area = inner(170, y, 200, FIELD_H);
        if app.focus == Focus::Check {
            ring(fb, area, &p);
        }
        text.push("Administrator", b[0] + p.px(22), area[1] + p.middle(area[3]), theme.text_primary, area);
        hits.push(Hit { target: Target::Control(Focus::Check), rect: area });
    }
    let by = sheet_h - BUTTON_H - 16;
    let ok = inner(SHEET_W - 2 * 120 - 16, by, 110, BUTTON_H);
    let cancel = inner(SHEET_W - 120 - 6, by, 110, BUTTON_H);
    button(fb, &mut text, &p, ok, sheet.confirm, !sheet.pending, app.focus == Focus::Ok);
    button(fb, &mut text, &p, cancel, "Cancel", !sheet.pending, app.focus == Focus::Cancel);
    hits.push(Hit { target: Target::Control(Focus::Ok), rect: ok });
    hits.push(Hit { target: Target::Control(Focus::Cancel), rect: cancel });
    text.finish(fb, font.as_mut(), t.size);
    hits
}

fn node(key: &str, parent: Option<&str>, role: Role, name: &str, value: Value, bounds: [i64; 4], flags: Vec<Flag>) -> Node {
    Node { key: key.into(), parent: parent.map(Into::into), role, name: name.into(), value, bounds, clip: bounds, flags }
}

fn focus_key(app: &App) -> String {
    match (app.focus, &app.sheet) {
        (Focus::Field(i), Some(sheet)) => sheet.fields.get(i).map_or_else(|| app.focus.key(), |f| f.key.to_string()),
        (focus, _) => focus.key(),
    }
}

/// The UI tree: roles, labels, and values for each control. A secret field
/// reports its length in place of its value.
fn publish(win: &mut Window, app: &App, hits: &[Hit]) {
    let all = [0, 0, i64::from(win.width()), i64::from(win.height())];
    let bounds = |find: &dyn Fn(&Target) -> bool| {
        hits.iter().find(|h| find(&h.target)).map_or(all, |h| [h.rect[0] as i64, h.rect[1] as i64, h.rect[2] as i64, h.rect[3] as i64])
    };
    let visible = vec![Flag::Enabled, Flag::Visible];
    let root_value = json!({
        "pane": app.pane.key(),
        "focus": focus_key(app),
        "status": app.status,
        "uid": app.uid,
        "sheet": app.sheet.as_ref().map(|s| s.kind.key()),
    });
    let mut children = vec![node(
        "panes",
        Some("prefs"),
        Role::List,
        "Panes",
        json!({"rows": PANES.iter().map(|p| p.title()).collect::<Vec<_>>(), "selected": PANES.iter().position(|p| *p == app.pane)}),
        all,
        visible.clone(),
    )];
    match (app.pane, &app.about, &app.users) {
        (Pane::About, Loaded::Failed(e), _) | (Pane::Users, _, Loaded::Failed(e)) => {
            children.push(node(app.pane.key(), Some("prefs"), Role::Status, app.pane.title(), json!({"error": e}), all, visible.clone()));
        }
        (Pane::About, Loaded::Ready(a), _) => {
            let lines = |r: &Result<Vec<String>, String>| match r {
                Ok(lines) => json!({"lines": lines}),
                Err(e) => json!({"error": e}),
            };
            let value = json!({
                "error": Value::Null,
                "kernel": a.kernel,
                "userland": a.userland.as_ref().ok(),
                "machine": a.machine,
                "processors": a.processors.as_ref().ok(),
                "memory_kb": a.memory_kb,
                "display": a.display.as_ref().ok().map(|(w, h, s)| json!({"width": w, "height": h, "scale": s})),
                "pci": lines(&a.pci),
                "usb": lines(&a.usb),
            });
            children.push(node("about", Some("prefs"), Role::Status, "About", value, all, visible.clone()));
        }
        (Pane::Users, _, Loaded::Ready(users)) => {
            let rows: Vec<Value> = users.rows.iter().map(|r| json!({"login": r.login, "name": r.full_name, "uid": r.uid, "admin": r.admin})).collect();
            let me = users.me.as_ref().map(|m| json!({"name": String::from_utf8_lossy(&m.name), "uid": m.uid}));
            let value = json!({"error": Value::Null, "me": me, "admin": users.me_admin, "rows": rows, "selected": app.selected});
            children.push(node("users", Some("prefs"), Role::List, "Users", value, all, visible.clone()));
            for b in BUTTONS {
                let why = app.disabled(b);
                let mut flags = vec![Flag::Visible];
                if why.is_none() {
                    flags.push(Flag::Enabled);
                }
                if app.focus == Focus::Button(b) {
                    flags.push(Flag::Focused);
                }
                let r = bounds(&|t| matches!(t, Target::Control(Focus::Button(x)) if *x == b));
                children.push(node(b.key(), Some("users"), Role::Button, button_label(app, b), json!({"enabled": why.is_none(), "disabled": why.map(|w| w.reason()), "why": why.map(|w| w.message())}), r, flags));
            }
        }
        (Pane::Network, _, _) => match &app.network {
            Loaded::Failed(e) => {
                children.push(node("network", Some("prefs"), Role::Status, "Network", json!({"error": e}), all, visible.clone()));
            }
            Loaded::Ready(n) => {
                let interfaces: Vec<Value> = n
                    .interfaces
                    .iter()
                    .map(|i| {
                        let configured = i.configured.as_ref().map(|c| json!({"method": c.method, "address": c.address, "netmask": c.netmask, "gateway": c.gateway, "auto": c.auto}));
                        json!({"name": i.name, "up": i.up, "addresses": i.addresses, "configured": configured})
                    })
                    .collect();
                let client = n.client.as_ref().map(|c| json!({"state": c.state, "address": c.address, "pending": c.pending, "last_result": c.last_result}));
                let value = json!({
                    "error": Value::Null,
                    "interfaces": interfaces,
                    "selected": app.iface_selected,
                    "gateway": n.gateway.as_ref().map(|(gw, dev)| json!({"address": gw, "dev": dev})),
                    "pnp": {"proto": if n.pnp.dhcp { "dhcp" } else { "manual" }, "nameservers": n.pnp.nameservers},
                    "dhcp": client,
                    "nameservers": n.nameservers,
                    "hostname": n.hostname,
                });
                children.push(node("network", Some("prefs"), Role::List, "Network", value, all, visible.clone()));
                for b in NET_BUTTONS {
                    let why = app.net_disabled(b);
                    let mut flags = vec![Flag::Visible];
                    if why.is_none() {
                        flags.push(Flag::Enabled);
                    }
                    if app.focus == Focus::Button(b) {
                        flags.push(Flag::Focused);
                    }
                    let r = bounds(&|t| matches!(t, Target::Control(Focus::Button(x)) if *x == b));
                    children.push(node(b.key(), Some("network"), Role::Button, button_label(app, b), json!({"enabled": why.is_none(), "disabled": why.map(|w| w.reason()), "why": why.map(|w| w.message())}), r, flags));
                }
            }
        },
    }
    if let Some(sheet) = &app.sheet {
        let fields: Vec<Value> = sheet
            .fields
            .iter()
            .map(|f| if f.is_secret() { json!({"key": f.key, "label": f.label, "secret": true, "length": f.shown().chars().count()}) } else { json!({"key": f.key, "label": f.label, "secret": false, "text": String::from_utf8_lossy(f.bytes())}) })
            .collect();
        let value = json!({
            "kind": sheet.kind.key(),
            "login": sheet.login,
            "message": sheet.message,
            "fields": fields,
            "admin": sheet.admin,
            "error": sheet.error,
            "pending": sheet.pending,
        });
        children.push(node("sheet", Some("prefs"), Role::Dialog, &sheet.title, value, all, visible.clone()));
        for (i, f) in sheet.fields.iter().enumerate() {
            let mut flags = vec![Flag::Enabled, Flag::Visible, Flag::Editable];
            if app.focus == Focus::Field(i) {
                flags.push(Flag::Focused);
            }
            let r = bounds(&|t| matches!(t, Target::Control(Focus::Field(x)) if *x == i));
            let value = if f.is_secret() { json!({"secret": true, "length": f.shown().chars().count()}) } else { json!({"secret": false, "text": String::from_utf8_lossy(f.bytes())}) };
            children.push(node(f.key, Some("sheet"), Role::Textfield, f.label, value, r, flags));
        }
    }
    win.set_tree(Tree { root: node("prefs", None, Role::Window, "Preferences", root_value, all, visible), children });
}

fn key_of(keycode: u32, shift: bool) -> Option<Key> {
    Some(match keycode {
        15 if shift => Key::BackTab,
        15 => Key::Tab,
        103 => Key::Up,
        108 => Key::Down,
        28 | 96 => Key::Enter,
        1 => Key::Escape,
        57 => Key::Space,
        14 => Key::Backspace,
        _ => return None,
    })
}

fn click(app: &mut App, hits: &[Hit], x: i32, y: i32) {
    let Some(hit) = hits.iter().rev().find(|h| contains(h.rect, x, y)) else { return };
    match hit.target {
        Target::Pane(pane) => app.choose_pane(pane),
        Target::User(i) => {
            app.selected = i;
            app.focus = Focus::Users;
        }
        Target::Iface(i) => {
            app.iface_selected = i;
            app.focus = Focus::Interfaces;
        }
        Target::Control(focus) => {
            app.focus = focus;
            match focus {
                Focus::Check => app.key(Key::Space),
                Focus::Field(_) => {}
                _ => app.activate(focus),
            }
        }
    }
    app.settle_focus();
}

fn quit(mut app: App) -> ! {
    if let Some(sheet) = app.sheet.as_mut() {
        sheet.clear_secrets();
    }
    drop(app);
    std::process::exit(0)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut pane = Pane::About;
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--pane", Some(name)) if Pane::from_key(&name).is_some() => pane = Pane::from_key(&name).unwrap_or(Pane::About),
            _ => {
                eprintln!("usage: bprefs [--pane about|users|network]");
                std::process::exit(2);
            }
        }
    }
    let uid = bu_sys::user_ids().0;
    let (about, users) = load(uid);
    let mut app = App::new(uid, pane, about, users);
    app.replace_network(load_network());
    let mut network_read = std::time::Instant::now();

    let mut win = Window::new(b"Preferences", WIN_W, WIN_H).unwrap_or_else(|e| {
        eprintln!("bprefs: window: {e}");
        std::process::exit(1)
    });
    let scale = win.surface().map(|fb| fb.ui_scale()).unwrap_or(1);
    if scale != 1 {
        if let Err(e) = win.apply_resize(WIN_W * scale, WIN_H * scale) {
            eprintln!("bprefs: resize: {e}");
        }
    }
    let mut font = win.take_display_font();
    let mut font_size = if win.display_size() >= 6.0 { win.display_size() } else { 14.0 };
    let mut hits: Vec<Hit> = Vec::new();
    let mut pending: Option<helper_client::Pending> = None;
    let mut redraw = true;
    loop {
        if redraw {
            let t = ScaledText::new(font.as_ref(), font_size, scale);
            match win.surface() {
                Ok(fb) => hits = render(fb, &app, &t, &mut font),
                Err(e) => {
                    eprintln!("bprefs: surface: {e}");
                    std::process::exit(1);
                }
            }
            publish(&mut win, &app, &hits);
            if let Err(e) = win.present() {
                eprintln!("bprefs: present: {e}");
            }
            redraw = false;
        }
        let mut close = false;
        let mut resize = None;
        let mut reload_font = false;
        let mut changed = false;
        let mut serial = false;
        let count = match win.wait_dispatch(100_000_000, |delivered| {
            serial |= delivered.serial != 0;
            match delivered.event.clone() {
                Event::KeyPress { keycode, modifiers, .. } => {
                    if MODIFIER_KEYS.contains(&keycode) {
                        return Handled::NoChange;
                    }
                    if modifiers.ctrl && keycode == 16 {
                        close = true;
                    } else if let Some(key) = key_of(keycode, modifiers.shift) {
                        app.key(key);
                    }
                }
                // bwm also sends control text after Tab and Enter.
                Event::Text { text } if !text.chars().all(char::is_control) => app.text(&text),
                Event::MouseButton { button: breengel::buttons::LEFT, pressed: true, x, y } => click(&mut app, &hits, x, y),
                Event::CloseRequested => close = true,
                Event::ResizeRequested { width, height } => resize = Some((width, height)),
                Event::FontChanged => reload_font = true,
                Event::Resized { .. } => {}
                _ => return Handled::NoChange,
            }
            changed = true;
            Handled::Redraw
        }) {
            Ok(count) => count,
            Err(libbreenix::error::Error::Os(libbreenix::errno::Errno::ETIMEDOUT)) => 0,
            Err(e) => {
                eprintln!("bprefs: dispatch: {e}");
                std::process::exit(1);
            }
        };
        if close {
            quit(app);
        }
        if let Some((w, h)) = resize {
            if let Err(e) = win.apply_resize(w, h) {
                eprintln!("bprefs: resize: {e}");
            }
        }
        if reload_font {
            win.put_display_font(font.take());
            font = win.take_display_font();
            font_size = if win.display_size() >= 6.0 { win.display_size() } else { 14.0 };
        }
        if app.submit {
            app.submit = false;
            let started = app.run().map(|run| helper_client::Pending::start(run.op, &run.fields));
            match started {
                Some(Ok(running)) => {
                    pending = Some(running);
                    app.started();
                }
                Some(Err(e)) => app.finished(Err(e)),
                None => app.finished(Err("the request has the wrong fields".into())),
            }
        }
        if let Some(running) = pending.as_mut() {
            if let Some(result) = running.poll() {
                pending = None;
                app.finished(result);
                redraw = true;
            }
        }
        if app.reload {
            app.reload = false;
            let (about, users) = load(uid);
            app.replace(about, users);
            app.replace_network(load_network());
            network_read = std::time::Instant::now();
            redraw = true;
        }
        // While the DHCP client works toward a lease, follow it, so the pane
        // shows the lease it gets without a Retry.
        if app.network_working() && app.sheet.is_none() && network_read.elapsed() >= NETWORK_FOLLOW {
            app.replace_network(load_network());
            network_read = std::time::Instant::now();
            redraw = true;
        }
        redraw |= changed;
        if !redraw && count != 0 && serial {
            if let Err(e) = win.commit_no_change() {
                eprintln!("bprefs: commit: {e}");
            }
        }
    }
}
