//! Preferences' state: the panes, the focus, the sheets that collect a change,
//! and what each key does. This module neither draws nor touches the system;
//! the main loop reads the live state into it and runs the helper for what it returns.
use crate::about::About;
use crate::datetime::DateTime;
use crate::netconf::{self, MAX_HOSTNAME, MAX_SERVERS_FIELD};
use crate::network::{Iface, Network};
use crate::rules::{self, Account, Change, Refusal};
use crate::secret_dialog::Field;
use crate::timeconf::{self, MAX_SERVERS_TEXT, MAX_ZONE, TIME_TEXT};
use crate::wire::{Op, MAX_FULL_NAME, MAX_LOGIN, MIN_NEW_SECRET};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    About,
    Users,
    Network,
    DateTime,
}

pub const PANES: [Pane; 4] = [Pane::About, Pane::Users, Pane::Network, Pane::DateTime];

impl Pane {
    pub fn title(self) -> &'static str {
        match self {
            Pane::About => "About",
            Pane::Users => "Users",
            Pane::Network => "Network",
            Pane::DateTime => "Date & Time",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Pane::About => "about",
            Pane::Users => "users",
            Pane::Network => "network",
            Pane::DateTime => "datetime",
        }
    }
    pub fn from_key(key: &str) -> Option<Pane> {
        PANES.into_iter().find(|pane| pane.key() == key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Tab,
    BackTab,
    Up,
    Down,
    Enter,
    Escape,
    Space,
    Backspace,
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

/// In the order they are drawn, which Tab follows: + and − under the list, then the selected
/// account's password and account type.
pub const BUTTONS: [Button; 5] = [Button::AddUser, Button::Remove, Button::ChangePassword, Button::SetPassword, Button::Admin];
/// The network pane's buttons, in focus order.
pub const NET_BUTTONS: [Button; 4] = [Button::UseDhcp, Button::SetStatic, Button::SetDns, Button::SetHostname];
/// The date and time pane's buttons, in focus order.
pub const TIME_BUTTONS: [Button; 3] = [Button::SetZone, Button::NetworkTime, Button::SetTime];
/// `date -s` sets the system clock only; the real-time clock keeps its own
/// time (plan K8), so the next boot starts from it.
pub const MANUAL_TIME_LASTS: &str = "A time set here lasts until the next boot.";

impl Button {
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

/// `text` with its first letter capitalized and a full stop, as a sentence.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect());
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// What can hold the keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Panes,
    Retry,
    Users,
    Interfaces,
    Button(Button),
    Field(usize),
    Check,
    Ok,
    Cancel,
}

impl Focus {
    pub fn key(self) -> String {
        match self {
            Focus::Panes => "panes".into(),
            Focus::Retry => "retry".into(),
            Focus::Users => "users".into(),
            Focus::Interfaces => "interfaces".into(),
            Focus::Button(button) => button.key().into(),
            Focus::Field(i) => format!("field-{i}"),
            Focus::Check => "check".into(),
            Focus::Ok => "ok".into(),
            Focus::Cancel => "cancel".into(),
        }
    }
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

/// A modal sheet that collects one change.
pub struct Sheet {
    pub kind: SheetKind,
    pub title: String,
    pub message: String,
    /// The account acted on, for display (empty for your own password and a
    /// new account).
    pub login: String,
    /// The account acted on, as /etc/passwd holds it, for the helper.
    pub target: Vec<u8>,
    pub fields: Vec<Field>,
    /// The Administrator box, for a new account.
    pub admin: Option<bool>,
    pub confirm: &'static str,
    pub error: Option<String>,
    /// The helper is running for this sheet.
    pub pending: bool,
    /// How far a sheet taller than the window is scrolled, in logical units.
    pub scroll: i32,
}

impl Sheet {
    /// Whether the change loses something it cannot get back, so its button is red and Return
    /// does not press it (ruling DEV-650 (2)).
    pub fn destructive(&self) -> bool {
        self.kind == SheetKind::Remove
    }
    /// The button Return presses.
    pub fn default_button(&self) -> Focus {
        if self.destructive() { Focus::Cancel } else { Focus::Ok }
    }
    fn field(&self, key: &str) -> &[u8] {
        self.fields.iter().find(|f| f.key == key).map_or(&[], |f| f.bytes())
    }
    fn chars(&self, key: &str) -> usize {
        String::from_utf8_lossy(self.field(key)).chars().count()
    }
    /// Wipe the secret fields.
    pub fn clear_secrets(&mut self) {
        self.fields.iter_mut().for_each(Field::clear_secret);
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
    pub focus: Focus,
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
    /// Set when a key asks for the live state to be read again.
    pub reload: bool,
    /// Set when the sheet's change should be handed to the helper.
    pub submit: bool,
    /// How far the pane's column is scrolled, in logical units (layout::settle_scroll).
    pub scroll: i32,
    /// The focus and selections the scroll last brought into sight.
    pub revealed: Option<(Pane, Focus, usize, usize)>,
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
            focus: Focus::Panes,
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
            scroll: 0,
            revealed: None,
        }
    }

    /// What the scroll keeps in sight: the pane, the focus, and the selections.
    pub fn reveal_key(&self) -> (Pane, Focus, usize, usize) {
        (self.pane, self.focus, self.selected, self.iface_selected)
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
    /// account's card. The UI tree keeps the five buttons; a button the pane does not draw
    /// leaves the Tab chain and is published without Visible.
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

    pub fn selected_row(&self) -> Option<&UserRow> {
        self.users()?.rows.get(self.selected)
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

    /// The controls Tab moves through, in order.
    pub fn chain(&self) -> Vec<Focus> {
        if let Some(sheet) = &self.sheet {
            let mut chain: Vec<Focus> = (0..sheet.fields.len()).map(Focus::Field).collect();
            if sheet.admin.is_some() {
                chain.push(Focus::Check);
            }
            chain.extend([Focus::Cancel, Focus::Ok]);
            return chain;
        }
        let mut chain = vec![Focus::Panes];
        match self.pane {
            Pane::About => {
                if matches!(self.about, Loaded::Failed(_)) {
                    chain.push(Focus::Retry);
                }
            }
            Pane::Users => match &self.users {
                Loaded::Failed(_) => chain.push(Focus::Retry),
                Loaded::Ready(_) => {
                    chain.push(Focus::Users);
                    chain.extend(BUTTONS.into_iter().filter(|b| self.shown(*b) && self.disabled(*b).is_none()).map(Focus::Button));
                }
            },
            Pane::Network => match &self.network {
                Loaded::Failed(_) => chain.push(Focus::Retry),
                Loaded::Ready(network) => {
                    if !network.interfaces.is_empty() {
                        chain.push(Focus::Interfaces);
                    }
                    chain.extend(NET_BUTTONS.into_iter().filter(|b| self.available(*b)).map(Focus::Button));
                }
            },
            Pane::DateTime => match &self.datetime {
                Loaded::Failed(_) => chain.push(Focus::Retry),
                Loaded::Ready(_) => chain.extend(TIME_BUTTONS.into_iter().filter(|b| self.available(*b)).map(Focus::Button)),
            },
        }
        chain
    }

    /// A sheet's first field, or else its default button.
    fn opening_focus(&self) -> Focus {
        match (&self.sheet, self.chain().first()) {
            (Some(sheet), Some(Focus::Field(i))) if *i < sheet.fields.len() => Focus::Field(*i),
            (Some(sheet), _) => sheet.default_button(),
            (None, first) => first.copied().unwrap_or(Focus::Panes),
        }
    }

    fn step_focus(&mut self, forward: bool) {
        let chain = self.chain();
        let at = chain.iter().position(|f| *f == self.focus);
        self.focus = match (at, forward) {
            (Some(i), true) => chain[(i + 1) % chain.len()],
            (Some(i), false) => chain[(i + chain.len() - 1) % chain.len()],
            (None, _) => chain[0],
        };
    }

    /// Keep the focus on something that can take it after a change of state.
    pub fn settle_focus(&mut self) {
        if !self.chain().contains(&self.focus) {
            self.focus = self.chain()[0];
        }
        if let Some(users) = self.users() {
            self.selected = self.selected.min(users.rows.len().saturating_sub(1));
        }
        if let Some(network) = self.network() {
            self.iface_selected = self.iface_selected.min(network.interfaces.len().saturating_sub(1));
        }
    }

    pub fn choose_pane(&mut self, pane: Pane) {
        if pane != self.pane {
            self.scroll = 0;
        }
        self.pane = pane;
        self.focus = Focus::Panes;
    }

    pub fn key(&mut self, key: Key) {
        if self.sheet.as_ref().is_some_and(|s| s.pending) {
            return;
        }
        match key {
            Key::Tab => self.step_focus(true),
            Key::BackTab => self.step_focus(false),
            Key::Up | Key::Down => {
                let down = key == Key::Down;
                match self.focus {
                    Focus::Panes => {
                        let i = PANES.iter().position(|p| *p == self.pane).unwrap_or(0);
                        let next = if down { (i + 1).min(PANES.len() - 1) } else { i.saturating_sub(1) };
                        self.choose_pane(PANES[next]);
                    }
                    Focus::Users => {
                        let count = self.users().map_or(0, |u| u.rows.len());
                        self.selected = if down { (self.selected + 1).min(count.saturating_sub(1)) } else { self.selected.saturating_sub(1) };
                    }
                    Focus::Interfaces => {
                        let count = self.network().map_or(0, |n| n.interfaces.len());
                        self.iface_selected = if down { (self.iface_selected + 1).min(count.saturating_sub(1)) } else { self.iface_selected.saturating_sub(1) };
                    }
                    _ => {}
                }
            }
            Key::Escape => {
                if let Some(mut sheet) = self.sheet.take() {
                    sheet.clear_secrets();
                    self.settle_focus();
                }
            }
            Key::Space if self.sheet.is_some() && matches!(self.focus, Focus::Ok | Focus::Cancel) => self.activate(self.focus),
            Key::Space => {
                if self.focus == Focus::Check {
                    if let Some(admin) = self.sheet.as_mut().and_then(|s| s.admin.as_mut()) {
                        *admin = !*admin;
                    }
                }
            }
            Key::Backspace => {
                if let (Focus::Field(i), Some(sheet)) = (self.focus, self.sheet.as_mut()) {
                    if let Some(field) = sheet.fields.get_mut(i) {
                        field.pop();
                    }
                }
            }
            Key::Enter => match self.sheet.as_ref().map(Sheet::default_button) {
                Some(default) => self.activate(default),
                None => self.activate(self.focus),
            },
        }
    }

    /// Typed text, for the focused field.
    pub fn text(&mut self, text: &str) {
        if let (Focus::Field(i), Some(sheet)) = (self.focus, self.sheet.as_mut()) {
            if !sheet.pending {
                if let Some(field) = sheet.fields.get_mut(i) {
                    field.push_str(text);
                }
            }
        }
    }

    /// Press a control: from Enter on the focus, or a click. A button acts only when the pane
    /// shows it for the current selection, so a press meant for another account's card is
    /// ignored (DEV-635(2)(b)). While the helper runs, its sheet takes no press, so one change
    /// is not started twice.
    pub fn activate(&mut self, focus: Focus) {
        if self.sheet.as_ref().is_some_and(|s| s.pending) {
            return;
        }
        match (focus, self.sheet.is_some()) {
            (Focus::Cancel, true) => self.key(Key::Escape),
            (Focus::Field(_) | Focus::Check | Focus::Ok, true) => self.validate(),
            (Focus::Retry, false) => self.reload = true,
            (Focus::Button(button), false) if self.shown(button) && self.available(button) => self.open(button),
            _ => {}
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
        let your = |fields: &mut Vec<Field>| {
            if needs_password {
                fields.push(Field::secret("your-password", "Your password"));
            }
        };
        let mut fields = Vec::new();
        let (kind, title, message, confirm) = match button {
            Button::ChangePassword => {
                if needs_password {
                    fields.push(Field::secret("current", "Current password"));
                }
                fields.push(Field::secret("new", "New password"));
                fields.push(Field::secret("confirm", "Confirm password"));
                (SheetKind::ChangePassword, "Change Password".to_string(), "At least 8 characters.".to_string(), "Change")
            }
            Button::AddUser => {
                fields.push(Field::text("full-name", "Full name", MAX_FULL_NAME / 4));
                fields.push(Field::text("login", "Account name", MAX_LOGIN));
                fields.push(Field::secret("new", "Password"));
                fields.push(Field::secret("confirm", "Confirm password"));
                your(&mut fields);
                (SheetKind::AddUser, "Add User".to_string(), "At least 8 characters.".to_string(), "Add")
            }
            Button::SetPassword => {
                fields.push(Field::secret("new", "New password"));
                fields.push(Field::secret("confirm", "Confirm password"));
                your(&mut fields);
                (SheetKind::SetPassword, format!("Set Password for {target}"), "At least 8 characters.".to_string(), "Set")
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
        let admin = (kind == SheetKind::AddUser).then_some(false);
        self.sheet = Some(Sheet { kind, title, message, login, target, fields, admin, confirm, error: None, pending: false, scroll: 0 });
        self.focus = self.opening_focus();
    }

    /// The network pane's sheets. An interface sheet names the selected
    /// interface; each asks for the caller's password unless the caller is root.
    fn open_network(&mut self, button: Button) {
        let iface = self.selected_iface().map(|i| i.name.clone()).unwrap_or_default();
        let mut fields = Vec::new();
        let (kind, title, message, login) = match button {
            Button::UseDhcp => (SheetKind::Dhcp, "Use DHCP".to_string(), format!("Configure {iface} by DHCP?"), iface),
            Button::SetStatic => {
                fields.push(Field::text("address", "Address", 15));
                fields.push(Field::text("netmask", "Netmask", 15));
                fields.push(Field::text("gateway", "Gateway", 15));
                (SheetKind::Static, format!("Static Address for {iface}"), "The netmask may be a prefix length, such as 24.".to_string(), iface)
            }
            Button::SetDns => {
                fields.push(Field::text("servers", "Name servers", MAX_SERVERS_FIELD));
                (SheetKind::Dns, "DNS Servers".to_string(), "Up to three addresses, separated by spaces.".to_string(), String::new())
            }
            Button::SetHostname => {
                fields.push(Field::text("hostname", "Host name", MAX_HOSTNAME));
                (SheetKind::Hostname, "Host Name".to_string(), "Letters, digits, hyphens, and dots.".to_string(), String::new())
            }
            _ => return,
        };
        if self.uid != 0 {
            fields.push(Field::secret("your-password", "Your password"));
        }
        let target = login.clone().into_bytes();
        self.sheet = Some(Sheet { kind, title, message, login, target, fields, admin: None, confirm: "Apply", error: None, pending: false, scroll: 0 });
        self.focus = self.opening_focus();
    }

    /// The date and time pane's sheets, each asking for the caller's password
    /// unless the caller is root. Turning network time on offers the servers
    /// the site file lists now, to keep or change.
    fn open_time(&mut self, button: Button) {
        let Some(datetime) = self.datetime() else { return };
        let mut fields = Vec::new();
        let (kind, title, message, confirm) = match button {
            Button::SetZone => {
                fields.push(Field::text("zone", "Time zone", MAX_ZONE));
                (SheetKind::Zone, "Time Zone", "A name under /usr/share/zoneinfo, such as Europe/Paris, or UTC.", "Apply")
            }
            Button::NetworkTime if datetime.network_time => {
                (SheetKind::NetworkTime(false), "Turn Off Network Time", "Stop setting the clock from time servers?", "Turn Off")
            }
            Button::NetworkTime => {
                fields.push(Field::text("servers", "Time servers", MAX_SERVERS_TEXT).filled(&datetime.servers.join(" ")));
                (SheetKind::NetworkTime(true), "Turn On Network Time", "Up to four servers, separated by spaces; none uses the servers DHCP gives.", "Turn On")
            }
            Button::SetTime => {
                fields.push(Field::text("time", "Date and time", TIME_TEXT));
                (SheetKind::Time, "Set Date & Time", "Enter the local time as YYYY-MM-DD HH:MM:SS.", "Set")
            }
            _ => return,
        };
        if self.uid != 0 {
            fields.push(Field::secret("your-password", "Your password"));
        }
        let (title, mut message) = (title.to_string(), message.to_string());
        if matches!(kind, SheetKind::Time) {
            message = format!("{message} {MANUAL_TIME_LASTS}");
        }
        self.sheet = Some(Sheet { kind, title, message, login: String::new(), target: Vec::new(), fields, admin: None, confirm, error: None, pending: false, scroll: 0 });
        self.focus = self.opening_focus();
    }

    /// Check the sheet's entries; when they pass, ask the main loop to run it.
    fn validate(&mut self) {
        let Some(sheet) = self.sheet.as_mut() else { return };
        let value_error = match sheet.kind {
            SheetKind::Static => netconf::method(b"static", sheet.field("address"), sheet.field("netmask"), sheet.field("gateway")).err(),
            SheetKind::Dns => netconf::nameservers(sheet.field("servers")).err(),
            SheetKind::Hostname => netconf::hostname(sheet.field("hostname")).err(),
            SheetKind::Zone => timeconf::zone_name(sheet.field("zone")).err(),
            SheetKind::NetworkTime(true) => timeconf::servers(sheet.field("servers")).err(),
            SheetKind::Time => timeconf::local_time(sheet.field("time")).err(),
            _ => None,
        };
        let error = if sheet.fields.iter().any(|f| f.key == "new") && sheet.field("new") != sheet.field("confirm") {
            Some("The passwords do not match".to_string())
        } else if sheet.fields.iter().any(|f| f.key == "new") && sheet.chars("new") < MIN_NEW_SECRET {
            Some("Use at least 8 characters".to_string())
        } else if sheet.kind == SheetKind::AddUser && sheet.field("login").is_empty() {
            Some("Enter an account name".to_string())
        } else {
            value_error.map(sentence)
        };
        match error {
            Some(error) => {
                sheet.error = Some(error);
                sheet.clear_secrets();
                self.focus = self.opening_focus();
            }
            None => self.submit = true,
        }
    }

    /// The helper request for the open sheet, with the caller's password first.
    pub fn run(&self) -> Option<Run<'_>> {
        let sheet = self.sheet.as_ref()?;
        let password = if sheet.kind == SheetKind::ChangePassword { sheet.field("current") } else { sheet.field("your-password") };
        let flag = |on: bool| -> &'static [u8] { if on { b"1" } else { b"0" } };
        let fields = match sheet.kind {
            SheetKind::ChangePassword => vec![password, &sheet.target, sheet.field("new")],
            SheetKind::SetPassword => vec![password, &sheet.target, sheet.field("new")],
            SheetKind::AddUser => vec![password, sheet.field("login"), sheet.field("full-name"), sheet.field("new"), flag(sheet.admin == Some(true))],
            SheetKind::Remove => vec![password, &sheet.target],
            SheetKind::Admin(on) => vec![password, &sheet.target, flag(on)],
            SheetKind::Dhcp => vec![password, &sheet.target, b"dhcp", b"", b"", b""],
            SheetKind::Static => vec![password, &sheet.target, b"static", sheet.field("address"), sheet.field("netmask"), sheet.field("gateway")],
            SheetKind::Dns => vec![password, sheet.field("servers")],
            SheetKind::Hostname => vec![password, sheet.field("hostname")],
            SheetKind::Zone => vec![password, sheet.field("zone")],
            SheetKind::NetworkTime(true) => vec![password, b"on", sheet.field("servers")],
            SheetKind::NetworkTime(false) => vec![password, b"off", b""],
            SheetKind::Time => vec![password, sheet.field("time")],
        };
        let op = sheet.kind.op();
        (fields.len() == op.fields()).then_some(Run { op, fields })
    }

    /// The helper has been started: wipe the secrets it was given.
    pub fn started(&mut self) {
        if let Some(sheet) = self.sheet.as_mut() {
            sheet.clear_secrets();
            sheet.pending = true;
            sheet.error = None;
        }
    }

    /// The helper finished: close the sheet on success, or show its answer.
    pub fn finished(&mut self, result: Result<(), String>) {
        let Some(mut sheet) = self.sheet.take() else { return };
        sheet.pending = false;
        match result {
            Ok(()) => {
                let login = if sheet.login.is_empty() { String::from_utf8_lossy(sheet.field("login")).into_owned() } else { sheet.login.clone() };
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
                    SheetKind::Hostname => format!("Host name set to {}", String::from_utf8_lossy(sheet.field("hostname"))),
                    SheetKind::Zone => format!("Time zone set to {}", String::from_utf8_lossy(sheet.field("zone"))),
                    SheetKind::NetworkTime(true) => "Network time is on".into(),
                    SheetKind::NetworkTime(false) => "Network time is off".into(),
                    SheetKind::Time => "Date and time set".into(),
                };
                sheet.clear_secrets();
                self.reload = true;
            }
            Err(error) => {
                sheet.error = Some(error);
                sheet.clear_secrets();
                self.sheet = Some(sheet);
                self.focus = self.chain().into_iter().find(|f| matches!(f, Focus::Field(i) if self.sheet.as_ref().is_some_and(|s| s.fields[*i].is_secret()))).unwrap_or_else(|| self.opening_focus());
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
        self.settle_focus();
    }

    /// Replace the date and time pane's state after a read.
    pub fn replace_datetime(&mut self, datetime: Loaded<DateTime>) {
        self.datetime = datetime;
        self.settle_focus();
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
        self.settle_focus();
    }
}
