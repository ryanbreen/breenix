//! Preferences' state: the panes, the selections, the sheets that collect a change, and what
//! each button does. This module neither draws nor touches the system: `view` shows it and
//! passes on what the user did, and `bprefs.rs` reads the live state into it and runs the
//! helper for what it returns.
use crate::about::About;
use crate::datetime::DateTime;
use crate::netconf::{self, MAX_HOSTNAME, MAX_SERVERS_FIELD};
use crate::network::{Iface, Network};
use crate::rules::{self, Account, Change, Refusal};
use crate::timeconf::{self, MAX_SERVERS_TEXT, TIME_TEXT};
use crate::wire::{Op, MAX_FULL_NAME, MAX_LOGIN, MIN_NEW_SECRET};
use libbui::widget::dialog::{Dialog, Kind};
use libbui::widget::form::{Form, Row, Section};
use libbui::{Rect, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    About,
    Users,
    Network,
    DateTime,
    Appearance,
}

pub const PANES: [Pane; 5] = [Pane::About, Pane::Users, Pane::Network, Pane::DateTime, Pane::Appearance];

/// A switch of a pane, and what it was turned to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    /// The 24-hour clock.
    Hours(bool),
    /// The light desktop.
    Light(bool),
}

impl Pane {
    pub fn title(self) -> &'static str {
        match self {
            Pane::About => "About",
            Pane::Users => "Users",
            Pane::Network => "Network",
            Pane::DateTime => "Date & Time",
            Pane::Appearance => "Appearance",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Pane::About => "about",
            Pane::Users => "users",
            Pane::Network => "network",
            Pane::DateTime => "datetime",
            Pane::Appearance => "appearance",
        }
    }
    pub fn from_key(key: &str) -> Option<Pane> {
        PANES.into_iter().find(|pane| pane.key() == key)
    }
}

/// The users and network panes' buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    ChangePassword,
    AddUser,
    SetPassword,
    Admin,
    Remove,
    /// Configure the selected interface by DHCP.
    UseDhcp,
    /// Give the selected interface a static address.
    SetStatic,
    SetDns,
    SetHostname,
    /// Set the time zone.
    SetZone,
    /// Turn network time on or off, whichever it is not.
    NetworkTime,
    /// Set the clock by hand.
    SetTime,
}

/// The users pane's buttons, in the order they are drawn: two under the list, then the selected
/// account's password and account type.
pub const BUTTONS: [Button; 5] = [Button::AddUser, Button::Remove, Button::ChangePassword, Button::SetPassword, Button::Admin];
/// The network pane's buttons, in the order they are drawn.
pub const NET_BUTTONS: [Button; 4] = [Button::UseDhcp, Button::SetStatic, Button::SetDns, Button::SetHostname];
/// The date and time pane's buttons, in the order they are drawn.
pub const TIME_BUTTONS: [Button; 3] = [Button::SetTime, Button::SetZone, Button::NetworkTime];
/// `date -s` sets the system clock only; the real-time clock keeps its own
/// time (plan K8), so the next boot starts from it.
pub const MANUAL_TIME_LASTS: &str = "A time set here lasts until the next boot.";
/// Whose setting the appearance is, for the pane that has it.
pub const APPEARANCE_IS: &str = "For everyone who uses this computer. Open windows change with it.";

impl Button {
    pub fn from_key(key: &str) -> Option<Button> {
        BUTTONS.into_iter().chain(NET_BUTTONS).chain(TIME_BUTTONS).find(|b| b.key() == key)
    }
    pub fn key(self) -> &'static str {
        match self {
            Button::ChangePassword => "change-password",
            Button::AddUser => "add-user",
            Button::SetPassword => "set-password",
            Button::Admin => "admin",
            Button::Remove => "remove-user",
            Button::UseDhcp => "use-dhcp",
            Button::SetStatic => "set-static",
            Button::SetDns => "set-dns",
            Button::SetHostname => "set-hostname",
            Button::SetZone => "set-zone",
            Button::NetworkTime => "network-time",
            Button::SetTime => "set-time",
        }
    }
    fn op(self) -> Op {
        match self {
            Button::ChangePassword => Op::Password,
            Button::AddUser => Op::AddUser,
            Button::SetPassword => Op::SetPassword,
            Button::Admin => Op::SetAdmin,
            Button::Remove => Op::RemoveUser,
            Button::UseDhcp | Button::SetStatic => Op::Interface,
            Button::SetDns => Op::Dns,
            Button::SetHostname => Op::Hostname,
            Button::SetZone => Op::Zone,
            Button::NetworkTime => Op::NetworkTime,
            Button::SetTime => Op::Time,
        }
    }
    /// Whether it acts on the selected interface.
    fn on_interface(self) -> bool {
        matches!(self, Button::UseDhcp | Button::SetStatic)
    }
}

/// Why a network pane button cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetBlock {
    /// The helper's authority rule refuses the caller.
    Refused(Refusal),
    /// The button acts on an interface, and the list is empty.
    NoInterface,
}

impl NetBlock {
    pub fn reason(self) -> &'static str {
        match self {
            NetBlock::Refused(why) => why.reason(),
            NetBlock::NoInterface => "no-interface",
        }
    }
    pub fn message(self) -> &'static str {
        match self {
            NetBlock::Refused(why) => why.network_message(),
            NetBlock::NoInterface => "there is no network interface to configure",
        }
    }
}

pub fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// `text` with its first letter capitalized and a full stop, as a sentence.
pub fn sentence(text: &str) -> String {
    let mut out = capitalized(text);
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// A row of the users pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserRow {
    /// The account name as /etc/passwd holds it, sent to the helper unchanged.
    pub name: Vec<u8>,
    /// The account name for display.
    pub login: String,
    pub full_name: String,
    pub uid: u32,
    pub admin: bool,
}

/// The account files as read, and what they say about the caller.
pub struct Users {
    pub me: Option<Account>,
    pub me_admin: bool,
    pub rows: Vec<UserRow>,
    passwd: Vec<u8>,
    group: Vec<u8>,
}

impl Users {
    pub fn new(uid: u32, passwd: Vec<u8>, group: Vec<u8>) -> Self {
        let listed = rules::wheel_listed(&group);
        let rows = rules::accounts(&passwd)
            .into_iter()
            .filter(Account::is_user)
            .map(|a| UserRow {
                name: a.name.clone(),
                login: String::from_utf8_lossy(&a.name).into_owned(),
                full_name: String::from_utf8_lossy(&a.full_name).into_owned(),
                uid: a.uid,
                admin: rules::in_wheel(&a, &listed),
            })
            .collect();
        Self {
            me: rules::by_uid(&passwd, uid),
            me_admin: rules::is_admin(uid, &passwd, &group),
            rows,
            passwd,
            group,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetKind {
    ChangePassword,
    AddUser,
    SetPassword,
    Remove,
    Admin(bool),
    Dhcp,
    Static,
    Dns,
    Hostname,
    Zone,
    /// Turn network time on (true) or off (false).
    NetworkTime(bool),
    Time,
}

impl SheetKind {
    pub fn key(self) -> &'static str {
        match self {
            SheetKind::ChangePassword => "change-password",
            SheetKind::AddUser => "add-user",
            SheetKind::SetPassword => "set-password",
            SheetKind::Remove => "remove-user",
            SheetKind::Admin(_) => "admin",
            SheetKind::Dhcp => "use-dhcp",
            SheetKind::Static => "set-static",
            SheetKind::Dns => "set-dns",
            SheetKind::Hostname => "set-hostname",
            SheetKind::Zone => "set-zone",
            SheetKind::NetworkTime(_) => "network-time",
            SheetKind::Time => "set-time",
        }
    }
    fn op(self) -> Op {
        match self {
            SheetKind::ChangePassword => Op::Password,
            SheetKind::AddUser => Op::AddUser,
            SheetKind::SetPassword => Op::SetPassword,
            SheetKind::Remove => Op::RemoveUser,
            SheetKind::Admin(_) => Op::SetAdmin,
            SheetKind::Dhcp | SheetKind::Static => Op::Interface,
            SheetKind::Dns => Op::Dns,
            SheetKind::Hostname => Op::Hostname,
            SheetKind::Zone => Op::Zone,
            SheetKind::NetworkTime(_) => Op::NetworkTime,
            SheetKind::Time => Op::Time,
        }
    }
}

/// One entry a sheet asks for. `key` names it in the UI tree.
pub struct Entry {
    pub key: &'static str,
    pub label: &'static str,
    pub secret: bool,
    max_chars: usize,
    /// What it holds when the sheet opens, and the quiet text it shows while it is empty.
    first: String,
    hint: &'static str,
    /// What it is one of, when it is picked from a list in place of typed.
    pub options: Vec<String>,
}

impl Entry {
    fn text(key: &'static str, label: &'static str, max_chars: usize) -> Self {
        Self { key, label, secret: false, max_chars, first: String::new(), hint: "", options: Vec::new() }
    }
    /// One of `options`, starting at `first`.
    fn choice(key: &'static str, label: &'static str, options: Vec<String>, first: String) -> Self {
        Self { options, first, ..Self::text(key, label, 0) }
    }
    fn secret(key: &'static str, label: &'static str) -> Self {
        Self { secret: true, ..Self::text(key, label, 0) }
    }
    fn hint(mut self, hint: &'static str) -> Self {
        self.hint = hint;
        self
    }
    fn filled(mut self, text: String) -> Self {
        self.first = text;
        self
    }
    fn row(&self) -> Row {
        if !self.options.is_empty() {
            return Row::choice(self.key, self.label, &self.options, self.options.iter().position(|o| *o == self.first).unwrap_or(0));
        }
        let row = if self.secret { Row::secret(self.key, self.label) } else { Row::field(self.key, self.label, self.max_chars) };
        row.placeholder(self.hint).filled(&self.first)
    }
}

/// The answers of a sheet's dialog.
pub const CANCEL: u32 = 0;
pub const OK: u32 = 1;
/// The Administrator box of a new account.
pub const CHECK: &str = "check";
/// What a sheet that sets a password says.
const PASSWORD_RULE: &str = "At least 8 characters.";

/// A modal sheet that collects one change. Its entries are in the dialog's form, a secret in
/// one buffer that is wiped (`libbui::secret_field`).
pub struct Sheet {
    pub kind: SheetKind,
    pub message: String,
    /// The account acted on, for display (empty for your own password and a
    /// new account).
    pub login: String,
    /// The account acted on, as /etc/passwd holds it, for the helper.
    pub target: Vec<u8>,
    pub entries: Vec<Entry>,
    pub dialog: Dialog,
}

impl Sheet {
    /// The sheet over `window`, its first entry with the keyboard, or its default button. A
    /// change that loses something it cannot get back has a red button, and Return presses
    /// Cancel (ruling DEV-650 (2)).
    fn open(kind: SheetKind, title: &str, message: String, confirm: &str, entries: Vec<Entry>, window: Rect) -> Self {
        let mut rows: Vec<Row> = entries.iter().map(Entry::row).collect();
        if kind == SheetKind::AddUser {
            rows.push(Row::check(CHECK, "Administrator", false));
        }
        // The rule for a new password is the hint in its field.
        let shown = if message == PASSWORD_RULE { "" } else { message.as_str() };
        let mut dialog = Dialog::new(title, shown);
        if !rows.is_empty() {
            let mut form = Form::new(Rect::new(0, 0, 0, 0));
            form.set_sections(vec![Section::new("").rows(rows)]);
            dialog = dialog.with_form(form);
        }
        let (cancel, ok) = if kind == SheetKind::Remove { (Kind::Default, Kind::Destructive) } else { (Kind::Cancel, Kind::Default) };
        let dialog = dialog.button(CANCEL, "Cancel", cancel).button(OK, confirm, ok).open(window, Theme::active());
        Self { kind, message, login: String::new(), target: Vec::new(), entries, dialog }
    }
    fn on(mut self, login: String, target: Vec<u8>) -> Self {
        (self.login, self.target) = (login, target);
        self
    }
    /// What is typed or picked in entry `key`, borrowed from its control.
    pub fn entry(&self, key: &str) -> &[u8] {
        self.dialog.form().map_or(&[], |form| form.bytes(key))
    }
    /// How many characters are in entry `key`.
    pub fn chars(&self, key: &str) -> usize {
        self.dialog.form().map_or(0, |form| form.chars(key))
    }
    fn has(&self, key: &str) -> bool {
        self.entries.iter().any(|e| e.key == key)
    }
    /// The Administrator box, for a new account.
    pub fn admin(&self) -> Option<bool> {
        (self.kind == SheetKind::AddUser).then(|| self.dialog.form().is_some_and(|form| form.is_on(CHECK)))
    }
    /// The helper is running for this sheet.
    pub fn pending(&self) -> bool {
        self.dialog.is_busy()
    }
    /// The key of what has the keyboard: an entry, the box, or a button.
    pub fn focused(&self) -> &str {
        match self.dialog.focused_button() {
            Some(OK) => "ok",
            Some(_) => "cancel",
            None => self.dialog.form().and_then(Form::focused).unwrap_or(""),
        }
    }
    /// Wipe the secret entries.
    fn clear_secrets(&mut self) {
        if let Some(form) = self.dialog.form_mut() {
            form.clear_secrets();
        }
    }
    /// Say why the change was not made, wipe the secrets, and give the keyboard to `to`.
    fn failed(&mut self, error: &str, to: Option<&str>) {
        self.clear_secrets();
        self.dialog.set_busy(None);
        self.dialog.set_error(Some(error));
        if let Some(key) = to {
            self.dialog.focus_row(key);
        }
    }
}

/// A change the main loop hands to bprefs-helper. The fields borrow the sheet,
/// so secrets are written to the helper's pipe straight from their buffers.
pub struct Run<'a> {
    pub op: Op,
    pub fields: Vec<&'a [u8]>,
}

pub enum Loaded<T> {
    Ready(T),
    Failed(String),
}

pub struct App {
    pub uid: u32,
    pub pane: Pane,
    pub about: Loaded<About>,
    pub users: Loaded<Users>,
    /// The network pane's state; the main loop reads it after `new`.
    pub network: Loaded<Network>,
    /// The date and time pane's state; the main loop reads it after `new`.
    pub datetime: Loaded<DateTime>,
    pub selected: usize,
    /// The interface chosen in the network pane.
    pub iface_selected: usize,
    pub sheet: Option<Sheet>,
    /// The last change's outcome, shown under the pane.
    pub status: String,
    /// Set when the live state should be read again.
    pub reload: bool,
    /// Set when the sheet's change, or the switch's, should be handed to the helper.
    pub submit: bool,
    /// The switch that was turned, until the helper has made that the setting.
    pub switch: Option<Switch>,
    /// Whether the desktop is a light one.
    pub light: bool,
    /// The window's place, which a sheet stands in the middle of.
    pub window: Rect,
    /// Lists the system's compiled time zones, for the sheet that sets one. The main loop
    /// gives it; until then the list is empty.
    pub zones: fn() -> Vec<String>,
}

impl App {
    /// The selection starts on the signed-in account's row when it is listed, so the pane
    /// opens on the account its password button applies to.
    pub fn new(uid: u32, pane: Pane, about: Loaded<About>, users: Loaded<Users>) -> Self {
        let selected = match &users {
            Loaded::Ready(users) => users.rows.iter().position(|r| r.uid == uid).unwrap_or(0),
            Loaded::Failed(_) => 0,
        };
        Self {
            uid,
            pane,
            about,
            users,
            network: Loaded::Failed("not read yet".into()),
            datetime: Loaded::Failed("not read yet".into()),
            selected,
            iface_selected: 0,
            sheet: None,
            status: String::new(),
            reload: false,
            submit: false,
            switch: None,
            light: false,
            window: Rect::new(0, 0, 0, 0),
            zones: Vec::new,
        }
    }

    /// The password button the selected account's card offers: Change Password for your own
    /// account, or with no selection; Set Password for another.
    pub fn password_button(&self) -> Button {
        match self.selected_row() {
            Some(row) if row.uid != self.uid => Button::SetPassword,
            _ => Button::ChangePassword,
        }
    }

    /// The login Change Password changes: the selected account when it is yours, or else
    /// your own account as the account files name it (root's, for root, who is not listed).
    /// Two logins may share your ID, so the helper is told which one (DEV-635).
    pub fn own_login(&self) -> Option<Vec<u8>> {
        match self.selected_row() {
            Some(row) if row.uid == self.uid => Some(row.name.clone()),
            _ => self.users()?.me.as_ref().map(|me| me.name.clone()),
        }
    }

    /// Whether the list has no row for you: root, or an account outside the listed range. Your
    /// own password then has a card of its own under the list (DEV-635(2)(d)).
    pub fn unlisted(&self) -> bool {
        self.users().is_some_and(|users| !users.rows.iter().any(|r| r.uid == self.uid))
    }

    /// Whether the pane draws `button` now: + and − under the list, Change Password on your own card
    /// or, when you are not listed, on the card of your own, and the rest on the selected
    /// account's card. The UI tree keeps the five buttons; a button the pane does not draw is
    /// published without Visible.
    pub fn shown(&self, button: Button) -> bool {
        let row = self.selected_row();
        match button {
            Button::AddUser | Button::Remove => true,
            Button::ChangePassword => self.unlisted() || row.is_some_and(|r| r.uid == self.uid),
            Button::SetPassword => row.is_some_and(|r| r.uid != self.uid),
            Button::Admin => row.is_some(),
            Button::UseDhcp | Button::SetStatic | Button::SetDns | Button::SetHostname => true,
            Button::SetZone | Button::NetworkTime | Button::SetTime => true,
        }
    }

    fn users(&self) -> Option<&Users> {
        match &self.users {
            Loaded::Ready(users) => Some(users),
            Loaded::Failed(_) => None,
        }
    }

    pub fn network(&self) -> Option<&Network> {
        match &self.network {
            Loaded::Ready(network) => Some(network),
            Loaded::Failed(_) => None,
        }
    }

    pub fn datetime(&self) -> Option<&DateTime> {
        match &self.datetime {
            Loaded::Ready(datetime) => Some(datetime),
            Loaded::Failed(_) => None,
        }
    }

    /// Why a date and time pane button cannot be used; it can be used when
    /// this is empty. A manual time waits for network time to be off.
    pub fn time_disabled(&self, button: Button) -> Option<Refusal> {
        if let Some(why) = self.disabled(button) {
            return Some(why);
        }
        if button != Button::SetTime {
            return None;
        }
        rules::check_manual_time(self.datetime()?.network_time).err()
    }

    pub fn user(&self, row: usize) -> Option<&UserRow> {
        self.users()?.rows.get(row)
    }
    pub fn selected_row(&self) -> Option<&UserRow> {
        self.user(self.selected)
    }

    pub fn selected_iface(&self) -> Option<&Iface> {
        self.network()?.interfaces.get(self.iface_selected)
    }

    /// Why a network pane button cannot be used; it can be used when this is
    /// empty.
    pub fn net_disabled(&self, button: Button) -> Option<NetBlock> {
        if let Some(why) = self.disabled(button) {
            return Some(NetBlock::Refused(why));
        }
        (button.on_interface() && self.selected_iface().is_none()).then_some(NetBlock::NoInterface)
    }

    /// Whether a button can be pressed now.
    pub fn available(&self, button: Button) -> bool {
        if NET_BUTTONS.contains(&button) {
            self.net_disabled(button).is_none()
        } else if TIME_BUTTONS.contains(&button) {
            self.time_disabled(button).is_none()
        } else {
            self.disabled(button).is_none()
        }
    }

    /// The network pane is following a DHCP exchange, so the main loop reads
    /// the state again until it settles.
    pub fn network_working(&self) -> bool {
        self.pane == Pane::Network && self.network().is_some_and(Network::working)
    }

    /// Why a button cannot be used now; it can be used when this is empty.
    pub fn disabled(&self, button: Button) -> Option<Refusal> {
        let users = self.users()?;
        // The helper's own rules, so a button is offered exactly when the
        // helper would take the change.
        if let Err(why) = rules::authorize(button.op().needs_admin(), self.uid, &users.passwd, &users.group) {
            return Some(why);
        }
        let change = match button {
            // The login a password change names must carry your ID, as the helper checks.
            Button::ChangePassword => return rules::own_account(self.uid, &self.own_login().unwrap_or_default(), &users.passwd).err(),
            // The network, date, and time changes act on no account.
            Button::AddUser
            | Button::UseDhcp
            | Button::SetStatic
            | Button::SetDns
            | Button::SetHostname
            | Button::SetZone
            | Button::NetworkTime
            | Button::SetTime => return None,
            Button::SetPassword => Change::SetPassword,
            Button::Admin => Change::Admin(!self.selected_row()?.admin),
            Button::Remove => Change::Remove,
        };
        let Some(row) = self.selected_row() else { return Some(Refusal::NoSuchUser) };
        rules::check_target(change, self.uid, &row.name, &users.passwd, &users.group).err()
    }

    /// Keep the selections on rows that are there after a change of state.
    pub fn settle(&mut self) {
        if let Some(users) = self.users() {
            self.selected = self.selected.min(users.rows.len().saturating_sub(1));
        }
        if let Some(network) = self.network() {
            self.iface_selected = self.iface_selected.min(network.interfaces.len().saturating_sub(1));
        }
    }

    /// Press a button. It acts only when the pane shows it for the current selection, so a
    /// press meant for another account's card is ignored (DEV-635(2)(b)).
    pub fn press(&mut self, button: Button) {
        if self.sheet.is_none() && self.switch.is_none() && self.shown(button) && self.available(button) {
            self.open(button);
        }
    }

    /// Why the switch for a light desktop cannot be turned: the helper's rule for it.
    pub fn light_disabled(&self) -> Option<Refusal> {
        let users = self.users()?;
        rules::authorize(Op::Appearance.needs_admin(), self.uid, &users.passwd, &users.group).err()
    }

    /// A switch was turned. It takes effect without a sheet, one turn at a time.
    pub fn turn(&mut self, switch: Switch) {
        if self.switch.is_none() {
            self.switch = Some(switch);
            self.submit = true;
        }
    }

    /// The sheet's dialog gave `answer`. While the helper runs, its sheet takes no answer, so
    /// one change is not started twice.
    pub fn answer(&mut self, answer: u32) {
        match &self.sheet {
            Some(sheet) if !sheet.pending() => {}
            _ => return,
        }
        match answer {
            OK => self.validate(),
            _ => self.sheet = None,
        }
    }

    fn open(&mut self, button: Button) {
        if NET_BUTTONS.contains(&button) {
            return self.open_network(button);
        }
        if TIME_BUTTONS.contains(&button) {
            return self.open_time(button);
        }
        let needs_password = self.uid != 0;
        let row = self.selected_row().cloned();
        let target = row.as_ref().map(|r| r.login.clone()).unwrap_or_default();
        let your = |fields: &mut Vec<Entry>| {
            if needs_password {
                fields.push(Entry::secret("your-password", "Your password"));
            }
        };
        let mut fields = Vec::new();
        let (kind, title, message, confirm) = match button {
            Button::ChangePassword => {
                if needs_password {
                    fields.push(Entry::secret("current", "Current password"));
                }
                fields.push(Entry::secret("new", "New password").hint("At least 8 characters"));
                fields.push(Entry::secret("confirm", "Confirm password"));
                (SheetKind::ChangePassword, "Change Password".to_string(), PASSWORD_RULE.to_string(), "Change")
            }
            Button::AddUser => {
                fields.push(Entry::text("full-name", "Full name", MAX_FULL_NAME / 4));
                fields.push(Entry::text("login", "Account name", MAX_LOGIN));
                fields.push(Entry::secret("new", "Password").hint("At least 8 characters"));
                fields.push(Entry::secret("confirm", "Confirm password"));
                your(&mut fields);
                (SheetKind::AddUser, "Add User".to_string(), PASSWORD_RULE.to_string(), "Add")
            }
            Button::SetPassword => {
                fields.push(Entry::secret("new", "New password").hint("At least 8 characters"));
                fields.push(Entry::secret("confirm", "Confirm password"));
                your(&mut fields);
                (SheetKind::SetPassword, format!("Set Password for {target}"), PASSWORD_RULE.to_string(), "Set")
            }
            Button::Admin => {
                your(&mut fields);
                let on = !row.as_ref().is_some_and(|r| r.admin);
                let message = if on { format!("Make {target} an administrator?") } else { format!("Make {target} a standard user?") };
                (SheetKind::Admin(on), "Administrator".to_string(), message, "Apply")
            }
            Button::Remove => {
                your(&mut fields);
                (SheetKind::Remove, "Remove User".to_string(), format!("Remove {target} and their home folder?"), "Remove")
            }
            Button::UseDhcp | Button::SetStatic | Button::SetDns | Button::SetHostname | Button::SetZone | Button::NetworkTime | Button::SetTime => return,
        };
        let (login, target) = match kind {
            SheetKind::AddUser => (String::new(), Vec::new()),
            SheetKind::ChangePassword => {
                let own = self.own_login().unwrap_or_default();
                (String::from_utf8_lossy(&own).into_owned(), own)
            }
            _ => (target, row.map(|r| r.name).unwrap_or_default()),
        };
        self.sheet = Some(Sheet::open(kind, &title, message, confirm, fields, self.window).on(login, target));
    }

    /// The selected interface's address, netmask or prefix length, and gateway: its stanza's
    /// where that gives an address, or else the ones it has now.
    fn static_now(&self) -> [String; 3] {
        let Some(iface) = self.selected_iface() else { return Default::default() };
        let routed = || self.network().and_then(|n| n.gateway.as_ref()).filter(|(_, dev)| *dev == iface.name).map(|(gw, _)| gw.clone());
        let configured = iface.configured.as_ref().and_then(|c| Some((c.address.clone()?, c)));
        let (address, netmask, gateway) = match configured {
            Some((address, c)) => (address, c.netmask.clone(), c.gateway.clone()),
            None => (iface.addresses.first().cloned().unwrap_or_default(), None, routed()),
        };
        let (address, prefix) = address.split_once('/').map_or((address.as_str(), ""), |parts| parts);
        [address.to_string(), netmask.unwrap_or_else(|| prefix.to_string()), gateway.unwrap_or_default()]
    }

    /// The network pane's sheets. An interface sheet names the selected
    /// interface; each opens with the present values, and asks for the caller's
    /// password unless the caller is root.
    fn open_network(&mut self, button: Button) {
        let iface = self.selected_iface().map(|i| i.name.clone()).unwrap_or_default();
        let mut fields = Vec::new();
        let (kind, title, message, login) = match button {
            Button::UseDhcp => (SheetKind::Dhcp, "Use DHCP".to_string(), format!("Configure {iface} by DHCP?"), iface),
            Button::SetStatic => {
                let [address, netmask, gateway] = self.static_now();
                fields.push(Entry::text("address", "Address", 15).filled(address));
                fields.push(Entry::text("netmask", "Netmask", 15).filled(netmask));
                fields.push(Entry::text("gateway", "Gateway", 15).filled(gateway));
                (SheetKind::Static, format!("Static Address for {iface}"), "The netmask may be a prefix length, such as 24.".to_string(), iface)
            }
            Button::SetDns => {
                let now = self.network().map(|n| n.nameservers.join(" ")).unwrap_or_default();
                fields.push(Entry::text("servers", "Name servers", MAX_SERVERS_FIELD).filled(now));
                (SheetKind::Dns, "DNS Servers".to_string(), "Up to three addresses, separated by spaces.".to_string(), String::new())
            }
            Button::SetHostname => {
                let now = self.network().map(|n| n.hostname.clone()).unwrap_or_default();
                fields.push(Entry::text("hostname", "Host name", MAX_HOSTNAME).filled(now));
                (SheetKind::Hostname, "Host Name".to_string(), "Letters, digits, hyphens, and dots.".to_string(), String::new())
            }
            _ => return,
        };
        if self.uid != 0 {
            fields.push(Entry::secret("your-password", "Your password"));
        }
        let target = login.clone().into_bytes();
        self.sheet = Some(Sheet::open(kind, &title, message, "Apply", fields, self.window).on(login, target));
    }

    /// UTC, then the system's other zones: the compiled ones, the ones it has rules for, and
    /// the present one.
    fn zone_list(&self, now: &str) -> Vec<String> {
        let mut zones = (self.zones)();
        zones.extend(timeconf::RULES.map(|(name, _)| name.to_string()));
        zones.push(now.to_string());
        zones.retain(|zone| zone != timeconf::UTC);
        zones.sort();
        zones.dedup();
        zones.insert(0, timeconf::UTC.to_string());
        zones
    }

    /// The date and time pane's sheets, each asking for the caller's password
    /// unless the caller is root. Each opens with the present values: the zone,
    /// the clock, or the servers the site file lists, to keep or change.
    fn open_time(&mut self, button: Button) {
        let Some(datetime) = self.datetime() else { return };
        let mut fields = Vec::new();
        let (kind, title, message, confirm) = match button {
            Button::SetZone => {
                let now = datetime.zone.name().unwrap_or(timeconf::UTC);
                let zones = self.zone_list(now);
                let message = if (self.zones)().is_empty() { "To add more zones, compile them into /usr/share/zoneinfo with zic." } else { "" };
                fields.push(Entry::choice("zone", "Time zone", zones, now.to_string()));
                (SheetKind::Zone, "Time Zone", message, "Apply")
            }
            Button::NetworkTime if datetime.network_time => {
                (SheetKind::NetworkTime(false), "Turn Off Network Time", "Stop setting the clock from time servers?", "Turn Off")
            }
            Button::NetworkTime => {
                fields.push(Entry::text("servers", "Time servers", MAX_SERVERS_TEXT).filled(datetime.servers.join(" ")));
                (SheetKind::NetworkTime(true), "Turn On Network Time", "Up to four servers, separated by spaces; none uses the servers DHCP gives.", "Turn On")
            }
            Button::SetTime => {
                fields.push(Entry::text("time", "Date and time", TIME_TEXT + " AM".len()).filled(datetime.local().0));
                let message = if datetime.hours_24 { "Enter the local time as YYYY-MM-DD HH:MM:SS." } else { "Enter the local time as YYYY-MM-DD HH:MM:SS AM or PM." };
                (SheetKind::Time, "Set Date & Time", message, "Set")
            }
            _ => return,
        };
        if self.uid != 0 {
            fields.push(Entry::secret("your-password", "Your password"));
        }
        let mut message = message.to_string();
        if matches!(kind, SheetKind::Time) {
            message = format!("{message} {MANUAL_TIME_LASTS}");
        }
        self.sheet = Some(Sheet::open(kind, title, message, confirm, fields, self.window));
    }

    /// Check the sheet's entries; when they pass, ask the main loop to run it.
    fn validate(&mut self) {
        let Some(sheet) = self.sheet.as_mut() else { return };
        let value_error = match sheet.kind {
            SheetKind::Static => netconf::method(b"static", sheet.entry("address"), sheet.entry("netmask"), sheet.entry("gateway")).err(),
            SheetKind::Dns => netconf::nameservers(sheet.entry("servers")).err(),
            SheetKind::Hostname => netconf::hostname(sheet.entry("hostname")).err(),
            SheetKind::Zone => timeconf::zone_name(sheet.entry("zone")).err(),
            SheetKind::NetworkTime(true) => timeconf::servers(sheet.entry("servers")).err(),
            SheetKind::Time => timeconf::local_time(sheet.entry("time")).err(),
            _ => None,
        };
        let error = if sheet.has("new") && sheet.entry("new") != sheet.entry("confirm") {
            Some("The passwords do not match".to_string())
        } else if sheet.has("new") && sheet.chars("new") < MIN_NEW_SECRET {
            Some("Use at least 8 characters".to_string())
        } else if sheet.kind == SheetKind::AddUser && sheet.entry("login").is_empty() {
            Some("Enter an account name".to_string())
        } else {
            value_error.map(sentence)
        };
        match error {
            Some(error) => {
                let first = sheet.entries.first().map(|e| e.key);
                sheet.failed(&error, first);
            }
            None => self.submit = true,
        }
    }

    /// The helper request for the open sheet, with the caller's password first, or for a switch,
    /// which needs none.
    pub fn run(&self) -> Option<Run<'_>> {
        match self.switch {
            Some(Switch::Hours(on)) => return Some(Run { op: Op::Hours, fields: vec![b"", if on { b"24" } else { b"12" }] }),
            Some(Switch::Light(on)) => return Some(Run { op: Op::Appearance, fields: vec![b"", if on { b"light" } else { b"dark" }] }),
            None => {}
        }
        let sheet = self.sheet.as_ref()?;
        let password = if sheet.kind == SheetKind::ChangePassword { sheet.entry("current") } else { sheet.entry("your-password") };
        let flag = |on: bool| -> &'static [u8] { if on { b"1" } else { b"0" } };
        let fields = match sheet.kind {
            SheetKind::ChangePassword => vec![password, &sheet.target, sheet.entry("new")],
            SheetKind::SetPassword => vec![password, &sheet.target, sheet.entry("new")],
            SheetKind::AddUser => vec![password, sheet.entry("login"), sheet.entry("full-name"), sheet.entry("new"), flag(sheet.admin() == Some(true))],
            SheetKind::Remove => vec![password, &sheet.target],
            SheetKind::Admin(on) => vec![password, &sheet.target, flag(on)],
            SheetKind::Dhcp => vec![password, &sheet.target, b"dhcp", b"", b"", b""],
            SheetKind::Static => vec![password, &sheet.target, b"static", sheet.entry("address"), sheet.entry("netmask"), sheet.entry("gateway")],
            SheetKind::Dns => vec![password, sheet.entry("servers")],
            SheetKind::Hostname => vec![password, sheet.entry("hostname")],
            SheetKind::Zone => vec![password, sheet.entry("zone")],
            SheetKind::NetworkTime(true) => vec![password, b"on", sheet.entry("servers")],
            SheetKind::NetworkTime(false) => vec![password, b"off", b""],
            SheetKind::Time => vec![password, sheet.entry("time")],
        };
        let op = sheet.kind.op();
        (fields.len() == op.fields()).then_some(Run { op, fields })
    }

    /// The helper has been started: wipe the secrets it was given.
    pub fn started(&mut self) {
        if let Some(sheet) = self.sheet.as_mut() {
            sheet.clear_secrets();
            sheet.dialog.set_error(None);
            sheet.dialog.set_busy(Some("Working\u{2026}"));
        }
    }

    /// The helper finished: close the sheet on success, or show its answer.
    pub fn finished(&mut self, result: Result<(), String>) {
        if let Some(switch) = self.switch.take() {
            self.status = match (result, switch) {
                (Ok(()), Switch::Hours(on)) => format!("24-hour clock is {}", if on { "on" } else { "off" }),
                (Ok(()), Switch::Light(on)) => {
                    self.light = on;
                    format!("The desktop is {}", if on { "light" } else { "dark" })
                }
                (Err(error), _) => sentence(&error),
            };
            self.reload = true;
            return;
        }
        let Some(mut sheet) = self.sheet.take() else { return };
        match result {
            Ok(()) => {
                let login = if sheet.login.is_empty() { String::from_utf8_lossy(sheet.entry("login")).into_owned() } else { sheet.login.clone() };
                self.status = match sheet.kind {
                    SheetKind::ChangePassword => "Password changed".into(),
                    SheetKind::AddUser => format!("Added {login}"),
                    SheetKind::SetPassword => format!("Password set for {login}"),
                    SheetKind::Remove => format!("Removed {login}"),
                    SheetKind::Admin(true) => format!("{login} is an administrator"),
                    SheetKind::Admin(false) => format!("{login} is a standard user"),
                    SheetKind::Dhcp => format!("{login} uses DHCP"),
                    SheetKind::Static => format!("{login} uses a static address"),
                    SheetKind::Dns => "Name servers set".into(),
                    SheetKind::Hostname => format!("Host name set to {}", String::from_utf8_lossy(sheet.entry("hostname"))),
                    SheetKind::Zone => format!("Time zone set to {}", String::from_utf8_lossy(sheet.entry("zone"))),
                    SheetKind::NetworkTime(true) => "Network time is on".into(),
                    SheetKind::NetworkTime(false) => "Network time is off".into(),
                    SheetKind::Time => "Date and time set".into(),
                };
                self.reload = true;
            }
            Err(error) => {
                let to = sheet.entries.iter().find(|e| e.secret).or(sheet.entries.first()).map(|e| e.key);
                sheet.failed(&error, to);
                self.sheet = Some(sheet);
            }
        }
    }

    /// Replace the live state after a read, keeping the selection on the same
    /// account when it is still there.
    pub fn replace(&mut self, about: Loaded<About>, users: Loaded<Users>) {
        let name = self.selected_row().map(|r| r.name.clone());
        self.about = about;
        self.users = users;
        if let (Some(name), Some(users)) = (name, self.users()) {
            if let Some(i) = users.rows.iter().position(|r| r.name == name) {
                self.selected = i;
            }
        }
        self.settle();
    }

    /// Replace the date and time pane's state after a read.
    pub fn replace_datetime(&mut self, datetime: Loaded<DateTime>) {
        self.datetime = datetime;
        self.settle();
    }

    /// Replace the network pane's state after a read, keeping the selection on
    /// the same interface when it is still listed.
    pub fn replace_network(&mut self, network: Loaded<Network>) {
        let name = self.selected_iface().map(|i| i.name.clone());
        self.network = network;
        if let (Some(name), Some(network)) = (name, self.network()) {
            if let Some(i) = network.interfaces.iter().position(|i| i.name == name) {
                self.iface_selected = i;
            }
        }
        self.settle();
    }
}
