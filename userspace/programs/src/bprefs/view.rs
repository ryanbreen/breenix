//! What Preferences shows (rulings DEV-628 and DEV-635(2)): the pane list down the left side,
//! the chosen pane as a `Form`, the last change's outcome at the foot, and a sheet over them.
//! Logical units throughout; this file calls libbui and libgfx only, so the host renderer
//! draws exactly what the app draws.
use crate::about;
use crate::app::{self, capitalized, sentence, App, Button, Loaded, Pane, Switch, UserRow, Users, APPEARANCE_IS, BUTTONS, MANUAL_TIME_LASTS, NET_BUTTONS, PANES, TIME_BUTTONS};
use crate::rules::Refusal;
use crate::{datetime, network};
use libbui::text::{self, Align};
use libbui::theme::Hue;
use libbui::tree::{Flag, Node, Role, Tree};
use libbui::widget::dialog::DialogEvent;
use libbui::widget::file_browser::icons::mix;
use libbui::widget::form::{self, Form, FormEvent, Part, Row, Section};
use libbui::widget::group::{self, BadgeKind};
use libbui::widget::list::{List, ListEvent, ListItem};
use libbui::widget::status_line::{StatusKind, StatusLine};
use libbui::widget::Widget;
use libbui::{drawing, InputState, Key, KeyInput, Rect, Theme};
use libgfx::smooth;
use libgfx::surface::{Rect as Clip, Surface};
use libjson::{json, Value};

/// The window's size when it opens.
pub const WINDOW: (i32, i32) = (760, 520);

const NOWHERE: Rect = Rect { x: 0, y: 0, w: 0, h: 0 };
/// The rows the view draws itself.
const HEADER: &str = "header";
const HERO: &str = "hero";
const ACCOUNT: &str = "account";
/// The other stops besides the buttons.
const PANE_LIST: &str = "panes";
const USERS: &str = "users";
const INTERFACES: &str = "interfaces";
const RETRY: &str = "retry";
const HOURS: &str = "clock-24-hour";
const LIGHT: &str = "light-appearance";

pub struct Prefs {
    pub app: App,
    panes: List,
    form: Form,
    /// `app.status` at the foot, for as long as it shows.
    status: StatusLine,
    size: (i32, i32),
    /// Whether the window shows the present rows. A press that comes before it does was aimed
    /// at what the rows were, such as another account's button (DEV-635(2)(b)).
    drawn: bool,
}

impl Prefs {
    pub fn new(app: App) -> Self {
        let theme = Theme::active();
        let rows = PANES.iter().map(|p| ListItem::new(p.key(), p.title())).collect();
        let mut panes = List::new(NOWHERE, theme.sidebar.row_height, rows).bare(theme.sidebar.back);
        panes.select(PANES.iter().position(|p| *p == app.pane));
        let mut prefs = Self { app, panes, form: Form::new(NOWHERE), status: StatusLine::new(NOWHERE), size: WINDOW, drawn: false };
        prefs.layout(WINDOW);
        prefs
    }

    pub fn layout(&mut self, size: (i32, i32)) {
        self.size = size;
        let theme = Theme::active();
        self.app.window = self.window();
        self.panes.set_theme(theme);
        self.panes.set_rect(Rect::new(0, theme.space.m, theme.sidebar.width - theme.border_width, size.1 - theme.space.m));
        self.form.set_theme(theme);
        if let Some(sheet) = &mut self.app.sheet {
            sheet.dialog.layout(self.app.window);
        }
        self.refresh();
    }

    fn window(&self) -> Rect {
        Rect::new(0, 0, self.size.0, self.size.1)
    }

    /// Say `app.status`, what the change that just finished did or why it failed, for a while.
    pub fn say(&mut self, kind: StatusKind, now_ms: u64) {
        if !self.app.status.is_empty() {
            self.status.show(kind, self.app.status.as_str(), now_ms);
        }
    }

    /// The strip at the foot that says what the last change did, while it does.
    fn foot(&self) -> Rect {
        let theme = Theme::active();
        let h = if self.app.status.is_empty() { 0 } else { theme.group.row_height };
        let x = theme.sidebar.width;
        Rect::new(x, self.size.1 - h, (self.size.0 - x).max(0), h)
    }

    /// Show the app's state as it is now.
    pub fn refresh(&mut self) {
        let (foot, theme) = (self.foot(), Theme::active());
        self.form.set_sections(sections(&self.app));
        self.form.set_rect(Rect::new(foot.x, 0, foot.w, foot.y));
        let pad = theme.space.xxl + theme.group.pad;
        self.status.set_rect(Rect::new(foot.x + pad, foot.y, (foot.w - 2 * pad).max(0), foot.h));
    }

    /// The rows are about to stand for something else: a press in progress is not for them.
    fn turned(&mut self) {
        self.drawn = false;
        self.form.cancel_press();
        self.refresh();
    }

    /// The key of the stop that has the keyboard.
    pub fn focused(&self) -> &str {
        match &self.app.sheet {
            Some(sheet) => sheet.focused(),
            None => self.form.focused().unwrap_or(PANE_LIST),
        }
    }

    pub fn choose_pane(&mut self, pane: Pane) {
        if pane != self.app.pane {
            self.app.pane = pane;
            // What another program changed since the last read, such as an account removed.
            self.app.reload = true;
            self.panes.select(PANES.iter().position(|p| *p == pane));
            // Each pane starts at its top.
            self.form = Form::new(self.form.rect());
        }
        self.form.focus(None);
        self.turned();
    }

    /// Press a button, or retry a failed pane.
    fn press(&mut self, key: &str) {
        if key == RETRY {
            self.app.reload = true;
        } else if let Some(button) = Button::from_key(key) {
            self.app.press(button);
            if self.app.sheet.is_some() {
                self.turned();
            }
        }
    }

    fn took(&mut self, event: FormEvent) -> bool {
        match event {
            FormEvent::Pressed(key) => self.press(&key),
            FormEvent::Toggled(key, on) if key == HOURS || key == LIGHT => {
                self.app.turn(if key == HOURS { Switch::Hours(on) } else { Switch::Light(on) });
                self.refresh();
            }
            FormEvent::Selected(key, i) => {
                if key == USERS { self.app.selected = i } else { self.app.iface_selected = i }
                self.turned();
            }
            _ => return self.form.last_update_redraw(),
        }
        true
    }

    fn answered(&mut self, event: DialogEvent) -> bool {
        let DialogEvent::Chose(answer) = event else {
            return self.app.sheet.as_ref().is_some_and(|sheet| sheet.dialog.last_update_redraw());
        };
        self.app.answer(answer);
        self.drawn &= self.app.sheet.is_some();
        true
    }

    fn pane_event(&mut self, event: ListEvent) -> bool {
        match event {
            ListEvent::Selected(i) => self.choose_pane(PANES[i]),
            ListEvent::Activated(_) | ListEvent::None => return self.panes.last_update_redraw(),
        }
        true
    }

    /// A key; whether the window changed.
    pub fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if let Some(sheet) = &mut self.app.sheet {
            let event = sheet.dialog.key(key);
            return self.answered(event);
        }
        if key.key == Key::Tab && !key.primary() && !key.alt {
            // Past either end of the pane's stops, the pane list has the keyboard.
            self.form.step(!key.shift);
            return true;
        }
        if self.form.focused().is_none() {
            self.panes.set_focused(true);
            let event = self.panes.key(key);
            return self.pane_event(event);
        }
        let event = self.form.key(key);
        self.took(event)
    }

    /// The pointer; whether the window changed.
    pub fn pointer(&mut self, input: &InputState) -> bool {
        if input.mouse_pressed && !self.drawn {
            return false;
        }
        if let Some(sheet) = &mut self.app.sheet {
            let event = sheet.dialog.update(input);
            return self.answered(event);
        }
        let on_list = self.panes.update(input);
        let redraw = self.panes.last_update_redraw();
        if input.mouse_pressed && self.panes.rect().contains(input.mouse_x, input.mouse_y) {
            self.form.focus(None);
            self.pane_event(on_list);
            return true;
        }
        let event = self.form.update(input);
        self.took(event) || redraw
    }

    pub fn wheel(&mut self, dx: i32, dy: i32) -> bool {
        match &mut self.app.sheet {
            Some(sheet) => sheet.dialog.form_mut().is_some_and(|form| form.wheel(dx, dy)),
            None => self.form.wheel(dx, dy),
        }
    }

    /// While a scroll bar's track is held: how long to wait before `tick`, and what it moves.
    pub fn wake(&mut self) -> Option<u64> {
        self.shown_form().and_then(Form::wake)
    }
    pub fn tick(&mut self, now_ms: u64) -> bool {
        self.shown_form().is_some_and(|form| form.tick(now_ms))
    }
    fn shown_form(&mut self) -> Option<&mut Form> {
        match &mut self.app.sheet {
            Some(sheet) => sheet.dialog.form_mut(),
            None => Some(&mut self.form),
        }
    }

    /// How long to wait before `status_tick`, which ends the message at the foot.
    pub fn status_wake(&mut self) -> Option<u64> {
        self.status.wake()
    }
    pub fn status_tick(&mut self, now_ms: u64) -> bool {
        let ended = self.status.tick(now_ms);
        if ended {
            self.app.status.clear();
            self.refresh();
        }
        ended
    }

    /// The window shows the present rows from now on, so presses are for them.
    pub fn shows(&mut self) {
        self.drawn = true;
    }

    pub fn draw(&mut self, fb: &mut Surface, theme: &Theme) {
        self.shows();
        fb.clear(theme.panel_bg);
        let (side, line) = (theme.sidebar, theme.border_width);
        drawing::fill_rect(fb, 0, 0, side.width, self.size.1, side.back);
        drawing::fill_rect(fb, side.width - line, 0, line, self.size.1, theme.separator);
        self.panes.set_focused(self.form.focused().is_none() && self.app.sheet.is_none());
        self.panes.draw_with(fb, theme, |fb, row| {
            let s = theme.tiles.small;
            let tile = Rect::new(row.rect.x + side.pad, row.rect.y + (row.rect.h - s) / 2, s, s);
            draw_pane_tile(fb, PANES[row.index], tile, theme.tiles.radius, theme);
            let x = tile.right() + theme.space.m;
            let name = Rect::new(x, row.rect.y, (row.rect.right() - x).max(0), row.rect.h);
            text::draw_in(fb, &row.item.name, &name, Align::Left, theme.text.body, row.ink, theme);
        });
        let app = &self.app;
        self.form.draw_with(fb, theme, |fb, part| draw_part(fb, app, &part, theme));
        let foot = self.foot();
        if foot.h > 0 {
            drawing::fill_rect(fb, foot.x, foot.y, foot.w, line, theme.separator);
            self.status.draw(fb, theme);
        }
        if let Some(sheet) = &app.sheet {
            sheet.dialog.draw(fb, theme);
        }
    }

    /// The UI tree. The controls of the pane and of the sheet are reported by their own keys,
    /// with the values Preferences gives them, among the parts the form reports.
    pub fn tree(&self) -> Tree {
        let (app, theme, window) = (&self.app, Theme::active(), self.window());
        let mut root = node("prefs", None, Role::Window, "Preferences", window, window);
        root.value = json!({
            "pane": app.pane.key(),
            "focus": self.focused(),
            "status": app.status,
            "uid": app.uid,
            "sheet": app.sheet.as_ref().map(|s| s.kind.key()),
        });
        let mut children = self.panes.tree_nodes(PANE_LIST, Some("prefs"), window, theme);
        children[0].name = "Panes".into();
        children[0].value = json!({"rows": PANES.iter().map(|p| p.title()).collect::<Vec<_>>(), "selected": self.panes.selected()});
        flag(&mut children[0], Flag::Focused, self.focused() == PANE_LIST);

        let mut parts = self.form.tree_nodes("form", Some("prefs"), window, theme);
        for key in [INTERFACES, RETRY, HOURS, LIGHT] {
            rename(&mut parts, &format!("form/{key}"), key);
        }
        // The pane's state, on the list it has or else on the form as a whole.
        let state = node(app.pane.key(), Some("prefs"), Role::Status, app.pane.title(), self.form.rect(), window);
        name_part(&mut parts, "form/users", state, state_value(app));
        for (button, why, message) in buttons(app) {
            let absent = node(button.key(), Some(app.pane.key()), Role::Button, "", NOWHERE, window);
            let at = name_part(&mut parts, &format!("form/{}", button.key()), absent,
                json!({"enabled": why.is_none(), "disabled": why, "why": message}));
            parts[at].name = button_name(app, button).into();
            flag(&mut parts[at], Flag::Enabled, why.is_none());
        }
        children.append(&mut parts);
        if !app.status.is_empty() {
            children.push(self.status.tree_node("status", Some("prefs"), window));
        }

        if let Some(sheet) = &app.sheet {
            let mut parts = sheet.dialog.tree_nodes("sheet", Some("prefs"), window);
            let fields: Vec<Value> = sheet.entries.iter().map(|e| {
                let mut value = entry_value(sheet, e);
                value["key"] = e.key.into();
                value["label"] = e.label.into();
                value
            }).collect();
            parts[0].value = json!({
                "kind": sheet.kind.key(),
                "login": sheet.login,
                "message": sheet.message,
                "fields": fields,
                "admin": sheet.admin(),
                "error": sheet.dialog.error(),
                "pending": sheet.pending(),
            });
            for e in &sheet.entries {
                let absent = node(e.key, Some("sheet"), Role::Textfield, e.label, NOWHERE, window);
                name_part(&mut parts, &format!("sheet.form/{}", e.key), absent, entry_value(sheet, e));
            }
            for (part, key) in [(format!("sheet.form/{}", app::CHECK), app::CHECK), (format!("sheet.button{}", app::OK), "ok"),
                (format!("sheet.button{}", app::CANCEL), "cancel")] {
                rename(&mut parts, &part, key);
            }
            children.append(&mut parts);
        }
        Tree { root, children }
    }
}

// ---- The UI tree ----

fn node(key: &str, parent: Option<&str>, role: Role, name: &str, bounds: Rect, window: Rect) -> Node {
    let clip = bounds.intersection(window);
    let mut flags = vec![Flag::Enabled];
    if clip.w > 0 && clip.h > 0 {
        flags.push(Flag::Visible);
    }
    Node {
        key: key.into(), parent: parent.map(Into::into), role, name: name.into(), value: Value::Null,
        bounds: bounds.as_tree_rect(), clip: clip.as_tree_rect(), flags,
    }
}

fn flag(node: &mut Node, flag: Flag, on: bool) {
    node.flags.retain(|f| *f != flag);
    if on {
        node.flags.push(flag);
    }
}

/// Call part `from`, and what is under it, `to`.
fn rename(parts: &mut [Node], from: &str, to: &str) {
    let under = format!("{from}/");
    let renamed = |key: &str| if key == from { Some(to.to_string()) } else { key.strip_prefix(&under).map(|rest| format!("{to}/{rest}")) };
    for n in parts {
        if let Some(key) = renamed(&n.key) {
            n.key = key;
        }
        if let Some(parent) = n.parent.as_deref().and_then(renamed) {
            n.parent = Some(parent);
        }
    }
}

/// Give part `from` the key, the parent, and `value` of `as_node`, or add `as_node` when no
/// such part shows. Returns where it is.
fn name_part(parts: &mut Vec<Node>, from: &str, mut as_node: Node, value: Value) -> usize {
    let Some(at) = parts.iter().position(|n| n.key == from) else {
        as_node.value = value;
        parts.push(as_node);
        return parts.len() - 1;
    };
    rename(parts, from, &as_node.key);
    parts[at].parent = as_node.parent;
    parts[at].name = as_node.name;
    parts[at].value = value;
    at
}

/// A secret entry reports its length in place of its value.
fn entry_value(sheet: &app::Sheet, e: &app::Entry) -> Value {
    if e.secret {
        json!({"secret": true, "length": sheet.chars(e.key)})
    } else if !e.options.is_empty() {
        json!({"secret": false, "text": String::from_utf8_lossy(sheet.entry(e.key)), "options": e.options})
    } else {
        json!({"secret": false, "text": String::from_utf8_lossy(sheet.entry(e.key))})
    }
}

/// The pane's buttons, each with why it cannot be used and what the pane says about that.
fn buttons(app: &App) -> Vec<(Button, Option<&'static str>, Option<&'static str>)> {
    match app.pane {
        Pane::Users if matches!(app.users, Loaded::Ready(_)) => {
            BUTTONS.iter().map(|&b| (b, app.disabled(b))).map(|(b, why)| (b, why.map(|w| w.reason()), why.map(|w| w.message()))).collect()
        }
        Pane::Network if app.network().is_some() => {
            NET_BUTTONS.iter().map(|&b| (b, app.net_disabled(b))).map(|(b, why)| (b, why.map(|w| w.reason()), why.map(|w| w.message()))).collect()
        }
        Pane::DateTime if app.datetime().is_some() => {
            TIME_BUTTONS.iter().map(|&b| (b, app.time_disabled(b))).map(|(b, why)| (b, why.map(|w| w.reason()), why.map(|w| w.time_message()))).collect()
        }
        _ => Vec::new(),
    }
}

/// What the pane read, or why it could not.
fn state_value(app: &App) -> Value {
    if let Some(error) = failure(app) {
        return json!({"error": error});
    }
    match (app.pane, &app.about, &app.users) {
        (Pane::About, Loaded::Ready(a), _) => {
            let lines = |r: &Result<Vec<String>, String>| match r {
                Ok(lines) => json!({"lines": lines}),
                Err(e) => json!({"error": e}),
            };
            json!({
                "error": Value::Null,
                "kernel": a.kernel,
                "userland": a.userland.as_ref().ok(),
                "machine": a.machine,
                "processors": a.processors.as_ref().ok(),
                "memory_kb": a.memory_kb,
                "display": a.display.as_ref().ok().map(|(w, h, s)| json!({"width": w, "height": h, "scale": s})),
                "pci": lines(&a.pci),
                "usb": lines(&a.usb),
            })
        }
        (Pane::Users, _, Loaded::Ready(users)) => {
            let rows: Vec<Value> = users.rows.iter().map(|r| json!({"login": r.login, "name": r.full_name, "uid": r.uid, "admin": r.admin})).collect();
            let me = users.me.as_ref().map(|m| json!({"name": String::from_utf8_lossy(&m.name), "uid": m.uid}));
            json!({"error": Value::Null, "me": me, "admin": users.me_admin, "rows": rows, "selected": app.selected})
        }
        (Pane::Network, ..) => app.network().map_or(Value::Null, |n| {
            let interfaces: Vec<Value> = n.interfaces.iter().map(|i| {
                let configured = i.configured.as_ref().map(|c| json!({"method": c.method, "address": c.address, "netmask": c.netmask, "gateway": c.gateway, "auto": c.auto}));
                json!({"name": i.name, "up": i.up, "addresses": i.addresses, "configured": configured})
            }).collect();
            json!({
                "error": Value::Null,
                "interfaces": interfaces,
                "selected": app.iface_selected,
                "gateway": n.gateway.as_ref().map(|(gw, dev)| json!({"address": gw, "dev": dev})),
                "pnp": {"proto": if n.pnp.dhcp { "dhcp" } else { "manual" }, "nameservers": n.pnp.nameservers},
                "dhcp": n.client.as_ref().map(|c| json!({"state": c.state, "address": c.address, "pending": c.pending, "last_result": c.last_result})),
                "nameservers": n.nameservers,
                "hostname": n.hostname,
            })
        }),
        (Pane::DateTime, ..) => app.datetime().map_or(Value::Null, |d| json!({
            "error": Value::Null,
            "clock": d.clock,
            "shown": d.local().0,
            "hours_24": d.hours_24,
            "zone": {"name": d.zone.name(), "shown": d.zone.shown()},
            "network_time": d.network_time,
            "servers": d.servers,
            "service": d.service.as_ref().map(|s| json!({"state": s.state, "pid": s.pid, "starts": s.starts})),
            "sync": d.sync.as_ref().map(|s| json!({"syncs": s.syncs, "last_ms": s.last_ms, "source": s.source})),
        })),
        (Pane::Appearance, ..) => json!({"error": Value::Null, "light": app.light}),
        _ => Value::Null,
    }
}

// ---- The panes' rows ----

/// Why the pane shows no state.
fn failure(app: &App) -> Option<&str> {
    let error = match app.pane {
        Pane::About => failed(&app.about),
        Pane::Users => failed(&app.users),
        Pane::Network => failed(&app.network),
        Pane::DateTime => failed(&app.datetime),
        // Whether a change is offered is for the accounts to say.
        Pane::Appearance => failed(&app.users),
    };
    error.map(String::as_str)
}
fn failed<T>(loaded: &Loaded<T>) -> Option<&String> {
    match loaded {
        Loaded::Failed(error) => Some(error),
        Loaded::Ready(_) => None,
    }
}

fn sections(app: &App) -> Vec<Section> {
    let theme = Theme::active();
    let lines = text::line_height_at(theme.text.title, theme) + text::line_height_at(theme.text.small, theme);
    let mut out = vec![Section::new("").bare().row(Row::custom(HEADER, theme.tiles.large.max(lines)))];
    if let Some(error) = failure(app) {
        out.push(Section::new("").row(Row::button(RETRY, "These settings could not be read", "Retry")).note(error));
        return out;
    }
    match app.pane {
        Pane::About => {
            if let Loaded::Ready(about) = &app.about {
                out.extend(about_sections(about, theme));
            }
        }
        Pane::Users => {
            if let Loaded::Ready(users) = &app.users {
                out.extend(users_sections(app, users, theme));
            }
        }
        Pane::Network => out.extend(app.network().map(|n| network_sections(app, n)).into_iter().flatten()),
        Pane::DateTime => out.extend(app.datetime().map(|d| datetime_sections(app, d)).into_iter().flatten()),
        Pane::Appearance => out.push(appearance_section(app)),
    }
    out
}

fn facts(caption: &str, rows: Vec<(&'static str, String)>) -> Section {
    Section::new(caption).rows(rows.iter().map(|(label, value)| Row::value(label, label, value)))
}

fn about_sections(about: &about::About, theme: &Theme) -> Vec<Section> {
    let t = theme.text;
    let lines: i32 = [t.display, t.body, t.small].iter().map(|size| text::line_height_at(*size, theme)).sum();
    let mut out = vec![
        Section::new("").row(Row::custom(HERO, theme.tiles.hero.max(lines) + 2 * theme.group.pad)),
        facts("Hardware", about::hardware_rows(about)),
    ];
    let software = about::software_rows(about);
    if !software.is_empty() {
        out.push(facts("Software", software));
    }
    out
}

fn users_sections(app: &App, users: &Users, theme: &Theme) -> Vec<Section> {
    let two_lines = text::line_height_at(theme.text.body, theme) + text::line_height_at(theme.text.small, theme);
    let items = users.rows.iter().map(|r| ListItem::new(&r.login, name_of(r)).detail(&r.login)).collect();
    let why = |buttons: &[Button]| reasons(buttons.iter().filter_map(|b| app.disabled(*b)).map(|why| why.message()));
    let mut out = vec![Section::new("")
        .list(USERS, "Users", items, Some(app.selected))
        .item_height(theme.group.tall_row_height.max(two_lines + 2 * theme.space.m))
        .empty_message("No user accounts")
        .button(Button::AddUser.key(), "Add User\u{2026}", app.available(Button::AddUser))
        .button(Button::Remove.key(), "Remove User\u{2026}", app.available(Button::Remove))
        .note(&why(&[Button::AddUser, Button::Remove]))];
    // Who is signed in, with their own password, when the list has no row for them (root).
    if app.unlisted() {
        let who = users.me.as_ref().map_or_else(|| format!("user ID {}", app.uid), |me| String::from_utf8_lossy(&me.name).into_owned());
        let role = if users.me_admin { "an administrator" } else { "a standard account" };
        let b = Button::ChangePassword;
        out.push(Section::new("").row(Row::button(b.key(), &format!("Signed in as {who}, {role}"), button_name(app, b)).enabled(app.available(b))));
    }
    if app.selected_row().is_some() {
        let row = |label: &str, b: Button, press: &str| Row::button(b.key(), label, press).enabled(app.available(b));
        let mut card = Section::new("").row(Row::custom(ACCOUNT, theme.tiles.avatar_large.max(two_lines) + 2 * theme.space.m));
        let password = app.password_button();
        // Your own password has one button: on the card above when you are not listed.
        if password != Button::ChangePassword || !app.unlisted() {
            card = card.row(row("Password", password, "Change\u{2026}"));
        }
        card = card.row(row("Account type", Button::Admin, button_name(app, Button::Admin)));
        // Said once, when the reason is the one under the list.
        let (above, here) = (why(&[Button::AddUser, Button::Remove]), why(&[password, Button::Admin]));
        out.push(if above.contains(&here) { card } else { card.note(&here) });
    }
    out
}

fn network_sections(app: &App, n: &network::Network) -> Vec<Section> {
    let list = |v: &[String]| if v.is_empty() { "None".to_string() } else { v.join(", ") };
    let items = n.interfaces.iter().map(|i| {
        let name = if i.up { i.name.clone() } else { format!("{} (down)", i.name) };
        let addresses = if i.addresses.is_empty() { "No address".to_string() } else { i.addresses.join(", ") };
        ListItem::new(&i.name, &name).detail(&format!("{addresses}  \u{b7}  {}", method_label(i, &n.pnp)))
    }).collect();
    let gateway = n.gateway.as_ref().map_or_else(|| "None".to_string(), |(gw, dev)| format!("{gw} on {dev}"));
    let button = |b: Button, label: &str, value: &str| Row::button(b.key(), label, "Change\u{2026}").showing(value).enabled(app.available(b));
    vec![
        Section::new("Interfaces")
            .list(INTERFACES, "Interfaces", items, Some(app.iface_selected))
            .empty_message("No network interfaces")
            .button(Button::UseDhcp.key(), button_name(app, Button::UseDhcp), app.available(Button::UseDhcp))
            .button(Button::SetStatic.key(), button_name(app, Button::SetStatic), app.available(Button::SetStatic))
            .note(&reasons(NET_BUTTONS.iter().filter_map(|b| app.net_disabled(*b)).map(|why| why.message()))),
        Section::new("Settings")
            .row(button(Button::SetDns, "DNS servers", &list(&n.nameservers)))
            .row(button(Button::SetHostname, "Host name", &n.hostname))
            .row(Row::value("gateway-now", "Gateway", &gateway))
            .row(Row::value("client", "DHCP", &dhcp_label(n))),
    ]
}

fn datetime_sections(app: &App, d: &datetime::DateTime) -> Vec<Section> {
    let servers = if d.servers.is_empty() { "From DHCP".to_string() } else { d.servers.join(", ") };
    let synced = match &d.sync {
        None => "Not since this computer started".to_string(),
        Some(s) => {
            let from = match s.source.as_str() {
                "site" => ", from the servers above",
                "dhcp" => ", from the servers DHCP gave",
                "manual" => ", from a server named by hand",
                _ => "",
            };
            format!("{}{from}", ago(d.now_ms.saturating_sub(s.last_ms) / 1000))
        }
    };
    let (now, zone) = d.local();
    let (date, time) = now.split_once(' ').unwrap_or((&now, ""));
    let time = format!("{time} {zone}");
    let button = |b: Button, label: &str, value: &str, press: &str| Row::button(b.key(), label, press).showing(value).enabled(app.available(b));
    let (now, turn) = if d.network_time { ("On", "Turn Off\u{2026}") } else { ("Off", "Turn On\u{2026}") };
    // How long a manual time lasts while one can be set, or why it cannot be.
    let lasts = if app.available(Button::SetTime) { MANUAL_TIME_LASTS.to_string() } else {
        reasons(TIME_BUTTONS.iter().filter_map(|b| app.time_disabled(*b)).map(|why| why.time_message()))
    };
    vec![
        Section::new("Clock")
            // A row each: the date stays where it is, and a narrow window has room for AM and PM.
            .row(Row::value("date", "Date", date))
            .row(button(Button::SetTime, "Time", &time, "Set\u{2026}"))
            .row(button(Button::SetZone, "Time zone", &d.zone.shown(), "Change\u{2026}"))
            // Offered to whom the helper would take it from, as the zone is.
            .row(Row::switch(HOURS, "24-hour clock", if let Some(Switch::Hours(on)) = app.switch { on } else { d.hours_24 }).enabled(app.available(Button::SetZone)))
            .note(&lasts),
        Section::new("Network Time")
            .row(button(Button::NetworkTime, "Network time", now, turn))
            .row(Row::value("time-servers", "Time servers", &servers))
            .row(Row::value("time-client", "Time client", &service_label(&d.service)))
            .row(Row::value("synchronized", "Last synchronized", &synced)),
    ]
}

fn appearance_section(app: &App) -> Section {
    let light = match app.switch {
        Some(Switch::Light(on)) => on,
        _ => app.light,
    };
    let why = app.light_disabled();
    Section::new("Desktop")
        .row(Row::switch(LIGHT, "Light appearance", light).enabled(why.is_none()))
        .note(&why.map_or_else(|| APPEARANCE_IS.to_string(), |why| capitalized(match why {
            Refusal::NotAdmin => "only administrators can change how the desktop looks",
            why => why.message(),
        })))
}

/// A button's whole name, for the UI tree and for a button without a label beside it.
fn button_name(app: &App, b: Button) -> &'static str {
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

/// The distinct reasons some buttons cannot be used, as sentences.
fn reasons(why: impl Iterator<Item = &'static str>) -> String {
    let mut out: Vec<String> = Vec::new();
    for message in why {
        let message = sentence(message);
        if !out.contains(&message) {
            out.push(message);
        }
    }
    out.join(" ")
}

/// How long ago `seconds` is, in its largest whole unit.
fn ago(seconds: u64) -> String {
    let (n, unit) = match seconds {
        0..60 => return "Less than a minute ago".into(),
        60..3600 => (seconds / 60, "minute"),
        3600..86400 => (seconds / 3600, "hour"),
        _ => (seconds / 86400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// The time client's service, in words.
fn service_label(service: &Option<datetime::Service>) -> String {
    match service.as_ref().map(|s| s.state.as_str()) {
        None | Some("done" | "stopped") => "Not running".into(),
        Some("waiting") => "Waiting to start".into(),
        Some("backoff") => "Starting again after it failed".into(),
        Some("crash-loop") => "Stopped: it failed too many times".into(),
        Some(state) => capitalized(state),
    }
}

/// What the kernel's DHCP client is doing, in words, with the address it holds.
fn dhcp_label(n: &network::Network) -> String {
    let Some(client) = &n.client else {
        return if n.pnp.dhcp { "In use".into() } else { "Not used".into() };
    };
    let words = match client.state.as_str() {
        "static" => return "Not used: the address is static".into(),
        "released" => return "Off: the address was given back".into(),
        "INIT" | "SELECTING" => "Looking for a server",
        "REQUESTING" => "Asking for an address",
        "BOUND" => "Connected",
        "REBOOTING" => "Checking the last address",
        "RENEWING" | "REBINDING" => "Renewing the address",
        other => other,
    };
    client.address.as_ref().map_or_else(|| words.to_string(), |address| format!("{words} ({address})"))
}

/// How an interface is configured, for the list: its stanza's method, or,
/// without a stanza, how the kernel configured it at boot.
fn method_label(iface: &network::Iface, pnp: &network::Pnp) -> String {
    match (&iface.configured, pnp.dhcp) {
        (Some(c), _) if c.method == "dhcp" => "DHCP".into(),
        (Some(c), _) if c.method == "static" => "Static".into(),
        (Some(c), _) => c.method.clone(),
        (None, true) => "DHCP".into(),
        (None, false) => "Set at startup".into(),
    }
}

/// An account whose full name is empty goes by its login.
fn name_of(user: &UserRow) -> &str {
    if user.full_name.is_empty() { &user.login } else { &user.full_name }
}

// ---- Drawing ----

fn pane_hue(pane: Pane) -> Hue {
    match pane {
        Pane::About => Hue::Blue,
        Pane::Users => Hue::Orange,
        Pane::Network => Hue::Teal,
        Pane::DateTime => Hue::Purple,
        Pane::Appearance => Hue::Graphite,
    }
}

fn description(pane: Pane) -> &'static str {
    match pane {
        Pane::About => "This computer\u{2019}s software and hardware.",
        Pane::Users => "Who can sign in to this computer.",
        Pane::Network => "How this computer reaches the network.",
        Pane::DateTime => "This computer\u{2019}s clock, time zone, and network time.",
        Pane::Appearance => "How this computer\u{2019}s desktop looks.",
    }
}

/// The rows this app draws itself; false for a list the form draws.
fn draw_part(fb: &mut Surface, app: &App, part: &Part<'_>, theme: &Theme) -> bool {
    let (g, tiles, sp, t) = (theme.group, theme.tiles, theme.space, theme.text);
    let r = part.rect;
    let inner = Rect::new(r.x + g.pad, r.y, (r.w - 2 * g.pad).max(0), r.h);
    match (part.key, part.item) {
        (HEADER, _) => {
            let tile = Rect::new(r.x, r.y + (r.h - tiles.large) / 2, tiles.large, tiles.large);
            draw_pane_tile(fb, app.pane, tile, tiles.large_radius, theme);
            let x = tile.right() + sp.l;
            draw_lines(fb, Rect::new(x, r.y, (r.right() - x).max(0), r.h),
                &[(app.pane.title(), t.title, true), (description(app.pane), t.small, false)], theme);
        }
        (HERO, _) => {
            let Loaded::Ready(about) = &app.about else { return true };
            let mark = Rect::new(inner.x, r.y + (r.h - tiles.hero) / 2, tiles.hero, tiles.hero);
            group::draw_tile(fb, &mark, tiles.hero_radius, theme.accent);
            text::draw_in(fb, "B", &mark, Align::Center, 1.4 * t.display, tiles.glyph, theme);
            let release = about::kernel_release(&about.kernel);
            let version = release.version.map_or_else(|| about.kernel.clone(), |v| format!("Version {v}"));
            let build = release.build.map(|b| format!("Build {b}")).unwrap_or_default();
            let x = mark.right() + sp.xl;
            draw_lines(fb, Rect::new(x, r.y, (inner.right() - x).max(0), r.h),
                &[("Breenix", t.display, true), (&version, t.body, false), (&build, t.small, false)], theme);
        }
        (ACCOUNT, _) => {
            if let Some(user) = app.selected_row() {
                draw_account(fb, app, user, inner, (tiles.avatar_large, t.heading), false, theme);
            }
        }
        (USERS, Some(i)) => {
            if let Some(user) = app.user(i) {
                draw_account(fb, app, user, inner, (tiles.avatar, t.caption), part.selected, theme);
            }
        }
        _ => return false,
    }
    true
}

/// Lines one under the other, as a block in the middle of `r`: the text, its size, and whether
/// it is a title. An empty line takes no room.
fn draw_lines(fb: &mut Surface, r: Rect, lines: &[(&str, f32, bool)], theme: &Theme) {
    let height = |size: f32| text::line_height_at(size, theme);
    let lines = lines.iter().filter(|(line, ..)| !line.is_empty());
    let mut y = r.y + (r.h - lines.clone().map(|(_, size, _)| height(*size)).sum::<i32>()) / 2;
    for &(line, size, title) in lines {
        let line = text::fit(line, r.w, size, theme);
        if title {
            text::draw_text_medium_at(fb, line.as_bytes(), r.x, y, size, theme.text_primary, theme);
        } else {
            text::draw_text_at(fb, line.as_bytes(), r.x, y, size, theme.text_secondary, theme);
        }
        y += height(size);
    }
}

/// An account in `r`: a round picture with its initials, its name over its login, whether it is
/// yours, and its type at the right. On a selected row the quiet parts take inks that read on
/// the highlight.
fn draw_account(fb: &mut Surface, app: &App, user: &UserRow, r: Rect, (side, initials): (i32, f32), selected: bool, theme: &Theme) {
    let (sp, t) = (theme.space, theme.text);
    let quiet = form::selected_quiet(theme);
    let (mark, below) = if selected { (quiet, quiet) } else { (theme.badge.mark, theme.text_secondary) };
    let picture = Rect::new(r.x, r.y + (r.h - side) / 2, side, side);
    group::draw_tile(fb, &picture, side / 2, group::hue(theme, group::avatar_hue(&user.name)));
    text::draw_in(fb, &group::initials(&user.full_name, &user.login), &picture, Align::Center, initials, theme.tiles.glyph, theme);

    let (label, kind) = if user.admin { ("Administrator", BadgeKind::Accent) } else { ("Standard", BadgeKind::Plain) };
    let (w, h) = (group::badge_width(text::text_width_at(label.as_bytes(), t.caption, theme), theme), theme.badge.height);
    let pill = Rect::new(r.right() - w, r.y + (r.h - h) / 2, w, h);
    let (back, ink) = if selected { (mix(theme.selected_focus, theme.text_primary, 40), theme.text_primary) } else { group::badge_colors(kind, theme) };
    drawing::rounded_rect(fb, pill.x, pill.y, pill.w, pill.h, pill.h / 2, back);
    text::draw_in(fb, label, &pill, Align::Center, t.caption, ink, theme);

    // An account whose full name is empty or is its login shows the login once.
    let name = name_of(user);
    let login = if name == user.login { "" } else { user.login.as_str() };
    let (name_h, login_h) = (text::line_height_at(t.body, theme), if login.is_empty() { 0 } else { text::line_height_at(t.small, theme) });
    let x = picture.right() + sp.l;
    let room = (pill.x - sp.m - x).max(0);
    let y = r.y + (r.h - name_h - login_h) / 2;
    let you = if user.uid == app.uid { text::text_width_at(b"You", t.caption, theme) } else { 0 };
    let name = text::fit(name, if you > 0 { room - you - sp.m } else { room }, t.body, theme);
    let line = Rect::new(x, y, room, name_h);
    text::draw_in(fb, &name, &line, Align::Left, t.body, theme.text_primary, theme);
    if you > 0 {
        let after = x + text::text_width_at(name.as_bytes(), t.body, theme) + sp.m;
        text::draw_in(fb, "You", &Rect::new(after, y, you + 1, name_h), Align::Left, t.caption, mark, theme);
    }
    text::draw_in(fb, login, &Rect::new(x, y + name_h, room, login_h), Align::Left, t.small, below, theme);
}

/// A pane's coloured tile with its glyph: an "i" for About, a head and shoulders for Users, a
/// globe for Network, a clock for Date & Time, and a disc that is half light for Appearance. Proportions are of the tile's side.
fn draw_pane_tile(fb: &mut Surface, pane: Pane, tile: Rect, radius: i32, theme: &Theme) {
    let back = group::hue(theme, pane_hue(pane));
    group::draw_tile(fb, &tile, radius, back);
    let (color, k) = (theme.tiles.glyph, fb.ui_scale() as i32);
    let (s, left, top) = (tile.w * k, tile.x * k, tile.y * k);
    let cx = left + s / 2;
    let bar = |fb: &mut Surface, x, y, w, h| libgfx::shapes::fill_rect(fb, x, y, w, h, color);
    match pane {
        Pane::About => {
            let dot = (s * 5 / 24).max(2);
            smooth::disc(fb, cx - dot / 2, top + s * 5 / 24, dot, color);
            let stem = (s * 4 / 24).max(2);
            smooth::rounded_rect(fb, cx - stem / 2, top + s * 11 / 24, stem, s * 9 / 24, stem / 2, color);
        }
        Pane::Users => {
            let head = s * 9 / 24;
            smooth::disc(fb, cx - head / 2, top + s * 4 / 24, head, color);
            let body = s * 17 / 24;
            fb.push_clip(Clip::new(left, top, s, s * 20 / 24));
            smooth::disc(fb, cx - body / 2, top + s * 14 / 24, body, color);
            fb.pop_clip();
        }
        Pane::Appearance => {
            let (d, w) = (s * 16 / 24, (s * 2 / 24).max(1));
            let (x, y) = (cx - d / 2, top + (s - d) / 2);
            smooth::disc(fb, x, y, d, color);
            fb.push_clip(Clip::new(cx, y, d - d / 2, d));
            smooth::disc(fb, x + w, y + w, d - 2 * w, back);
            fb.pop_clip();
        }
        Pane::Network | Pane::DateTime => {
            let (d, w) = (s * 16 / 24, (s * 2 / 24).max(1));
            let (x, y) = (cx - d / 2, top + (s - d) / 2);
            smooth::disc(fb, x, y, d, color);
            smooth::disc(fb, x + w, y + w, d - 2 * w, back);
            let cy = y + d / 2;
            if pane == Pane::Network {
                // An equator and a meridian.
                bar(fb, x, cy - w / 2, d, w);
                bar(fb, cx - w / 2, y, w, d);
            } else {
                // A minute hand and an hour hand.
                bar(fb, cx - w / 2, y + d * 5 / 24, w, cy - y - d * 5 / 24 + w / 2);
                bar(fb, cx - w / 2, cy - w / 2, d * 6 / 24, w);
            }
        }
    }
}
