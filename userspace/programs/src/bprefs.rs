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
#[path = "bprefs/hits.rs"]
mod hits;
#[path = "bprefs/layout.rs"]
mod layout;
#[path = "bprefs_helper/netconf.rs"]
mod netconf;
#[path = "bprefs/network.rs"]
mod network;
mod network_time;
#[path = "bprefs_helper/rules.rs"]
mod rules;
#[path = "secret_field.rs"]
mod secret_field;
#[path = "bprefs/secret_dialog.rs"]
mod secret_dialog;
#[path = "bprefs_helper/timeconf.rs"]
mod timeconf;
#[path = "bprefs_helper/wire.rs"]
mod wire;

use app::{App, Button, Focus, Key, Loaded, Pane, UserRow, Users, BUTTONS, MANUAL_TIME_LASTS, NET_BUTTONS, PANES, TIME_BUTTONS};
use breengel::tree::{Flag, Node, Role, Tree};
use breengel::{CachedFont, Event, Handled, Window};
use hits::{Hit, Hits, Target};
use layout::{Area, Frame, VISIBLE_IFACES};
use libbui::text::ScaledText;
use libbui::theme::Hue;
use libbui::widget::group::{self, BadgeKind};
use libbui::{Rect, Theme};
use libgfx::bitmap_font;
use libgfx::color::Color;
use libgfx::shapes;
use libgfx::smooth;
use libgfx::surface::{Rect as Clip, Surface};
use libgfx::ttf_font;
use serde_json::{json, Value};

const WIN_W: u32 = layout::WINDOW[0] as u32;
const WIN_H: u32 = layout::WINDOW[1] as u32;
/// Keys that only modify others.
const MODIFIER_KEYS: [u32; 8] = [29, 42, 54, 56, 97, 100, 125, 126];

/// How often the network pane reads again while the DHCP client works.
const NETWORK_FOLLOW: std::time::Duration = std::time::Duration::from_secs(1);
/// How often the date and time pane reads again, so its clock keeps time.
const CLOCK_FOLLOW: std::time::Duration = std::time::Duration::from_secs(1);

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
    /// While set, each run is clipped to it as well: the scrolled column's viewport.
    bound: Option<[i32; 4]>,
}

/// The overlap of two device rectangles, with a width or height of 0 when they do not meet.
fn intersect(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    let (x0, y0) = (a[0].max(b[0]), a[1].max(b[1]));
    let (x1, y1) = ((a[0] + a[2]).min(b[0] + b[2]), (a[1] + a[3]).min(b[1] + b[3]));
    [x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)]
}

impl Text {
    fn push(&mut self, text: impl Into<String>, x: i32, y: i32, t: &ScaledText, color: Color, clip: [i32; 4]) {
        let clip = self.bound.map_or(clip, |b| intersect(clip, b));
        self.runs.push((text.into(), x, y, t.size, color, clip));
    }
    /// `text` in the look's title weight: struck twice a device pixel apart at scale 2 when the
    /// look's titles are medium, as bwm's window title is.
    fn push_medium(&mut self, text: &str, x: i32, y: i32, t: &ScaledText, color: Color, clip: [i32; 4]) {
        self.push(text, x, y, t, color, clip);
        if Theme::active().text.medium && t.scale >= 2 {
            self.push(text, x + 1, y, t, color, clip);
        }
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

/// The look's type sizes at the window's scale, the window's size in device pixels, and the
/// frame the layout places things in.
struct Painter {
    display: ScaledText,
    title: ScaledText,
    heading: ScaledText,
    body: ScaledText,
    small: ScaledText,
    caption: ScaledText,
    w: i32,
    h: i32,
    f: Frame,
}

impl Painter {
    fn new(font: Option<&CachedFont>, scale: u32, w: i32, h: i32, f: Frame) -> Self {
        let sizes = Theme::active().text;
        let at = |size| ScaledText::new(font, size, scale);
        Painter {
            display: at(sizes.display),
            title: at(sizes.title),
            heading: at(sizes.heading),
            body: at(sizes.body),
            small: at(sizes.small),
            caption: at(sizes.caption),
            w,
            h,
            f,
        }
    }
    fn px(&self, n: i32) -> i32 {
        self.body.px(n)
    }
    /// A logical area in device pixels.
    fn area(&self, a: Area) -> [i32; 4] {
        [self.px(a[0]), self.px(a[1]), self.px(a[2]), self.px(a[3])]
    }
    /// The top of a line of `t` that centres it in a box `h` device pixels tall.
    fn middle(&self, h: i32, t: &ScaledText) -> i32 {
        (h - t.line_h) / 2
    }
}

fn rect(a: Area) -> Rect {
    Rect { x: a[0], y: a[1], w: a[2], h: a[3] }
}

/// The device width of `text` in `t`'s size.
fn measure(font: &mut Option<CachedFont>, text: &str, t: &ScaledText) -> i32 {
    match font {
        Some(font) => ttf_font::text_width_bytes(font, text.as_bytes(), t.size),
        None => text.chars().count() as i32 * t.cell_w,
    }
}

/// The logical width of `text` in `t`'s size, rounded up.
fn measure_logical(font: &mut Option<CachedFont>, text: &str, t: &ScaledText) -> i32 {
    let scale = t.scale.max(1) as i32;
    (measure(font, text, t) + scale - 1) / scale
}

/// `text`, shortened with an ellipsis until it is at most `room` device pixels wide.
fn fit(font: &mut Option<CachedFont>, text: &str, t: &ScaledText, room: i32) -> String {
    if measure(font, text, t) <= room {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while chars.pop().is_some() {
        let short = format!("{}\u{2026}", chars.iter().collect::<String>().trim_end());
        if measure(font, &short, t) <= room {
            return short;
        }
    }
    String::new()
}

fn fill(fb: &mut Surface, r: [i32; 4], color: Color) {
    shapes::fill_rect(fb, r[0], r[1], r[2], r[3], color);
}

/// The look's focus ring round a control at `r` that sits on `backdrop`: it stands off the
/// control by the look's gap, so it reads on any fill (ruling DEV-635(2)(e)).
fn focus_ring(fb: &mut Surface, p: &Painter, r: [i32; 4], backdrop: Color) {
    let theme = Theme::active();
    group::draw_focus_ring(fb, &Rect { x: r[0], y: r[1], w: r[2], h: r[3] }, p.px(theme.radius), p.px(1), backdrop, theme);
}

/// A control's box on `backdrop`: `fill` inside a one-unit hairline of the look's border
/// colour, ringed by the look's focus ring while the control has the focus.
fn control(fb: &mut Surface, p: &Painter, r: [i32; 4], fill: Color, (focused, backdrop): (bool, Color)) {
    let theme = Theme::active();
    if focused {
        focus_ring(fb, p, r, backdrop);
    }
    let (radius, line) = (p.px(theme.radius), p.px(theme.border_width));
    smooth::rounded_rect(fb, r[0], r[1], r[2], r[3], radius, theme.border);
    smooth::rounded_rect(fb, r[0] + line, r[1] + line, r[2] - 2 * line, r[3] - 2 * line, (radius - line).max(0), fill);
}

/// A selected row's soft fill inside `r`, inset by the spacing scale. The focus deepens the
/// fill rather than drawing a box round the row (DEV-628(3)(a)).
fn selection(fb: &mut Surface, p: &Painter, r: Area, focused: bool) {
    let theme = Theme::active();
    let xs = theme.space.xs;
    let inner = p.area([r[0] + xs, r[1] + xs, r[2] - 2 * xs, r[3] - 2 * xs]);
    let fill = if focused { theme.selected_focus } else { theme.selected_soft };
    smooth::rounded_rect(fb, inner[0], inner[1], inner[2], inner[3], p.px(theme.radius), fill);
}

/// A button whose label is `label_w` device pixels wide, centred in `r`.
fn button(fb: &mut Surface, text: &mut Text, p: &Painter, r: [i32; 4], (label, label_w): (&str, i32), enabled: bool, focused: (bool, Color)) {
    let theme = Theme::active();
    control(fb, p, r, theme.widget_bg, focused);
    let color = if enabled { theme.text_primary } else { theme.text_secondary };
    text.push(label, r[0] + (r[2] - label_w) / 2, r[1] + p.middle(r[3], &p.body), &p.body, color, r);
}

/// A sheet's default button on the sheet: the accent's fill and its text, ringed by the
/// look's focus ring while it has the focus.
fn default_button(fb: &mut Surface, text: &mut Text, p: &Painter, r: [i32; 4], (label, label_w): (&str, i32), enabled: bool, focused: bool) {
    let theme = Theme::active();
    if !enabled {
        return button(fb, text, p, r, (label, label_w), false, (focused, theme.group.back));
    }
    if focused {
        focus_ring(fb, p, r, theme.group.back);
    }
    smooth::rounded_rect(fb, r[0], r[1], r[2], r[3], p.px(theme.radius), theme.accent);
    text.push(label, r[0] + (r[2] - label_w) / 2, r[1] + p.middle(r[3], &p.body), &p.body, theme.text_active, r);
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

/// The network pane's settings card, in the order Tab reaches the buttons in it.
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
    vec![("DNS servers", list(&n.nameservers)), ("Host name", n.hostname.clone()), ("Gateway", gateway), ("DHCP client", client)]
}

/// The distinct reasons the users pane's shown buttons are unavailable, as sentences.
fn disabled_messages(app: &App) -> Vec<String> {
    let mut messages: Vec<String> = Vec::new();
    for why in BUTTONS.iter().filter(|b| app.shown(**b)).filter_map(|b| app.disabled(*b)) {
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

/// Each pane's tile colour and one-line description.
fn pane_hue(pane: Pane) -> Hue {
    match pane {
        Pane::About => Hue::Blue,
        Pane::Users => Hue::Orange,
        Pane::Network => Hue::Teal,
        Pane::DateTime => Hue::Purple,
    }
}

fn description(pane: Pane) -> &'static str {
    match pane {
        Pane::About => "This computer's software and hardware.",
        Pane::Users => "Who can sign in to this computer.",
        Pane::Network => "How this computer reaches the network.",
        Pane::DateTime => "This computer's clock, time zone, and network time.",
    }
}

/// A pane's glyph in the look's glyph colour on its tile at `r` (device pixels): an "i" for
/// About, a head and shoulders for Users, a globe for Network, a clock for Date & Time. Proportions are of the tile's side.
fn glyph(fb: &mut Surface, pane: Pane, r: [i32; 4]) {
    let theme = Theme::active();
    let color = theme.tiles.glyph;
    let (s, cx) = (r[2], r[0] + r[2] / 2);
    match pane {
        Pane::About => {
            let dot = (s * 5 / 24).max(2);
            smooth::disc(fb, cx - dot / 2, r[1] + s * 5 / 24, dot, color);
            let stem = (s * 4 / 24).max(2);
            smooth::rounded_rect(fb, cx - stem / 2, r[1] + s * 11 / 24, stem, s * 9 / 24, stem / 2, color);
        }
        Pane::Users => {
            let head = s * 9 / 24;
            smooth::disc(fb, cx - head / 2, r[1] + s * 4 / 24, head, color);
            let body = s * 17 / 24;
            fb.push_clip(Clip::new(r[0], r[1], s, s * 20 / 24));
            smooth::disc(fb, cx - body / 2, r[1] + s * 14 / 24, body, color);
            fb.pop_clip();
        }
        Pane::Network => {
            // A ring with an equator and a meridian.
            let (d, w) = (s * 16 / 24, (s * 2 / 24).max(1));
            let (x, y) = (cx - d / 2, r[1] + (s - d) / 2);
            smooth::disc(fb, x, y, d, color);
            smooth::disc(fb, x + w, y + w, d - 2 * w, group::hue(theme, pane_hue(pane)));
            fill(fb, [x, y + d / 2 - w / 2, d, w], color);
            fill(fb, [cx - w / 2, y, w, d], color);
        }
        Pane::DateTime => {
            // A clock face: a ring, an hour hand, and a minute hand.
            let (d, w) = (s * 16 / 24, (s * 2 / 24).max(1));
            let (x, y) = (cx - d / 2, r[1] + (s - d) / 2);
            smooth::disc(fb, x, y, d, color);
            smooth::disc(fb, x + w, y + w, d - 2 * w, group::hue(theme, pane_hue(pane)));
            let cy = y + d / 2;
            fill(fb, [cx - w / 2, y + d * 5 / 24, w, cy - y - d * 5 / 24 + w / 2], color);
            fill(fb, [cx - w / 2, cy - w / 2, d * 6 / 24, w], color);
        }
    }
}

/// A round avatar `d` logical units across at (`x`, `y`), in the colour its account's name
/// hashes to, with the account's initials in the look's glyph colour.
fn avatar(fb: &mut Surface, text: &mut Text, p: &Painter, font: &mut Option<CachedFont>, (x, y, d): (i32, i32, i32), row: &UserRow, t: &ScaledText) {
    let theme = Theme::active();
    let color = group::hue(theme, group::avatar_hue(&row.name));
    let a = p.area([x, y, d, d]);
    smooth::disc(fb, a[0], a[1], a[2], color);
    let letters = group::initials(&row.full_name, &row.login);
    let w = measure(font, &letters, t);
    text.push_medium(&letters, a[0] + (a[2] - w) / 2, a[1] + p.middle(a[3], t), t, theme.tiles.glyph, a);
}

/// A badge pill whose right edge is at logical `right`, centred on a row at `r`: an
/// administrator's in the accent's kind, a standard account's plain. Returns its left edge.
fn badge(fb: &mut Surface, text: &mut Text, p: &Painter, font: &mut Option<CachedFont>, r: Area, right: i32, admin: bool) -> i32 {
    let theme = Theme::active();
    let (label, kind) = if admin { ("Administrator", BadgeKind::Accent) } else { ("Standard", BadgeKind::Plain) };
    let w = group::badge_width(measure_logical(font, label, &p.caption), theme);
    let h = theme.badge.height;
    let pill = [right - w, r[1] + (r[3] - h) / 2, w, h];
    group::draw_badge_back(fb, &rect(pill), kind, theme);
    let (_, color) = group::badge_colors(kind, theme);
    let a = p.area(pill);
    let label_w = measure(font, label, &p.caption);
    text.push(label, a[0] + (a[2] - label_w) / 2, a[1] + p.middle(a[3], &p.caption), &p.caption, color, a);
    pill[0]
}

/// The pane list: a tile and a name per pane, the chosen pane in the soft accent.
fn sidebar(fb: &mut Surface, text: &mut Text, hits: &mut Vec<Hit>, app: &App, p: &Painter) {
    let theme = Theme::active();
    let side = layout::sidebar(theme, p.f);
    fill(fb, p.area(side), theme.sidebar.back);
    let line = p.px(theme.border_width);
    fill(fb, [p.px(side[2]) - line, 0, line, p.h], theme.separator);
    let tile = theme.tiles.small;
    for (i, pane) in PANES.iter().enumerate() {
        let r = layout::pane_row(theme, i);
        if *pane == app.pane {
            selection(fb, p, r, app.focus == Focus::Panes && app.sheet.is_none());
        }
        let t = [r[0] + theme.sidebar.pad, r[1] + (r[3] - tile) / 2, tile, tile];
        group::draw_tile(fb, &rect(t), theme.tiles.radius, group::hue(theme, pane_hue(*pane)));
        glyph(fb, *pane, p.area(t));
        let x = p.px(t[0] + tile + theme.space.m);
        let d = p.area(r);
        text.push(pane.title(), x, d[1] + p.middle(d[3], &p.body), &p.body, theme.text_primary, d);
        hits.push(Hit { target: Target::Pane(*pane), rect: d });
    }
}

/// The pane's header: its tile, its title, and its description.
fn header(fb: &mut Surface, text: &mut Text, p: &Painter, pane: Pane) {
    let theme = Theme::active();
    let t = layout::header_tile(theme, p.f);
    group::draw_tile(fb, &rect(t), theme.tiles.large_radius, group::hue(theme, pane_hue(pane)));
    glyph(fb, pane, p.area(t));
    let (left, width) = layout::column(theme, p.f);
    let x = t[0] + t[2] + theme.space.l;
    let clip = p.area([x, t[1], left + width - x, t[3]]);
    let block = p.title.line_h + p.small.line_h;
    let top = clip[1] + (clip[3] - block) / 2;
    text.push_medium(pane.title(), clip[0], top, &p.title, theme.text_primary, clip);
    text.push(description(pane), clip[0], top + p.title.line_h, &p.small, theme.text_secondary, clip);
}

/// A section caption over a card.
fn caption(text: &mut Text, p: &Painter, a: Area, label: &str) {
    let theme = Theme::active();
    let d = p.area([a[0] + theme.group.pad, a[1], a[2] - theme.group.pad, a[3]]);
    text.push(label, d[0], d[1] + p.middle(d[3], &p.caption), &p.caption, theme.text_secondary, d);
}

/// A card of label-and-value rows: the label on the left, the value on the right in the
/// secondary colour, shortened to fit.
fn facts(fb: &mut Surface, text: &mut Text, p: &Painter, font: &mut Option<CachedFont>, card: Area, rows: &[(&str, String)]) {
    let theme = Theme::active();
    let g = theme.group;
    let heights = vec![g.row_height; rows.len()];
    group::draw_group(fb, &rect(card), theme);
    group::draw_rules(fb, &rect(card), &heights, theme);
    for (i, (label, value)) in rows.iter().enumerate() {
        let r = group::row_rect(&rect(card), &heights, i);
        let d = p.area([r.x, r.y, r.w, r.h]);
        let (x, right) = (d[0] + p.px(g.pad), d[0] + d[2] - p.px(g.pad));
        let y = d[1] + p.middle(d[3], &p.body);
        text.push(*label, x, y, &p.body, theme.text_primary, d);
        let room = right - x - measure(font, label, &p.body) - p.px(theme.space.xl);
        let shown = fit(font, value, &p.body, room);
        let w = measure(font, &shown, &p.body);
        text.push(shown, right - w, y, &p.body, theme.text_secondary, d);
    }
}

fn about_pane(fb: &mut Surface, text: &mut Text, p: &Painter, font: &mut Option<CachedFont>, about: &about::About) {
    let theme = Theme::active();
    let (g, tiles) = (theme.group, theme.tiles);
    let (hardware, software) = (about::hardware_rows(about), about::software_rows(about));
    let l = layout::about(theme, p.f, hardware.len(), software.len());

    // The hero: the mark, the name, the version, and the build.
    group::draw_group(fb, &rect(l.hero), theme);
    let mark = [l.hero[0] + g.pad, l.hero[1] + g.pad, tiles.hero, tiles.hero];
    group::draw_tile(fb, &rect(mark), tiles.hero_radius, theme.accent);
    let m = p.area(mark);
    let b_w = measure(font, "B", &p.display);
    text.push_medium("B", m[0] + (m[2] - b_w) / 2, m[1] + p.middle(m[3], &p.display), &p.display, tiles.glyph, m);
    let release = about::kernel_release(&about.kernel);
    let x = mark[0] + mark[2] + theme.space.l;
    let clip = p.area([x, l.hero[1], l.hero[0] + l.hero[2] - g.pad - x, l.hero[3]]);
    let version = match &release.version {
        Some(v) => format!("Version {v}"),
        None => fit(font, &about.kernel, &p.body, clip[2]),
    };
    let build = release.build.map(|b| format!("Build {b}"));
    let block = p.display.line_h + p.body.line_h + build.as_ref().map_or(0, |_| p.small.line_h);
    let mut y = clip[1] + (clip[3] - block) / 2;
    text.push_medium("Breenix", clip[0], y, &p.display, theme.text_primary, clip);
    y += p.display.line_h;
    text.push(version, clip[0], y, &p.body, theme.text_secondary, clip);
    y += p.body.line_h;
    if let Some(build) = build {
        text.push(build, clip[0], y, &p.small, theme.text_secondary, clip);
    }

    match l.software {
        Some((software_caption, software_card)) => {
            caption(text, p, l.hardware_caption, "Hardware");
            facts(fb, text, p, font, l.hardware, &hardware);
            caption(text, p, software_caption, "Software");
            facts(fb, text, p, font, software_card, &software);
        }
        None => {
            caption(text, p, l.hardware_caption, "System");
            facts(fb, text, p, font, l.hardware, &[hardware, software].concat());
        }
    }
}

/// The + and − under the account list: a cross or a bar in a square control.
fn sign_button(fb: &mut Surface, hits: &mut Vec<Hit>, app: &App, p: &Painter, b: Button, a: Area) {
    let theme = Theme::active();
    let enabled = app.disabled(b).is_none();
    let d = p.area(a);
    control(fb, p, d, theme.widget_bg, (app.focus == Focus::Button(b) && app.sheet.is_none(), theme.panel_bg));
    let color = if enabled { theme.text_primary } else { theme.text_secondary };
    let (len, w) = (d[2] * 2 / 5, (d[2] / 12).max(p.px(theme.border_width)));
    let (cx, cy) = (d[0] + d[2] / 2, d[1] + d[3] / 2);
    fill(fb, [cx - len / 2, cy - w / 2, len, w], color);
    if b == Button::AddUser {
        fill(fb, [cx - w / 2, cy - len / 2, w, len], color);
    }
    if enabled {
        hits.push(Hit { target: Target::Control(Focus::Button(b)), rect: d });
    }
}

/// A button sized to its label with its right edge at logical `right`, centred on row `r`.
fn row_button(fb: &mut Surface, text: &mut Text, hits: &mut Vec<Hit>, app: &App, p: &Painter, font: &mut Option<CachedFont>, b: Button, r: Area, right: i32, backdrop: Color) {
    let theme = Theme::active();
    let label = button_label(app, b);
    let label_w = measure(font, label, &p.body);
    let w = measure_logical(font, label, &p.body) + 2 * theme.space.l;
    let h = theme.control_height;
    let d = p.area([right - w, r[1] + (r[3] - h) / 2, w, h]);
    let enabled = app.available(b);
    button(fb, text, p, d, (label, label_w), enabled, (app.focus == Focus::Button(b) && app.sheet.is_none(), backdrop));
    if enabled {
        hits.push(Hit { target: Target::Control(Focus::Button(b)), rect: d });
    }
}

/// An account's name over its login, starting at logical `x` on row `r` and ending before
/// `right`, with the signed-in account marked after its name.
fn names(text: &mut Text, p: &Painter, font: &mut Option<CachedFont>, user: &UserRow, me: bool, (x, right): (i32, i32), r: Area) {
    let theme = Theme::active();
    let d = p.area(r);
    let (x, right) = (p.px(x), p.px(right));
    // An account whose full name is empty or is its login shows the login once, centred.
    let login_line = !user.full_name.is_empty() && user.full_name != user.login;
    let block = p.body.line_h + if login_line { p.small.line_h } else { 0 };
    let top = d[1] + (d[3] - block) / 2;
    let mark = if me { measure(font, "You", &p.caption) + p.px(theme.space.s) } else { 0 };
    let name = if login_line { &user.full_name } else { &user.login };
    let shown = fit(font, name, &p.body, right - x - mark);
    let name_w = measure(font, &shown, &p.body);
    let clip = [x, d[1], (right - x).max(0), d[3]];
    text.push(shown, x, top, &p.body, theme.text_primary, clip);
    if me {
        let mx = x + name_w + p.px(theme.space.s);
        text.push("You", mx, top + (p.body.line_h - p.caption.line_h), &p.caption, theme.badge.mark, clip);
    }
    if login_line {
        text.push(fit(font, &user.login, &p.small, right - x), x, top + p.body.line_h, &p.small, theme.text_secondary, clip);
    }
}

fn users_pane(fb: &mut Surface, text: &mut Text, hits: &mut Vec<Hit>, app: &App, p: &Painter, font: &mut Option<CachedFont>, users: &Users) {
    let theme = Theme::active();
    let (g, tiles, sp) = (theme.group, theme.tiles, theme.space);
    let l = layout::users(theme, p.f, users.rows.len(), app.unlisted());

    // The accounts, one card row each.
    let first = layout::first_shown(app.selected, l.visible);
    let shown = users.rows.len().saturating_sub(first).min(l.visible);
    let heights = vec![g.tall_row_height; shown.max(1)];
    group::draw_group(fb, &rect(l.list), theme);
    group::draw_rules(fb, &rect(l.list), &heights, theme);
    let focused = app.focus == Focus::Users && app.sheet.is_none();
    for (row_index, user) in users.rows.iter().enumerate().skip(first).take(l.visible) {
        let r = group::row_rect(&rect(l.list), &heights, row_index - first);
        let r = [r.x, r.y, r.w, r.h];
        if row_index == app.selected {
            selection(fb, p, r, focused);
        }
        let d = tiles.avatar;
        let ax = r[0] + g.pad;
        avatar(fb, text, p, font, (ax, r[1] + (r[3] - d) / 2, d), user, &p.caption);
        let badge_x = badge(fb, text, p, font, r, r[0] + r[2] - g.pad, user.admin);
        names(text, p, font, user, user.uid == app.uid, (ax + d + sp.m, badge_x - sp.m), r);
        hits.push(Hit { target: Target::User(row_index), rect: p.area(r) });
    }
    if users.rows.is_empty() {
        let d = p.area([l.list[0] + g.pad, l.list[1], l.list[2] - 2 * g.pad, g.tall_row_height]);
        text.push("No user accounts", d[0], d[1] + p.middle(d[3], &p.small), &p.small, theme.text_secondary, d);
    }

    // Adding and removing, with why either is unavailable beside them.
    sign_button(fb, hits, app, p, Button::AddUser, l.add);
    sign_button(fb, hits, app, p, Button::Remove, l.remove);
    // Why a control is unavailable.
    let reason = p.area(l.reason);
    let hint = fit(font, &disabled_messages(app).join(" "), &p.small, reason[2]);
    text.push(hint, reason[0], reason[1] + p.middle(reason[3], &p.small), &p.small, theme.text_secondary, reason);

    // Who is signed in, with their own password, when the list has no row for them (root).
    if let Some(card) = l.me {
        group::draw_group(fb, &rect(card), theme);
        let who = users.me.as_ref().map_or_else(|| format!("user ID {}", app.uid), |me| String::from_utf8_lossy(&me.name).into_owned());
        let role = if users.me_admin { "an administrator" } else { "a standard account" };
        let label_w = measure_logical(font, button_label(app, Button::ChangePassword), &p.body) + 2 * sp.l;
        let right = card[0] + card[2] - g.pad;
        let a = p.area([card[0] + g.pad, card[1], card[2] - 2 * g.pad - label_w - sp.m, card[3]]);
        let line = fit(font, &format!("Signed in as {who}, {role}"), &p.body, a[2]);
        text.push(line, a[0], a[1] + p.middle(a[3], &p.body), &p.body, theme.text_primary, a);
        row_button(fb, text, hits, app, p, font, Button::ChangePassword, card, right, g.back);
    }

    // The selected account: who it is, then its password and its account type.
    let Some(user) = app.selected_row() else { return };
    let heights = l.detail_rows(theme);
    let card = rect(l.detail);
    group::draw_group(fb, &card, theme);
    group::draw_rules(fb, &card, &heights, theme);
    let row = |i: usize| {
        let r = group::row_rect(&card, &heights, i);
        [r.x, r.y, r.w, r.h]
    };
    let right = l.detail[0] + l.detail[2] - g.pad;
    let head = row(0);
    let d = tiles.avatar_large;
    let ax = head[0] + g.pad;
    avatar(fb, text, p, font, (ax, head[1] + (head[3] - d) / 2, d), user, &p.body);
    let badge_x = badge(fb, text, p, font, head, right, user.admin);
    names(text, p, font, user, user.uid == app.uid, (ax + d + sp.l, badge_x - sp.m), head);
    for (i, (label, b)) in [("Password", app.password_button()), ("Account type", Button::Admin)].into_iter().enumerate() {
        let r = row(i + 1);
        let a = p.area(r);
        text.push(label, p.px(r[0] + g.pad), a[1] + p.middle(a[3], &p.body), &p.body, theme.text_primary, a);
        row_button(fb, text, hits, app, p, font, b, r, right, g.back);
    }
}

/// The Network pane: the interfaces, with the two changes that act on the chosen one under
/// them, then a card of the settings, the name servers and the host name with their buttons.
fn network_pane(fb: &mut Surface, text: &mut Text, hits: &mut Vec<Hit>, app: &App, p: &Painter, font: &mut Option<CachedFont>, n: &network::Network) {
    let theme = Theme::active();
    let g = theme.group;
    let l = layout::network(theme, p.f, n.interfaces.len());
    let focused = app.focus == Focus::Interfaces && app.sheet.is_none();

    caption(text, p, l.interfaces_caption, "Interfaces");
    let rows = n.interfaces.len().clamp(1, VISIBLE_IFACES);
    let heights = vec![g.row_height; rows];
    group::draw_group(fb, &rect(l.interfaces), theme);
    group::draw_rules(fb, &rect(l.interfaces), &heights, theme);
    let first = layout::first_shown(app.iface_selected, VISIBLE_IFACES);
    for (i, iface) in n.interfaces.iter().enumerate().skip(first).take(VISIBLE_IFACES) {
        let r = group::row_rect(&rect(l.interfaces), &heights, i - first);
        let r = [r.x, r.y, r.w, r.h];
        if i == app.iface_selected {
            selection(fb, p, r, focused);
        }
        let d = p.area(r);
        let (x, right) = (d[0] + p.px(g.pad), d[0] + d[2] - p.px(g.pad));
        let method = method_label(iface, &n.pnp);
        let method_w = measure(font, &method, &p.small);
        text.push(method.clone(), right - method_w, d[1] + p.middle(d[3], &p.small), &p.small, theme.text_secondary, d);
        let name = if iface.up { iface.name.clone() } else { format!("{} (down)", iface.name) };
        let name_w = measure(font, &name, &p.body);
        let y = d[1] + p.middle(d[3], &p.body);
        text.push(name, x, y, &p.body, theme.text_primary, d);
        let addresses = if iface.addresses.is_empty() { "No address".to_string() } else { iface.addresses.join(", ") };
        let ax = x + name_w + p.px(theme.space.l);
        let shown = fit(font, &addresses, &p.body, right - method_w - p.px(theme.space.l) - ax);
        text.push(shown, ax, y, &p.body, theme.text_secondary, d);
        hits.push(Hit { target: Target::Iface(i), rect: d });
    }
    if n.interfaces.is_empty() {
        let d = p.area([l.interfaces[0] + g.pad, l.interfaces[1], l.interfaces[2] - 2 * g.pad, g.row_height]);
        text.push("No network interfaces", d[0], d[1] + p.middle(d[3], &p.small), &p.small, theme.text_secondary, d);
    }

    // The changes to the chosen interface, sized to their labels, and why any is unavailable.
    let mut x = l.actions[0];
    for b in [Button::UseDhcp, Button::SetStatic] {
        let w = measure_logical(font, button_label(app, b), &p.body) + 2 * theme.space.l;
        row_button(fb, text, hits, app, p, font, b, l.actions, x + w, theme.panel_bg);
        x += w + theme.space.m;
    }
    let reason = p.area([x + theme.space.s, l.actions[1], (l.actions[0] + l.actions[2] - x - theme.space.s).max(0), l.actions[3]]);
    let hint = fit(font, &net_disabled_messages(app).join(" "), &p.small, reason[2]);
    text.push(hint, reason[0], reason[1] + p.middle(reason[3], &p.small), &p.small, theme.text_secondary, reason);

    // The settings: a label, its value, and the button that changes it where there is one.
    caption(text, p, l.settings_caption, "Settings");
    let settings = network_rows(n);
    let heights = vec![g.row_height; settings.len()];
    let card = rect(l.settings);
    group::draw_group(fb, &card, theme);
    group::draw_rules(fb, &card, &heights, theme);
    let right = l.settings[0] + l.settings[2] - g.pad;
    for (i, (label, value)) in settings.into_iter().enumerate() {
        let r = group::row_rect(&card, &heights, i);
        let r = [r.x, r.y, r.w, r.h];
        let d = p.area(r);
        let x = d[0] + p.px(g.pad);
        let y = d[1] + p.middle(d[3], &p.body);
        text.push(label, x, y, &p.body, theme.text_primary, d);
        let changer = match label {
            "DNS servers" => Some(Button::SetDns),
            "Host name" => Some(Button::SetHostname),
            _ => None,
        };
        let value_right = match changer {
            Some(b) => {
                let w = measure_logical(font, button_label(app, b), &p.body) + 2 * theme.space.l;
                row_button(fb, text, hits, app, p, font, b, r, right, g.back);
                p.px(right - w - theme.space.m)
            }
            None => p.px(right),
        };
        let room = value_right - x - measure(font, label, &p.body) - p.px(theme.space.xl);
        let shown = fit(font, &value, &p.body, room);
        let w = measure(font, &shown, &p.body);
        text.push(shown, value_right - w, y, &p.body, theme.text_secondary, d);
    }
}

/// The Date & Time pane: the clock card and the network time card, each row with the button
/// that changes it where there is one, then how long a manual time lasts or why a change is
/// unavailable.
fn datetime_pane(fb: &mut Surface, text: &mut Text, hits: &mut Vec<Hit>, app: &App, p: &Painter, font: &mut Option<CachedFont>, d: &datetime::DateTime) {
    let theme = Theme::active();
    let g = theme.group;
    let l = layout::datetime(theme, p.f);
    let rows = datetime_rows(d);
    let (clock, network) = rows.split_at(layout::CLOCK_ROWS);
    for (caption_area, card, rows, label) in [(l.clock_caption, l.clock, clock, "Clock"), (l.network_caption, l.network, network, "Network Time")] {
        caption(text, p, caption_area, label);
        let heights = vec![g.row_height; rows.len()];
        group::draw_group(fb, &rect(card), theme);
        group::draw_rules(fb, &rect(card), &heights, theme);
        let right = card[0] + card[2] - g.pad;
        for (i, (label, value)) in rows.iter().enumerate() {
            let r = group::row_rect(&rect(card), &heights, i);
            let r = [r.x, r.y, r.w, r.h];
            let a = p.area(r);
            let x = a[0] + p.px(g.pad);
            let y = a[1] + p.middle(a[3], &p.body);
            text.push(*label, x, y, &p.body, theme.text_primary, a);
            let changer = match *label {
                "Date and time" => Some(Button::SetTime),
                "Time zone" => Some(Button::SetZone),
                "Network time" => Some(Button::NetworkTime),
                _ => None,
            };
            let value_right = match changer {
                Some(b) => {
                    let w = measure_logical(font, button_label(app, b), &p.body) + 2 * theme.space.l;
                    row_button(fb, text, hits, app, p, font, b, r, right, g.back);
                    p.px(right - w - theme.space.m)
                }
                None => p.px(right),
            };
            let room = value_right - x - measure(font, label, &p.body) - p.px(theme.space.xl);
            let shown = fit(font, value, &p.body, room);
            let w = measure(font, &shown, &p.body);
            text.push(shown, value_right - w, y, &p.body, theme.text_secondary, a);
        }
    }
    let hint = p.area([l.hint[0] + g.pad, l.hint[1], l.hint[2] - g.pad, l.hint[3]]);
    let shown = fit(font, &time_disabled_messages(app).join(" "), &p.small, hint[2]);
    text.push(shown, hint[0], hint[1] + p.middle(hint[3], &p.small), &p.small, theme.text_secondary, hint);
}

/// Draw the window and return what each area does when clicked. Sizes, colours, and spaces
/// come from the look (ruling DEV-628); `layout` places the cards.
fn render(fb: &mut Surface, app: &App, scale: u32, font: &mut Option<CachedFont>) -> Vec<Hit> {
    let theme = Theme::active();
    let (sp, ch) = (theme.space, theme.control_height);
    let (w, h) = (fb.width() as i32, fb.height() as i32);
    let logical = |n: i32| n / scale.max(1) as i32;
    let f = Frame::new([logical(w), logical(h)], app.scroll);
    let p = Painter::new(font.as_ref(), scale, w, h, f);
    let mut hits = Vec::new();
    let mut text = Text::default();
    fb.clear(theme.panel_bg);

    sidebar(fb, &mut text, &mut hits, app, &p);
    // The pane's column scrolls under the sidebar and above the status line: its shapes, its
    // text, and its hit areas are clipped to what shows (ruling DEV-635(2)(c)).
    let view = p.area(layout::viewport(theme, f));
    let column_hits = hits.len();
    fb.push_clip(Clip::new(view[0], view[1], view[2], view[3]));
    text.bound = Some(view);
    header(fb, &mut text, &p, app.pane);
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
    match (app.pane, &app.about, &app.users) {
        _ if failed.is_some() => {
            // What failed, with Retry on the right of the same card row.
            let r = layout::failed(theme, f);
            group::draw_group(fb, &rect(r), theme);
            let label_w = measure(font, "Retry", &p.body);
            let w = measure_logical(font, "Retry", &p.body) + 2 * sp.l;
            let b = p.area([r[0] + r[2] - theme.group.pad - w, r[1] + (r[3] - ch) / 2, w, ch]);
            button(fb, &mut text, &p, b, ("Retry", label_w), true, (app.focus == Focus::Retry && app.sheet.is_none(), theme.group.back));
            hits.push(Hit { target: Target::Control(Focus::Retry), rect: b });
            let a = p.area(r);
            let x = a[0] + p.px(theme.group.pad);
            let room = b[0] - x - p.px(sp.l);
            let error = fit(font, failed.as_deref().unwrap_or(""), &p.small, room);
            text.push(error, x, a[1] + p.middle(a[3], &p.small), &p.small, theme.text_secondary, a);
        }
        (Pane::About, Loaded::Ready(about), _) => about_pane(fb, &mut text, &p, font, about),
        (Pane::Users, _, Loaded::Ready(users)) => users_pane(fb, &mut text, &mut hits, app, &p, font, users),
        (Pane::Network, _, _) => {
            if let Loaded::Ready(n) = &app.network {
                network_pane(fb, &mut text, &mut hits, app, &p, font, n);
            }
        }
        (Pane::DateTime, _, _) => {
            if let Loaded::Ready(d) = &app.datetime {
                datetime_pane(fb, &mut text, &mut hits, app, &p, font, d);
            }
        }
        _ => {}
    }
    fb.pop_clip();
    text.bound = None;
    for hit in &mut hits[column_hits..] {
        hit.rect = intersect(hit.rect, view);
    }
    hits.retain(|hit| hit.rect[2] > 0 && hit.rect[3] > 0);
    let status = p.area(layout::status_line(theme, f));
    text.push(app.status.clone(), status[0], status[1] + p.middle(status[3], &p.small), &p.small, theme.text_secondary, status);
    text.finish(fb, font.as_mut());

    // A sheet covers the window; only its controls take clicks.
    let Some(sheet) = &app.sheet else { return hits };
    hits.clear();
    let mut text = Text::default();
    // A sheet that sets a password states the rule beside the new password, the field it
    // describes; any other sheet's message is its question, under its title. Its lines come
    // from the layout, which scrolls a sheet taller than the window.
    let l = layout::sheet_of(theme, f, sheet, sheet.scroll);
    let row = p.px(l.line);
    let beside = sheet.fields.iter().position(|f| f.key == "new");
    let pad = p.px(l.pad);
    let label_w = sheet.fields.iter().map(|f| measure(font, f.label, &p.small)).max().unwrap_or(0) + p.px(sp.l);
    let hint_w = if beside.is_some() { p.px(sp.m) + measure(font, &sheet.message, &p.small) } else { 0 };
    let message_w = if beside.is_none() { measure(font, &sheet.message, &p.small) } else { 0 };
    // The field narrows, down to four controls' height, when the window is too narrow for it.
    let room = p.w - 2 * p.px(sp.m) - 2 * pad - label_w - hint_w;
    let field_w = p.px(theme.field_width).min(room).max(p.px(4 * ch));
    let sheet_w = (label_w + field_w + hint_w).max(measure(font, &sheet.title, &p.heading)).max(message_w) + 2 * pad;
    let s = [((p.w - sheet_w) / 2).max(p.px(sp.m)), p.px(l.top), sheet_w, p.px(l.h)];
    let line = p.px(theme.border_width);
    let radius = p.px(theme.group.radius);
    // The sheet stands off the pane on a rim of the look's shadow.
    let rim = p.px(sp.s);
    smooth::rounded_rect(fb, s[0] - rim, s[1] - rim + line, s[2] + 2 * rim, s[3] + 2 * rim, radius + rim, theme.group.shadow);
    smooth::rounded_rect(fb, s[0], s[1], s[2], s[3], radius, theme.border);
    smooth::rounded_rect(fb, s[0] + line, s[1] + line, s[2] - 2 * line, s[3] - 2 * line, (radius - line).max(0), theme.group.back);
    let x0 = s[0] + pad;
    let title_y = p.px(l.title);
    text.push_medium(&sheet.title, x0, title_y + p.middle(row, &p.heading), &p.heading, theme.text_primary, s);
    if let Some(y) = l.message {
        text.push(sheet.message.clone(), x0, p.px(y) + p.middle(row, &p.small), &p.small, theme.text_secondary, s);
    }
    let note = if sheet.pending { Some("Working\u{2026}".to_string()) } else { sheet.error.clone() };
    if let Some(note) = note {
        text.push(note, x0, p.px(l.note) + p.middle(row, &p.body), &p.body, theme.text_primary, s);
    }
    let fx = x0 + label_w;
    let field_h = p.px(ch);
    for (i, field) in sheet.fields.iter().enumerate() {
        let y = p.px(l.fields[i]);
        let r = [fx, y, field_w, field_h];
        text.push(field.label, x0, y + p.middle(field_h, &p.small), &p.small, theme.text_secondary, s);
        control(fb, &p, r, theme.panel_bg, (app.focus == Focus::Field(i), theme.group.back));
        let inside = [r[0] + p.px(sp.s), r[1], r[2] - p.px(2 * sp.s), r[3]];
        text.push(field.shown(), r[0] + p.px(sp.m), y + p.middle(field_h, &p.body), &p.body, theme.text_primary, inside);
        if beside == Some(i) {
            text.push(sheet.message.clone(), r[0] + r[2] + p.px(sp.m), y + p.middle(field_h, &p.small), &p.small, theme.text_secondary, s);
        }
        hits.push(Hit { target: Target::Control(Focus::Field(i)), rect: r });
    }
    if let (Some(admin), Some(check_y)) = (sheet.admin, l.check) {
        let y = p.px(check_y);
        let c = p.px(theme.check_size);
        let b = [fx, y + (field_h - c) / 2, c, c];
        control(fb, &p, b, if admin { theme.accent } else { theme.panel_bg }, (app.focus == Focus::Check, theme.group.back));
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
    let by = p.px(l.buttons);
    let cancel = [s[0] + s[2] - pad - bw, by, bw, field_h];
    let ok = [cancel[0] - p.px(sp.m) - bw, by, bw, field_h];
    default_button(fb, &mut text, &p, ok, (sheet.confirm, ok_w), !sheet.pending, app.focus == Focus::Ok);
    button(fb, &mut text, &p, cancel, ("Cancel", cancel_w), !sheet.pending, (app.focus == Focus::Cancel, theme.group.back));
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
                // A button the pane does not draw now (the other account's password button)
                // stays in the tree without Visible.
                let mut flags = Vec::new();
                if app.shown(b) {
                    flags.push(Flag::Visible);
                }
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
    let mut hits = Hits::default();
    let mut pending: Option<helper_client::Pending> = None;
    let mut redraw = true;
    loop {
        if redraw {
            match win.surface() {
                Ok(fb) => {
                    // The layout follows the client's size; keep the focus in sight in it.
                    let logical = |n: usize| n as i32 / scale.max(1) as i32;
                    layout::settle_scroll(Theme::active(), [logical(fb.width()), logical(fb.height())], &mut app);
                    hits = Hits::new(render(fb, &app, scale, &mut font), &app);
                }
                Err(e) => {
                    eprintln!("bprefs: surface: {e}");
                    std::process::exit(1);
                }
            }
            publish(&mut win, &app, hits.list());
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
                // The wheel scrolls the sheet, or else the pane's column, a row a step;
                // settle_scroll keeps it within what there is.
                Event::Scroll { delta_y, .. } if delta_y != 0 => {
                    let step = delta_y * Theme::active().row_height;
                    match app.sheet.as_mut() {
                        Some(sheet) => sheet.scroll = (sheet.scroll - step).max(0),
                        None => app.scroll = (app.scroll - step).max(0),
                    }
                }
                Event::MouseButton { button: breengel::buttons::LEFT, pressed: true, x, y } => hits.click(&mut app, x, y),
                Event::CloseRequested => close = true,
                // After a resize or a new font, the last frame's areas are out of date.
                Event::ResizeRequested { width, height } => {
                    resize = Some((width, height));
                    hits.invalidate();
                }
                Event::FontChanged => {
                    reload_font = true;
                    hits.invalidate();
                }
                Event::Resized { .. } => hits.invalidate(),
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
