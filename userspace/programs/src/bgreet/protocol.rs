//! The login screen's messages between bgreet (the greeter account) and bdm (root), over
//! one socketpair (`docs/users/login.md`, "Desktop logins").
//!
//! A frame is a 16-bit little-endian body length, then the body: one kind byte and its
//! fields. A field is a 16-bit little-endian length, then that many bytes. bdm parses a
//! greeter frame of at most `MAX_REQUEST` bytes before anything else, and the secrets in
//! it are borrowed from the buffer it was read into; the parser makes no copy.
//!
//! This module holds what both ends share; `bdm_side.rs` reads requests and writes
//! replies, and `greeter_side.rs` writes requests and reads replies, so each program
//! carries only its own direction.

/// The longest account name.
pub const MAX_NAME: usize = 32;
/// The longest secret, as bu_crypt and the shared login input allow.
pub const MAX_SECRET: usize = 1024;
/// The most accounts the login screen lists.
pub const MAX_ACCOUNTS: usize = 64;
/// The longest full name sent, in bytes; a longer one is cut at a character boundary.
pub const MAX_FULL_NAME: usize = 64;

pub const LOGIN: u8 = 1;
pub const SETUP: u8 = 2;
pub const RENEW: u8 = 3;
pub const CANCEL: u8 = 4;
pub const HELLO: u8 = 0x81;
pub const REFUSED: u8 = 0x82;
pub const ACCEPTED: u8 = 0x83;
pub const CHANGE: u8 = 0x84;

/// What the greeter asks.
#[derive(Debug, PartialEq, Eq)]
pub enum Request<'a> {
    /// Log in as `name` with `secret`.
    Login { name: &'a [u8], secret: &'a [u8] },
    /// The box account's first password.
    Setup { secret: &'a [u8] },
    /// The new password for an account whose password aged out (after `Reply::Change`).
    Renew { secret: &'a [u8] },
    /// Leave the new-password form.
    Cancel,
}

/// What the login screen shows first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The account list and the password field.
    Login,
    /// The first-boot form for the box account, alone until it is done.
    Setup,
    /// The account list, with a notice that the box account is locked by an administrator.
    Locked,
}

/// One account the login screen lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub login: String,
    pub full_name: String,
    pub uid: u32,
}

/// Why bdm refused a request. A failed login is `Incorrect` whatever its cause, as
/// login does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A login failed: wrong password, unknown, locked, expired, or not allowed.
    Incorrect,
    /// A new password is shorter than 8 characters, longer than 1,024 bytes, or holds NUL.
    Length,
    /// The new password could not be written.
    NotSet,
    /// A renewed password is the old one.
    Same,
}

/// What bdm answers.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    /// The first frame: the mode, the box account (login and full name), and the list.
    Hello { mode: Mode, box_login: String, box_name: String, accounts: Vec<Listed> },
    Refused(Refusal),
    /// The session is starting; the greeter is about to end.
    Accepted,
    /// The password is right but has aged out: ask for a new one.
    Change,
}

/// One field: a 16-bit little-endian length, then the bytes.
pub fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Split one field off the front of `rest`.
pub fn take<'a>(rest: &mut &'a [u8], limit: usize) -> Result<&'a [u8], &'static str> {
    let [a, b, tail @ ..] = *rest else { return Err("a field is cut short") };
    let len = usize::from(u16::from_le_bytes([*a, *b]));
    if len > limit {
        return Err("a field is too long");
    }
    if tail.len() < len {
        return Err("a field is cut short");
    }
    let (value, tail) = tail.split_at(len);
    *rest = tail;
    Ok(value)
}

/// The first complete frame body in `buffer`: its range, and where the next frame
/// starts; `Ok` without a frame while the frame is still arriving. A length above `limit` is an
/// error, so a peer cannot make the reader wait for or hold more than one bounded frame.
pub fn frame_at(buffer: &[u8], limit: usize) -> Result<Option<(core::ops::Range<usize>, usize)>, &'static str> {
    let [a, b, ..] = *buffer else { return Ok(None) };
    let len = usize::from(u16::from_le_bytes([a, b]));
    if len == 0 || len > limit {
        return Err("a frame length out of bounds");
    }
    if buffer.len() < 2 + len {
        return Ok(None);
    }
    Ok(Some((2..2 + len, 2 + len)))
}
