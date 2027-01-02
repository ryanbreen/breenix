//! init's service supervisor (`libbreenix::services` defines the table and
//! the restart policy).
//!
//! The supervisor sleeps until a child ends, a request or a service's output comes,
//! or a time it has set is reached (`next_pass`, `init_wake`).
//!
//! Each pass starts the services whose needs hold, in table order, so a
//! service that waits (sshd on the random pool) does not hold up the ones after
//! it. It reaps init's children, restarts services by policy with backoff, reports
//! crash loops, stops services on request (SIGTERM, then SIGKILL after the
//! stop timeout), and publishes the state in `/run/breenix/services`.
//!
//! A process that lost its parent becomes init's child. Until init reaps one that has ended, it counts
//! toward its user's limit of processes. So init reaps many at once before it writes anything,
//! does so between two passes too, and logs nothing about those that are no service. After each
//! `PORTION` it makes a whole pass, so that a stream of them holds up no service and no request.
//!
//! Each service has a session of its own. When its main process ends and the service is
//! to start again, or was stopped, init ends the processes that are left in the session
//! first, in the same way: they can hold the port that the next one needs. It looks at the
//! session again until it is empty, also when it cannot be read or a process does not end.
//!
//! `svc` asks for changes on `/run/breenix/svc.sock`, one line per
//! connection (`start NAME`, `stop NAME`, `restart NAME`, `reload NAME`, `enable NAME`,
//! `disable NAME`, `reload`), and gets one line back (`ok ...` or `error ...`), after which
//! others can have notes. The caller is identified by SO_PEERCRED: root may do anything; another account may start, stop,
//! restart, and reload the services that run as that account.
//!
//! What a service should be, and what runs, are two things. The first is the definition in the last
//! table that was read whole, and each start and the checks before it use that. The second is the
//! definition that the running process was started with: how it reloads and stops.
//!
//! What cannot be read or written ends nothing that runs. A table that cannot be read whole is an
//! error of the request that needed it. The control socket and the published state are tried again
//! until they are there, and the answers say so. Every request gets one answer, as soon as it is
//! known that it waits for more than time, and only a few can wait for theirs.
//!
//! The units of systemd's files run beside the table's services, which are units too (`init_units.rs`).
//!
//! There is always a way to sign in. While no getty, sshd, or bdm runs or is about to, whatever the
//! reason, init has a login of its own on the console (`keep_a_login`).

use std::ffi::CString;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

use libbreenix::process::{self, ForkResult};
use libbreenix::types::{Fd, OwnedFd, Pid};
use libbreenix::services::{self, AfterExit, Need, Service, Status, OVERTAKEN};
use libbreenix::signal;

use super::init_wake::Wake;

#[path = "init_unit_child.rs"]
mod child;
#[path = "init_unit_folder.rs"]
mod folder;
#[path = "init_unit_view.rs"]
mod view;
#[path = "init_units.rs"]
mod units;

/// The desktop's one service: bdm, the display manager, which runs the login screen
/// (bwm and bgreet as `greeter`) and each session. Its output carries bwm's receipts.
const DESKTOP: &str = "bdm";
use libbreenix::service_logs::{Log, Lines};
use libbreenix::ssh::account::{self, Account, Credentials};

extern "C" {
    fn setgroups(count: usize, groups: *const u32) -> i32;
    fn getgroups(count: i32, groups: *mut u32) -> i32;
    fn setgid(gid: u32) -> i32;
    fn setuid(uid: u32) -> i32;
    fn getuid() -> u32;
    fn geteuid() -> u32;
    fn getgid() -> u32;
    fn getegid() -> u32;
    fn getsockopt(fd: i32, level: i32, name: i32, value: *mut u8, length: *mut u32) -> i32;
    fn ioctl(fd: i32, request: u64, arg: u64) -> i32;
}

const SOL_SOCKET: i32 = 1;
const EBUSY: i64 = -16;
const SO_PEERCRED: i32 = 17;
const GRND_NONBLOCK: u64 = 1;
const FITHAW: u64 = 0xc004_5878;
/// The least time between two passes, so that a service which writes line by line
/// has its log written in batches, and how soon a pass follows one that left
/// something no event will tell of.
const TICK_MS: u64 = 50;
/// So many ended children are reaped before init looks at its services and requests again.
const PORTION: usize = 64;
/// A control connection that sends no whole request line in this time is closed.
const REQUEST_MS: u64 = 2_000;
/// So many requests of users can wait at once, for their line or for their answer, and as many of root.
/// The next one is told that init is busy.
const REQUESTS: usize = 48;
/// So many descriptors stay free for init's own files and pipes when it takes a request.
const SPARE_DESCRIPTORS: usize = 16;
/// How long until init tries again to make its socket or to publish a state that it could not write.
const STATE_RETRY_MS: u64 = 1_000;
/// The note after the first line of an answer, when the published state is not the true one.
const UNRECORDED: &str = "done, but not recorded: ";
/// What SIGKILL has not ended in this time is taken to be stuck in the kernel.
const KILL_WAIT_MS: u64 = 10_000;
/// The longest pause between two looks at the session of a service that does not end.
const SESSION_PAUSE_MS: u64 = 10_000;
/// `/proc/net/pnp` is read at most this often while a service waits for the network.
const NETWORK_POLL_MS: u64 = 250;

/// Which of the table's services this init supervises.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The whole table (the default x86 init).
    All,
    /// Services without login terminals (the ARM64 desktop boot).
    Daemons,
    /// The graphical session, using the production service policy.
    Desktop,
    /// Only the login terminals (`init console`).
    Logins,
}

/// The process's own credentials, through the C library's system calls.
struct System;

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(-1)
}

impl Credentials for System {
    fn set_groups(&mut self, groups: &[u32]) -> Result<(), i32> {
        if unsafe { setgroups(groups.len(), groups.as_ptr()) } == 0 { Ok(()) } else { Err(errno()) }
    }
    fn set_gid(&mut self, gid: u32) -> Result<(), i32> {
        if unsafe { setgid(gid) } == 0 { Ok(()) } else { Err(errno()) }
    }
    fn set_uid(&mut self, uid: u32) -> Result<(), i32> {
        if unsafe { setuid(uid) } == 0 { Ok(()) } else { Err(errno()) }
    }
    fn ids(&self) -> (u32, u32, u32, u32) {
        unsafe { (getuid(), geteuid(), getgid(), getegid()) }
    }
    fn groups(&self) -> Vec<u32> {
        let mut groups = vec![0u32; 64];
        let count = unsafe { getgroups(groups.len() as i32, groups.as_mut_ptr()) };
        groups.truncate(count.max(0) as usize);
        groups
    }
}

fn now_ms() -> u64 {
    libbreenix::time::now_monotonic().map(|t| (t.as_nanos() / 1_000_000) as u64).unwrap_or(0)
}

/// Whether the kernel's random pool is ready: a non-blocking getrandom succeeds.
fn entropy_ready() -> bool {
    use libbreenix::syscall::{nr, raw};
    let mut byte = [0u8; 1];
    let ret = unsafe { raw::syscall3(nr::GETRANDOM, byte.as_mut_ptr() as u64, 1, GRND_NONBLOCK) } as i64;
    ret == 1
}

fn network_up() -> bool {
    std::fs::read_to_string("/proc/net/pnp").map(|text| services::network_configured(&text)).unwrap_or(false)
}

/// For a getty service, the terminal it serves; an inner value without a name is the console.
fn login_terminal(service: &Service) -> Option<Option<&str>> {
    let line = || service.command[1..].iter().map(String::as_str).find(|word| !word.starts_with('-'));
    service.command[0].ends_with("/getty").then(|| line().filter(|&line| line != "tty1"))
}

/// init's own login. It leaves on the screen what init has said about it.
fn own_login() -> Service {
    Service { name: OWN_LOGIN.into(), command: vec!["/bin/getty".into(), "--noclear".into()], ..console_login() }
}

/// Whether somebody is signed in, or is typing a password for login(1), at the getty that began as process `pid`: it has
/// become login(1) then, or the shell that sulogin(8) starts. What cannot be told counts as somebody.
fn signed_in(pid: i32) -> bool {
    !std::fs::read(format!("/proc/{pid}/comm")).is_ok_and(|name| [&b"getty"[..], b"sulogin"].contains(&name.trim_ascii()))
}

/// What a getty has sulogin(8) for: it asks for root's password and nothing else, so that root gets in whatever the
/// rules of pam.d(5) say.
const SULOGIN: &str = "--login-program=/sbin/sulogin";

fn asks_root(service: &Service) -> bool {
    login_terminal(service).is_some() && service.command.iter().any(|word| word == SULOGIN)
}

/// Whether root has a password that can be typed, and whether the field for it is empty. An image's root is locked,
/// which is neither.
fn root_password() -> (bool, bool) {
    bu_login::session::inspect(Path::new("/"), "root").map_or((false, false), |root| (root.entry.password_usable(), root.entry.empty()))
}

/// Whether sulogin(8) is to ask for root. It takes Enter for an empty password, which is right in rescue mode only.
fn root_can_sign_in(rescue: bool) -> bool {
    let (set, empty) = root_password();
    set || rescue && empty
}

/// What runs when `service` starts now: a getty that asks for root's password has login(1) instead while root has none
/// to ask for. That lets the other accounts in, and refuses an empty password.
fn as_it_starts(service: &Service, rescue: bool) -> Service {
    let mut service = service.clone();
    if asks_root(&service) && !root_can_sign_in(rescue) { service.command.retain(|word| word != SULOGIN && word != "--skip-login"); }
    service
}

/// The services of a table at which people sign in, but not in this mode.
fn elsewhere(scope: Scope, table: &[Service]) -> String {
    let names: Vec<&str> = table.iter().filter(|s| services::signs_in(s) && !in_scope(scope, s)).map(|s| s.name.as_str()).collect();
    if names.is_empty() { String::new() } else { format!("not in this mode: {}", names.join(", ")) }
}

/// The login on the console when no table tells of one.
fn console_login() -> Service {
    Service {
        name: "getty-console".into(),
        command: vec!["/bin/getty".into()],
        user: "root".into(),
        restart: services::Restart::Always,
        needs: Vec::new(),
        stop_timeout_ms: services::DEFAULT_STOP_TIMEOUT_MS,
        give_up: None,
        reload: None,
        enabled: true,
    }
}

/// The one login of rescue mode: init's own if it is there, or else the table's for the console, but whatever it waits
/// for is not there. It asks for root's password. Where root has none it is the login that it was, for the other accounts.
fn rescue_login(own: bool, table: Vec<Service>) -> Service {
    let on_console = |service: &Service| login_terminal(service) == Some(None);
    let login = if own { own_login() } else { table.into_iter().find(on_console).unwrap_or_else(console_login) };
    let words = if own { &["/bin/getty", "--noclear", "--skip-login", SULOGIN][..] } else { &["/bin/getty", "--skip-login", SULOGIN] };
    let command = if root_can_sign_in(true) { words.iter().map(|word| word.to_string()).collect() } else { login.command.clone() };
    Service { command, user: "root".into(), needs: Vec::new(), restart: services::Restart::Always, give_up: None, ..login }
}

/// Descriptors that nothing else gets while they are held.
fn spare_descriptors() -> std::io::Result<Vec<std::fs::File>> {
    let first = std::fs::File::open("/dev/null")?;
    (0..SPARE_DESCRIPTORS).map(|_| first.try_clone()).collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Waiting,
    Running,
    Backoff,
    CrashLoop,
    Stopping,
    Stopped,
    Done,
    Failed,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Waiting => "waiting",
            State::Running => "running",
            State::Backoff => "backoff",
            State::CrashLoop => "crash-loop",
            State::Stopping => "stopping",
            State::Stopped => "stopped",
            State::Done => "done",
            State::Failed => "failed",
        }
    }
}

/// Services whose other processes stay when the main one ends, as Debian's units for them have it
/// (`KillMode=process`): somebody's SSH session goes on while sshd restarts, and so does a cron job.
const PROCESSES_STAY: [&str; 2] = ["sshd", "cron"];

/// init's own login on the console. No table can have a service of this name, `services::valid_name`.
const OWN_LOGIN: &str = "console_login";
/// So long a login service may take to start until init helps out with its own.
const LOGIN_WAIT_MS: u64 = 30_000;

/// Whether init ends what is left in the service's session when its main process has ended. getty(8) has a
/// session of its own, whose end the terminal tells of.
fn whole_session(service: &Service) -> bool {
    let program = service.command[0].rsplit('/').next();
    login_terminal(service).is_none() && !program.is_some_and(|name| PROCESSES_STAY.contains(&name))
}

/// The processes of session `id`: what the main process of a service has left. A process that made a session
/// of its own is on its own, and one that has ended and waits for its parent holds nothing.
/// Nobody is left when two looks in a row found nobody and no change: a process can start another one after
/// the list was made and then leave the session, and only the next list has what it started.
fn session_processes(id: i32) -> Result<Vec<i32>, String> {
    if id == 0 { return Ok(Vec::new()); }
    // The name before the last ')' is bytes, which can end in the middle of a character.
    let has_ended = |pid| std::fs::read(&format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit(|&byte| byte == b')').next().is_some_and(|rest| rest.trim_ascii_start().starts_with(b"Z"))
    });
    let (mut dead, mut empty) = (Vec::new(), 0);
    for _ in 0..8 {
        let text = std::fs::read_to_string("/proc/pids").map_err(|e| format!("/proc/pids: {e}"))?;
        let mut left = Vec::new();
        // One that has ended since the list was made can have started another one, which the list lacks.
        let mut again = false;
        for pid in text.split_whitespace().filter_map(|pid| pid.parse().ok()) {
            match process::getsid(pid) {
                Ok(session) if session.raw() as i32 != id || dead.contains(&pid) => {}
                Ok(_) if !has_ended(pid) => left.push(pid),
                Ok(_) => { dead.push(pid); again = true; }
                Err(_) => again = true,
            }
        }
        empty = if again { 0 } else { empty + 1 };
        if !left.is_empty() || empty == 2 { return Ok(left); }
    }
    Err("processes come and go all the time".into())
}

/// Send `signal` to process `pid` if it is in session `id` still, and say whether it went out. The pidfd keeps
/// it from another process that gets the same number. Between the last look at the session and the signal are a
/// few instructions, in which the process can still make a session of its own: no call does both at once.
fn signal_in_session(id: i32, pid: i32, signal: i32) -> bool {
    let Ok(handle) = process::pidfd_open(Pid::from_raw(pid as u64)) else { return false };
    process::getsid(pid).is_ok_and(|session| session.raw() as i32 == id)
        && process::pidfd_send_signal(&handle, signal).is_ok()
}

/// A main process that has ended, while init ends the others of its session.
struct Ended {
    status: i32,
    at_ms: u64,
    /// Who of those in the session at the last look has had the signal of the moment: SIGTERM, or SIGKILL
    /// after the stop timeout.
    told: Vec<i32>,
    /// The next look at the session, and the pause before it, which grows.
    look_ms: u64,
    pause_ms: u64,
    /// The log has said that it takes long.
    said: bool,
}

/// What follows a requested stop.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterStop {
    /// Nobody asked: the main process ended, and the service's policy decides once the others have.
    Policy,
    Stay,
    Start,
    Remove,
}

/// A request whose answer waits for a service to stop or to start.
struct Pending {
    stream: UnixStream,
    started: bool,
    root: bool,
}

struct Entry {
    /// What the service should be. Each start takes it as it is then.
    def: Service,
    /// What the last run was started with.
    ran: Service,
    state: State,
    pid: i32,
    /// The session whose processes end with the main one, or 0.
    session: i32,
    /// Set while others of the session are left.
    ended: Option<Ended>,
    started_ms: u64,
    first_start_ms: u64,
    since_ms: u64,
    next_ms: u64,
    starts: u32,
    quick_failures: u32,
    crash_loop_reported: bool,
    failures: services::FailureHistory,
    last_exit: String,
    /// The main process of the last run, and when that run ended.
    main_pid: i32,
    ended_ms: u64,
    /// SIGKILL is sent at this time; after it, when a stop stops waiting.
    stop_deadline_ms: u64,
    killed: bool,
    /// Shutdown has said that it goes on without this process.
    left_behind: bool,
    after_stop: AfterStop,
    pending: Vec<Pending>,
    log: Option<Log>,
    outputs: Vec<Output>,
}

impl Entry {
    fn new(def: Service, now: u64) -> Self {
        let state = if def.enabled { State::Waiting } else { State::Stopped };
        Entry {
            ran: def.clone(),
            def,
            state,
            pid: 0,
            session: 0,
            ended: None,
            started_ms: 0,
            first_start_ms: 0,
            since_ms: now,
            next_ms: 0,
            starts: 0,
            quick_failures: 0,
            crash_loop_reported: false,
            failures: services::FailureHistory::default(),
            last_exit: String::new(),
            main_pid: 0,
            ended_ms: 0,
            stop_deadline_ms: 0,
            killed: false,
            left_behind: false,
            after_stop: AfterStop::Stay,
            pending: Vec::new(),
            log: None,
            outputs: Vec::new(),
        }
    }

    /// What runs, or else what would.
    fn current(&self) -> &Service {
        if self.state.is_live() { &self.ran } else { &self.def }
    }

    /// Whether people can sign in at this service, or will in a moment. One that ends at once each time lets nobody in.
    fn lets_in(&self, now: u64) -> bool {
        let soon = matches!(self.state, State::Waiting | State::Backoff | State::Stopping) && now < self.since_ms + LOGIN_WAIT_MS;
        services::signs_in(self.current()) && self.quick_failures < services::CRASH_LOOP_FAILURES && (self.state == State::Running || soon)
    }

    /// Still there although SIGKILL has had its time.
    fn survived_kill(&self, now: u64) -> bool {
        self.state == State::Stopping && self.killed && now >= self.stop_deadline_ms
    }

    /// A process of the service: the main one, or when that has ended, one of those it left.
    fn shown_pid(&self) -> i32 {
        if self.pid != 0 { return self.pid; }
        session_processes(self.session).ok().and_then(|left| left.first().copied()).unwrap_or(self.session)
    }

    fn set(&mut self, state: State, now: u64) {
        self.state = state;
        self.since_ms = now;
    }

    /// Tell those who wait for a start or an end, once the new state is published.
    fn answer(&mut self, started: bool, text: &str, answers: &mut Vec<(UnixStream, String)>) {
        let (told, kept): (Vec<_>, _) = self.pending.drain(..).partition(|pending| pending.started == started);
        self.pending = kept;
        answers.extend(told.into_iter().map(|pending| (pending.stream, text.to_string())));
    }
}

/// Where init's routine supervisor notices go (#2282): init's own log,
/// `/var/log/init.log`, each record headed with the supervisor's monotonic
/// clock in milliseconds, and also the console until the console's getty
/// starts. From then on the console carries only what a person there must see:
/// its own session's start and end, a crash loop, and the boot receipts serial
/// gates read. Without a log (an init that does not publish), notices stay on
/// the console.
/// A receipt the boot harnesses read from serial goes to the console's serial
/// line and not its screen (ruling DEV-235): a person at a held console sees
/// only the login prompt and their session. Before /dev/console-serial can be
/// opened (no devfs yet), the receipt goes to the console as before, so serial
/// still carries it.
fn to_serial(text: &str) {
    // Earlier console output reaches serial before the receipt.
    let _ = std::io::stdout().flush();
    match std::fs::OpenOptions::new().write(true).open("/dev/console-serial") {
        Ok(mut serial) => { let _ = serial.write_all(text.as_bytes()); }
        Err(_) => print!("{}", text),
    }
}

struct Notices {
    console_owned: bool,
    log: Option<Log>,
}

impl Notices {
    /// A routine notice: a service started, exited, restarted or stopped.
    fn say(&mut self, text: &str) {
        if !self.console_owned || self.log.is_none() { print!("{}\n", text); }
        self.keep(text);
    }

    fn keep(&mut self, text: &str) {
        if let Some(log) = &mut self.log { log.record(format!("{} {}\n", now_ms(), text).as_bytes()); }
    }

    /// A notice a person at the console must see; also kept in the log.
    fn alert(&mut self, text: &str) {
        print!("{}\n", text);
        self.keep(text);
    }
}

struct Connection {
    stream: UnixStream,
    uid: u32,
    opened_ms: u64,
    line: Vec<u8>,
}

pub struct Supervisor {
    scope: Scope,
    desktop_fallback: bool,
    /// Publish state and serve `svc`: only the system's init (PID 1) does.
    publish: bool,
    entries: Vec<Entry>,
    facts: services::Supervisor,
    /// What the table has to do with it when nobody can sign in.
    absent: String,
    listener: Option<UnixListener>,
    /// The file that is the listener's name, by device and number.
    socket: (u64, u64),
    connections: Vec<Connection>,
    /// What goes to those who asked, after the next state.
    answers: Vec<(UnixStream, String)>,
    network_checked_ms: u64,
    changed: bool,
    /// The published state is not the true one: when to write it again, and why it could not be written.
    unrecorded: Option<(u64, String)>,
    /// The last pass changed something, on which another service may wait.
    moved: bool,
    /// When the last pass looked at the clock.
    looked_ms: u64,
    boot_id: String,
    shutdown_nonce_ready: bool,
    names: Option<super::init_resolv::Names>,
    notices: Notices,
    sweep_pending: bool,
    /// The last look for ended children took a whole portion, so more can have ended.
    more_ended: bool,
    level: u8,
    shutdown_record: bool,
    shutdown: Option<(u64, u8, u64)>,
    shutdown_restart: Vec<String>,
    /// The units of unit files. Only the system's init has them.
    units: Option<Box<units::Units>>,
    /// The children that ended and are no service's, with their status, for `units`.
    unit_ends: Vec<(i32, i32)>,
}

fn exit_text(status: i32) -> String {
    if process::wifsignaled(status) {
        format!("signal:{}", process::wtermsig(status))
    } else {
        format!("code:{}", process::wexitstatus(status))
    }
}

/// Detach configured shares while their independently spawned servers still run.
fn unmount_sequence_shares() -> Result<(), String> {
    let table = match std::fs::read_to_string("/etc/shares") {
        Ok(table) => table,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read /etc/shares: {e}")),
    };
    let (shares, errors) = smbfs::shares::parse_shares(&table);
    if !errors.is_empty() {
        return Err(errors.iter().map(|e| format!("/etc/shares line {}: {}", e.line, e.message))
            .collect::<Vec<_>>().join("; "));
    }
    let mounted = |text: &str| -> Vec<String> {
        text.lines().filter_map(|line| {
            let mut fields = line.split_whitespace();
            fields.next()?;
            let directory = fields.next()?;
            if fields.next()? != "ufs" { return None; }
            // kernel/src/fs/ufs/mounts_line.rs escapes these four bytes.
            let directory = directory.replace("\\040", " ").replace("\\011", "\t")
                .replace("\\012", "\n").replace("\\134", "\\");
            shares.iter().any(|s| s.directory == directory).then_some(directory)
        }).collect()
    };
    // A mount's source has any bytes that mount(2) was given.
    let mounts = std::fs::read("/proc/mounts").map_err(|e| format!("read /proc/mounts: {e}"))?;
    let mut targets = mounted(&String::from_utf8_lossy(&mounts));
    // Nested shares must detach before their parents.
    targets.sort_by_key(|path| core::cmp::Reverse(path.len()));
    targets.dedup();
    let mut errors = Vec::new();
    for target in targets {
        // A stalled runner can leave orphaned open files. MNT_FORCE invalidates their
        // handles before the global sweep, without killing the live share server.
        let detached = libbreenix::fs::umount2(&target, 0).or_else(|e| match e {
            libbreenix::error::Error::Os(libbreenix::Errno::EBUSY) => {
                libbreenix::fs::umount2(&target, libbreenix::fs::MNT_FORCE)
            }
            e => Err(e),
        });
        if let Err(e) = detached {
            errors.push(format!("umount {target}: {e}"));
        }
    }
    let mounts = std::fs::read("/proc/mounts").map_err(|e| format!("read back /proc/mounts: {e}"))?;
    let remaining = mounted(&String::from_utf8_lossy(&mounts));
    print!("[init] sequence shares readback pid={} configured={} mounted={}\n",
        std::process::id(), shares.len(), remaining.len());
    for target in remaining {
        errors.push(format!("mount {target} remains"));
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
}

fn sequence_processes() -> String {
    match std::fs::read_to_string("/proc/pids") {
        Ok(text) => text.split_whitespace().filter(|pid| *pid != "1").collect::<Vec<_>>().join(","),
        Err(e) => format!("inventory unavailable: {e}"),
    }
}

/// The processes besides init, by name and number, for a line that says what a shutdown left.
fn remaining_processes() -> String {
    let pids = sequence_processes();
    let named = |pid: &str| match std::fs::read(format!("/proc/{pid}/comm")) {
        Ok(name) => format!("{} process {pid}", String::from_utf8_lossy(&name).trim_end()),
        Err(_) => format!("process {pid}"),
    };
    pids.split(',').map(named).collect::<Vec<_>>().join(", ")
}

/// End a freeze (fsfreeze(8)) of the filesystems with the logs. A shutdown does this
/// when no process is left that could begin another. One that is not frozen refuses.
fn thaw_logs() {
    for directory in ["/", "/var/log"] {
        if let Ok(directory) = std::fs::File::open(directory) {
            // SAFETY: the request takes no memory, and `directory` is open.
            unsafe { ioctl(directory.as_raw_fd(), FITHAW, 0) };
        }
    }
}

fn in_scope(scope: Scope, service: &Service) -> bool {
    match scope {
        Scope::All => service.name != DESKTOP,
        Scope::Daemons => login_terminal(service).is_none() && service.name != DESKTOP,
        Scope::Desktop => services::desktop_service(service, std::process::id() == 1),
        Scope::Logins => login_terminal(service).is_some(),
    }
}

fn desktop_log_receipt(line: &[u8]) -> bool {
    line.starts_with(b"[bwm] Breenix Window Manager starting")
        || line.starts_with(b"[bwm] compositor claim:")
        || line.starts_with(b"[bwm] first frame read back:")
        || line.starts_with(b"[bwm] desktop fills the scanout:")
        || line.starts_with(b"[bwm] composited client frame")
        || line.starts_with(b"[bwm] Discovered window")
        || line.starts_with(b"[bwm] ERROR:")
        || line.starts_with(b"[bwm] terminal prompt read back:")
        || line.starts_with(b"[bwm] terminal prompt check FAILED:")
        || line.starts_with(b"[bwm] client frame check FAILED:")
        || line.starts_with(b"[bwm] first frame check FAILED:")
        || line.starts_with(b"[bwm] desktop fill check FAILED:")
        || line.starts_with(b"[bwm] GPU frame failed:")
        || line.starts_with(b"[bwm] compositor acknowledgment failed:")
        || line.starts_with(b"[bwm] display held by another process:")
        || line.starts_with(b"[bwm] display back:")
        || line.starts_with(b"VALUE bwm-check-us ")
}

/// reboot(2). It returns only a refusal, as a negative errno.
fn reboot(command: u64) -> i64 {
    #[cfg(target_arch = "x86_64")]
    let number = 169;
    #[cfg(target_arch = "aarch64")]
    let number = 142;
    // SAFETY: the call takes numbers only.
    unsafe { libbreenix::syscall::raw::syscall3(number, 0xfee1dead, 672274793, command) as i64 }
}

impl Supervisor {
    pub fn running(&self, name: &str) -> bool {
        self.entries.iter().any(|e| e.def.name == name && e.state == State::Running)
    }

    pub fn service_state(&self, name: &str) -> Option<&str> {
        self.entries.iter().find(|e| e.def.name == name).map(|e| e.state.name())
    }

    /// Read the table and, for the system's init, open `/run/breenix` and the control socket.
    pub fn load(scope: Scope, publish: bool) -> Self {
        let now = now_ms();
        let table = services::load(Path::new("/"));
        let absent = table.as_ref().map_or_else(|why| format!("no table: {why}"), |(table, _)| elsewhere(scope, table));
        let (mut definitions, problems) = table.unwrap_or_else(|why| (Vec::new(), vec![why]));
        for problem in &problems {
            print!("[init] service table: {}\n", problem);
        }
        // Who runs a desktop inside another system wants it now, whatever starts with the system.
        if !publish { definitions.iter_mut().for_each(|service| service.enabled = true); }
        // Without its display manager, the desktop's screen would stay empty.
        let desktop_fallback = scope == Scope::Desktop && definitions.iter().any(|s| s.name == DESKTOP && !s.enabled);
        let entries: Vec<Entry> =
            definitions.into_iter().filter(|s| in_scope(scope, s)).map(|s| Entry::new(s, now)).collect();
        print!("[init] supervising {} services from {}\n", entries.len(), services::TABLE);
        let mut supervisor = Supervisor {
            scope,
            desktop_fallback,
            publish,
            entries,
            facts: services::Supervisor { pid: std::process::id(), began_ms: now, entropy_ms: 0, network_ms: 0 },
            absent,
            listener: None,
            socket: (0, 0),
            connections: Vec::new(),
            answers: Vec::new(),
            network_checked_ms: 0,
            changed: true,
            unrecorded: None,
            moved: true,
            looked_ms: 0,
            boot_id: String::new(),
            shutdown_nonce_ready: false,
            names: publish.then(super::init_resolv::Names::new),
            notices: Notices { console_owned: false, log: None },
            sweep_pending: false,
            more_ended: false,
            level: if scope == Scope::Desktop { b'5' } else { b'3' },
            shutdown_record: true,
            shutdown: None,
            shutdown_restart: Vec::new(),
            units: publish.then(|| Box::new(units::Units::new())),
            unit_ends: Vec::new(),
        };
        if publish {
            if let Err(error) = bu_initctl::records().level(0, supervisor.level) {
                eprintln!("[init] run level accounting: {error}");
            }
            supervisor.boot_id = crate::log_boot_id().to_string();
            supervisor.notices.log = Some(Log::new(Path::new("/var/log"), "init", &supervisor.boot_id)
                .unwrap_or_else(|e| {
                    print!("[init] init: log unavailable; its notices are counted as lost until it is: {}\n", e);
                    Log::deferred(Path::new("/var/log"), "init", &supervisor.boot_id)
                }));
            for problem in &problems { supervisor.notices.keep(&format!("[init] service table: {problem}")); }
            supervisor.publish_state(now);
        }
        supervisor
    }

    /// Keep in init's log what the console showed before there was a supervisor.
    pub fn record(&mut self, lines: &[String]) {
        if let Some(log) = &mut self.notices.log {
            for line in lines { log.record(format!("{} {line}\n", now_ms()).as_bytes()); }
        }
    }

    pub fn run(mut self) -> ! {
        let mut watch = if self.publish { super::init_slept::Watch::start() } else { None };
        let mut wake = Wake::new()
            .map_err(|e| self.notices.alert(&format!("[init] a look every {TICK_MS} ms, for want of a signal: {e}"))).ok();
        loop {
            if let Some(wake) = &mut wake { wake.lower(); }
            self.tick();
            // Each step of a unit's start waits for a pass, and a boot has many.
            if self.units.as_ref().is_some_and(|units| units.is_busy()) { let _ = libbreenix::time::sleep_ms(2); }
            else { self.pause(wake.as_mut()); }
            // A look at the clock alone takes no pass.
            loop {
                let slept = watch.as_mut().and_then(|watch| watch.look());
                if let (Some(slept), Some(units)) = (slept, &mut self.units) { units.slept(slept); }
                let Some(wake) = &mut wake else { break };
                let next = self.next_pass().map(|at| at.saturating_sub(now_ms()));
                if next == Some(0) { break; }
                let clock = watch.as_ref().map(|watch| watch.next_ms());
                if wake.sleep(self.readable(), [next, clock].into_iter().flatten().min()) { break; }
            }
        }
    }

    /// Let the time between two passes go by, and reap each child that ends meanwhile. After a whole
    /// portion the next pass comes at once.
    fn pause(&mut self, wake: Option<&mut Wake>) {
        if self.more_ended { return; }
        let Some(wake) = wake else {
            let _ = libbreenix::time::sleep_ms(TICK_MS);
            return;
        };
        let end = now_ms() + TICK_MS;
        while let Some(left) = end.checked_sub(now_ms()).filter(|&left| left > 0) {
            if wake.sleep(core::iter::empty(), Some(left)) {
                wake.lower();
                // The next pass finds an error here again.
                let _ = self.reap_children(None);
                if self.more_ended { return; }
            }
        }
    }

    /// The descriptors on which a request or a service's output comes.
    fn readable(&self) -> impl Iterator<Item = i32> + '_ {
        let outputs = self.entries.iter().flat_map(|e| &e.outputs).map(|output| output.reader.as_raw_fd());
        self.listener.iter().map(|listener| listener.as_raw_fd())
            .chain(self.names.iter().filter_map(|names| names.descriptor()))
            .chain(self.connections.iter().map(|connection| connection.stream.as_raw_fd()))
            .chain(outputs)
            .chain(self.units.iter().flat_map(|units| units.readable()))
    }

    /// When the next pass has something to do that no event tells of: 0 for a pass at
    /// once, and none when only an event brings work.
    fn next_pass(&self) -> Option<u64> {
        const SOON: Option<u64> = Some(0);
        let unready = (self.publish && !self.shutdown_nonce_ready) || self.sweep_pending || self.moved || self.changed
            || self.more_ended;
        // A log that could not be written is tried again, and its service's output waits for it.
        if unready || self.shutdown.is_some() || self.entries.iter().any(|e| e.log.as_ref().is_some_and(Log::waits)) {
            return SOON;
        }
        let mut next: Option<u64> = None;
        let mut by = |at: u64| next = Some(next.map_or(at, |next| next.min(at)));
        for entry in &self.entries {
            if let Some(ended) = &entry.ended { by(ended.look_ms); }
            match entry.state {
                State::Stopping if entry.stop_deadline_ms > self.looked_ms => by(entry.stop_deadline_ms),
                State::Running if entry.quick_failures > 0 => by(entry.started_ms + services::STABLE_MS),
                State::Waiting | State::Backoff | State::CrashLoop => {
                    for need in &entry.def.needs {
                        match need {
                            Need::Entropy if self.facts.entropy_ms == 0 => by(0),
                            Need::NetworkUp if self.facts.network_ms == 0 => by(self.network_checked_ms + NETWORK_POLL_MS),
                            // Another service's start or end is a change, which has a pass of its own.
                            _ => {}
                        }
                    }
                    if entry.next_ms > self.looked_ms { by(entry.next_ms); }
                }
                _ => {}
            }
        }
        // When a login service has taken too long, or has run for long enough to take over from init's own.
        let own = self.entries.iter().any(|e| e.def.name == OWN_LOGIN);
        for entry in self.entries.iter().filter(|e| self.publish && services::signs_in(e.current())) {
            let at = match entry.state {
                State::Running if own => entry.started_ms + services::STABLE_MS,
                State::Waiting | State::Backoff | State::Stopping if !own => entry.since_ms + LOGIN_WAIT_MS,
                _ => continue,
            };
            if at > self.looked_ms { by(at); }
        }
        for connection in &self.connections { by(connection.opened_ms + REQUEST_MS); }
        if let Some((again_ms, _)) = &self.unrecorded { by(*again_ms); }
        if let Some(names) = &self.names { by(names.next_ms()); }
        if let Some(at) = self.units.as_ref().and_then(|units| units.next_ms()) { by(at); }
        next
    }

    /// One pass: reap, serve requests, update conditions, stop and start.
    pub fn tick(&mut self) {
        self.tick_child(None);
    }

    /// Service pass that also returns the watched child's exit status, without a second reaper.
    pub fn tick_child(&mut self, child: Option<i32>) -> Option<i32> {
        self.prepare_shutdown_nonce();
        self.drain_logs();
        let status = self.reap(child);
        self.serve();
        let now = now_ms();
        self.looked_ms = now;
        self.enforce_stops(now);
        self.end_sessions(now);
        if self.shutdown.is_none() {
            if let Some(text) = self.names.as_mut().and_then(|names| names.look(now)) { self.notices.say(&text); }
            if self.level != b'S' { self.recover_desktop(now); }
            self.conditions(now);
            self.start_due(now);
            self.mark_stable(now);
            self.keep_a_login(now);
        }
        // Units stop before the services that they may need.
        let stopped = self.units.take().is_none_or(|mut units| {
            let stopped = units.pass(self);
            self.units = Some(units);
            stopped
        });
        if stopped && self.shutdown.is_some() { self.shutdown_tick(now); }
        self.moved = self.changed;
        self.publish_state(now);
        self.answer_waiting();
        self.send_answers();
        status
    }

    /// Finish a desktop suite through the same ordered shutdown as the poweroff command.
    pub fn poweroff(&mut self) {
        self.begin_shutdown(0x4321fedc, false, true);
    }

    /// Quiesce PID 1's services and shares for an exec hand-off, without rebooting.
    pub fn stop_for_sequence(&mut self) -> Result<(), String> {
        if std::process::id() != 1 {
            return Err("sequence teardown requires PID 1".into());
        }
        // Do not serve control requests, start due services, or resume pending restarts.
        for entry in &mut self.entries {
            entry.after_stop = AfterStop::Stay;
            if !entry.state.is_live() {
                entry.set(State::Stopped, now_ms());
            }
        }
        self.changed = true;
        loop {
            let (now, _) = self.sequence_poll()?;
            if self.entries.iter().any(|e| e.state == State::Stopping) {
                if let Some(entry) = self.entries.iter().find(|e| e.survived_kill(now)) {
                    return Err(format!("service {} process {} did not exit after SIGKILL", entry.def.name, entry.shown_pid()));
                }
            } else if let Some(index) = self.next_shutdown_service() {
                Self::stop(&mut self.entries[index], AfterStop::Stay, now);
                self.changed = true;
                continue;
            } else {
                break;
            }
            libbreenix::time::sleep_ms(TICK_MS).map_err(|e| format!("service stop wait: {e}"))?;
        }
        unmount_sequence_shares()?;
        // SSH jobs and share servers can outlive their service's leader.
        signal::kill(-1, signal::SIGTERM).or_else(|e| match e {
            libbreenix::error::Error::Os(libbreenix::Errno::ESRCH) => Ok(()),
            e => Err(e),
        }).map_err(|e| format!("SIGTERM processes {}: {e}", sequence_processes()))?;
        let (now, _) = self.sequence_poll()?;
        let term_deadline = now.saturating_add(2_000);
        loop {
            let (now, _) = self.sequence_poll()?;
            if now >= term_deadline { break; }
            libbreenix::time::sleep_ms(TICK_MS).map_err(|e| format!("SIGTERM wait: {e}"))?;
        }
        signal::kill(-1, signal::SIGKILL).or_else(|e| match e {
            libbreenix::error::Error::Os(libbreenix::Errno::ESRCH) => Ok(()),
            e => Err(e),
        }).map_err(|e| format!("SIGKILL processes {}: {e}", sequence_processes()))?;
        let (now, _) = self.sequence_poll()?;
        let deadline = now.saturating_add(10_000);
        loop {
            let (now, empty) = self.sequence_poll()?;
            let outputs: Vec<_> = self.entries.iter().filter(|e| !e.outputs.is_empty())
                .map(|e| e.def.name.clone()).collect();
            if empty && outputs.is_empty() {
                for entry in &mut self.entries { entry.set(State::Stopped, now); }
                self.changed = true;
                self.publish_state(now);
                return Ok(());
            }
            if now >= deadline {
                return Err(format!("sequence teardown incomplete: processes [{}], service output [{}]",
                    sequence_processes(), outputs.join(", ")));
            }
            libbreenix::time::sleep_ms(TICK_MS).map_err(|e| format!("process/log drain wait: {e}"))?;
        }
    }

    /// Reuse the supervisor's reaper so stopped leaders update their service states.
    fn sequence_poll(&mut self) -> Result<(u64, bool), String> {
        let now = libbreenix::time::now_monotonic()
            .map_err(|e| format!("sequence teardown clock: {e}"))?.as_nanos() / 1_000_000;
        let now = now as u64;
        let (_, empty) = self.reap_children(None);
        let empty = empty.map_err(|e| format!("reap processes {}: {e}", sequence_processes()))?;
        self.enforce_stops(now);
        self.end_sessions(now);
        self.drain_logs();
        self.publish_state(now);
        self.send_answers();
        Ok((now, empty))
    }

    fn begin_shutdown(&mut self, command: u64, force: bool, record: bool) {
        self.shutdown_record = record;
        self.shutdown_restart = self.entries.iter()
            .filter(|e| matches!(e.state, State::Running | State::Waiting | State::Backoff | State::CrashLoop))
            .map(|e| e.def.name.clone()).collect();
        // Even a forced transition must satisfy reboot(2)'s rule that no process
        // is left but those SIGKILL was sent to. Skip service stops and TERM, then
        // use the usual KILL and reap.
        self.shutdown = Some((command, u8::from(force), now_ms()));
        self.changed = true;
    }

    /// Admission or the desktop's startup failed; finish stopping bdm before logins own the tty.
    pub fn fallback_to_console(&mut self) {
        self.desktop_fallback = true;
    }

    fn recover_desktop(&mut self, now: u64) {
        if self.scope != Scope::Desktop { return; }
        let compositor = self.entries.iter().position(|e| e.def.name == DESKTOP);
        if !self.desktop_fallback
            && compositor.is_some_and(|i| self.entries[i].state != State::Failed)
        {
            return;
        }
        self.desktop_fallback = true;
        if let Some(index) = compositor {
            let entry = &mut self.entries[index];
            if entry.state.is_live() {
                if entry.state != State::Stopping {
                    Self::stop(entry, AfterStop::Stay, now);
                }
                return;
            }
            if entry.state != State::Failed {
                entry.set(State::Stopped, now);
            }
        }
        if !self.publish {
            println!("[init] desktop unavailable; child supervisor exiting");
            std::process::exit(1);
        }
        self.notices.alert("[init] desktop unavailable; starting login terminals");
        let why = crate::older_programs();
        if let Some(why) = &why {
            self.notices.alert(why);
        }
        crate::greet_logins(why.as_deref());
        crate::console_text_mode();
        crate::detach_console();
        self.scope = if self.publish { Scope::All } else { Scope::Logins };
        // Without a table, `keep_a_login` sees to it that people can sign in.
        let (definitions, problems) = match services::load(Path::new("/")) {
            Ok(table) => { self.absent.clear(); table }
            Err(why) => (Vec::new(), vec![why]),
        };
        for problem in problems {
            self.notices.alert(&format!("[init] service table: {}", problem));
        }
        for service in definitions.into_iter().filter(|s| login_terminal(s).is_some()) {
            if !self.entries.iter().any(|e| e.def.name == service.name) {
                self.entries.push(Entry::new(service, now));
            }
        }
        self.changed = true;
    }

    /// Shutdown receipts need entropy; console and service startup do not wait for it.
    fn prepare_shutdown_nonce(&mut self) {
        if !self.publish || self.shutdown_nonce_ready { return; }
        use libbreenix::syscall::{nr, raw};
        let mut nonce = [0u8; 32];
        let n = unsafe {
            raw::syscall3(nr::GETRANDOM, nonce.as_mut_ptr() as u64, nonce.len() as u64, GRND_NONBLOCK)
        } as i64;
        // EAGAIN, EINTR and short reads are retried on a later supervisor pass.
        if n != nonce.len() as i64 { return; }
        let text: String = nonce.iter().map(|b| format!("{:02x}", b)).collect();
        if std::fs::write("/run/breenix/shutdown-nonce", format!("{}\n", text)).is_err() { return; }
        // The harnesses' shutdown challenge, read from serial: a getty prompt may
        // already be on the line, so the receipt starts its own.
        to_serial(&format!("\n[init] shutdown nonce={}\n", text));
        self.shutdown_nonce_ready = true;
    }

    /// Stop leaves of the service dependency graph, one at a time. Keep the
    /// kernel logger until the other services have ended; do not restart any.
    /// Each definition was right when its service started, but those of two tables
    /// can make a circle. Then any of them is the next one: nothing holds up a shutdown.
    fn next_shutdown_service(&mut self) -> Option<usize> {
        let leaf = self.entries.iter().enumerate().rev().find(|(_, entry)| {
            entry.state == State::Running
                && (entry.def.name != "blogd" || !self.entries.iter().any(|e| e.state == State::Running && e.def.name != "blogd"))
                && !self.entries.iter().any(|dependent| dependent.state == State::Running
                    && dependent.ran.needs.iter().any(|n| matches!(n, Need::Service(name) if name == &entry.def.name)))
        }).map(|(index, _)| index);
        leaf.or_else(|| {
            let next = self.entries.iter().rposition(|e| e.state == State::Running && e.def.name != "blogd")
                .or_else(|| self.entries.iter().rposition(|e| e.state == State::Running))?;
            self.notices.say(&format!("[shutdown] the needs of the running services go in a circle; {} stops first", self.entries[next].def.name));
            Some(next)
        })
    }

    /// Each wait here ends: a process that SIGKILL does not end is stuck in the
    /// kernel, so it is named and left, and the filesystems still stop. A frozen
    /// filesystem refuses init's writes, so its logs keep the lines until `thaw_logs`.
    fn shutdown_tick(&mut self, now: u64) {
        let Some((command, phase, deadline)) = self.shutdown else { return };
        if phase == 0 {
            for entry in self.entries.iter_mut().filter(|e| e.survived_kill(now) && !e.left_behind) {
                entry.left_behind = true;
                self.notices.alert(&format!("[shutdown] {} process {} did not exit after SIGKILL; going on without it",
                    entry.def.name, entry.shown_pid()));
            }
            if self.entries.iter().any(|e| e.state == State::Stopping && !e.left_behind) { return; }
            let next = self.next_shutdown_service();
            if let Some(index) = next {
                self.notices.alert(&format!("[shutdown] stopping {}", self.entries[index].def.name));
                Self::stop(&mut self.entries[index], AfterStop::Stay, now);
                self.changed = true;
                return;
            }
            // SSH sessions and jobs can outlive their service's leader.
            let _ = signal::kill(-1, signal::SIGTERM);
            self.shutdown = Some((command, 1, now + 2_000));
            return;
        }
        if phase == 1 && now >= deadline {
            let _ = signal::kill(-1, signal::SIGKILL);
            self.shutdown = Some((command, 2, now + KILL_WAIT_MS));
            return;
        }
        if phase == 2 {
            let reaped = matches!(self.reap_children(None).1, Ok(true));
            if !reaped && now < deadline { return; }
            thaw_logs();
            self.drain_logs();
            // The freeze refused the record of a logout too, and a login can have ended just now.
            self.sweep_pending = crate::sweep_logins();
            // A process that is left keeps its end of the output open.
            let undrained = self.entries.iter().any(|e| !e.outputs.is_empty());
            if (undrained || self.sweep_pending) && now < deadline { return; }
            self.changed = true;
            self.publish_state(now);
            self.notices.alert(&if !reaped {
                format!("[shutdown] did not exit after SIGKILL and left behind: {}", remaining_processes())
            } else if undrained {
                "[shutdown] processes reaped; service output did not drain".to_string()
            } else {
                "[shutdown] services stopped and processes reaped".to_string()
            });
            let final_level = if command == 0x01234567 { b'6' } else { b'0' };
            if self.shutdown_record {
                let records = bu_initctl::records();
                if let Err(error) = records.level(self.level, final_level).and_then(|_| records.shutdown()) {
                    self.notices.alert(&format!("[shutdown] accounting: {error}"));
                }
            }
            let result = reboot(command);
            self.notices.alert(&format!("[shutdown] kernel refused transition: {}", result));
            if self.shutdown_record {
                if let Err(error) = bu_initctl::records().level(final_level, self.level) {
                    self.notices.alert(&format!("[shutdown] resume accounting: {error}"));
                }
            }
            self.resume_after_refusal(now);
        }
    }

    /// Resume the services shutdown interrupted, including login and SSH access.
    /// A failed filesystem barrier may leave a mount read-only; services can
    /// still start, and their deferred logs preserve access for repair.
    fn resume_after_refusal(&mut self, now: u64) {
        self.shutdown = None;
        for entry in &mut self.entries {
            if !self.shutdown_restart.contains(&entry.def.name) { continue; }
            if entry.state == State::Stopping {
                entry.after_stop = AfterStop::Start;
            } else if entry.state != State::Running {
                entry.next_ms = now;
                entry.quick_failures = 0;
                entry.crash_loop_reported = false;
                entry.set(State::Waiting, now);
            }
        }
        self.shutdown_restart.clear();
        self.changed = true;
        self.notices.alert("[shutdown] refused; resuming services");
    }

    fn drain_logs(&mut self) {
        for entry in &mut self.entries {
            let Some(log) = &mut entry.log else { continue };
            let open = !entry.outputs.is_empty();
            log.retry();
            for output in &mut entry.outputs {
                if output.ended { continue; }
                let mut bytes = [0u8; 4096];
                for _ in 0..16 {
                    // One batch fits in what a frozen filesystem lets a log keep.
                    // The rest waits in the pipe.
                    if log.is_held() { break; }
                    match output.reader.read(&mut bytes) {
                        Ok(0) => { output.lines.finish(output.stream, log); output.ended = true; break; },
                        Ok(n) => {
                            output.lines.feed_observed(&bytes[..n], output.stream, log, |line| {
                                // Explicit boot receipts still feed serial gates. Ordinary daemon
                                // output stays in the log and cannot overwrite a getty prompt.
                                let receipt = "\nsshd: listening on 0.0.0.0:22\n";
                                let readiness = entry.def.name == "sshd"
                                    && line == receipt.trim_matches('\n').as_bytes();
                                let desktop = entry.def.name == DESKTOP && desktop_log_receipt(line);
                                if readiness {
                                    // Getty writes its prompt from another process. Send the
                                    // line break and receipt together so the receipt starts a line.
                                    to_serial(receipt);
                                } else if desktop {
                                    if let Ok(text) = core::str::from_utf8(line) {
                                        to_serial(&format!("{}\n", text));
                                    }
                                }
                            });
                        },
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(_) => { log.record(b"[log] lost lines=unknown reason=pipe-read-error\n"); output.ended = true; break; },
                    }
                }
            }
            entry.outputs.retain(|o| !o.ended);
            // Publish the end of the drain: everything the service wrote is in its log.
            if open && entry.outputs.is_empty() { self.changed = true; }
        }
    }

    fn conditions(&mut self, now: u64) {
        let waiting = |need: &Need| {
            self.entries.iter().any(|e| {
                matches!(e.state, State::Waiting | State::Backoff | State::CrashLoop) && e.def.needs.contains(need)
            })
        };
        if self.facts.entropy_ms == 0 && waiting(&Need::Entropy) && entropy_ready() {
            self.facts.entropy_ms = now;
            self.notices.say("[init] random pool ready; starting the services that need entropy");
            self.changed = true;
        }
        if self.facts.network_ms == 0
            && now >= self.network_checked_ms + NETWORK_POLL_MS
            && waiting(&Need::NetworkUp)
        {
            self.network_checked_ms = now;
            if network_up() {
                self.facts.network_ms = now;
                self.notices.say("[init] network up; starting the services that need it");
                self.changed = true;
            }
        }
    }

    /// What a service needs before its next start and does not have, if there is anything.
    fn unmet(&self, index: usize) -> Option<String> {
        let runs = |name: &str| {
            self.entries.iter().any(|e| e.def.name == name && matches!(e.state, State::Running | State::Done))
        };
        let needs = self.entries[index].def.needs.iter().filter(|need| match need {
            Need::Entropy => self.facts.entropy_ms == 0,
            Need::NetworkUp => self.facts.network_ms == 0,
            Need::Service(name) => !runs(name),
        });
        let needs: Vec<&str> = needs.map(Need::name).chain(self.console_holder(index)).collect();
        (!needs.is_empty()).then(|| needs.join(", "))
    }

    /// There is always a way to sign in: while no login service runs or is about to, init has a login of its own on the
    /// console. It looks at what is, and not at why. Its own login ends when another one has run for a while, or
    /// waits for the console, and not while somebody is signed in there.
    fn keep_a_login(&mut self, now: u64) {
        if !self.publish { return; }
        let Some(own) = self.entries.iter().position(|e| e.def.name == OWN_LOGIN) else {
            if self.entries.iter().any(|e| e.lets_in(now)) { return; }
            let why = self.no_login();
            self.notices.alert(&format!("[init] nobody could sign in ({why}), so init starts a login on the console"));
            self.entries.push(Entry::new(own_login(), now));
            self.changed = true;
            return;
        };
        let other = (0..self.entries.len()).find(|&index| {
            let entry = &self.entries[index];
            let runs = entry.state == State::Running && now >= entry.started_ms + services::STABLE_MS;
            index != own && entry.lets_in(now) && runs || self.waits_for_console(index, now)
        });
        let Some(other) = other.map(|index| self.entries[index].def.name.clone()) else { return };
        let entry = &mut self.entries[own];
        match entry.state {
            State::Stopping => return,
            State::Running if signed_in(entry.pid) => return,
            State::Running => Self::stop(entry, AfterStop::Remove, now),
            _ => { self.entries.remove(own); }
        }
        self.notices.alert(&format!("[init] init's login on the console ends: {other} takes over"));
        self.changed = true;
    }

    /// Whether a login of the table's would start on the console now, if init's own were not there.
    fn waits_for_console(&self, index: usize, now: u64) -> bool {
        let entry = &self.entries[index];
        matches!(entry.state, State::Waiting | State::Backoff) && now >= entry.next_ms
            && entry.quick_failures < services::CRASH_LOOP_FAILURES && self.unmet(index).as_deref() == Some(OWN_LOGIN)
    }

    /// init's own login and the table's have the console one after the other: the one that has it when this service waits for it.
    fn console_holder(&self, index: usize) -> Option<&str> {
        let own = |e: &Entry| e.def.name == OWN_LOGIN;
        let entry = &self.entries[index];
        let holder = self.entries.iter().find(|e| own(e) != own(entry) && e.state.is_live() && login_terminal(&e.ran) == Some(None))?;
        (login_terminal(&entry.def) == Some(None)).then_some(&holder.def.name)
    }

    /// Why nobody can sign in, for the console and the log.
    fn no_login(&self) -> String {
        let mut why: Vec<String> = self.entries.iter().filter(|e| services::signs_in(&e.def)).map(|e| {
            let what = match e.state {
                State::Stopped if !e.def.enabled => "is disabled",
                State::Stopped => "was stopped",
                State::Done => "is done",
                State::Failed => "has failed",
                _ if e.quick_failures > 0 => "keeps failing",
                State::Stopping => "does not end",
                _ => "does not start",
            };
            format!("{} {what}", e.def.name)
        }).collect();
        if !self.absent.is_empty() { why.push(self.absent.clone()); }
        if why.is_empty() { "the table has no getty, sshd, or bdm".into() } else { why.join("; ") }
    }

    fn start_due(&mut self, now: u64) {
        for index in 0..self.entries.len() {
            let entry = &self.entries[index];
            if !matches!(entry.state, State::Waiting | State::Backoff | State::CrashLoop) || now < entry.next_ms {
                continue;
            }
            if self.unmet(index).is_some() {
                continue;
            }
            if (self.level == b'S' || entry.def.name == OWN_LOGIN) && login_terminal(&entry.def) == Some(None) {
                // Reload stops the compositor asynchronously. Give tty1 to
                // the console login only after the compositor has exited.
                if self.entries.iter().any(|e| e.def.name == DESKTOP && e.state.is_live() && !e.survived_kill(now)) {
                    continue;
                }
                crate::console_text_mode();
                crate::detach_console();
            }
            self.start(index, now);
        }
    }

    fn start(&mut self, index: usize, now: u64) {
        let entry = &mut self.entries[index];
        entry.ran = as_it_starts(&entry.def, self.level == b'S');
        if self.publish && entry.log.is_none() {
            entry.log = Some(Log::new(Path::new("/var/log"), &entry.def.name, &self.boot_id)
                .unwrap_or_else(|e| {
                    to_serial(&format!("[init] {}: log unavailable; starting anyway: {}\n", entry.def.name, e));
                    Log::deferred(Path::new("/var/log"), &entry.def.name, &self.boot_id)
                }));
        }
        if let Some(log) = &mut entry.log { log.begin(); }
        let notices = &mut self.notices;
        let result = account::read_account(Path::new("/"), &entry.def.user)
            .map_err(|why| why.to_string())
            .and_then(|account| {
                // Complete the announcement before fork: the child may write its
                // login prompt as soon as it runs (#2270).
                match login_terminal(&entry.def) {
                    Some(None) => {
                        print!("[init] getty on the console\n");
                        notices.console_owned = true;
                    }
                    Some(Some(tty)) => notices.say(&format!("[init] getty on {}", tty)),
                    None => {},
                }
                launch(&entry.ran, &account, self.publish)
            });
        self.changed = true;
        match result {
            Ok((pid, outputs)) => {
                entry.outputs.extend(outputs);
                entry.pid = pid;
                entry.main_pid = pid;
                entry.ended_ms = 0;
                entry.session = if whole_session(&entry.def) { pid } else { 0 };
                entry.starts += 1;
                entry.started_ms = now;
                if entry.first_start_ms == 0 {
                    entry.first_start_ms = now;
                }
                entry.next_ms = 0;
                entry.killed = false;
                entry.set(State::Running, now);
                if login_terminal(&entry.def).is_none() {
                    self.notices.say(&format!("[init] {} started (PID {})", entry.def.name, pid));
                }
                entry.answer(true, &format!("ok started {} pid {}", entry.def.name, pid), &mut self.answers);
            }
            Err(why) => {
                self.notices.say(&format!("[init] {}: cannot start: {}", entry.def.name, why));
                entry.last_exit = "start-failed".into();
                entry.main_pid = 0;
                (entry.started_ms, entry.ended_ms) = (now, now);
                let decision = services::after_exit(entry.def.restart, 0, true, entry.quick_failures);
                entry.answer(true, &format!("error {} did not start: {}", entry.def.name, why), &mut self.answers);
                Self::schedule(entry, decision, now, &mut self.notices);
            }
        }
    }

    /// Put an ended run into its next state by the policy's decision.
    fn schedule(entry: &mut Entry, mut decision: AfterExit, now: u64, notices: &mut Notices) {
        if let Some(limit) = entry.def.give_up {
            if entry.failures.record(limit, now, entry.last_exit != "code:0") {
                entry.next_ms = 0;
                entry.quick_failures = decision.quick_failures;
                entry.set(State::Failed, now);
                notices.alert(&format!("[init] {} gave up: {} failures in {} s; stopped",
                    entry.def.name, limit.failures, limit.window_ms / 1000));
                return;
            }
            // Exponential backoff would put five immediate failures outside
            // bdm's ten-second window; opted-in services use the base delay.
            decision.delay_ms = services::BASE_DELAY_MS;
            decision.crash_loop = false;
        }
        entry.quick_failures = decision.quick_failures;
        if decision.quick_failures == 0 {
            entry.crash_loop_reported = false;
        }
        if !decision.restart {
            let failed = entry.last_exit != "code:0";
            entry.set(if failed { State::Failed } else { State::Done }, now);
            return;
        }
        entry.next_ms = now + decision.delay_ms;
        if decision.crash_loop {
            entry.set(State::CrashLoop, now);
            if !entry.crash_loop_reported {
                entry.crash_loop_reported = true;
                notices.alert(&format!(
                    "[init] {} is crash-looping: {} failures in a row, each within {} s of starting; restarting every {} s",
                    entry.def.name,
                    decision.quick_failures,
                    services::STABLE_MS / 1000,
                    services::MAX_DELAY_MS / 1000
                ));
            }
        } else {
            entry.set(State::Backoff, now);
        }
    }

    fn reap(&mut self, watched: Option<i32>) -> Option<i32> {
        let status = self.reap_children(watched).0;
        if self.sweep_pending {
            self.sweep_pending = crate::sweep_logins();
        }
        status
    }

    /// One SIGCHLD can tell of several children, so this takes every one that has ended, up to a
    /// `PORTION`, and only then does what follows, which can wait for the disk.
    /// The boolean is true only after waitpid reports ECHILD, not on other errors.
    fn reap_children(&mut self, watched: Option<i32>) -> (Option<i32>, Result<bool, libbreenix::error::Error>) {
        let mut watched_status = None;
        let mut room = PORTION;
        loop {
            let mut ended = Vec::new();
            let none_left = loop {
                if room == 0 { break Ok(false); }
                let mut status = 0;
                match process::waitpid(-1, &mut status, process::WNOHANG) {
                    Ok(pid) if pid.raw() != 0 => {
                        room -= 1;
                        ended.push((pid.raw() as i32, status));
                    }
                    Ok(_) => break Ok(false),
                    Err(libbreenix::error::Error::Os(libbreenix::Errno::ECHILD)) => break Ok(true),
                    Err(libbreenix::error::Error::Os(libbreenix::Errno::EINTR)) => {}
                    Err(e) => break Err(e),
                }
            };
            let mut service = false;
            for (pid, status) in ended {
                self.sweep_pending = self.publish;
                if watched == Some(pid) {
                    watched_status = Some(status);
                    continue;
                }
                let now = now_ms();
                let Some(index) = self.entries.iter().position(|e| e.pid == pid && e.state.is_live()) else {
                    // It can have been the last of a session, if it was in one at the last look.
                    for ended in self.entries.iter_mut().filter_map(|e| e.ended.as_mut()) {
                        if ended.told.contains(&pid) { ended.look_ms = now; }
                    }
                    if self.publish { self.unit_ends.push((pid, status)); }
                    continue;
                };
                service = true;
                self.changed = true;
                let entry = &mut self.entries[index];
                entry.pid = 0;
                entry.last_exit = exit_text(status);
                entry.ended_ms = now;
                entry.ended = Some(Ended { status, at_ms: now, told: Vec::new(), look_ms: now, pause_ms: 0, said: false });
                // One that is done has done its work, and what it started may be that work: `mount -a` leaves servers.
                let again = entry.state == State::Stopping
                    || services::after_exit(entry.def.restart, 0, entry.last_exit != "code:0", 0).restart;
                if !again {
                    self.finish(index, now);
                    continue;
                }
                if entry.state != State::Stopping {
                    entry.stop_deadline_ms = now + entry.ran.stop_timeout_ms;
                    entry.killed = false;
                    entry.after_stop = AfterStop::Policy;
                    entry.set(State::Stopping, now);
                }
                self.end_session(index, now);
            }
            // What such a service left was told to end, and can have ended by now.
            self.more_ended = room == 0;
            if !service || self.more_ended { return (watched_status, none_left); }
        }
    }

    fn end_sessions(&mut self, now: u64) {
        for index in (0..self.entries.len()).rev() { self.end_session(index, now); }
    }

    /// If it is time, end what the main process left in its session, and go on with the service when nothing is.
    fn end_session(&mut self, index: usize, now: u64) {
        let entry = &mut self.entries[index];
        let survived = entry.survived_kill(now);
        let Some(ended) = entry.ended.as_mut().filter(|ended| now >= ended.look_ms) else { return };
        let left = session_processes(entry.session);
        if left.as_ref().is_ok_and(Vec::is_empty) {
            self.changed = true;
            return self.finish(index, now);
        }
        let first = ended.pause_ms == 0;
        ended.pause_ms = (ended.pause_ms * 2).clamp(TICK_MS, SESSION_PAUSE_MS);
        ended.look_ms = now + ended.pause_ms;
        let (name, signal) = (&entry.def.name, if entry.killed { signal::SIGKILL } else { signal::SIGTERM });
        for &pid in left.iter().flatten() {
            if !ended.told.contains(&pid) && signal_in_session(entry.session, pid, signal) { ended.told.push(pid); }
        }
        let trouble = match left {
            Err(why) => format!("cannot tell what {name} left: {why}"),
            Ok(left) => {
                if first { self.notices.say(&format!("[init] {name} left processes {left:?}; ending them")); }
                ended.told.retain(|pid| left.contains(pid));
                if !survived { return; }
                format!("{name} left processes {left:?}, which did not exit after SIGKILL")
            }
        };
        if !core::mem::replace(&mut ended.said, true) {
            self.notices.say(&format!("[init] {trouble}; trying again until none is left"));
        }
        // Whoever waits for the service in `svc` hears it too.
        for started in [false, true] { entry.answer(started, &format!("error {trouble}; init goes on trying"), &mut self.answers); }
    }

    /// No process of the service is left: do what was asked for, or what its policy says.
    fn finish(&mut self, index: usize, now: u64) {
        let entry = &mut self.entries[index];
        let Some(Ended { status, at_ms: ended_ms, .. }) = entry.ended.take() else { return };
        let failed = entry.last_exit != "code:0";
        let run_ms = ended_ms.saturating_sub(entry.started_ms);
        let terminal = login_terminal(&entry.ran);
        if entry.state == State::Stopping && entry.after_stop != AfterStop::Policy {
            let text = format!("ok stopped {} ({})", entry.def.name, entry.last_exit.replace(':', " "));
            self.notices.say(&format!("[init] {} stopped ({})", entry.def.name, entry.last_exit.replace(':', " ")));
            entry.quick_failures = 0;
            entry.crash_loop_reported = false;
            entry.failures.clear();
            entry.set(State::Stopped, now);
            entry.answer(false, &text, &mut self.answers);
            match entry.after_stop {
                AfterStop::Stay | AfterStop::Policy => {}
                AfterStop::Start => {
                    entry.next_ms = 0;
                    entry.set(State::Waiting, now);
                }
                AfterStop::Remove => {
                    self.entries.remove(index);
                }
            }
            return;
        }
        let decision = services::after_exit(entry.def.restart, run_ms, failed, entry.quick_failures);
        let notices = &mut self.notices;
        match terminal {
            Some(None) if decision.restart => print!("[init] console session ended; restarting getty\n"),
            Some(None) => print!("[init] console session ended\n"),
            Some(Some(tty)) => notices.say(&format!("[init] {} session ended", tty)),
            None if process::wifsignaled(status) => {
                notices.say(&format!("[init] {} killed by signal {}", entry.def.name, process::wtermsig(status)))
            }
            None => notices.say(&format!("[init] {} exited (code {})", entry.def.name, process::wexitstatus(status))),
        }
        if terminal.is_none() && decision.restart && !decision.crash_loop {
            notices.say(&format!("[init] {} restarts in {} ms", entry.def.name, decision.delay_ms));
        }
        Self::schedule(entry, decision, now, notices);
    }

    fn enforce_stops(&mut self, now: u64) {
        for entry in &mut self.entries {
            if entry.state == State::Stopping && !entry.killed && now >= entry.stop_deadline_ms {
                entry.killed = true;
                entry.stop_deadline_ms = now + KILL_WAIT_MS;
                self.notices.say(&format!(
                    "[init] {} did not stop within {} s of SIGTERM; sending SIGKILL",
                    entry.def.name,
                    entry.ran.stop_timeout_ms / 1000
                ));
                if let Some(ended) = &mut entry.ended {
                    // `end_session` does the rest.
                    (ended.told, ended.look_ms) = (Vec::new(), now);
                    continue;
                }
                if entry.pid != 0 { let _ = signal::kill(entry.pid, signal::SIGKILL); }
            }
        }
    }

    /// A run that lasts STABLE_MS ends a backoff streak and a crash loop.
    fn mark_stable(&mut self, now: u64) {
        for entry in &mut self.entries {
            if entry.state == State::Running
                && entry.quick_failures > 0
                && now.saturating_sub(entry.started_ms) >= services::STABLE_MS
            {
                entry.quick_failures = 0;
                if entry.crash_loop_reported {
                    entry.crash_loop_reported = false;
                    self.notices.say(&format!("[init] {} recovered: running for {} s", entry.def.name, services::STABLE_MS / 1000));
                }
                self.changed = true;
            }
        }
    }

    /// Begin stopping a running service: SIGTERM now, SIGKILL at its stop timeout.
    fn stop(entry: &mut Entry, after: AfterStop, now: u64) {
        entry.after_stop = after;
        entry.stop_deadline_ms = now + entry.ran.stop_timeout_ms;
        entry.killed = false;
        entry.left_behind = false;
        entry.set(State::Stopping, now);
        let _ = signal::kill(entry.pid, signal::SIGTERM);
    }

    fn serve(&mut self) {
        let Some(listener) = &self.listener else { return };
        let now = now_ms();
        // Those of users, and those of root.
        let mut waiting = [0; 2];
        let asked = self.connections.iter().map(|connection| connection.uid == 0);
        asked.chain(self.entries.iter().flat_map(|entry| &entry.pending).map(|pending| pending.root))
            .for_each(|root| waiting[usize::from(root)] += 1);
        // Without spare descriptors, those who ask wait in the socket's queue.
        if let Ok(_spare) = spare_descriptors() {
            for _ in 0..PORTION {
                let Ok((mut stream, _)) = listener.accept() else { break };
                if stream.set_nonblocking(true).is_err() { continue; }
                let refusal: &[u8] = match peer_uid(&stream) {
                    None => b"error the caller's credentials are unavailable\n",
                    Some(uid) if waiting[usize::from(uid == 0)] >= REQUESTS =>
                        b"error init is busy with other requests; ask again in a moment\n",
                    Some(uid) => {
                        self.connections.push(Connection { stream, uid, opened_ms: now, line: Vec::new() });
                        waiting[usize::from(uid == 0)] += 1;
                        continue;
                    }
                };
                let _ = stream.write_all(refusal);
            }
        }
        let mut index = 0;
        while index < self.connections.len() {
            let connection = &mut self.connections[index];
            let mut buffer = [0u8; 128];
            let mut closed = false;
            loop {
                match connection.stream.read(&mut buffer) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(n) => connection.line.extend_from_slice(&buffer[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        closed = true;
                        break;
                    }
                }
            }
            if let Some(end) = connection.line.iter().position(|b| *b == b'\n') {
                let connection = self.connections.swap_remove(index);
                let line = String::from_utf8_lossy(&connection.line[..end]).into_owned();
                self.request(connection.stream, connection.uid, line.trim(), now);
                continue;
            }
            if closed || connection.line.len() > 256 || now >= connection.opened_ms + REQUEST_MS {
                let mut connection = self.connections.swap_remove(index);
                let _ = connection.stream.write_all(b"error no request line\n");
                continue;
            }
            index += 1;
        }
    }

    fn request(&mut self, mut stream: UnixStream, uid: u32, line: &str, now: u64) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let reply = match words.as_slice() {
            ["shutdown" | "runlevel", ..] if uid != 0 => Err("permission denied: shutdown needs root".to_string()),
            _ if self.shutdown.is_some() => Err("shutdown is in progress".to_string()),
            ["runlevel", target @ ("S" | "2" | "3" | "4" | "5")] if self.publish => {
                let level = target.as_bytes()[0];
                let previous = std::mem::replace(&mut self.level, level);
                let entered = if level != previous && (previous == b'S' || level == b'S') { self.reload(now) } else { Ok(String::new()) };
                // Without the table there is nothing to go back to, and the login of rescue mode stays.
                if entered.is_err() { self.level = previous; }
                if self.level != previous {
                    if let Err(error) = bu_initctl::records().level(previous, level) {
                        self.notices.alert(&format!("[init] run level accounting: {error}"));
                    }
                }
                entered.map(|_| Some(format!("runlevel {target} accepted")))
            }
            ["shutdown", action @ ("halt" | "reboot" | "poweroff"), flags @ ..]
                if self.publish && matches!(flags, [] | ["force"] | ["no-wtmp"] | ["force", "no-wtmp"]) => {
                let command = match *action {
                    "reboot" => 0x01234567,
                    "halt" => 0xcdef0123,
                    _ => 0x4321fedc,
                };
                // The caller ends with the other processes, so it hears now of a refusal that
                // is certain. The kernel has no other objection than the processes that still run.
                let refusal = reboot(command);
                if refusal == EBUSY {
                    self.begin_shutdown(command, flags.contains(&"force"), !flags.contains(&"no-wtmp"));
                    self.notices.alert(&format!("[init] shutdown requested: {}", action));
                    Ok(Some(format!("shutdown {} accepted", action)))
                } else {
                    let reason = std::io::Error::from_raw_os_error(-refusal as i32);
                    Err(format!("the kernel refuses {action} on this machine: {reason}"))
                }
            }
            ["reload"] if uid != 0 => Err("permission denied: reload needs root".to_string()),
            // Nothing of the table runs in rescue mode, so this only says what it is like.
            ["reload"] if self.level == b'S' => self.read_table().map(|(table, problems)|
                Some(format!("checked {} services: {} problems; they start when rescue mode ends", table.len(), problems))),
            ["reload"] => self.reload(now).map(Some),
            [verb @ ("enable" | "disable"), _] if uid != 0 => Err(format!("permission denied: {verb} needs root")),
            [verb @ ("enable" | "disable"), name] => self.enable(name, *verb == "enable").map(Some),
            [verb @ ("start" | "stop" | "restart" | "reload"), name] => self.control(&mut stream, uid, verb, name, now),
            _ => Err(format!("unknown request '{}'", line)),
        };
        self.changed = true;
        match reply {
            Ok(Some(text)) => self.answers.push((stream, format!("ok {text}"))),
            Ok(None) => {}
            Err(text) => self.answers.push((stream, format!("error {text}"))),
        }
        // Who asked for a shutdown ends with the other processes.
        if self.shutdown.is_some() { self.send_answers(); }
    }

    /// Say whether a service starts on its own from now on. What it does at the moment stays.
    fn enable(&mut self, name: &str, enabled: bool) -> Result<String, String> {
        // The table also has services that this start of the system does not run, as the login terminals.
        if !self.entries.iter().any(|e| e.def.name == name) && !services::load(Path::new("/"))?.0.iter().any(|s| s.name == name) {
            return Err(format!("no service '{name}'"));
        }
        services::set_enabled(Path::new("/"), name, enabled).map_err(|e| format!("{}: {e}", services::DISABLED))?;
        for entry in self.entries.iter_mut().filter(|e| e.def.name == name) {
            entry.def.enabled = enabled;
        }
        let text = format!("{} {name}", if enabled { "enabled" } else { "disabled" });
        self.notices.say(&format!("[init] {text}"));
        Ok(text)
    }

    /// Start, stop, restart or reload one service. An `Ok` without text means the answer
    /// waits for the service, and `stream` has been kept for it.
    fn control(&mut self, stream: &mut UnixStream, uid: u32, verb: &str, name: &str, now: u64) -> Result<Option<String>, String> {
        let index = self.entries.iter().position(|e| e.def.name == name).ok_or_else(|| format!("no service '{}'", name))?;
        // The next start can be as another account than the one that runs now, and a request can touch both.
        for user in [&self.entries[index].current().user, &self.entries[index].def.user] {
            if uid != 0 && account::read_account(Path::new("/"), user).map(|a| a.uid) != Ok(uid) {
                return Err(format!("permission denied: {name} runs as {user}"));
            }
        }
        let keep = |entry: &mut Entry, started: bool, stream: &mut UnixStream| -> Result<Option<String>, String> {
            let kept = stream.try_clone().map_err(|e| format!("cannot keep the request: {}", e))?;
            entry.pending.push(Pending { stream: kept, started, root: uid == 0 });
            Ok(None)
        };
        let state = self.entries[index].state;
        match verb {
            "stop" if (self.level == b'S' || name == OWN_LOGIN) && login_terminal(&self.entries[index].def) == Some(None) =>
                Err(format!("{name} is the one way into the system{}", if self.level == b'S' { " in rescue mode" } else { "" })),
            "reload" => {
                let entry = &self.entries[index];
                let (pid, signal) = (entry.pid, entry.current().reload);
                let signal = signal.ok_or_else(|| format!("{name} has no reload; restart it"))?;
                if state != State::Running { return Err(format!("{name} is not running ({})", state.name())); }
                signal::kill(pid, signal).map_err(|e| format!("{name}: {e}"))?;
                self.notices.say(&format!("[init] {name} reloads"));
                Ok(Some(format!("reloaded {name}")))
            }
            "stop" => match state {
                State::Running => {
                    Self::stop(&mut self.entries[index], AfterStop::Stay, now);
                    keep(&mut self.entries[index], false, stream)
                }
                State::Stopping => {
                    self.entries[index].after_stop = AfterStop::Stay;
                    keep(&mut self.entries[index], false, stream)
                }
                State::Waiting | State::Backoff | State::CrashLoop => {
                    let entry = &mut self.entries[index];
                    entry.next_ms = 0;
                    entry.quick_failures = 0;
                    entry.crash_loop_reported = false;
                    entry.failures.clear();
                    entry.set(State::Stopped, now);
                    self.notices.say(&format!("[init] {} stopped before its next start", name));
                    Ok(Some(format!("stopped {} (not running)", name)))
                }
                State::Stopped | State::Done | State::Failed => Ok(Some(format!("{} is not running ({})", name, state.name()))),
            },
            "start" | "restart" => match state {
                State::Running if verb == "start" => Ok(Some(format!("{} is already running (pid {})", name, self.entries[index].pid))),
                State::Running => {
                    Self::stop(&mut self.entries[index], AfterStop::Start, now);
                    keep(&mut self.entries[index], true, stream)
                }
                State::Stopping => {
                    self.entries[index].after_stop = AfterStop::Start;
                    keep(&mut self.entries[index], true, stream)
                }
                _ => {
                    let entry = &mut self.entries[index];
                    entry.next_ms = 0;
                    entry.quick_failures = 0;
                    entry.crash_loop_reported = false;
                    entry.failures.clear();
                    entry.set(State::Waiting, now);
                    keep(entry, true, stream)
                }
            },
            _ => Err(format!("unknown request '{}'", verb)),
        }
    }

    /// The services of the tables as they are now, and how many problems these have, which the log names.
    fn read_table(&mut self) -> Result<(Vec<Service>, usize), String> {
        let (table, problems) = services::load(Path::new("/")).map_err(|why| {
            self.notices.say(&format!("[init] service table: {why}; the services stay as they are"));
            format!("{why}; the services stay as they are")
        })?;
        for problem in &problems {
            self.notices.say(&format!("[init] service table: {}", problem));
        }
        Ok((table, problems.len()))
    }

    /// Read the tables again: add new services, have changed ones as they are now
    /// from their next start on, and stop and drop services that are gone. A table that
    /// cannot be read changes nothing, and nothing goes on the word of one with
    /// a stanza that is wrong: it can be the stanza of what runs. Rescue mode
    /// needs no table: all it has is a login on the console, as the last table had it, or init's own
    /// if that is there, at which somebody can be signed in.
    fn reload(&mut self, now: u64) -> Result<String, String> {
        let rescue = self.level == b'S';
        let (table, problems) = match self.read_table() {
            Err(_) if rescue => (self.entries.iter().map(|e| e.def.clone()).collect(), 1),
            table => table?,
        };
        let known: Vec<String> = table.iter().map(|service| service.name.clone()).collect();
        if !rescue { self.absent = elsewhere(self.scope, &table); }
        let own = self.entries.iter().any(|e| e.def.name == OWN_LOGIN);
        let definitions: Vec<Service> = if rescue { vec![rescue_login(own, table)] }
            else { table.into_iter().filter(|s| in_scope(self.scope, s)).chain(own.then(own_login)).collect() };
        let (mut added, mut changed, mut removed, mut kept) = (0, 0, 0, 0);
        let mut index = 0;
        while index < self.entries.len() {
            let name = self.entries[index].def.name.clone();
            if definitions.iter().any(|d| d.name == name) {
                index += 1;
                continue;
            }
            if !rescue && problems > 0 && !known.contains(&name) {
                self.notices.say(&format!("[init] {name} stays as it is until the table has no wrong stanza"));
                kept += 1;
                index += 1;
                continue;
            }
            removed += 1;
            let entry = &mut self.entries[index];
            match entry.state {
                State::Running => Self::stop(entry, AfterStop::Remove, now),
                State::Stopping => entry.after_stop = AfterStop::Remove,
                _ => {
                    entry.answer(true, &format!("error {} was removed from the table", name), &mut self.answers);
                    self.entries.remove(index);
                    continue;
                }
            }
            index += 1;
        }
        for def in definitions {
            let Some(entry) = self.entries.iter_mut().find(|e| e.def.name == def.name) else {
                added += 1;
                self.entries.push(Entry::new(def, now));
                continue;
            };
            if entry.state == State::Stopping && entry.after_stop == AfterStop::Remove { entry.after_stop = AfterStop::Start; }
            if entry.def != (Service { enabled: entry.def.enabled, ..def.clone() }) {
                changed += 1;
                entry.failures.clear();
            }
            entry.def = def;
            // A prompt that asks for the other kind of login makes way at once, unless somebody has signed in there.
            if entry.state == State::Running && asks_root(&as_it_starts(&entry.def, rescue)) != asks_root(&entry.ran) && !signed_in(entry.pid) {
                Self::stop(entry, AfterStop::Start, now);
            }
        }
        // The one way into the system then, whether it is disabled, was stopped, or failed too often.
        for entry in self.entries.iter_mut().filter(|e| rescue && login_terminal(&e.def) == Some(None)) {
            match entry.state {
                State::Running | State::Waiting => {}
                State::Stopping => entry.after_stop = AfterStop::Start,
                _ => {
                    entry.next_ms = 0;
                    entry.set(State::Waiting, now);
                }
            }
        }
        let text = format!("{added} added, {changed} changed, {removed} removed");
        self.notices.say(&format!("[init] service table reloaded: {text}"));
        let kept = if kept == 0 { String::new() } else { format!("; {kept} that it lacks stay until it has no problem") };
        Ok(format!("reloaded {} services: {text}, {problems} problems{kept}", self.entries.len()))
    }

    /// Tell those who wait for a start that does not come, because something else was asked for since, and those
    /// whose start waits for something other than time.
    fn answer_waiting(&mut self) {
        for index in 0..self.entries.len() {
            let waits = matches!(self.entries[index].state, State::Waiting | State::Backoff | State::CrashLoop);
            let unmet = if waits { self.unmet(index) } else { None };
            let entry = &mut self.entries[index];
            let comes = self.shutdown.is_none() && match entry.state {
                State::Stopping => entry.after_stop == AfterStop::Start,
                state => !matches!(state, State::Stopped | State::Done | State::Failed),
            };
            if !comes { entry.answer(true, &format!("error {} does not start: {OVERTAKEN}", entry.def.name), &mut self.answers); }
            if let Some(unmet) = unmet { entry.answer(true, &format!("ok {} waits for {unmet}", entry.def.name), &mut self.answers); }
        }
    }

    /// Who asked for a change finds it in the published state when the answer comes. If not, a line after the answer
    /// says so: clients know the first line by its words.
    fn send_answers(&mut self) {
        let unrecorded = match &self.unrecorded {
            Some((_, why)) => format!("{UNRECORDED}{why}\n"),
            None => String::new(),
        };
        for (mut stream, text) in self.answers.drain(..) {
            let note = if text.starts_with("ok ") { unrecorded.as_str() } else { "" };
            let _ = stream.write_all(format!("{text}\n{note}").as_bytes());
        }
    }

    /// Publish the state if it has changed, or if it is time to try again what could not be written.
    fn publish_state(&mut self, now: u64) {
        let due = match &self.unrecorded {
            Some((again_ms, _)) => now >= *again_ms,
            None => self.publish && self.listener.is_some() && !self.has_name(),
        };
        if due && self.unrecorded.is_none() { self.notices.say(&format!("[init] {} is gone; making it anew", services::SOCKET)); }
        if !self.changed && !due { return; }
        self.changed = false;
        let failed = self.unrecorded.take().is_some();
        match self.write_state() {
            Ok(()) if failed => self.notices.say("[init] the service state is published again"),
            Ok(()) => {}
            Err(why) => {
                if !failed { self.notices.say(&format!("[init] cannot publish service state: {why}; trying again until it is written")); }
                self.unrecorded = Some((now + STATE_RETRY_MS, why));
            }
        }
    }

    /// Whether the name of the control socket leads to init's own, so that somebody who asks reaches init.
    fn has_name(&self) -> bool {
        std::fs::symlink_metadata(services::SOCKET).is_ok_and(|file| (file.dev(), file.ino()) == self.socket)
    }

    /// Have the control socket, and write the state.
    fn write_state(&mut self) -> Result<(), String> {
        if !self.publish {
            return Ok(());
        }
        if self.listener.is_none() || !self.has_name() {
            let (listener, socket) = open_control(&mut self.notices)?;
            (self.listener, self.socket) = (Some(listener), socket);
            // It was in the folder too, and without it a kernel with a power token refuses each shutdown.
            self.shutdown_nonce_ready = false;
        }
        let statuses: Vec<Status> = self
            .entries
            .iter()
            .map(|e| Status {
                name: e.def.name.clone(),
                state: e.state.name().into(),
                user: e.current().user.clone(),
                restart: e.def.restart.name().into(),
                needs: e.def.needs.iter().map(|n| n.name().to_string()).collect(),
                pid: e.pid.max(0) as u32,
                starts: e.starts,
                first_start_ms: e.first_start_ms,
                since_ms: e.since_ms,
                next_ms: e.next_ms,
                quick_failures: e.quick_failures,
                last_exit: e.last_exit.clone(),
                output_open: !e.outputs.is_empty(),
                enabled: e.def.enabled,
                reload: e.current().reload.is_some(),
                main_pid: e.main_pid.max(0) as u32,
                started_ms: e.started_ms,
                ended_ms: e.ended_ms,
            })
            .collect();
        let text = services::render(&self.facts, &statuses);
        let staged = format!("{}.new", services::STATE);
        std::fs::write(&staged, text.as_bytes())
            .and_then(|()| std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o644)))
            .and_then(|()| std::fs::rename(&staged, services::STATE))
            .map_err(|e| format!("{}: {e}", services::STATE))
    }
}

impl State {
    /// A process exists for the service.
    fn is_live(self) -> bool {
        matches!(self, State::Running | State::Stopping)
    }
}

/// The control socket and its file, in init's folder, which is made if it is not there.
fn open_control(notices: &mut Notices) -> Result<(UnixListener, (u64, u64)), String> {
    // The state of the last start names processes that are gone. It must not stand while this one cannot be written.
    let _ = std::fs::remove_file(services::STATE);
    for (directory, mode) in [(services::RUN_DIR, 0o755), (services::RUNTIME_TABLES, 0o755)] {
        // A file in the place of the folder goes to the first name that is free.
        if std::fs::symlink_metadata(directory).is_ok() && !Path::new(directory).is_dir() {
            let aside = (1..).map(|n| format!("{directory}.{n}")).find(|name| std::fs::symlink_metadata(name).is_err()).unwrap_or_default();
            std::fs::rename(directory, &aside).map_err(|e| format!("{directory}: {e}"))?;
            notices.say(&format!("[init] {directory} was no folder; what was there is {aside} now"));
        }
        match std::fs::create_dir(directory) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {}", directory, e)),
        }
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode)).map_err(|e| format!("{}: {}", directory, e))?;
    }
    match std::fs::remove_file(services::SOCKET) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {}", services::SOCKET, e)),
    }
    let listener = UnixListener::bind(services::SOCKET).map_err(|e| format!("{}: {}", services::SOCKET, e))?;
    // Any account may ask; each request is checked against the caller's uid.
    std::fs::set_permissions(services::SOCKET, std::fs::Permissions::from_mode(0o666))
        .map_err(|e| format!("{}: {}", services::SOCKET, e))?;
    listener.set_nonblocking(true).map_err(|e| format!("{}: {}", services::SOCKET, e))?;
    let file = std::fs::symlink_metadata(services::SOCKET).map_err(|e| format!("{}: {}", services::SOCKET, e))?;
    Ok((listener, (file.dev(), file.ino())))
}

/// The connecting process's uid, from SO_PEERCRED (pid, uid, gid).
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut credentials = [0u32; 3];
    let mut length = 12u32;
    let ret = unsafe {
        getsockopt(stream.as_raw_fd(), SOL_SOCKET, SO_PEERCRED, credentials.as_mut_ptr().cast(), &mut length)
    };
    (ret == 0 && length == 12).then_some(credentials[1])
}

/// One captured service stream; retained across exits until its pipe reaches EOF.
struct Output {
    reader: std::fs::File,
    stream: &'static str,
    lines: Lines,
    ended: bool,
}

/// Fork, take the account credentials and exec with a system PATH, HOME, USER,
/// LOGNAME and init's TERM. The child's working directory is `/`.
fn launch(def: &Service, account: &Account, capture: bool) -> Result<(i32, Vec<Output>), String> {
    let words: Vec<CString> =
        def.command.iter().map(|w| CString::new(w.as_str())).collect::<Result<_, _>>().map_err(|_| "command contains NUL")?;
    let mut environment = vec![
        format!("HOME={}", account.home),
        format!("USER={}", account.name),
        format!("LOGNAME={}", account.name),
        "PATH=/usr/sbin:/usr/bin:/sbin:/bin".to_string(),
    ];
    if capture && login_terminal(def).is_some() {
        environment.push("BREENIX_SERVICE_LOG=1".into());
    }
    if let Ok(term) = std::env::var("TERM") {
        environment.push(format!("TERM={}", term));
    }
    if def.name == DESKTOP {
        environment.extend(crate::init_bwm_environment::bwm_environment(|key| std::env::var(key).ok()));
        if let Some(path) = std::env::var_os("BREENIX_STARTUP_TRACE_DIR") {
            environment.push(format!("BREENIX_STARTUP_TRACE_DIR={}", path.to_string_lossy()));
        }
    }
    let environment: Vec<CString> =
        environment.into_iter().map(CString::new).collect::<Result<_, _>>().map_err(|_| "environment contains NUL")?;
    let path = words[0].as_bytes_with_nul().to_vec();
    let mut argv: Vec<*const u8> = words.iter().map(|w| w.as_ptr().cast()).collect();
    argv.push(core::ptr::null());
    let mut envp: Vec<*const u8> = environment.iter().map(|e| e.as_ptr().cast()).collect();
    envp.push(core::ptr::null());
    let mut outputs = Vec::new();
    let mut writers = Vec::new();
    if capture {
        for stream in ["stdout", "stderr"] {
            let (read, write) = libbreenix::io::pipe2(libbreenix::io::status_flags::O_CLOEXEC)
                .map_err(|e| format!("log pipe: {}", e))?;
            let reader = unsafe { std::fs::File::from_raw_fd(read.raw() as i32) };
            libbreenix::io::fcntl(read, libbreenix::io::fcntl_cmd::F_SETFL,
                libbreenix::io::status_flags::O_NONBLOCK as i64).map_err(|e| format!("log reader: {}", e))?;
            outputs.push(Output { reader, stream, lines: Lines::new(), ended: false });
            writers.push(OwnedFd::new(write));
        }
    }
    // The writer closes on successful exec; setup and exec failures send an
    // error instead. Bound the wait so a stalled child cannot wedge init.
    let (read, write) = libbreenix::io::pipe2(libbreenix::io::status_flags::O_CLOEXEC | libbreenix::io::status_flags::O_NONBLOCK)
        .map_err(|e| format!("exec pipe: {}", e))?;
    let mut reader = unsafe { std::fs::File::from_raw_fd(read.raw() as i32) };
    let writer = OwnedFd::new(write);
    match process::fork().map_err(|e| format!("fork: {}", e))? {
        ForkResult::Child => {
            drop(reader);
            drop(outputs);
            let fail = |why: String, code: i32| -> ! {
                let _ = libbreenix::io::write(writer.fd(), why.as_bytes());
                process::exit(code);
            };
            for (output, target) in writers.iter().zip([Fd::STDOUT, Fd::STDERR]) {
                if let Err(e) = libbreenix::io::dup2(output.fd(), target) { fail(format!("log output: {}", e), 126); }
            }
            drop(writers);
            // Getty acquires its terminal. Other services, bdm among them (its bwm
            // reads the input stream), get EOF on stdin.
            if login_terminal(def).is_none() {
                let redirect = || -> Result<(), String> {
                    let input = OwnedFd::new(libbreenix::fs::open("/dev/null", libbreenix::fs::O_RDONLY)
                        .map_err(|e| format!("open service stdin: {}", e))?);
                    libbreenix::io::dup2(input.fd(), Fd::STDIN).map_err(|e| format!("service stdin: {}", e))?;
                    Ok(())
                };
                if let Err(why) = redirect() {
                    fail(why, 126);
                }
            }
            // A session of its own tells init which processes are the service's.
            if login_terminal(def).is_none() {
                if let Err(why) = process::setsid() { fail(format!("setsid: {}", why), 126); }
            }
            if let Err(why) = account::become_account(account, &mut System) {
                fail(format!("cannot become {}: {}", account.name, why), 126);
            }
            if let Err(why) = process::chdir(b"/\0") {
                fail(format!("chdir: {}", why), 126);
            }
            default_signals();
            let error = process::execve(&path, argv.as_ptr(), envp.as_ptr());
            fail(format!("exec {}: {:?}", def.command[0], error.err()), 127);
        }
        ForkResult::Parent(pid) => {
            drop(writer);
            drop(writers);
            let deadline = now_ms() + REQUEST_MS;
            let mut buffer = [0u8; 512];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => return Ok((pid.raw() as i32, outputs)),
                    Ok(n) => return Err(String::from_utf8_lossy(&buffer[..n]).into_owned()),
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock && now_ms() < deadline => {
                        let _ = libbreenix::time::sleep_ms(1);
                    }
                    Err(why) => {
                        let _ = signal::kill(pid.raw() as i32, signal::SIGKILL);
                        return Err(format!("exec acknowledgement: {}", why));
                    }
                }
            }
        }
    }
}

/// Give a child of init the default action of each signal, with none blocked, before it
/// runs its program. exec(2) keeps what is ignored: SIGPIPE, which Rust's runtime ignores
/// in init, and SIGHUP, which init ignores when it lets go of the console.
pub fn default_signals() {
    for number in 1..=64 {
        // SIGKILL and SIGSTOP take no action of their own.
        let _ = signal::sigaction(number, Some(&signal::Sigaction::default_action()), None);
    }
    let _ = signal::sigprocmask(signal::SIG_SETMASK, Some(&0), None);
}

/// Run by the services suite as a non-root service with no terminal input.
pub fn check_service_io() {
    use libbreenix::io::{fcntl, fcntl_cmd, status_flags};
    let mut byte = [0u8; 1];
    for fd in [Fd::STDIN, Fd::STDOUT, Fd::STDERR] {
        let flags = fcntl(fd, fcntl_cmd::F_GETFL, 0).expect("service descriptor flags");
        fcntl(fd, fcntl_cmd::F_SETFL, flags | status_flags::O_NONBLOCK as i64).expect("nonblocking service descriptor");
        let result = unsafe {
            libbreenix::syscall::raw::syscall3(libbreenix::syscall::nr::READ, fd.raw(), byte.as_mut_ptr() as u64, 1)
        } as i64;
        assert_eq!(result, if fd == Fd::STDIN { 0 } else { -9 }, "service console input on {:?}", fd);
    }
    println!("service-io-ok");
}
