//! bdm, the desktop's display manager (`docs/users/login.md`, "Desktop logins").
//!
//! The one root process of a desktop: it holds `/dev/seat0`, gives it to `greeter`
//! while nobody is logged in and to an account while that account's session runs,
//! starts the session's leader (bsession) as the account, writes the login
//! records, and ends the session's processes when the leader exits. It draws
//! no pixels and parses only the account files, login.defs, the test switch, and
//! the login screen's requests.
//!
//! While nobody is logged in, bdm runs the login screen (`bdm/greeter.rs`): bwm and
//! bgreet as `greeter`. bgreet sends what the person typed over a socket, and bdm
//! checks it as root (`bdm/auth.rs`); when a login succeeds the login screen ends and
//! the account's session starts. When the session ends, the login screen returns.
//! init starts bdm as the desktop's one service (`init desktop`).
#[path = "bdm/accounts.rs"]
mod accounts;
#[path = "bdm/auth.rs"]
mod auth;
#[path = "bdm/environment.rs"]
mod environment;
#[path = "bdm/greeter.rs"]
mod greeter;
#[path = "bdm/pids.rs"]
mod pids;
#[path = "bdm/records.rs"]
mod records;
#[path = "bdm/seat.rs"]
mod seat;
#[path = "bdm/session.rs"]
mod session;
#[path = "bdm/sweep.rs"]
mod sweep;
#[path = "bdm/test_login.rs"]
mod test_login;
#[path = "bgreet/protocol.rs"]
mod protocol;
#[path = "bgreet/bdm_side.rs"]
mod bdm_side;
mod new_password;

use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// The switch file.
const SWITCH: &str = "/run/breenix/test-login";
/// The test image's record of its fixture accounts (`scripts/install-layout.sh`).
const FIXTURES: &str = "/etc/breenix/test-fixtures";

const USAGE: &str = "Usage: bdm\n\
Run the desktop's display manager. init starts it; it takes no operands.\n\
\n\
  --help     display this help and exit\n\
  --version  output version information and exit\n";

unsafe extern "C" {
    fn geteuid() -> u32;
}

/// bdm's signals: SIGTERM ends the session (through its leader) and then bdm.
mod signals {
    use libbreenix::signal::{self, Sigaction};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static STOP: AtomicBool = AtomicBool::new(false);
    static LEADER: AtomicU64 = AtomicU64::new(0);

    extern "C" fn on_term(_: i32) {
        STOP.store(true, Ordering::SeqCst);
        let leader = LEADER.load(Ordering::SeqCst);
        if leader > 0 {
            super::pids::kill(leader, signal::SIGTERM);
        }
    }

    pub fn install() -> Result<(), String> {
        signal::sigaction(signal::SIGTERM, Some(&Sigaction::new(on_term)), None)
            .map_err(|e| format!("sigaction {}: {e:?}", signal::SIGTERM))
    }

    /// In the leader, before it execs: the default disposition and no blocked signal.
    pub fn reset_for_exec() {
        let _ = signal::sigaction(signal::SIGTERM, Some(&Sigaction::default_action()), None);
        let _ = signal::sigprocmask(signal::SIG_SETMASK, Some(&0), None);
    }

    /// The leader runs. A SIGTERM that arrived before its pid was known reaches it now.
    pub fn leader_started(pid: u64) {
        LEADER.store(pid, Ordering::SeqCst);
        if STOP.load(Ordering::SeqCst) {
            super::pids::kill(pid, signal::SIGTERM);
        }
    }

    pub fn leader_ended() {
        LEADER.store(0, Ordering::SeqCst);
    }

    pub fn stopping() -> bool {
        STOP.load(Ordering::SeqCst)
    }
}

/// The core-file size limit. bdm and the login screen hold passwords, so neither may
/// leave a core file: bdm lowers its own soft limit to 0 and the greeter's processes
/// run with both limits at 0. A session's leader gets bdm's original limit back.
pub mod core_limit {
    use std::sync::OnceLock;

    unsafe extern "C" {
        fn getrlimit(resource: i32, limit: *mut [u64; 2]) -> i32;
        fn setrlimit(resource: i32, limit: *const [u64; 2]) -> i32;
    }

    const RLIMIT_CORE: i32 = 4;
    static SAVED: OnceLock<[u64; 2]> = OnceLock::new();

    fn set(limit: [u64; 2]) -> bool {
        // SAFETY: `limit` is a valid rlimit for the call's duration.
        unsafe { setrlimit(RLIMIT_CORE, &limit) == 0 }
    }

    /// Save bdm's limit and lower its soft limit to 0.
    pub fn lower_own() -> Result<(), String> {
        let mut limit = [0u64; 2];
        // SAFETY: `limit` is writable for the call's duration.
        if unsafe { getrlimit(RLIMIT_CORE, &mut limit) } != 0 {
            return Err("getrlimit RLIMIT_CORE failed".into());
        }
        let _ = SAVED.set(limit);
        if !set([0, limit[1]]) {
            return Err("setrlimit RLIMIT_CORE failed".into());
        }
        Ok(())
    }

    /// In a greeter process before it execs: no core file, and no raising the limit.
    pub fn none() -> bool {
        set([0, 0])
    }

    /// In a session's leader before it execs: bdm's original limit.
    pub fn restore() -> bool {
        SAVED.get().is_none_or(|limit| set(*limit))
    }
}

/// The kernel's suite latch: STATE answers 1 in a suite boot and ENOSYS otherwise
/// (`kernel/src/test_control.rs`). Any answer but 1 counts as no suite boot, so a
/// change to the kernel's errors cannot open the switch.
fn suite_boot() -> bool {
    // SAFETY: a null argument of length 0; STATE reads and writes no memory.
    let ret = unsafe { libbreenix::test_control::raw_call(libbreenix::gpu::abi::test_control::STATE, core::ptr::null_mut(), 0) };
    ret == 1
}

/// What `fstat` says about `file`, after checking it is the file `lstat` found at
/// `path` (so a symbolic link, or a file replaced in between, is not followed).
fn facts(path: &str, file: &std::fs::File) -> Result<test_login::Facts, &'static str> {
    let named = std::fs::symlink_metadata(path).map_err(|_| "it vanished while read")?;
    let open = file.metadata().map_err(|_| "fstat failed")?;
    if named.dev() != open.dev() || named.ino() != open.ino() {
        return Err("it changed while read");
    }
    Ok(test_login::Facts {
        regular: named.file_type().is_file(),
        uid: open.uid(),
        gid: open.gid(),
        mode: open.mode() & 0o7777,
        links: open.nlink(),
    })
}

/// Read at most `limit` bytes of `path`, with its facts.
fn read_bounded(path: &str, limit: usize) -> Result<(test_login::Facts, Vec<u8>), &'static str> {
    let file = std::fs::File::open(path).map_err(|_| "it cannot be opened")?;
    let facts = facts(path, &file)?;
    if !facts.regular {
        return Ok((facts, Vec::new()));
    }
    let mut contents = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut contents).map_err(|_| "it cannot be read")?;
    Ok((facts, contents))
}

/// The account the switch names, or no answer when there is no switch file.
fn test_switch() -> Option<Result<String, &'static str>> {
    match std::fs::symlink_metadata(SWITCH) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        _ => (),
    }
    Some((|| {
        let latch = suite_boot();
        let (switch, contents) = read_bounded(SWITCH, 33)?;
        const FIXTURES_MAX: usize = 64 * 1024;
        let (list, fixtures) = read_bounded(FIXTURES, FIXTURES_MAX).map_err(|_| "the fixture record cannot be read")?;
        if fixtures.len() > FIXTURES_MAX {
            return Err("the fixture record is longer than 64 KiB");
        }
        test_login::decide(latch, &switch, &contents, &list, &fixtures)
    })())
}

/// The lock one running bdm holds for its lifetime (flock(2) LOCK_EX on
/// `/run/bdm.lock`). The descriptor closes on exec, and the session leader
/// closes it before its exec, so only bdm holds it.
fn instance_lock() -> Result<std::fs::File, String> {
    use std::os::fd::AsRawFd;
    const LOCK_EX: u64 = 2;
    const LOCK_NB: u64 = 4;
    const EWOULDBLOCK: i64 = 11;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open("/run/bdm.lock")
        .map_err(|e| format!("/run/bdm.lock: {e}"))?;
    // SAFETY: flock takes a descriptor this function owns and flag bits.
    let ret = unsafe {
        libbreenix::syscall::raw::syscall2(libbreenix::syscall::nr::FLOCK, file.as_raw_fd() as u64, LOCK_EX | LOCK_NB)
    } as i64;
    match ret {
        0 => Ok(file),
        r if r == -EWOULDBLOCK => Err("another bdm is running".into()),
        r => Err(format!("/run/bdm.lock: flock failed with errno {}", -r)),
    }
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.first().map(|a| a.as_encoded_bytes()) {
        None => (),
        Some(b"--help") if args.len() == 1 => {
            print!("{USAGE}");
            return;
        }
        Some(b"--version") if args.len() == 1 => {
            println!("bdm (Breenix) {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some(_) => {
            eprint!("bdm: unexpected operand\n{USAGE}");
            std::process::exit(2);
        }
    }
    // SAFETY: geteuid has no preconditions.
    if unsafe { geteuid() } != 0 {
        eprintln!("bdm: must be run as root");
        std::process::exit(1);
    }
    let fail = |why: String| -> ! {
        println!("[bdm] {why}");
        std::process::exit(1)
    };
    // One bdm runs at a time: a second stops here, before it takes the seat
    // or ends an earlier session's processes by their tag.
    let _instance = instance_lock().unwrap_or_else(|e| fail(e));
    // A bdm started from inside a session inherited that session's tag; it
    // is not one of the processes it ends.
    libbreenix::process::set_login_tag(0).unwrap_or_else(|e| fail(format!("login-session tag: {e:?}")));
    signals::install().unwrap_or_else(|e| fail(e));
    core_limit::lower_own().unwrap_or_else(|e| fail(e));
    libbreenix::process::set_child_subreaper(true).unwrap_or_else(|e| fail(format!("child subreaper: {e:?}")));
    let greeter = bu_accounts::Database::read_for_login(Path::new("/"))
        .and_then(|db| db.account("greeter").ok_or_else(|| "no greeter account".into()))
        .unwrap_or_else(|e| fail(e));
    let seat = seat::Seat::open().unwrap_or_else(|e| fail(e));
    // Whatever an earlier bdm's session still held is revoked here.
    seat.assign("greeter", greeter.uid, greeter.gid).unwrap_or_else(|e| fail(e));
    // Then whatever of that session still runs ends.
    session::end_stale();
    if let Err(why) = seat::clear(seat::BWM_DIR) {
        println!("[bdm] {why}");
    }
    seat::collect_stale();
    match test_switch() {
        None => (),
        Some(Err(why)) => println!("[bdm] test-login ignored: {why}"),
        Some(Ok(name)) => {
            println!("[bdm] test login {name}");
            session::run(&seat, &greeter, &name, "test-switch");
        }
    }
    while !signals::stopping() {
        match greeter::run(&seat, &greeter) {
            greeter::Outcome::Session { name, cmd } => session::run(&seat, &greeter, &name, cmd),
            greeter::Outcome::Stopped => break,
            greeter::Outcome::Failed(why) => fail(why),
        }
    }
    println!("[bdm] stopped");
}
