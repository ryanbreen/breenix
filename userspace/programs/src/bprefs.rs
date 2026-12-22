//! bprefs: Preferences, the desktop's settings app (docs/users/design.md,
//! "Preferences"). It runs as the user. A pane list on the left chooses the
//! pane on the right; each pane shows the live system state, read again after
//! a change, and a change that needs root goes through bprefs-helper with
//! the user's own password.
//!
//!   bprefs [--pane about|users|network|datetime]
//!
//! Keys: Tab and Shift+Tab move the focus, Up and Down choose a pane, an
//! account, or an interface, Enter presses the focused button or applies a
//! sheet, Space ticks a box, Escape closes a sheet, and Ctrl+Q quits.
#[path = "bprefs/about.rs"]
mod about;
#[path = "bprefs/app.rs"]
mod app;
#[path = "bprefs/datetime.rs"]
mod datetime;
#[path = "bprefs/helper_client.rs"]
mod helper_client;
#[path = "bprefs_helper/netconf.rs"]
mod netconf;
#[path = "bprefs/network.rs"]
mod network;
mod network_time;
#[path = "bprefs_helper/rules.rs"]
mod rules;
#[path = "bprefs/secret_dialog.rs"]
mod secret_dialog;
#[path = "bprefs_helper/timeconf.rs"]
mod timeconf;
#[path = "bprefs_helper/wire.rs"]
mod wire;

use app::{App, Button, Focus, Key, Loaded, Pane, Users, BUTTONS, MANUAL_TIME_LASTS, NET_BUTTONS, PANES, TIME_BUTTONS};
use breengel::tree::{Flag, Node, Role, Tree};
use breengel::{CachedFont, Event, Handled, Window};
use libbui::text::ScaledText;
use libbui::Theme;
use libgfx::bitmap_font;
use libgfx::color::Color;
use libgfx::shapes;
use libgfx::smooth;
use libgfx::surface::{Rect as Clip, Surface};
use libgfx::ttf_font;
use serde_json::{json, Value};

const WIN_W: u32 = 760;
const WIN_H: u32 = 520;
const SIDEBAR_W: i32 = 180;
const VISIBLE_USERS: usize = 7;
/// Keys that only modify others.
const MODIFIER_KEYS: [u32; 8] = [29, 42, 54, 56, 97, 100, 125, 126];

/// Interfaces the network pane's list shows at once.
const VISIBLE_IFACES: usize = 3;
/// How often the network pane reads again while the DHCP client works.
const NETWORK_FOLLOW: std::time::Duration = std::time::Duration::from_secs(1);
/// How often the date and time pane reads again, so its clock keeps time.
const CLOCK_FOLLOW: std::time::Duration = std::time::Duration::from_secs(1);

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

fn load_datetime() -> Loaded<datetime::DateTime> {
    let now_ms = match libbreenix::time::now_monotonic() {
        Ok(now) => (now.as_nanos() / 1_000_000) as u64,
        Err(e) => return Loaded::Failed(format!("monotonic clock: {e:?}")),
    };
    match datetime::read(now_ms) {
        Ok(datetime) => Loaded::Ready(datetime),
        Err(e) => Loaded::Failed(e),
    }
}

/// A frame's text, drawn after its shapes, each run clipped to its area and in its own size.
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
            let runs: Vec<ttf_font::TextRun<'_>> = self
                .runs
                .iter()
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

/// The look's three type sizes at the window's scale, and the window's size in device pixels.
struct Painter {
    heading: ScaledText,
    body: ScaledText,
    small: ScaledText,
    w: i32,
    h: i32,
}

impl Painter {
    fn new(font: Option<&CachedFont>, scale: u32, w: i32, h: i32) -> Self {
        let sizes = Theme::active().text;
        let at = |size| ScaledText::new(font, size, scale);
        Painter { heading: at(sizes.heading), body: at(sizes.body), small: at(sizes.small), w, h }
    }
    fn px(&self, n: i32) -> i32 {
        self.body.px(n)
    }
    fn rect(&self, x: i32, y: i32, w: i32, h: i32) -> [i32; 4] {
        [self.px(x), self.px(y), self.px(w), self.px(h)]
    }
    /// The top of a line of `t` that centres it in a box `h` device pixels tall.
    fn middle(&self, h: i32, t: &ScaledText) -> i32 {
        (h - t.line_h) / 2
    }
}

/// The device width of `text` in `t`'s size.
fn measure(font: &mut Option<CachedFont>, text: &str, t: &ScaledText) -> i32 {
    match font {
        Some(font) => ttf_font::text_width_bytes(font, text.as_bytes(), t.size),
        None => text.chars().count() as i32 * t.cell_w,
    }
}

fn fill(fb: &mut Surface, r: [i32; 4], color: Color) {
    shapes::fill_rect(fb, r[0], r[1], r[2], r[3], color);
}

/// `r` filled with the look's corners.
fn rounded(fb: &mut Surface, p: &Painter, r: [i32; 4], color: Color) {
    smooth::rounded_rect(fb, r[0], r[1], r[2], r[3], p.px(Theme::active().radius), color);
}

/// A control's box: `fill` inside a one-unit hairline of the look's border colour, or of its
/// accent while the control has the focus, as libbui's widgets draw theirs.
fn control(fb: &mut Surface, p: &Painter, r: [i32; 4], fill: Color, focused: bool) {
    let theme = Theme::active();
    let (radius, line) = (p.px(theme.radius), p.px(theme.border_width));
    smooth::rounded_rect(fb, r[0], r[1], r[2], r[3], radius, if focused { theme.focus_ring } else { theme.border });
    smooth::rounded_rect(fb, r[0] + line, r[1] + line, r[2] - 2 * line, r[3] - 2 * line, (radius - line).max(0), fill);
}

/// A button whose label is `label_w` device pixels wide, centred in `r`.
fn button(fb: &mut Surface, text: &mut Text, p: &Painter, r: [i32; 4], (label, label_w): (&str, i32), enabled: bool, focused: bool) {
    let theme = Theme::active();
    control(fb, p, r, theme.widget_bg, focused);
    let color = if enabled { theme.text_primary } else { theme.text_secondary };
    text.push(label, r[0] + (r[2] - label_w) / 2, r[1] + p.middle(r[3], &p.body), &p.body, color, r);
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
        Button::SetZone => "Time Zone\u{2026}",
        Button::NetworkTime if app.datetime().is_some_and(|d| d.network_time) => "Turn Off Network Time\u{2026}",
        Button::NetworkTime => "Turn On Network Time\u{2026}",
        Button::SetTime => "Set Date & Time\u{2026}",
    }
}

/// The date and time pane's hint: how long a manual time lasts while one can
/// be set, then the distinct reasons the unavailable buttons are unavailable.
fn time_disabled_messages(app: &App) -> Vec<String> {
    let mut messages: Vec<String> = Vec::new();
    if app.time_disabled(Button::SetTime).is_none() {
        messages.push(MANUAL_TIME_LASTS.to_string());
    }
    for why in TIME_BUTTONS.iter().filter_map(|b| app.time_disabled(*b)) {
        let message = format!("{}.", capitalized(why.time_message()));
        if !messages.contains(&message) {
            messages.push(message);
        }
    }
    messages
}

/// The time client's service, in words.
fn service_label(service: &Option<datetime::Service>) -> String {
    match service {
        None => "Not supervised".into(),
        Some(s) if s.state == "running" => format!("Running (process {})", s.pid),
        Some(s) if s.state == "done" => "Not running".into(),
        Some(s) => capitalized(&s.state),
    }
}

/// The date and time pane's rows.
fn datetime_rows(d: &datetime::DateTime) -> Vec<(&'static str, String)> {
    let servers = if d.servers.is_empty() { "From DHCP".to_string() } else { d.servers.join(", ") };
    let synced = match &d.sync {
        None => "Not this boot".to_string(),
        Some(s) => {
            let ago = d.now_ms.saturating_sub(s.last_ms) / 1000;
            let times = if s.syncs == 1 { "once".to_string() } else { format!("{} times", s.syncs) };
            format!("{ago} s ago from {} servers ({times} this boot)", s.source)
        }
    };
    vec![
        ("Date and time", d.clock.clone()),
        ("Time zone", d.zone.shown()),
        ("Network time", if d.network_time { "On" } else { "Off" }.to_string()),
        ("Time servers", servers),
        ("Time client", service_label(&d.service)),
        ("Last synchronized", synced),
    ]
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

/// The pane's left edge, in logical units: past the pane list by the spacing scale.
fn content_x() -> i32 {
    SIDEBAR_W + Theme::active().space.xl
}

/// The About pane's rows. A device list appears only when it found devices: a missing or
/// failing lister is not something to show (#4385).
fn about_rows(about: &about::About) -> Vec<(&'static str, String)> {
    let or_error = |r: &Result<String, String>| r.clone().unwrap_or_else(|e| format!("unavailable: {e}"));
    let devices = |r: &Result<Vec<String>, String>| match r {
        Ok(lines) if !lines.is_empty() => Some(format!("{} found", lines.len())),
        _ => None,
    };
    let mut rows = vec![
        ("Kernel", about.kernel.clone()),
        ("Userland", or_error(&about.userland)),
        ("Machine", about.machine.to_string()),
        ("Processors", about.processors.as_ref().map(|n| n.to_string()).unwrap_or_else(|e| format!("unavailable: {e}"))),
        ("Memory", format!("{} kB", about.memory_kb)),
        ("Display", about.display.as_ref().map(|(w, h, s)| format!("{w} \u{00d7} {h}, scale {s}")).unwrap_or_else(|e| format!("unavailable: {e}"))),
    ];
    for (label, list) in [("PCI devices", &about.pci), ("USB devices", &about.usb)] {
        if let Some(found) = devices(list) {
            rows.push((label, found));
        }
    }
    rows
}

/// Draw the window and return what each area does when clicked. Sizes and spaces are the
/// look's (ruling DEV-624): rows and controls are its heights, gaps its spacing scale.
fn render(fb: &mut Surface, app: &App, scale: u32, font: &mut Option<CachedFont>) -> Vec<Hit> {
    let theme = Theme::active();
    let (sp, ch, rh) = (theme.space, theme.control_height, theme.row_height);
    let p = Painter::new(font.as_ref(), scale, fb.width() as i32, fb.height() as i32);
    let mut hits = Vec::new();
    let mut text = Text::default();
    fb.clear(theme.panel_bg);

    // The pane list, ruled off from the pane by a hairline; the chosen pane in the accent.
    let line = p.px(theme.border_width);
    fill(fb, [0, 0, p.px(SIDEBAR_W), p.h], theme.widget_bg);
    fill(fb, [p.px(SIDEBAR_W) - line, 0, line, p.h], theme.separator);
    let row_w = SIDEBAR_W - 2 * sp.m;
    if app.focus == Focus::Panes && app.sheet.is_none() {
        let around = p.rect(sp.m - sp.xs, sp.m - sp.xs, row_w + 2 * sp.xs, rh * PANES.len() as i32 + 2 * sp.xs);
        control(fb, &p, around, theme.widget_bg, true);
    }
    for (i, pane) in PANES.iter().enumerate() {
        let r = p.rect(sp.m, sp.m + i as i32 * rh, row_w, rh);
        let chosen = *pane == app.pane;
        if chosen {
            rounded(fb, &p, r, theme.accent);
        }
        let color = if chosen { theme.text_active } else { theme.text_primary };
        text.push(pane.title(), r[0] + p.px(theme.row_inset), r[1] + p.middle(r[3], &p.body), &p.body, color, r);
        hits.push(Hit { target: Target::Pane(*pane), rect: r });
    }

    // The pane: its title level with the first pane, then lines a row apart.
    let left = p.px(content_x());
    let right = p.w - p.px(sp.xl);
    let content = [left, 0, right - left, p.h];
    let row = p.px(rh);
    let line_top = |n: i32| p.px(sp.m) + n * row;
    text.push(app.pane.title(), left, line_top(0) + p.middle(row, &p.heading), &p.heading, theme.text_primary, content);
    let failed = match (app.pane, &app.about, &app.users) {
        (Pane::About, Loaded::Failed(e), _) | (Pane::Users, _, Loaded::Failed(e)) => Some(e.clone()),
        (Pane::Network, _, _) => match &app.network {
            Loaded::Failed(e) => Some(e.clone()),
            Loaded::Ready(_) => None,
        },
        (Pane::DateTime, _, _) => match &app.datetime {
            Loaded::Failed(e) => Some(e.clone()),
            Loaded::Ready(_) => None,
        },
        _ => None,
    };
    if let Some(error) = failed {
        text.push(error, left, line_top(1) + p.middle(row, &p.small), &p.small, theme.text_secondary, content);
        let label_w = measure(font, "Retry", &p.body);
        let r = [left, line_top(2) + p.px(sp.s), label_w + p.px(2 * sp.l), p.px(ch)];
        button(fb, &mut text, &p, r, ("Retry", label_w), true, app.focus == Focus::Retry && app.sheet.is_none());
        hits.push(Hit { target: Target::Control(Focus::Retry), rect: r });
    }
    match (app.pane, &app.about, &app.users) {
        (Pane::About, Loaded::Ready(about), _) => {
            let rows = about_rows(about);
            let label_w = rows.iter().map(|(label, _)| measure(font, label, &p.small)).max().unwrap_or(0) + p.px(sp.xl);
            for (i, (label, value)) in rows.into_iter().enumerate() {
                let top = line_top(1 + i as i32) + p.px(sp.s);
                text.push(label, left, top + p.middle(row, &p.small), &p.small, theme.text_secondary, content);
                let value_x = left + label_w;
                text.push(value, value_x, top + p.middle(row, &p.body), &p.body, theme.text_primary, [value_x, 0, right - value_x, p.h]);
            }
        }
        (Pane::Users, _, Loaded::Ready(users)) => {
            let me = match (&users.me, users.me_admin) {
                (Some(me), admin) => format!("Signed in as {} ({})", String::from_utf8_lossy(&me.name), if admin { "Administrator" } else { "Standard" }),
                (None, _) => format!("Signed in as user ID {}", app.uid),
            };
            text.push(me, left, line_top(1) + p.middle(row, &p.small), &p.small, theme.text_secondary, content);
            let list = [left, line_top(2) + p.px(sp.s), right - left, row * VISIBLE_USERS as i32 + p.px(2 * sp.xs)];
            control(fb, &p, list, theme.widget_bg, app.focus == Focus::Users && app.sheet.is_none());
            // One line per row: the name, then the login in the secondary style when two rows
            // share a name, and an administrator's account type at the end in that style.
            let first = app.selected.saturating_sub(VISIBLE_USERS - 1);
            let shown = users.shown();
            for (row_index, (user, (name, login))) in users.rows.iter().zip(shown).enumerate().skip(first).take(VISIBLE_USERS) {
                let r = [list[0], list[1] + p.px(sp.xs) + (row_index - first) as i32 * row, list[2], row];
                let chosen = row_index == app.selected;
                if chosen {
                    rounded(fb, &p, [r[0] + p.px(sp.xs), r[1], r[2] - p.px(2 * sp.xs), r[3]], theme.accent);
                }
                let (name_color, minor_color) = if chosen { (theme.text_active, theme.text_active) } else { (theme.text_primary, theme.text_secondary) };
                let mut name_right = r[0] + r[2] - p.px(theme.row_inset);
                if user.admin {
                    let role_x = name_right - measure(font, "Administrator", &p.small);
                    text.push("Administrator", role_x, r[1] + p.middle(r[3], &p.small), &p.small, minor_color, r);
                    name_right = role_x - p.px(sp.l);
                }
                let name_x = r[0] + p.px(theme.row_inset);
                let line = [name_x, r[1], (name_right - name_x).max(0), r[3]];
                if let Some(login) = login {
                    let login_x = name_x + measure(font, name, &p.body) + p.px(sp.m);
                    text.push(login, login_x, r[1] + p.middle(r[3], &p.small), &p.small, minor_color, line);
                }
                text.push(name, name_x, r[1] + p.middle(r[3], &p.body), &p.body, name_color, line);
                hits.push(Hit { target: Target::User(row_index), rect: r });
            }
            if users.rows.is_empty() {
                text.push("No user accounts", list[0] + p.px(theme.row_inset), list[1] + p.middle(row, &p.small), &p.small, theme.text_secondary, list);
            }
            // The buttons, sized to their labels, wrap within the pane.
            let (mut x, mut y) = (left, list[1] + list[3] + p.px(sp.l));
            for b in BUTTONS {
                let label = button_label(app, b);
                let label_w = measure(font, label, &p.body);
                let w = label_w + p.px(2 * sp.l);
                if x > left && x + w > right {
                    (x, y) = (left, y + p.px(ch + sp.m));
                }
                let r = [x, y, w, p.px(ch)];
                let enabled = app.disabled(b).is_none();
                button(fb, &mut text, &p, r, (label, label_w), enabled, app.focus == Focus::Button(b) && app.sheet.is_none());
                if enabled {
                    hits.push(Hit { target: Target::Control(Focus::Button(b)), rect: r });
                }
                x += w + p.px(sp.m);
            }
            // Why the unavailable buttons are unavailable.
            let hint = disabled_messages(app).join(" ");
            text.push(hint, left, y + p.px(ch + sp.s) + p.middle(row, &p.small), &p.small, theme.text_secondary, content);
        }
        (Pane::Network, _, _) => {
            if let Loaded::Ready(n) = &app.network {
                // The settings, as the About pane lays out its rows.
                let rows = network_rows(n);
                let label_w = rows.iter().map(|(label, _)| measure(font, label, &p.small)).max().unwrap_or(0) + p.px(sp.xl);
                let shown = rows.len() as i32;
                for (i, (label, value)) in rows.into_iter().enumerate() {
                    let top = line_top(1 + i as i32) + p.px(sp.s);
                    text.push(label, left, top + p.middle(row, &p.small), &p.small, theme.text_secondary, content);
                    let value_x = left + label_w;
                    text.push(value, value_x, top + p.middle(row, &p.body), &p.body, theme.text_primary, [value_x, 0, right - value_x, p.h]);
                }
                // The interfaces: the name, its addresses a column over, and how it is
                // configured at the end in the secondary style.
                let list = [left, line_top(1 + shown) + p.px(sp.s + sp.m), right - left, row * VISIBLE_IFACES as i32 + p.px(2 * sp.xs)];
                control(fb, &p, list, theme.widget_bg, app.focus == Focus::Interfaces && app.sheet.is_none());
                let name_of = |iface: &network::Iface| if iface.up { iface.name.clone() } else { format!("{} (down)", iface.name) };
                let name_w = n.interfaces.iter().map(|i| measure(font, &name_of(i), &p.body)).max().unwrap_or(0) + p.px(sp.xl);
                let first = app.iface_selected.saturating_sub(VISIBLE_IFACES - 1);
                for (i, iface) in n.interfaces.iter().enumerate().skip(first).take(VISIBLE_IFACES) {
                    let r = [list[0], list[1] + p.px(sp.xs) + (i - first) as i32 * row, list[2], row];
                    let chosen = i == app.iface_selected;
                    if chosen {
                        rounded(fb, &p, [r[0] + p.px(sp.xs), r[1], r[2] - p.px(2 * sp.xs), r[3]], theme.accent);
                    }
                    let (main_color, minor_color) = if chosen { (theme.text_active, theme.text_active) } else { (theme.text_primary, theme.text_secondary) };
                    let method = method_label(iface, &n.pnp);
                    let method_x = r[0] + r[2] - p.px(theme.row_inset) - measure(font, &method, &p.small);
                    text.push(method, method_x, r[1] + p.middle(r[3], &p.small), &p.small, minor_color, r);
                    let name_x = r[0] + p.px(theme.row_inset);
                    let addresses_x = name_x + name_w;
                    text.push(name_of(iface), name_x, r[1] + p.middle(r[3], &p.body), &p.body, main_color, [name_x, r[1], name_w, r[3]]);
                    let addresses = if iface.addresses.is_empty() { "No address".to_string() } else { iface.addresses.join(", ") };
                    let addresses_clip = [addresses_x, r[1], (method_x - p.px(sp.l) - addresses_x).max(0), r[3]];
                    text.push(addresses, addresses_x, r[1] + p.middle(r[3], &p.body), &p.body, main_color, addresses_clip);
                    hits.push(Hit { target: Target::Iface(i), rect: r });
                }
                if n.interfaces.is_empty() {
                    text.push("No network interfaces", list[0] + p.px(theme.row_inset), list[1] + p.middle(row, &p.small), &p.small, theme.text_secondary, list);
                }
                // The buttons, sized to their labels, wrap within the pane.
                let (mut x, mut y) = (left, list[1] + list[3] + p.px(sp.l));
                for b in NET_BUTTONS {
                    let label = button_label(app, b);
                    let label_w = measure(font, label, &p.body);
                    let w = label_w + p.px(2 * sp.l);
                    if x > left && x + w > right {
                        (x, y) = (left, y + p.px(ch + sp.m));
                    }
                    let r = [x, y, w, p.px(ch)];
                    let enabled = app.available(b);
                    button(fb, &mut text, &p, r, (label, label_w), enabled, app.focus == Focus::Button(b) && app.sheet.is_none());
                    if enabled {
                        hits.push(Hit { target: Target::Control(Focus::Button(b)), rect: r });
                    }
                    x += w + p.px(sp.m);
                }
                // Why the unavailable buttons are unavailable.
                let hint = net_disabled_messages(app).join(" ");
                text.push(hint, left, y + p.px(ch + sp.s) + p.middle(row, &p.small), &p.small, theme.text_secondary, content);
            }
        }
        (Pane::DateTime, _, _) => {
            if let Loaded::Ready(d) = &app.datetime {
                // The settings, as the About pane lays out its rows.
                let rows = datetime_rows(d);
                let label_w = rows.iter().map(|(label, _)| measure(font, label, &p.small)).max().unwrap_or(0) + p.px(sp.xl);
                let shown = rows.len() as i32;
                for (i, (label, value)) in rows.into_iter().enumerate() {
                    let top = line_top(1 + i as i32) + p.px(sp.s);
                    text.push(label, left, top + p.middle(row, &p.small), &p.small, theme.text_secondary, content);
                    let value_x = left + label_w;
                    text.push(value, value_x, top + p.middle(row, &p.body), &p.body, theme.text_primary, [value_x, 0, right - value_x, p.h]);
                }
                // The buttons, sized to their labels, wrap within the pane.
                let (mut x, mut y) = (left, line_top(1 + shown) + p.px(sp.s + sp.l));
                for b in TIME_BUTTONS {
                    let label = button_label(app, b);
                    let label_w = measure(font, label, &p.body);
                    let w = label_w + p.px(2 * sp.l);
                    if x > left && x + w > right {
                        (x, y) = (left, y + p.px(ch + sp.m));
                    }
                    let r = [x, y, w, p.px(ch)];
                    let enabled = app.available(b);
                    button(fb, &mut text, &p, r, (label, label_w), enabled, app.focus == Focus::Button(b) && app.sheet.is_none());
                    if enabled {
                        hits.push(Hit { target: Target::Control(Focus::Button(b)), rect: r });
                    }
                    x += w + p.px(sp.m);
                }
                // Why the unavailable buttons are unavailable.
                let hint = time_disabled_messages(app).join(" ");
                text.push(hint, left, y + p.px(ch + sp.s) + p.middle(row, &p.small), &p.small, theme.text_secondary, content);
            }
        }
        _ => {}
    }
    text.push(app.status.clone(), left, p.h - p.px(sp.m) - row + p.middle(row, &p.small), &p.small, theme.text_secondary, content);
    text.finish(fb, font.as_mut());

    // A sheet covers the window; only its controls take clicks.
    let Some(sheet) = &app.sheet else { return hits };
    hits.clear();
    let mut text = Text::default();
    // A sheet that sets a password states the rule beside the new password, the field it
    // describes; any other sheet's message is its question, under its title.
    let beside = sheet.fields.iter().position(|f| f.key == "new");
    let pad = p.px(sp.xl);
    let field_w = p.px(theme.field_width);
    let label_w = sheet.fields.iter().map(|f| measure(font, f.label, &p.small)).max().unwrap_or(0) + p.px(sp.l);
    let hint_w = if beside.is_some() { p.px(sp.m) + measure(font, &sheet.message, &p.small) } else { 0 };
    let message_w = if beside.is_none() { measure(font, &sheet.message, &p.small) } else { 0 };
    let sheet_w = (label_w + field_w + hint_w).max(measure(font, &sheet.title, &p.heading)).max(message_w) + 2 * pad;
    let pitch = p.px(ch + sp.m);
    let heads = 2 + i32::from(beside.is_none());
    let fields = sheet.fields.len() as i32 + i32::from(sheet.admin.is_some());
    let sheet_h = pad + heads * row + p.px(sp.s) + fields * pitch + p.px(sp.m) + p.px(ch) + pad;
    let s = [(p.w - sheet_w) / 2, ((p.h - sheet_h) / 2).max(p.px(sp.m)), sheet_w, sheet_h];
    control(fb, &p, s, theme.widget_bg, false);
    let x0 = s[0] + pad;
    let mut y = s[1] + pad;
    text.push(sheet.title.clone(), x0, y + p.middle(row, &p.heading), &p.heading, theme.text_primary, s);
    y += row;
    if beside.is_none() {
        text.push(sheet.message.clone(), x0, y + p.middle(row, &p.small), &p.small, theme.text_secondary, s);
        y += row;
    }
    let note = if sheet.pending { Some("Working\u{2026}".to_string()) } else { sheet.error.clone() };
    if let Some(note) = note {
        text.push(note, x0, y + p.middle(row, &p.body), &p.body, theme.text_primary, s);
    }
    y += row + p.px(sp.s);
    let fx = x0 + label_w;
    let field_h = p.px(ch);
    for (i, field) in sheet.fields.iter().enumerate() {
        let r = [fx, y, field_w, field_h];
        text.push(field.label, x0, y + p.middle(field_h, &p.small), &p.small, theme.text_secondary, s);
        control(fb, &p, r, theme.panel_bg, app.focus == Focus::Field(i));
        let inside = [r[0] + p.px(sp.s), r[1], r[2] - p.px(2 * sp.s), r[3]];
        text.push(field.shown(), r[0] + p.px(sp.m), y + p.middle(field_h, &p.body), &p.body, theme.text_primary, inside);
        if beside == Some(i) {
            text.push(sheet.message.clone(), r[0] + r[2] + p.px(sp.m), y + p.middle(field_h, &p.small), &p.small, theme.text_secondary, s);
        }
        hits.push(Hit { target: Target::Control(Focus::Field(i)), rect: r });
        y += pitch;
    }
    if let Some(admin) = sheet.admin {
        let c = p.px(theme.check_size);
        let b = [fx, y + (field_h - c) / 2, c, c];
        control(fb, &p, b, if admin { theme.accent } else { theme.panel_bg }, app.focus == Focus::Check);
        if admin {
            // The tick, laid out on a 14-unit box as libbui's check box lays out its own.
            let at = |n: i32| n * c / 14;
            shapes::draw_line(fb, b[0] + at(3), b[1] + at(7), b[0] + at(5), b[1] + at(10), theme.text_active);
            shapes::draw_line(fb, b[0] + at(5), b[1] + at(10), b[0] + at(11), b[1] + at(3), theme.text_active);
        }
        let area = [fx, y, field_w, field_h];
        text.push("Administrator", b[0] + c + p.px(sp.m), y + p.middle(field_h, &p.body), &p.body, theme.text_primary, area);
        hits.push(Hit { target: Target::Control(Focus::Check), rect: area });
    }
    let (ok_w, cancel_w) = (measure(font, sheet.confirm, &p.body), measure(font, "Cancel", &p.body));
    let bw = ok_w.max(cancel_w) + p.px(2 * sp.xl);
    let by = s[1] + s[3] - pad - field_h;
    let cancel = [s[0] + s[2] - pad - bw, by, bw, field_h];
    let ok = [cancel[0] - p.px(sp.m) - bw, by, bw, field_h];
    button(fb, &mut text, &p, ok, (sheet.confirm, ok_w), !sheet.pending, app.focus == Focus::Ok);
    button(fb, &mut text, &p, cancel, ("Cancel", cancel_w), !sheet.pending, app.focus == Focus::Cancel);
    hits.push(Hit { target: Target::Control(Focus::Ok), rect: ok });
    hits.push(Hit { target: Target::Control(Focus::Cancel), rect: cancel });
    text.finish(fb, font.as_mut());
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
        (Pane::DateTime, _, _) => match &app.datetime {
            Loaded::Failed(e) => {
                children.push(node("datetime", Some("prefs"), Role::Status, "Date & Time", json!({"error": e}), all, visible.clone()));
            }
            Loaded::Ready(d) => {
                let value = json!({
                    "error": Value::Null,
                    "clock": d.clock,
                    "zone": {"name": d.zone.name(), "shown": d.zone.shown()},
                    "network_time": d.network_time,
                    "servers": d.servers,
                    "service": d.service.as_ref().map(|s| json!({"state": s.state, "pid": s.pid, "starts": s.starts})),
                    "sync": d.sync.as_ref().map(|s| json!({"syncs": s.syncs, "last_ms": s.last_ms, "source": s.source})),
                });
                children.push(node("datetime", Some("prefs"), Role::Status, "Date & Time", value, all, visible.clone()));
                for b in TIME_BUTTONS {
                    let why = app.time_disabled(b);
                    let mut flags = vec![Flag::Visible];
                    if why.is_none() {
                        flags.push(Flag::Enabled);
                    }
                    if app.focus == Focus::Button(b) {
                        flags.push(Flag::Focused);
                    }
                    let r = bounds(&|t| matches!(t, Target::Control(Focus::Button(x)) if *x == b));
                    children.push(node(b.key(), Some("datetime"), Role::Button, button_label(app, b), json!({"enabled": why.is_none(), "disabled": why.map(|w| w.reason()), "why": why.map(|w| w.time_message())}), r, flags));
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
                eprintln!("usage: bprefs [--pane about|users|network|datetime]");
                std::process::exit(2);
            }
        }
    }
    let uid = bu_sys::user_ids().0;
    let (about, users) = load(uid);
    let mut app = App::new(uid, pane, about, users);
    app.replace_network(load_network());
    let mut network_read = std::time::Instant::now();
    app.replace_datetime(load_datetime());
    let mut datetime_read = std::time::Instant::now();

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
    let mut hits: Vec<Hit> = Vec::new();
    let mut pending: Option<helper_client::Pending> = None;
    let mut redraw = true;
    loop {
        if redraw {
            match win.surface() {
                Ok(fb) => hits = render(fb, &app, scale, &mut font),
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
            app.replace_datetime(load_datetime());
            datetime_read = std::time::Instant::now();
            redraw = true;
        }
        // The date and time pane's clock, and the time client's state, as
        // they are each second while the pane shows.
        if app.pane == Pane::DateTime && app.sheet.is_none() && datetime_read.elapsed() >= CLOCK_FOLLOW {
            app.replace_datetime(load_datetime());
            datetime_read = std::time::Instant::now();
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
