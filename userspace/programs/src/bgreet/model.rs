//! The login screen's state: which form the card shows, the account chosen, the secret
//! fields, the focus, and what the card says about them. It reads keys and text and bdm's
//! replies, and makes the frames bgreet sends; `view.rs` draws it, so the host tests drive it
//! alone.
//!
//! A secret lives only in a `SecretField` (one fixed buffer, wiped with volatile writes)
//! until it is sent, and the fields that held it are wiped as the frame is made.
use crate::greeter_side::encode_request;
use crate::protocol::{Listed, Mode, Refusal, Reply, Request};
use libbui::secret_field::SecretField;

/// The fewest characters of a new password (bdm checks again).
pub const MIN_CHARS: usize = 8;
/// The uid of the account that owns the machine, which the list puts first.
const OWNER_UID: u32 = 1000;

pub const INCORRECT: &str = "Incorrect password";
pub const MISMATCH: &str = "The passwords do not match";
pub const MATCH: &str = "The passwords match";
pub const RULE: &str = "At least 8 characters";
pub const TOO_SHORT: &str = "Use at least 8 characters";
pub const NOT_SET: &str = "The password could not be set";
pub const SAME: &str = "Choose a password that differs from the old one";
pub const STARTING: &str = "Starting your session\u{2026}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The accounts to choose from.
    People,
    /// The chosen account and its password field.
    Password,
    /// The first-boot form: the box account's first password, twice.
    Setup,
    /// A new password for an account whose password aged out, twice.
    Renew,
}

/// What the keyboard acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Accounts,
    /// The row that shows and hides the test fixtures' accounts.
    Others,
    Password,
    New,
    Confirm,
    /// Shows and hides the typed characters.
    Reveal,
    Submit,
    /// The quiet button under the form: back to the accounts, or out of the renewal.
    Back,
}

impl Focus {
    pub fn key(self) -> &'static str {
        match self {
            Focus::Accounts => "accounts",
            Focus::Others => "others",
            Focus::Password => "password",
            Focus::New => "new",
            Focus::Confirm => "confirm",
            Focus::Reveal => "reveal",
            Focus::Submit => "submit",
            Focus::Back => "back",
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
    CapsLock,
}

/// How a line under a field reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Quiet,
    Good,
    Bad,
}

pub struct Model {
    pub screen: Screen,
    /// The accounts in the order the list shows them: the owner, other people, and then the
    /// test fixtures, from `people` on.
    pub accounts: Vec<Listed>,
    pub people: usize,
    /// Whether the list shows the test fixtures.
    pub expanded: bool,
    pub selected: usize,
    /// The box account's login and full name, which the first-boot form names.
    pub box_login: String,
    pub box_name: String,
    /// A standing notice: the box account is locked by an administrator.
    pub notice: Option<String>,
    pub password: SecretField,
    pub new: SecretField,
    pub confirm: SecretField,
    /// Whether the fields show their characters.
    pub reveal: bool,
    pub focus: Focus,
    /// Caps Lock, as its key presses since the login screen started leave it.
    pub caps: bool,
    pub message: Option<&'static str>,
    /// Return was pressed on a form that is not ready, with no typing since.
    pub tried: bool,
    /// How many characters each field held when its text was sent and wiped.
    sent: [usize; 3],
    /// A request is with bdm; input waits for its answer.
    pub pending: bool,
    /// bdm accepted: the session is starting and this greeter is about to end.
    pub accepted: bool,
}

/// The names of the accounts that the test image's record lists.
pub fn fixture_names(record: &str) -> Vec<&str> {
    record.lines().filter_map(|line| line.strip_prefix("passwd ")?.split(':').next()).collect()
}

impl Model {
    /// The model bdm's first frame describes, if that frame is HELLO. `fixtures` names the
    /// test image's accounts, which the list puts last.
    pub fn new(hello: Reply, fixtures: &[&str]) -> Option<Model> {
        let Reply::Hello { mode, box_login, box_name, mut accounts } = hello else { return None };
        let fixture = |a: &Listed| fixtures.contains(&a.login.as_str());
        accounts.sort_by_key(|a| (fixture(a), a.uid != OWNER_UID));
        // An image with fixtures alone lists them as it would people.
        let people = Some(accounts.iter().filter(|a| !fixture(a)).count()).filter(|&n| n > 0).unwrap_or(accounts.len());
        let (screen, focus) = match mode {
            Mode::Setup => (Screen::Setup, Focus::New),
            // With one person there is no choice to make.
            Mode::Login if people == 1 => (Screen::Password, Focus::Password),
            Mode::Login | Mode::Locked => (Screen::People, Focus::Accounts),
        };
        let notice = (mode == Mode::Locked).then(|| format!("The account {box_login} is locked"));
        Some(Model {
            screen,
            accounts,
            people,
            expanded: false,
            selected: 0,
            box_login,
            box_name,
            notice,
            password: SecretField::new(),
            new: SecretField::new(),
            confirm: SecretField::new(),
            reveal: false,
            focus,
            caps: false,
            message: None,
            tried: false,
            sent: [0; 3],
            pending: false,
            accepted: false,
        })
    }

    /// Whether the list has a row for the test fixtures.
    pub fn has_others(&self) -> bool {
        self.people < self.accounts.len()
    }

    /// Whether the form can be left for another: the list, or the login from a renewal.
    pub fn has_back(&self) -> bool {
        match self.screen {
            Screen::Password => self.accounts.len() > 1,
            Screen::Renew => true,
            Screen::People | Screen::Setup => false,
        }
    }

    /// The controls Tab visits on this screen, in order. A button that cannot be pressed is
    /// not among them.
    pub fn order(&self) -> Vec<Focus> {
        let mut order = match self.screen {
            Screen::People => vec![Focus::Accounts],
            Screen::Password => vec![Focus::Password, Focus::Reveal],
            Screen::Setup | Screen::Renew => vec![Focus::New, Focus::Confirm, Focus::Reveal],
        };
        order.extend((self.screen == Screen::People && self.has_others()).then_some(Focus::Others));
        order.extend(self.ready().then_some(Focus::Submit));
        order.extend(self.has_back().then_some(Focus::Back));
        order
    }

    pub fn busy(&self) -> bool {
        self.pending || self.accepted
    }

    /// The chosen account.
    pub fn account(&self) -> Option<&Listed> {
        self.accounts.get(self.selected)
    }

    /// Whether the accent button can be pressed.
    pub fn ready(&self) -> bool {
        !self.busy() && match self.screen {
            Screen::People => self.account().is_some(),
            Screen::Password => self.account().is_some() && !self.password.bytes().is_empty(),
            Screen::Setup | Screen::Renew => self.new.chars() >= MIN_CHARS && self.new.bytes() == self.confirm.bytes(),
        }
    }

    pub fn secret(&self, focus: Focus) -> Option<&SecretField> {
        match focus {
            Focus::Password => Some(&self.password),
            Focus::New => Some(&self.new),
            Focus::Confirm => Some(&self.confirm),
            _ => None,
        }
    }

    /// The characters a field shows. While bdm answers, its text is already wiped, and it
    /// shows as many dots as were sent.
    pub fn shown(&self, focus: Focus) -> usize {
        match focus {
            Focus::Password if self.busy() => self.sent[0],
            Focus::New if self.busy() => self.sent[1],
            Focus::Confirm if self.busy() => self.sent[2],
            _ => self.secret(focus).map_or(0, SecretField::chars),
        }
    }

    /// What the card says under a field, about that field.
    pub fn hint(&self, focus: Focus) -> Option<(&'static str, Tone)> {
        match focus {
            Focus::Password => self.message.filter(|_| !self.busy()).map(|m| (m, Tone::Bad)),
            Focus::New if self.busy() => Some((RULE, Tone::Good)),
            Focus::New => Some(match self.message {
                Some(message) => (message, Tone::Bad),
                None if self.new.chars() >= MIN_CHARS => (RULE, Tone::Good),
                // Too short is an error once the person has moved on, not while they type.
                None if self.tried || (self.focus != Focus::New && !self.new.bytes().is_empty()) => (RULE, Tone::Bad),
                None => (RULE, Tone::Quiet),
            }),
            Focus::Confirm if self.busy() || self.confirm.bytes().is_empty() => None,
            Focus::Confirm if self.new.bytes() == self.confirm.bytes() => Some((MATCH, Tone::Good)),
            // A copy that is right so far is not a mismatch while it is being typed.
            Focus::Confirm if self.focus == Focus::Confirm && !self.tried && self.new.bytes().starts_with(self.confirm.bytes()) => None,
            Focus::Confirm => Some((MISMATCH, Tone::Bad)),
            _ => None,
        }
    }

    fn field(&mut self) -> Option<&mut SecretField> {
        match self.focus {
            Focus::Password => Some(&mut self.password),
            Focus::New => Some(&mut self.new),
            Focus::Confirm => Some(&mut self.confirm),
            _ => None,
        }
    }

    /// The person typed: what the card said about the last attempt is over.
    fn edited(&mut self) {
        self.message = None;
        self.tried = false;
    }

    /// Choose account `index`; a password typed for another account is wiped.
    pub fn choose(&mut self, index: usize) {
        if !matches!(self.screen, Screen::People | Screen::Password) || self.busy() || index >= self.accounts.len() {
            return;
        }
        if index != self.selected {
            self.password.clear();
            self.reveal = false;
            self.edited();
        }
        self.expanded |= index >= self.people;
        self.selected = index;
    }

    /// Choose the account `step` rows from the chosen one, among the rows the list shows.
    pub fn choose_from(&mut self, step: i32) {
        let rows = if self.expanded { self.accounts.len() } else { self.people };
        self.choose((self.selected as i32 + step).clamp(0, (rows as i32 - 1).max(0)) as usize);
    }

    /// Show the chosen account's password field with the keyboard in it.
    pub fn pick(&mut self) {
        if self.screen == Screen::People && !self.busy() && self.account().is_some() {
            self.screen = Screen::Password;
            self.focus = Focus::Password;
            self.edited();
        }
    }

    /// Put the focus on `focus` when this screen has it.
    pub fn focus_on(&mut self, focus: Focus) {
        if !self.busy() && self.order().contains(&focus) {
            self.focus = focus;
        }
    }

    /// Press a control: a field or the list takes the focus, and a button acts. Returns the
    /// frame to send to bdm when it makes one.
    pub fn press(&mut self, focus: Focus) -> Option<Vec<u8>> {
        if self.busy() || !self.order().contains(&focus) {
            return None;
        }
        match focus {
            Focus::Others => {
                self.expanded = !self.expanded;
                if !self.expanded {
                    self.selected = self.selected.min(self.people - 1);
                }
                None
            }
            Focus::Reveal => {
                self.reveal = !self.reveal;
                None
            }
            Focus::Submit => self.submit(),
            Focus::Back => self.back(),
            _ => {
                self.focus = focus;
                None
            }
        }
    }

    /// Typed text goes to the focused secret field; from the list it goes to the chosen
    /// account's, and from a button to the form's first. A space presses a focused button; the
    /// frame to send to bdm when that makes one. Control characters are not typed.
    pub fn text(&mut self, text: &str) -> Option<Vec<u8>> {
        if self.busy() {
            return None;
        }
        if self.field().is_none() {
            if text == " " && self.focus != Focus::Accounts {
                return self.press(self.focus);
            }
            self.pick();
            self.focus = match self.screen {
                Screen::People => return None,
                Screen::Password => Focus::Password,
                Screen::Setup | Screen::Renew => Focus::New,
            };
        }
        if let Some(field) = self.field() {
            field.push_str(text);
        }
        self.edited();
        None
    }

    /// A key; the frame to send to bdm when it submits one.
    pub fn key(&mut self, key: Key) -> Option<Vec<u8>> {
        if key == Key::CapsLock {
            self.caps = !self.caps;
            return None;
        }
        if self.busy() {
            return None;
        }
        let order = self.order();
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        match key {
            Key::Tab => self.focus = order[(at + 1) % order.len()],
            Key::BackTab => self.focus = order[(at + order.len() - 1) % order.len()],
            Key::Up if matches!(self.focus, Focus::Accounts | Focus::Password) => self.choose(self.selected.saturating_sub(1)),
            Key::Down if matches!(self.focus, Focus::Accounts | Focus::Password) => self.choose(self.selected + 1),
            Key::Up | Key::Down | Key::CapsLock => {}
            Key::Enter => match self.focus {
                Focus::Others | Focus::Reveal | Focus::Back => return self.press(self.focus),
                _ => return self.submit(),
            },
            Key::Escape => match self.screen {
                Screen::Renew => return self.back(),
                Screen::Password if self.password.bytes().is_empty() => return self.back(),
                Screen::People => {}
                _ => {
                    self.wipe();
                    self.edited();
                    self.reveal = false;
                    self.focus = order[0];
                }
            },
            Key::Backspace => {
                if let Some(field) = self.field() {
                    field.pop();
                    self.edited();
                }
            }
        }
        None
    }

    /// Leave this form: a renewal is given up, and a password goes back to the list.
    fn back(&mut self) -> Option<Vec<u8>> {
        if !self.has_back() {
            return None;
        }
        self.wipe();
        self.edited();
        self.reveal = false;
        if self.screen == Screen::Renew {
            (self.screen, self.focus) = (Screen::Password, Focus::Password);
            return Some(encode_request(&Request::Cancel));
        }
        // The list of one person is opened for the others.
        self.expanded |= self.people == 1;
        (self.screen, self.focus) = (Screen::People, Focus::Accounts);
        None
    }

    /// Submit this screen: the frame for bdm, after which the secret fields are empty. A form
    /// that is not ready makes no frame, keeps what was typed, and puts the keyboard in the
    /// field that needs it.
    pub fn submit(&mut self) -> Option<Vec<u8>> {
        if self.busy() {
            return None;
        }
        if !self.ready() {
            self.focus = match self.screen {
                Screen::People => return None,
                Screen::Password => Focus::Password,
                _ if self.new.chars() < MIN_CHARS => Focus::New,
                _ => Focus::Confirm,
            };
            // Return in the first field of a pair moves on to the second.
            self.tried = self.focus == Focus::New || !self.confirm.bytes().is_empty();
            return None;
        }
        let frame = match self.screen {
            Screen::People => {
                self.pick();
                return None;
            }
            Screen::Password => encode_request(&Request::Login {
                name: self.accounts[self.selected].login.as_bytes(),
                secret: self.password.bytes(),
            }),
            Screen::Setup => encode_request(&Request::Setup { secret: self.new.bytes() }),
            Screen::Renew => encode_request(&Request::Renew { secret: self.new.bytes() }),
        };
        self.sent = [self.password.chars(), self.new.chars(), self.confirm.chars()];
        self.wipe();
        self.edited();
        self.reveal = false;
        self.focus = if self.screen == Screen::Password { Focus::Password } else { Focus::New };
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
            Reply::Change => (self.screen, self.focus) = (Screen::Renew, Focus::New),
            Reply::Refused(why) => {
                self.message = Some(match why {
                    Refusal::Incorrect => INCORRECT,
                    Refusal::Length => TOO_SHORT,
                    Refusal::NotSet => NOT_SET,
                    Refusal::Same => SAME,
                });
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
