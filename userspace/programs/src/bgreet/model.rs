//! The login screen's state: which screen shows, the account chosen, the secret fields,
//! the focus, and the one message line. It reads keys and text and bdm's replies, and
//! makes the frames bgreet sends; `view.rs` draws it, so the host tests drive it alone.
//!
//! A secret lives only in a `SecretField` (one fixed buffer, wiped with volatile writes)
//! until it is sent, and the fields that held it are wiped as the frame is made.
use crate::greeter_side::encode_request;
use crate::protocol::{Listed, Mode, Refusal, Reply, Request};
use crate::secret_field::SecretField;

/// The fewest characters of a new password (bdm checks again).
pub const MIN_CHARS: usize = 8;

pub const INCORRECT: &str = "Incorrect password";
pub const MISMATCH: &str = "The passwords do not match";
pub const TOO_SHORT: &str = "Use at least 8 characters";
pub const NOT_SET: &str = "The password could not be set";
pub const SAME: &str = "Choose a password that differs from the old one";
pub const EXPIRED: &str = "Your password has expired; choose a new one";
pub const STARTING: &str = "Starting your session\u{2026}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The account list and the password field.
    Login,
    /// The first-boot form: the box account's first password, twice.
    Setup,
    /// A new password for an account whose password aged out, twice.
    Renew,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Accounts,
    Password,
    New,
    Confirm,
    Submit,
}

impl Focus {
    pub fn key(self) -> &'static str {
        match self {
            Focus::Accounts => "accounts",
            Focus::Password => "password",
            Focus::New => "new",
            Focus::Confirm => "confirm",
            Focus::Submit => "submit",
        }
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
    Backspace,
}

pub struct Model {
    pub screen: Screen,
    pub accounts: Vec<Listed>,
    pub selected: usize,
    /// The box account's login and full name, which the first-boot form names.
    pub box_login: String,
    pub box_name: String,
    /// A standing notice: the box account is locked by an administrator.
    pub notice: Option<String>,
    pub password: SecretField,
    pub new: SecretField,
    pub confirm: SecretField,
    pub focus: Focus,
    pub message: Option<&'static str>,
    /// A request is with bdm; input waits for its answer.
    pub pending: bool,
    /// bdm accepted: the session is starting and this greeter is about to end.
    pub accepted: bool,
}

impl Model {
    /// The model bdm's first frame describes, if that frame is HELLO.
    pub fn new(hello: Reply) -> Option<Model> {
        let Reply::Hello { mode, box_login, box_name, accounts } = hello else { return None };
        let (screen, focus) = match mode {
            Mode::Setup => (Screen::Setup, Focus::New),
            Mode::Login | Mode::Locked => (Screen::Login, Focus::Password),
        };
        let notice = (mode == Mode::Locked).then(|| format!("The account {box_login} is locked"));
        Some(Model {
            screen,
            accounts,
            selected: 0,
            box_login,
            box_name,
            notice,
            password: SecretField::new(),
            new: SecretField::new(),
            confirm: SecretField::new(),
            focus,
            message: None,
            pending: false,
            accepted: false,
        })
    }

    /// The controls Tab visits on this screen, in order.
    pub fn order(&self) -> &'static [Focus] {
        match self.screen {
            Screen::Login => &[Focus::Accounts, Focus::Password, Focus::Submit],
            Screen::Setup | Screen::Renew => &[Focus::New, Focus::Confirm, Focus::Submit],
        }
    }

    fn busy(&self) -> bool {
        self.pending || self.accepted
    }

    /// The account the password field is for.
    pub fn account(&self) -> Option<&Listed> {
        self.accounts.get(self.selected)
    }

    fn field(&mut self) -> Option<&mut SecretField> {
        match self.focus {
            Focus::Password => Some(&mut self.password),
            Focus::New => Some(&mut self.new),
            Focus::Confirm => Some(&mut self.confirm),
            Focus::Accounts | Focus::Submit => None,
        }
    }

    /// Choose account `index`; a password typed for another account is wiped.
    pub fn choose(&mut self, index: usize) {
        if self.screen != Screen::Login || self.busy() || index >= self.accounts.len() {
            return;
        }
        if index != self.selected {
            self.password.clear();
            self.message = None;
        }
        self.selected = index;
    }

    /// Put the focus on `focus` when this screen has it.
    pub fn focus_on(&mut self, focus: Focus) {
        if !self.busy() && self.order().contains(&focus) {
            self.focus = focus;
        }
    }

    /// Typed text goes to the focused secret field, or to the password field from the
    /// account list or the button. Control characters are not typed.
    pub fn text(&mut self, text: &str) {
        if self.busy() {
            return;
        }
        if self.screen == Screen::Login && self.field().is_none() {
            self.focus = Focus::Password;
        }
        if let Some(field) = self.field() {
            field.push_str(text);
        }
    }

    /// A key; the frame to send to bdm when it submits one.
    pub fn key(&mut self, key: Key) -> Option<Vec<u8>> {
        if self.busy() {
            return None;
        }
        let order = self.order();
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        match key {
            Key::Tab => self.focus = order[(at + 1) % order.len()],
            Key::BackTab => self.focus = order[(at + order.len() - 1) % order.len()],
            Key::Up | Key::Down if self.screen == Screen::Login && matches!(self.focus, Focus::Accounts | Focus::Password) => {
                let next = if key == Key::Up { self.selected.saturating_sub(1) } else { self.selected + 1 };
                self.choose(next);
            }
            Key::Up | Key::Down => {}
            Key::Enter if self.focus == Focus::Accounts => self.focus = Focus::Password,
            Key::Enter => return self.submit(),
            Key::Escape if self.screen == Screen::Renew => {
                self.leave_renew();
                return Some(encode_request(&Request::Cancel));
            }
            Key::Escape => {
                self.password.clear();
                self.message = None;
            }
            Key::Backspace => {
                if let Some(field) = self.field() {
                    field.pop();
                }
            }
        }
        None
    }

    fn leave_renew(&mut self) {
        self.new.clear();
        self.confirm.clear();
        self.screen = Screen::Login;
        self.focus = Focus::Password;
        self.message = None;
    }

    /// Submit this screen: the frame for bdm, after which the secret fields are empty.
    /// When the fields fail bgreet's own checks it makes no frame and sets a message.
    pub fn submit(&mut self) -> Option<Vec<u8>> {
        if self.busy() {
            return None;
        }
        let frame = match self.screen {
            Screen::Login => {
                let name = self.account()?.login.clone();
                if self.password.bytes().is_empty() {
                    self.focus = Focus::Password;
                    return None;
                }
                let frame = encode_request(&Request::Login { name: name.as_bytes(), secret: self.password.bytes() });
                self.password.clear();
                frame
            }
            Screen::Setup | Screen::Renew => {
                let refusal = if self.new.bytes() != self.confirm.bytes() {
                    Some(MISMATCH)
                } else if self.new.chars() < MIN_CHARS {
                    Some(TOO_SHORT)
                } else {
                    None
                };
                let frame = match (refusal, self.screen) {
                    (Some(_), _) => None,
                    (None, Screen::Setup) => Some(encode_request(&Request::Setup { secret: self.new.bytes() })),
                    (None, _) => Some(encode_request(&Request::Renew { secret: self.new.bytes() })),
                };
                self.new.clear();
                self.confirm.clear();
                self.focus = Focus::New;
                self.message = refusal;
                frame?
            }
        };
        self.message = None;
        self.pending = true;
        Some(frame)
    }

    /// bdm's answer to the request sent.
    pub fn reply(&mut self, reply: Reply) {
        self.pending = false;
        match reply {
            Reply::Accepted => {
                self.accepted = true;
                self.message = Some(STARTING);
            }
            Reply::Change => {
                self.screen = Screen::Renew;
                self.focus = Focus::New;
                self.message = Some(EXPIRED);
            }
            Reply::Refused(why) => {
                self.message = Some(match why {
                    Refusal::Incorrect => INCORRECT,
                    Refusal::Length => TOO_SHORT,
                    Refusal::NotSet => NOT_SET,
                    Refusal::Same => SAME,
                });
                self.focus = if self.screen == Screen::Login { Focus::Password } else { Focus::New };
            }
            Reply::Hello { .. } => {}
        }
    }

    /// Wipe the secret fields, as bgreet does before it exits.
    pub fn wipe(&mut self) {
        self.password.clear();
        self.new.clear();
        self.confirm.clear();
    }
}
