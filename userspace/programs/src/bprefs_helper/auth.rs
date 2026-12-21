//! The caller's password, checked with su's rules: a locked, expired, or
//! wrongly answered account is refused after the authentication log and btmp
//! record the attempt and `FAIL_DELAY` passes, and a refusal takes the time
//! of one password check. Root needs no password, as with su.
use bu_login::session::{self, LoginDefs, Secret};
use bu_utmp::session::{Origin, Store};
use std::path::Path;

pub const ROOT: &str = "/";
/// The helper has no terminal; its records name `-` for it.
pub const TTY: &str = "-";

fn root() -> &'static Path {
    Path::new(ROOT)
}

/// One line in the authentication log: `bprefs-helper[pid] user= target=
/// tty=- result= cmd=<operation>`.
pub fn log(user: &str, target: &str, refused: Option<&str>, op: &str) {
    let record = bu_accounts::session::Record { program: "bprefs-helper", user, target, tty: TTY, refused, cmd: op };
    if let Err(why) = bu_accounts::log(root(), &record) {
        eprintln!("bprefs-helper: auth log: {why}");
    }
}

/// A refusal of the caller's own password: the log line and the btmp record,
/// then the fixed delay, so ending the helper during the delay cannot hide the
/// attempt.
fn refuse(name: &str, target: &str, why: &str, op: &str) {
    log(name, target, Some(&why.replace(' ', "-")), op);
    let _ = Store(root()).refused(&Origin::local(TTY.as_bytes()), std::process::id(), name.as_bytes());
    LoginDefs::read(root()).fail_wait();
}

/// Check `password` for the account `name`, which the caller's real ID names,
/// asking to change `target`.
pub fn authenticate(uid: u32, name: &str, target: &str, password: &[u8], op: &str) -> Result<(), ()> {
    if uid == 0 {
        return Ok(());
    }
    // One allocation of the exact size, so no copy is left behind by growth.
    let mut copy = Vec::with_capacity(password.len());
    copy.extend_from_slice(password);
    let secret = Secret(copy);
    let found = session::inspect(root(), name);
    match bu_login::su::check(found, &secret) {
        Ok(_) => Ok(()),
        Err(why) => {
            drop(secret);
            refuse(name, target, &why, op);
            Err(())
        }
    }
}
