//! Preferences' state: the panes, the focus, the sheets that collect a change,
//! and what each key does. This module neither draws nor touches the system;
//! the main loop reads the live state into it and runs the helper for what it returns.
use crate::about::About;
use crate::rules::{self, Account, Change, Refusal};
use crate::secret_dialog::Field;
use crate::wire::{Op, MAX_FULL_NAME, MAX_LOGIN, MIN_NEW_SECRET};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    About,
    Users,
}

pub const PANES: [Pane; 2] = [Pane::About, Pane::Users];

impl Pane {
    pub fn title(self) -> &'static str {
        match self {
            Pane::About => "About",
            Pane::Users => "Users",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Pane::About => "about",
            Pane::Users => "users",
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

/// The users pane's buttons, in focus order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    ChangePassword,
    AddUser,
    SetPassword,
    Admin,
    Remove,
}

/// In the order they are drawn, which Tab follows: + and − under the list, then the selected
/// account's password and account type.
pub const BUTTONS: [Button; 5] = [Button::AddUser, Button::Remove, Button::ChangePassword, Button::SetPassword, Button::Admin];

impl Button {
    pub fn key(self) -> &'static str {
        match self {
            Button::ChangePassword => "change-password",
            Button::AddUser => "add-user",
            Button::SetPassword => "set-password",
            Button::Admin => "admin",
            Button::Remove => "remove-user",
        }
    }
    fn op(self) -> Op {
        match self {
            Button::ChangePassword => Op::Password,
            Button::AddUser => Op::AddUser,
            Button::SetPassword => Op::SetPassword,
            Button::Admin => Op::SetAdmin,
            Button::Remove => Op::RemoveUser,
        }
    }
}

/// What can hold the keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Panes,
    Retry,
    Users,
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
}

impl SheetKind {
    pub fn key(self) -> &'static str {
        match self {
            SheetKind::ChangePassword => "change-password",
            SheetKind::AddUser => "add-user",
            SheetKind::SetPassword => "set-password",
            SheetKind::Remove => "remove-user",
            SheetKind::Admin(_) => "admin",
        }
    }
    fn op(self) -> Op {
        match self {
            SheetKind::ChangePassword => Op::Password,
            SheetKind::AddUser => Op::AddUser,
            SheetKind::SetPassword => Op::SetPassword,
            SheetKind::Remove => Op::RemoveUser,
            SheetKind::Admin(_) => Op::SetAdmin,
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
}

impl Sheet {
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
    pub selected: usize,
    pub sheet: Option<Sheet>,
    /// The last change's outcome, shown under the pane.
    pub status: String,
    /// Set when a key asks for the live state to be read again.
    pub reload: bool,
    /// Set when the sheet's change should be handed to the helper.
    pub submit: bool,
}

impl App {
    /// The selection starts on the signed-in account's row when it is listed, so the pane
    /// opens on the account its password button applies to.
    pub fn new(uid: u32, pane: Pane, about: Loaded<About>, users: Loaded<Users>) -> Self {
        let selected = match &users {
            Loaded::Ready(users) => users.rows.iter().position(|r| r.uid == uid).unwrap_or(0),
            Loaded::Failed(_) => 0,
        };
        Self { uid, pane, focus: Focus::Panes, about, users, selected, sheet: None, status: String::new(), reload: false, submit: false }
    }

    /// The password button the selected account's card offers: Change Password for your own
    /// account, or with no selection; Set Password for another.
    pub fn password_button(&self) -> Button {
        match self.selected_row() {
            Some(row) if row.uid != self.uid => Button::SetPassword,
            _ => Button::ChangePassword,
        }
    }

    /// Whether the pane draws `button` now. The UI tree keeps the five buttons; a button the pane
    /// does not draw leaves the Tab chain.
    pub fn shown(&self, button: Button) -> bool {
        match button {
            Button::AddUser => true,
            Button::ChangePassword | Button::SetPassword => self.password_button() == button,
            Button::Admin | Button::Remove => self.selected_row().is_some(),
        }
    }

    fn users(&self) -> Option<&Users> {
        match &self.users {
            Loaded::Ready(users) => Some(users),
            Loaded::Failed(_) => None,
        }
    }

    pub fn selected_row(&self) -> Option<&UserRow> {
        self.users()?.rows.get(self.selected)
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
            Button::ChangePassword | Button::AddUser => return None,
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
            chain.extend([Focus::Ok, Focus::Cancel]);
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
        }
        chain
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
    }

    pub fn choose_pane(&mut self, pane: Pane) {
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
                    _ => {}
                }
            }
            Key::Escape => {
                if let Some(mut sheet) = self.sheet.take() {
                    sheet.clear_secrets();
                    self.settle_focus();
                }
            }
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
            Key::Enter => self.activate(self.focus),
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

    /// Press a control: from Enter on the focus, or a click.
    pub fn activate(&mut self, focus: Focus) {
        match (focus, self.sheet.is_some()) {
            (Focus::Cancel, true) => self.key(Key::Escape),
            (Focus::Field(_) | Focus::Check | Focus::Ok, true) => self.validate(),
            (Focus::Retry, false) => self.reload = true,
            (Focus::Button(button), false) if self.disabled(button).is_none() => self.open(button),
            _ => {}
        }
    }

    fn open(&mut self, button: Button) {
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
        };
        let own = matches!(kind, SheetKind::ChangePassword | SheetKind::AddUser);
        let (login, target) = if own { (String::new(), Vec::new()) } else { (target, row.map(|r| r.name).unwrap_or_default()) };
        let admin = (kind == SheetKind::AddUser).then_some(false);
        self.sheet = Some(Sheet { kind, title, message, login, target, fields, admin, confirm, error: None, pending: false });
        self.focus = self.chain()[0];
    }

    /// Check the sheet's entries; when they pass, ask the main loop to run it.
    fn validate(&mut self) {
        let Some(sheet) = self.sheet.as_mut() else { return };
        let error = if sheet.fields.iter().any(|f| f.key == "new") && sheet.field("new") != sheet.field("confirm") {
            Some("The passwords do not match")
        } else if sheet.fields.iter().any(|f| f.key == "new") && sheet.chars("new") < MIN_NEW_SECRET {
            Some("Use at least 8 characters")
        } else if sheet.kind == SheetKind::AddUser && sheet.field("login").is_empty() {
            Some("Enter an account name")
        } else {
            None
        };
        match error {
            Some(error) => {
                sheet.error = Some(error.into());
                sheet.clear_secrets();
                self.focus = self.chain()[0];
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
            SheetKind::ChangePassword => vec![password, sheet.field("new")],
            SheetKind::SetPassword => vec![password, &sheet.target, sheet.field("new")],
            SheetKind::AddUser => vec![password, sheet.field("login"), sheet.field("full-name"), sheet.field("new"), flag(sheet.admin == Some(true))],
            SheetKind::Remove => vec![password, &sheet.target],
            SheetKind::Admin(on) => vec![password, &sheet.target, flag(on)],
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
                };
                sheet.clear_secrets();
                self.reload = true;
            }
            Err(error) => {
                sheet.error = Some(error);
                sheet.clear_secrets();
                self.sheet = Some(sheet);
                self.focus = self.chain().into_iter().find(|f| matches!(f, Focus::Field(i) if self.sheet.as_ref().is_some_and(|s| s.fields[*i].is_secret()))).unwrap_or(Focus::Ok);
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
}
