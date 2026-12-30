//! What a desktop session leaves behind: its utmp, wtmp, and lastlog records on
//! the line `seat0`, and its authentication log lines
//! (`bdm[pid] user= target= tty=seat0 result= cmd=`).
use bu_utmp::session::{Origin, Store};
use std::path::Path;

/// The line a desktop session's records name.
pub const LINE: &str = "seat0";

fn root() -> &'static Path {
    Path::new("/")
}

fn origin() -> Origin<'static> {
    Origin::local(LINE.as_bytes())
}

/// One authentication log line; `refused` is the refusal's reason, if any.
pub fn log(name: &str, refused: Option<&str>, cmd: &str) {
    let refused = refused.map(|why| why.replace(' ', "-"));
    let record = bu_accounts::session::Record {
        program: "bdm", user: name, target: name, tty: LINE, refused: refused.as_deref(), cmd,
    };
    if let Err(why) = bu_accounts::log(root(), &record) {
        eprintln!("[bdm] authentication log: {why}");
    }
}

/// The session led by `leader` started for `name` (uid `uid`). utmp holds a
/// 32-bit pid; a larger one is recorded as 0.
pub fn started(name: &str, uid: u32, leader: u64) {
    let store = Store(root());
    if let Err(why) = store.started(&origin(), u32::try_from(leader).unwrap_or(0), name.as_bytes()) {
        eprintln!("[bdm] utmp and wtmp: {why}");
    }
    if let Err(why) = store.last_login(&origin(), uid, name.as_bytes()) {
        eprintln!("[bdm] lastlog: {why}");
    }
}

/// The session on `seat0` ended.
pub fn ended() {
    if let Err(why) = Store(root()).ended(&origin()) {
        eprintln!("[bdm] utmp and wtmp: {why}");
    }
}

/// Whether the live record shows another session of `name`, on any line.
pub fn other_session(name: &str) -> bool {
    std::fs::read(bu_utmp::LIVE).ok()
        .and_then(|data| bu_utmp::read(&data).ok())
        .is_some_and(|rows| rows.iter().any(|row| row.active() && row.user == name.as_bytes()))
}
