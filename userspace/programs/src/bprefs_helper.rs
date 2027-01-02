//! bprefs-helper: the one privileged program behind Preferences, installed
//! set-user-ID root in /usr/libexec/breenix (docs/users/design.md, set-ID
//! table). Preferences runs it for each change that needs root.
//!
//!   bprefs-helper OPERATION < FIELDS
//!
//! The operation comes from a fixed list (`request::Op`); its operands and the
//! caller's own password arrive on standard input (`request`). The caller is
//! the real user. Changing your own password is open to each account; the
//! other account operations and the network, date, and time operations need
//! an administrator (`rules`), and a caller other than root gives their own
//! password, checked here with su's rules (`auth`), though sudo asks wheel for
//! no password. Only `hours` and `appearance`, how the desktop writes times and looks, ask for none. The account work goes through the existing account commands;
//! the network work writes its file (`netconf` gives the bytes) and runs
//! ifdown, ifup, or hostname; the date and time work points /etc/localtime at
//! a zone, writes the network time setting and runs svc, or runs date
//! (`ops`). A well-formed request leaves one line in the authentication log.
//!
//! Exit status: 0 done, 1 refused or failed (one line on standard error),
//! 2 a malformed request.
#[path = "bprefs_helper/auth.rs"]
mod auth;
#[path = "bprefs_helper/netchange.rs"]
mod netchange;
#[path = "bprefs_helper/netconf.rs"]
mod netconf;
#[path = "bprefs_helper/ops.rs"]
mod ops;
#[path = "bprefs_helper/request.rs"]
mod request;
#[path = "bprefs_helper/wire.rs"]
mod wire;
#[path = "bprefs_helper/rules.rs"]
mod rules;
#[path = "bprefs_helper/timechange.rs"]
mod timechange;
#[path = "bprefs_helper/timeconf.rs"]
mod timeconf;
mod fixed_address;
mod network_time;
mod new_password;

use std::ffi::OsString;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

const NAME: &str = "bprefs-helper";
/// Serializes the helpers' decide-then-change steps, so two removals at once
/// cannot both see a second administrator.
const LOCK: &str = "/run/bprefs-helper.lock";

fn complain(message: &str) {
    eprintln!("{NAME}: {message}");
}

/// Standard input, read whole into one buffer of the largest request, and
/// wiped when the helper is done with it.
struct Input {
    bytes: Box<[u8; request::MAX_REQUEST + 1]>,
    len: usize,
}

impl Input {
    fn read() -> Result<Self, String> {
        let mut input = Input { bytes: Box::new([0; request::MAX_REQUEST + 1]), len: 0 };
        let mut stdin = std::io::stdin().lock();
        while input.len < input.bytes.len() {
            match stdin.read(&mut input.bytes[input.len..]) {
                Ok(0) => break,
                Ok(n) => input.len += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("standard input: {e}")),
            }
        }
        Ok(input)
    }
    fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        bu_sys::wipe(&mut self.bytes[..]);
    }
}

/// Reset what the caller could have arranged before the commands run: the
/// environment holds PATH alone, the umask is 022, descriptors above 2 are
/// closed, and signals take their default handling.
fn sanitize() -> Result<(), String> {
    for (key, _) in std::env::vars_os() {
        std::env::remove_var(key);
    }
    std::env::set_var("PATH", ops::PATH);
    bu_sys::replace_umask(0o022);
    bu_sys::accounts::session::close_from(3).map_err(|e| format!("close descriptors: {e}"))?;
    for signal in 1..=31 {
        // SIGKILL and SIGSTOP cannot be changed.
        if signal != 9 && signal != 19 {
            let _ = bu_sys::signal::sigaction(signal, Some(&bu_sys::signal::Sigaction::default_action()), None);
        }
    }
    bu_sys::SignalSet::default().restore().map_err(|e| format!("signal mask: {e}"))?;
    // A command that exits before reading its input is an error here, not a
    // signal; the commands themselves start with SIGPIPE at its default.
    bu_sys::ignore_sigpipe().map_err(|e| format!("SIGPIPE: {e}"))
}

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    const LIMIT: u64 = 1024 * 1024;
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data).map_err(|e| format!("{path}: {e}"))?;
    if data.len() as u64 > LIMIT {
        return Err(format!("{path}: too large"));
    }
    Ok(data)
}

fn accounts() -> Result<(Vec<u8>, Vec<u8>), String> {
    Ok((read_file("/etc/passwd")?, read_file("/etc/group")?))
}

fn lock() -> Result<std::fs::File, String> {
    use std::os::fd::AsFd;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        // The helper locks the file and writes no bytes to it: keep it as it is.
        .truncate(false)
        // /run is root's, so nobody else can put a link at this name.
        .mode(0o600)
        .open(LOCK)
        .map_err(|e| format!("{LOCK}: {e}"))?;
    // A record lock that waits for the helper holding it.
    bu_sys::accounts::lock_whole_file(file.as_fd(), true).map_err(|e| format!("{LOCK}: {e}"))?;
    Ok(file)
}

fn change(request: &request::Request<'_>) -> Option<rules::Change> {
    use wire::Op;
    match request.op {
        Op::Password => None,
        Op::SetPassword => Some(rules::Change::SetPassword),
        Op::AddUser => Some(rules::Change::Add),
        Op::RemoveUser => Some(rules::Change::Remove),
        Op::SetAdmin => Some(rules::Change::Admin(request.admin)),
        // The network, date, and time operations act on no account.
        Op::Interface | Op::Dns | Op::Hostname | Op::Zone | Op::NetworkTime | Op::Time | Op::Hours | Op::Appearance => None,
    }
}

fn main() -> ExitCode {
    let caller_uid = bu_login::session::real_uid();
    let (_, effective) = bu_sys::user_ids();
    if let Err(why) = sanitize() {
        complain(&why);
        return ExitCode::from(1);
    }
    if effective != 0 {
        complain("must be installed set-user-ID root");
        return ExitCode::from(1);
    }
    let args: Vec<OsString> = std::env::args_os().collect();
    let Some(op) = (args.len() == 2).then(|| request::op(args[1].as_bytes())).flatten() else {
        let names: Vec<_> = request::OPS.iter().map(|op| op.name()).collect();
        complain(&format!("usage: {NAME} OPERATION < FIELDS, OPERATION one of {}", names.join(", ")));
        return ExitCode::from(2);
    };
    let input = match Input::read() {
        Ok(input) => input,
        Err(why) => {
            complain(&why);
            return ExitCode::from(2);
        }
    };
    let request = match request::parse(op, input.bytes()) {
        Ok(request) => request,
        Err(why) => {
            complain(&format!("malformed request: {why}"));
            return ExitCode::from(2);
        }
    };
    match decide_and_perform(&request, caller_uid) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            complain(&why);
            ExitCode::from(1)
        }
    }
}

fn decide_and_perform(request: &request::Request<'_>, caller_uid: u32) -> Result<(), String> {
    let op = request.op.name();
    let _held = lock()?;
    let (passwd, group) = accounts()?;
    let caller = match rules::by_uid(&passwd, caller_uid) {
        Some(account) => account.name,
        None if caller_uid == 0 => b"root".to_vec(),
        None => caller_uid.to_string().into_bytes(),
    };
    let caller_text = String::from_utf8_lossy(&caller).into_owned();
    let target = request.target();
    let target_text = if target.is_empty() { caller_text.clone() } else { String::from_utf8_lossy(&target).into_owned() };
    let refuse = |refusal: rules::Refusal| {
        auth::log(&caller_text, &target_text, Some(refusal.reason()), op);
        match (&request.network, &request.time) {
            (Some(_), _) => refusal.network_message(),
            (None, Some(_)) => refusal.time_message(),
            (None, None) => refusal.message(),
        }
        .to_string()
    };
    rules::authorize(request.op.needs_admin(), caller_uid, &passwd, &group).map_err(refuse)?;
    // A password change acts on the login it names, which must carry the caller's ID: of two
    // logins that share an ID, the first is not necessarily the one asked for (DEV-635).
    let own = request.op == wire::Op::Password;
    let caller = if own { rules::own_account(caller_uid, request.login, &passwd).map_err(refuse)? } else { caller };
    let caller_text = String::from_utf8_lossy(&caller).into_owned();
    if request.op.needs_password() && auth::authenticate(caller_uid, &caller_text, &target_text, request.password, op).is_err() {
        return Err("Authentication failure".into());
    }
    // The files may have changed while the password was checked.
    let (passwd, group) = accounts()?;
    if let Some(change) = change(request) {
        rules::check_target(change, caller_uid, request.login, &passwd, &group).map_err(refuse)?;
    }
    // A manual time is taken only while network time is off. The setting is
    // read under the lock, which the helper holds whenever it changes it.
    if matches!(request.time, Some(timechange::TimeChange::Time(_))) {
        rules::check_manual_time(network_time::is_on()).map_err(refuse)?;
    }
    if own {
        rules::own_account(caller_uid, request.login, &passwd).map_err(refuse)?;
    }
    // The commands see root's own identity, not a set-user-ID caller's.
    bu_sys::accounts::session::take_identity("root", 0, 0, &[0])?;
    let result = ops::perform(request, caller_uid, &caller);
    let refused = result.as_ref().err().map(|_| "failed");
    auth::log(&caller_text, &target_text, refused, op);
    result
}
