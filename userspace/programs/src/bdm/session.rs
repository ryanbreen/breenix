//! One desktop session: its leader, bsession, started as the account, and its
//! teardown when the leader exits.
use super::{environment, pids, records, seat::{self, Seat}, signals, sweep};
use bu_accounts::Account;
use bu_login::{runtime::Runtime, session::{self as login, LoginDefs}};
use libbreenix::errno::Errno;
use libbreenix::error::Error;
use libbreenix::process::{self, ForkResult};
use libbreenix::signal;
use libbreenix::types::Fd;
use std::ffi::{CString, OsStr};
use std::os::fd::IntoRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const LEADER: &[u8] = b"/usr/bin/bsession\0";
/// How long the session's processes get after SIGTERM, and then how long bdm
/// keeps killing what it finds.
const GRACE_MS: u64 = 5_000;
/// The pause between two looks at what is left of a session.
const ROUND_MS: u64 = 20;
/// The session's output, in its runtime directory.
const LOG: &str = "session.log";
/// The login-session tag of the session on seat0 (`docs/users/login.md`): the
/// leader takes it while still root, so each process the session starts holds
/// it, however it detaches. One session runs on the seat at a time, so one tag
/// names it, and a bdm that restarts after a crash finds the old session's
/// processes by it.
const SESSION_TAG: u64 = u64::from_be_bytes(*b"bdmseat0");

/// The account `name` may start a desktop session: it passes the checks a login
/// makes (a strict passwd entry, a shadow line, not expired, and a listed shell)
/// and is not root, whose desktop is not a session.
fn account(name: &str) -> Result<Account, String> {
    let entry = login::validate(Path::new("/"), name)?;
    if entry.account.uid == 0 {
        return Err("root has no desktop session".into());
    }
    Ok(entry.account)
}

/// Run `name`'s session on the seat and return when it has ended and the seat is
/// `greeter`'s again. `cmd` names what started it in the authentication log.
pub fn run(seat: &Seat, greeter: &Account, name: &str, cmd: &str) {
    let account = match account(name) {
        Ok(account) => account,
        Err(why) => {
            records::log(name, Some(&why), cmd);
            println!("[bdm] session {name} refused: {why}");
            return;
        }
    };
    let ready = seat.assign(name, account.uid, account.gid)
        .and_then(|()| seat::prepare_bwm(&account));
    if let Err(why) = ready {
        println!("[bdm] session {name} not started: {why}");
        give_back(seat, greeter);
        return;
    }
    // `/run/user/<uid>`, which login and sshd count the sessions of the account for in the same way: the first
    // one makes it, and the last one takes it away.
    let folder = Runtime::begin(&account).unwrap_or_else(|why| {
        println!("[bdm] session {name} has no {}: {why}", environment::runtime_dir(account.uid));
        None
    });
    // Without it the session still starts, with the other folder that is the account's alone.
    let runtime = folder.as_ref().and_then(|folder| folder.path().to_str()).unwrap_or(seat::BWM_DIR);
    let leader = match start(seat, &account, runtime) {
        Ok(pid) => pid,
        Err(why) => {
            println!("[bdm] session {name} not started: {why}");
            give_back(seat, greeter);
            return;
        }
    };
    records::started(name, account.uid, leader);
    records::log(name, None, cmd);
    println!("[bdm] session {name} leader {leader}");
    let status = wait_for(leader);
    signals::leader_ended();
    println!("[bdm] session {name} leader exited, wait status {status}");
    // The seat goes first: whatever of the session outlives the leader loses the
    // display, the compositor, input, and sound before bdm ends it.
    give_back(seat, greeter);
    end_processes();
    records::ended();
    records::log(name, None, "logout");
    if let Err(why) = seat::clear(seat::BWM_DIR) {
        println!("[bdm] {why}");
    }
    // After the record of the session, which would keep the folder.
    if let Some(Err(why)) = folder.map(|folder| folder.end()) {
        println!("[bdm] {}: {why}", environment::runtime_dir(account.uid));
    }
    seat::collect_stale();
    println!("[bdm] session {name} ended");
}

fn give_back(seat: &Seat, greeter: &Account) {
    if let Err(why) = seat.assign("greeter", greeter.uid, greeter.gid) {
        println!("[bdm] {why}");
    }
}

/// Fork the leader. The child closes the descriptors above the standard three (the
/// seat's among them), starts a new session, becomes the account (its groups, then
/// its group IDs, then its user IDs, each read back, after which taking uid 0 back
/// must fail), takes login.defs' umask and the account's home, puts `/dev/null` on
/// its input and its runtime directory's `session.log` on its output, and execs
/// bsession with the session's environment and no variable of bdm's.
fn start(seat: &Seat, account: &Account, runtime: &str) -> Result<u64, String> {
    let environment: Vec<CString> = environment::session(login::login_environment(account, None), &account.name, runtime, &login::system_variables(&account.name))
        .into_iter().map(CString::new).collect::<Result<_, _>>().map_err(|_| "a NUL byte in the environment")?;
    let mut envp: Vec<*const u8> = environment.iter().map(|v| v.as_ptr().cast()).collect();
    envp.push(core::ptr::null());
    let argv: [*const u8; 2] = [c"bsession".as_ptr().cast(), core::ptr::null()];
    let umask = LoginDefs::read(Path::new("/")).new_umask();
    let log = format!("{runtime}/{LOG}");
    let seat_fd = seat.fd().raw();
    match process::fork().map_err(|e| format!("fork: {e:?}"))? {
        ForkResult::Child => {
            signals::reset_for_exec();
            // Root sets the tag; the account the leader becomes cannot clear it.
            // It is set while the inherited instance lock is still held, so a
            // replacement bdm's sweep by tag cannot run between the two and
            // miss this session; a leader that cannot take it does not start.
            if let Err(e) = process::set_login_tag(SESSION_TAG) {
                child_failed(&format!("login-session tag: {e:?}"), 126);
            }
            for fd in 3..1024u64.max(seat_fd + 1) {
                let _ = libbreenix::io::close(Fd::from_raw(fd));
            }
            if process::setsid().is_err() {
                child_failed("setsid", 126);
            }
            if !super::core_limit::restore() {
                child_failed("setrlimit RLIMIT_CORE", 126);
            }
            if let Err(why) = login::take_identity(account) {
                child_failed(&why, 126);
            }
            // SAFETY: umask takes and returns a plain mask.
            unsafe { libbreenix::syscall::raw::syscall1(libbreenix::syscall::nr::UMASK, u64::from(umask)) };
            // As login does it: a home that is not there is one line, and the session runs in `/`.
            if let Err(why) = login::enter_home("login", account, OsStr::new(&account.home)) {
                child_failed(&why, 126);
            }
            if let Err(why) = session_output(&log) {
                child_failed(&why, 126);
            }
            let _ = process::execve(LEADER, argv.as_ptr(), envp.as_ptr());
            child_failed("exec /usr/bin/bsession failed", 127)
        }
        ForkResult::Parent(pid) => {
            let pid = pid.raw();
            signals::leader_started(pid);
            Ok(pid)
        }
    }
}

/// In the leader, as the account: `/dev/null` on standard input, and `log` (made
/// as the account, mode 0600, not through a symbolic link) on standard output and
/// error, so the session's output stays out of bdm's own log.
fn session_output(log: &str) -> Result<(), String> {
    let null = std::fs::OpenOptions::new().read(true).open("/dev/null").map_err(|e| format!("/dev/null: {e}"))?;
    let out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600)
        .custom_flags(libbreenix::fs::O_NOFOLLOW as i32).open(log).map_err(|e| format!("{log}: {e}"))?;
    let (null, out) = (Fd::from_raw(null.into_raw_fd() as u64), Fd::from_raw(out.into_raw_fd() as u64));
    for (from, to) in [(null, Fd::STDIN), (out, Fd::STDOUT), (out, Fd::STDERR)] {
        libbreenix::io::dup2(from, to).map_err(|e| format!("dup2: {e:?}"))?;
    }
    let _ = (libbreenix::io::close(null), libbreenix::io::close(out));
    Ok(())
}

fn child_failed(why: &str, code: i32) -> ! {
    eprintln!("[bdm] session leader: {why}");
    process::exit(code)
}

/// Reap children until the leader exits; return its wait status. Processes of the
/// session handed to bdm as orphans are reaped on the way.
fn wait_for(leader: u64) -> i32 {
    loop {
        let mut status = 0;
        match process::waitpid(-1, &mut status, 0) {
            Ok(pid) if pid.raw() == leader => return status,
            Ok(_) | Err(Error::Os(Errno::EINTR)) => continue,
            Err(e) => {
                println!("[bdm] wait for the session leader: {e:?}");
                return -1;
            }
        }
    }
}

/// The process table, from `/proc/<pid>/stat`.
fn table() -> Vec<(u64, u64)> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries.flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())))
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("stat")).ok())
        .filter_map(|line| sweep::parse_stat(&line))
        .collect()
}

/// Send `sig` to the session's processes: each holder of the session's tag, in
/// one call that also reaches a process forked while it runs, and each of bdm's
/// descendants as one look at the table finds them, which covers a leader that
/// could not take the tag. Return the descendants' IDs.
fn signal_session(sig: i32) -> Vec<u64> {
    let _ = process::kill_login_tag(SESSION_TAG, sig);
    let members = sweep::descendants(&table(), u64::from(std::process::id()));
    for &pid in &members {
        pids::kill(pid, sig);
    }
    members
}

/// Whether any process still holds the session's tag, a zombie not yet reaped
/// among them.
fn tag_held() -> bool {
    process::kill_login_tag(SESSION_TAG, 0).is_ok()
}

/// Reap what has exited, until the clock passes `end`; whether bdm has no child
/// left. bdm is the session's subreaper, so with no child of bdm's left no process
/// of the session is left.
fn reaped_all(end: u64) -> bool {
    loop {
        let mut status = 0;
        match process::waitpid(-1, &mut status, process::WNOHANG) {
            Ok(pid) if pid.raw() == 0 => return false,
            Ok(_) | Err(Error::Os(Errno::EINTR)) if now_ms() < end => continue,
            Ok(_) | Err(Error::Os(Errno::EINTR)) => return false,
            Err(_) => return true,
        }
    }
}

/// Whether the session has ended: bdm has no child left and no process holds
/// the session's tag.
fn ended(end: u64) -> bool {
    reaped_all(end) && !tag_held()
}

fn now_ms() -> u64 {
    libbreenix::time::now_monotonic().map_or(0, |t| (t.as_nanos() / 1_000_000) as u64)
}

/// End what is left of the session: SIGTERM, up to `GRACE_MS` for it to exit, then
/// SIGKILL to the session's tag and to what each fresh look at the table finds,
/// for up to `GRACE_MS` more. Each wait is bounded by the clock alone, so no
/// process of the session can hold bdm here. The tag's SIGKILL reaches each
/// holder, including one forked while it runs, so a chain of processes that each
/// fork and exit faster than one look at the table cannot outlast it. What is
/// left keeps no right to the seat, which went back to `greeter` first, and bdm
/// names it.
pub(super) fn end_processes() {
    let end = now_ms() + GRACE_MS;
    if ended(end) {
        return;
    }
    signal_session(signal::SIGTERM);
    while now_ms() < end {
        if ended(end) {
            return;
        }
        let _ = libbreenix::time::sleep_ms(ROUND_MS);
    }
    let end = now_ms() + GRACE_MS;
    let mut killed = 0;
    loop {
        let found = signal_session(signal::SIGKILL);
        killed += found.len();
        if ended(end) {
            println!("[bdm] session processes outlived SIGTERM; SIGKILL to the session tag and {killed} SIGKILLs ended them");
            return;
        }
        if now_ms() >= end {
            let named: Vec<String> = found.iter().take(16).map(u64::to_string).collect();
            println!("[bdm] session processes remain after {GRACE_MS} ms of SIGKILL: {}", named.join(" "));
            return;
        }
        let _ = libbreenix::time::sleep_ms(ROUND_MS);
    }
}

/// At bdm's start, after the seat went back to `greeter`: end the processes of a
/// session an earlier bdm started and did not end (it crashed or was killed).
/// They are no longer bdm's children, so only the tag finds them: SIGTERM, up to
/// `GRACE_MS`, then SIGKILL, waiting up to `GRACE_MS` for their parents to reap
/// them.
pub fn end_stale() {
    if process::kill_login_tag(SESSION_TAG, signal::SIGTERM).is_err() {
        return;
    }
    println!("[bdm] ending an earlier session's processes");
    let end = now_ms() + GRACE_MS;
    while tag_held() && now_ms() < end {
        let _ = libbreenix::time::sleep_ms(ROUND_MS);
    }
    let end = now_ms() + GRACE_MS;
    while process::kill_login_tag(SESSION_TAG, signal::SIGKILL).is_ok() && now_ms() < end {
        let _ = libbreenix::time::sleep_ms(ROUND_MS);
    }
    if tag_held() {
        println!("[bdm] an earlier session's processes remain after {GRACE_MS} ms of SIGKILL");
    }
}
