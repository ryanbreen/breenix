//! bdm's answers to the login screen (`docs/users/login.md`, "Desktop logins").
//!
//! LOGIN checks a listed account's password with su's rules; bdm records a refusal in
//! the authentication log and btmp, then waits out `FAIL_DELAY`, and bgreet gets one
//! reason (`Refusal::Incorrect`) whatever the cause. SETUP sets the box account's first password, and only while its
//! shadow field is empty or the install lock `!`, read again for each request. RENEW
//! sets a new password for the account whose password aged out, with the old password
//! bdm kept from that LOGIN.
use super::{accounts, new_password, protocol::{Listed, Mode, Refusal, Reply, Request}, records};
use bu_accounts::parse::PasswordAge;
use bu_login::session::{self as login, LoginDefs, Secret};
use bu_utmp::session::{Origin, Store};
use std::path::Path;

fn root() -> &'static Path {
    Path::new("/")
}

/// Overwrite `bytes` with zeros through volatile writes, which the compiler keeps.
pub fn zero(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, exclusive reference.
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

/// A copy of `bytes` in one allocation of its exact size, so growth leaves no copy behind.
fn secret(bytes: &[u8]) -> Secret {
    let mut copy = Vec::with_capacity(bytes.len());
    copy.extend_from_slice(bytes);
    Secret(copy)
}

/// An account whose password aged out, accepted once more to set a new one.
pub struct Renewal {
    name: String,
    old: Secret,
}

/// What bdm does with one request.
pub enum Answer {
    Reply(Reply),
    /// No reply (CANCEL).
    Quiet,
    /// The login succeeded: start `name`'s session.
    Session { name: String, cmd: &'static str },
    /// The request breaks the protocol; the login screen is restarted.
    Broken(&'static str),
}

/// The accounts the login screen lists, from the account files as they are now.
fn listed() -> Vec<Listed> {
    let passwd = std::fs::read("/etc/passwd").unwrap_or_default();
    let shells: Vec<Vec<u8>> = login::shells(root()).into_iter().map(String::into_bytes).collect();
    accounts::listed(&passwd, &shells)
}

/// The box account (uid `BOX_UID`) when the login screen lists it, and its shadow
/// password field.
fn box_account(listed: &[Listed]) -> Option<(Listed, Option<Vec<u8>>)> {
    let account = listed.iter().find(|a| a.uid == accounts::BOX_UID)?.clone();
    let db = bu_accounts::Database::read_for_login(root()).ok()?;
    let field = db.shadow(&account.login).map(|row| row.fields[1].to_vec());
    Some((account, field))
}

/// What the login screen shows first. A box account that a login would refuse (it
/// expired, or its shell left `/etc/shells`) gets the locked notice, not the form, so
/// SETUP cannot leave a password on an account an administrator disabled.
fn mode(box_row: Option<&(Listed, Option<Vec<u8>>)>) -> Mode {
    match box_row {
        Some((account, field)) => match accounts::mode(field.as_deref()) {
            Mode::Setup if login::validate(root(), &account.login).is_err() => Mode::Locked,
            mode => mode,
        },
        None => Mode::Login,
    }
}

/// The HELLO frame: the mode, the box account, and the accounts to list.
pub fn hello() -> Reply {
    let accounts = listed();
    let box_row = box_account(&accounts);
    let mode = mode(box_row.as_ref());
    let (box_login, box_name) = box_row.map(|(a, _)| (a.login, a.full_name)).unwrap_or_default();
    Reply::Hello { mode, box_login, box_name, accounts }
}

/// A refused login of `name`: the log line and the btmp record, then `FAIL_DELAY`,
/// so ending bdm during the delay cannot hide the attempt.
fn refuse(name: &str, why: &str, cmd: &str) -> Answer {
    records::log(name, Some(why), cmd);
    if let Err(e) = Store(root()).refused(&Origin::local(records::LINE.as_bytes()), std::process::id(), name.as_bytes()) {
        eprintln!("[bdm] btmp: {e}");
    }
    LoginDefs::read(root()).fail_wait();
    Answer::Reply(Reply::Refused(Refusal::Incorrect))
}

fn login(name: &[u8], password: &[u8], renewal: &mut Option<Renewal>) -> Answer {
    *renewal = None;
    let listed = listed();
    let Some(account) = listed.iter().find(|a| a.login.as_bytes() == name) else {
        // Not an account the screen lists: refused like a wrong password, after the
        // same delay, and logged under a name the log can hold.
        let shown = std::str::from_utf8(name).ok().filter(|n| n.bytes().all(|b| b.is_ascii_graphic())).unwrap_or("?");
        return refuse(shown, "not-listed", "login");
    };
    let name = account.login.clone();
    let typed = secret(password);
    match bu_login::su::check(login::inspect(root(), &name), &typed) {
        Ok(status) if status.age == PasswordAge::ChangeRequired => {
            records::log(&name, Some("password-change-required"), "login");
            *renewal = Some(Renewal { name, old: typed });
            Answer::Reply(Reply::Change)
        }
        Ok(_) => Answer::Session { name, cmd: "login" },
        Err(why) => {
            drop(typed);
            refuse(&name, &why, "login")
        }
    }
}

fn first_password(password: &[u8]) -> Answer {
    let listed = listed();
    let box_row = box_account(&listed);
    let Some((account, _)) = box_row.as_ref().filter(|_| mode(box_row.as_ref()) == Mode::Setup) else {
        return Answer::Broken("SETUP while the box account has no first-boot form");
    };
    if !accounts::acceptable(password) {
        return Answer::Reply(Reply::Refused(Refusal::Length));
    }
    let new = secret(password);
    match bu_shadow::first_password(&account.login, &new) {
        Ok(()) => {
            records::log(&account.login, None, "first-boot-password");
            Answer::Session { name: account.login.clone(), cmd: "first-boot" }
        }
        Err(why) => {
            records::log(&account.login, Some(&why.to_string()), "first-boot-password");
            Answer::Reply(Reply::Refused(Refusal::NotSet))
        }
    }
}

fn renew(password: &[u8], renewal: &mut Option<Renewal>) -> Answer {
    let Some(pending) = renewal.as_ref() else {
        return Answer::Broken("RENEW with no password to renew");
    };
    if !accounts::acceptable(password) {
        return Answer::Reply(Reply::Refused(Refusal::Length));
    }
    if pending.old.0 == password {
        return Answer::Reply(Reply::Refused(Refusal::Same));
    }
    let new = secret(password);
    match new_password::renew(&pending.name, &pending.old, &new) {
        Ok(()) => {
            let name = pending.name.clone();
            *renewal = None;
            records::log(&name, None, "password-change");
            Answer::Session { name, cmd: "login" }
        }
        Err(why) => {
            records::log(&pending.name, Some(&why.to_string()), "password-change");
            Answer::Reply(Reply::Refused(Refusal::NotSet))
        }
    }
}

/// Answer one request; `renewal` carries an aged-out login to its RENEW.
pub fn answer(request: Request<'_>, renewal: &mut Option<Renewal>) -> Answer {
    match request {
        Request::Login { name, secret } => login(name, secret, renewal),
        Request::Setup { secret } => first_password(secret),
        Request::Renew { secret } => renew(secret, renewal),
        Request::Cancel => {
            *renewal = None;
            Answer::Quiet
        }
    }
}
