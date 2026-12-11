//! Several suites in one boot (docs/suites/README.md, "Several suites in one boot").
//!
//! The launcher writes the suite ids, comma-separated, to [`LIST`] and boots the first
//! as PID 1. Each suite runs exactly as it does alone and prints the same lines. Around
//! them the runner prints `SUITE_SEQUENCE` records, and once a suite's DONE is out it
//! hands PID 1 to the next suite with exec:
//!
//! ```text
//! SUITE_SEQUENCE BEGIN suites=<id>,<id>,... baseline=<entries> memfree=<kB> heapfree=<kB>
//! SUITE_SEQUENCE RESET <id> removed=<n> changed=<n>[ paths=<path>,...] appended=<n>[ logs=<path>,...][ retained=<n>] tcp=<n> tcpwait=<ms> memfree=<kB> heapfree=<kB>
//! SUITE_SEQUENCE RESET_KEEP <id> <bundle-path>
//! SUITE_SEQUENCE RESET <id> FAIL <why>
//! SUITE_SEQUENCE FRAMES <id> <a line of /proc/breenix/frames>
//! SUITE_SEQUENCE READY <id>
//! SUITE_SEQUENCE STALLED <id> cases=<reported>/<total>
//! SUITE_SEQUENCE FAIL exec <id>
//! SUITE_SEQUENCE DONE suites=<n>
//! ```
//!
//! - Before the first suite's START the runner records the root filesystem as the boot
//!   left it in [`BASELINE`]: each path's type, permission bits, owner and size, with a
//!   content hash for symlinks and regular files of at most [`HASHED_BYTES`] and the
//!   modification time for larger files. `/proc` and `/dev` are left out, except the
//!   POSIX shared memory and message queue names in `/dev/shm` and `/dev/mqueue`. When a
//!   later suite's own boot starts after init's boot work (users) and this boot's PID 1
//!   is a suite, the first suite does that work (empty /tmp and /run, reconcile /etc)
//!   before it records the baseline.
//! - Before each later suite's START it puts the root back: what earlier suites created
//!   is removed, and a recorded path that is missing or differs is named in RESET (the
//!   runner kept no copy to restore it from). Verified appends to pre-existing regular
//!   files under `/var/log` are running state: RESET reports them separately and leaves
//!   them intact. Disk-only UI bundles, their markers and their ancestor directories stay
//!   for raw-disk scoring. Other differences remain changes. A RESET with `changed` above 0, or a RESET
//!   FAIL, means the suite did not start from the state its own boot gives it.
//! - Before each later suite's START it also waits, up to [`TCP_DRAIN_MS`], until
//!   `/proc/net/tcp` lists no listener or connection: an earlier suite's connections stay
//!   in TIME_WAIT for 60 seconds and keep their ports. RESET says how many were left
//!   (`tcp`, which must be 0) and how long it waited (`tcpwait`).
//! - Between suites PID 1 is the only process, descriptors 0-2 the only open ones, each
//!   signal has its default action and is unblocked, and no interval timer is armed.
//!   Exec gives the next suite a fresh address space and the environment the kernel gave
//!   the first. PID numbers, the page cache and kernel memory carry over. BEGIN and RESET report the free memory and kernel heap
//!   `/proc/meminfo` shows as each suite starts, so memory an earlier suite left
//!   allocated is visible, and the FRAMES lines after them name the code that
//!   allocated the frames in use and what became of process page tables.
//! - A watchdog ends a suite without progress after [`STALL_MS`]. A running case with
//!   a longer declared window keeps its own bound through teardown. SIGALRM from
//!   ITIMER_REAL prints STALLED with the cases reported so far
//!   and hands off to the next suite. The handler uses system calls only, since the
//!   runner may have been anywhere when it fired. A suite whose kernel stops altogether
//!   cannot be moved past; the launcher's own stall watchdog ends that boot.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::string::String;
use std::sync::OnceLock;
use std::vec::Vec;

use crate::io;
use crate::process::{self, WNOHANG};
use crate::signal::{self, Itimerval, Sigaction, Timeval, ITIMER_REAL, SIGALRM, SIGKILL, SIGSTOP, SIG_SETMASK};
use crate::types::Fd;

/// The suite ids, comma-separated, in the order they run.
pub const LIST: &str = "/etc/breenix/suite-sequence";
/// Suites whose own boot starts after init's boot work: the kernel runs them as
/// `/sbin/init suite <path>` (kernel/src/main.rs, kernel/src/main_aarch64.rs), and init,
/// as PID 1, empties /tmp and /run and reconciles /etc before it execs them
/// (`etc_reconcile::prepare`). A desktop sequence entry is init's own `sequence` mode,
/// which does no boot work, so gui-apps is not listed.
const AFTER_BOOT_WORK: [&str; 1] = ["users"];
/// The root filesystem as the first suite found it.
pub const BASELINE: &str = "/etc/breenix/suite-baseline";
pub(super) const DISK_ONLY_MARKER: &str = "retention.disk-only";
const RETENTION_BUNDLE: &str = "retention.bundle";
// Resolved once per process. PID 1 neither reads the private environment nor
// changes its installed paths. A scoped sequence also owns its executable links.
struct SequencePaths {
    list: std::path::PathBuf,
    baseline: std::path::PathBuf,
    executables: std::path::PathBuf,
    shares: std::path::PathBuf,
    desktop_shares: std::path::PathBuf,
}

fn sequence_paths() -> &'static SequencePaths {
    static PATHS: OnceLock<SequencePaths> = OnceLock::new();
    PATHS.get_or_init(|| {
        if process::getpid().is_ok_and(|pid| pid.raw() != 1) {
            if let Some(directory) = std::env::var_os("BREENIX_SUITE_SEQUENCE_DIR") {
                let directory = std::path::PathBuf::from(directory);
                return SequencePaths {
                    list: directory.join("suite-sequence"),
                    baseline: directory.join("suite-baseline"),
                    shares: directory.join("shares"),
                    desktop_shares: directory.join("desktop-shares"),
                    executables: directory,
                };
            }
        }
        SequencePaths { list: LIST.into(), baseline: BASELINE.into(), executables: "/sbin".into(),
            shares: "/etc/shares".into(), desktop_shares: "/etc/breenix/desktop-shares".into() }
    })
}

/// Default time a suite may go without reporting a case. A longer declared case
/// window temporarily takes precedence while the case runs.
pub const STALL_MS: u64 = 90_000;
/// Regular files up to this size are compared by content; larger ones by size and
/// modification time.
pub const HASHED_BYTES: u64 = 64 * 1024;
/// How many changed paths or appended logs a RESET record names in each list.
const PATHS_SHOWN: usize = 8;
/// The descriptors closed before exec: each one a process can hold (below the kernel's MAX_FDS).
const MAX_FDS: u64 = 4096;
/// How long the hand-off waits for killed processes to be reaped.
const REAP_MS: u64 = 2000;
/// How long a reset waits for the earlier suites' TCP connections to end: TIME_WAIT and
/// an orphan's FIN_WAIT2 each last 60 seconds.
pub const TCP_DRAIN_MS: u64 = 70_000;

static MEMBER: AtomicBool = AtomicBool::new(false);
static RUNNER_PID: AtomicU64 = AtomicU64::new(0);
/// Set once this suite is part of a sequence: cases' children then reset SIGALRM.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// When the watchdog may end the suite, in monotonic nanoseconds.
static STALL_AT_NS: AtomicU64 = AtomicU64::new(0);
/// Cases reported so far and the suite's total, for STALLED.
static REPORTED: AtomicU32 = AtomicU32::new(0);
static TOTAL: AtomicU32 = AtomicU32::new(0);
/// This suite's id and the prepared exec commands for suites after it.
static ID: OnceLock<String> = OnceLock::new();
struct Command { id: String, path: Vec<u8>, args: Vec<Vec<u8>> }
static AFTER: OnceLock<Vec<Command>> = OnceLock::new();
/// The number of suites in the sequence.
static COUNT: AtomicU32 = AtomicU32::new(0);

/// This suite's place in the sequence the launcher wrote, or no place when the boot runs
/// it alone (no list, or a list without it).
pub fn read(id: &str) -> Option<(Vec<String>, usize)> {
    let text = std::fs::read_to_string(&sequence_paths().list).ok()?;
    let ids: Vec<String> = text.trim_end().split(',').map(String::from).collect();
    let index = ids.iter().position(|other| other == id)?;
    Some((ids, index))
}

/// True for the runner explicitly marked by its PID 1 sequence owner.
pub fn is_member() -> bool {
    process::getpid().is_ok_and(|pid| pid.raw() != 1)
        && std::env::var_os("BREENIX_SUITE_SEQUENCE_MEMBER").is_some_and(|value| value == "1")
}

fn configure(ids: &[String], index: usize) {
    // Init owns desktop sequences without entering the suite argument parser.
    let hostkeys = super::hostkey_method().map(String::from).or_else(|| {
        let args: Vec<String> = std::env::args().skip(1).collect();
        args.windows(2).find(|pair| pair[0] == "--hostkeys").map(|pair| pair[1].clone())
    });
    let desktop = std::fs::read_to_string(sequence_paths().list.with_file_name("desktop-suite")).ok();
    let _ = ID.set(ids[index].clone());
    let _ = AFTER.set(ids[index + 1..].iter().map(|id| {
        let suite = std::format!("{}/suite-{id}\0", sequence_paths().executables.display()).into_bytes();
        let (path, mut args) = if desktop.as_deref().is_some_and(|name| name.trim_end() == id) {
            let init = b"/sbin/init\0".to_vec();
            (init.clone(), vec![init, b"sequence\0".to_vec(), suite])
        } else {
            (suite.clone(), vec![suite])
        };
        if let Some(method) = &hostkeys {
            args.push(b"--hostkeys\0".to_vec());
            let mut method = method.as_bytes().to_vec();
            method.push(0);
            args.push(method);
        }
        Command { id: id.clone(), path, args }
    }).collect());
    COUNT.store(ids.len() as u32, Ordering::Relaxed);
}

// A staged desktop table belongs to its entry, not to the other suites' baseline.
fn park_desktop_shares() -> Result<(), String> {
    let paths = sequence_paths();
    if !std::fs::read_to_string(paths.list.with_file_name("desktop-suite"))
        .is_ok_and(|id| id.trim_end() == "gui-apps") { return Ok(()); }
    if paths.desktop_shares.exists() {
        return Err("desktop shares parking path already exists".into());
    }
    match std::fs::rename(&paths.shares, &paths.desktop_shares) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(std::format!("park desktop shares: {e}")),
    }
}

/// Activate the parked table after owner baseline/reset and before desktop services.
/// RESET removes this entry's copy; the parked baseline remains available.
pub fn activate_desktop_shares() -> Result<(), String> {
    let paths = sequence_paths();
    if !paths.desktop_shares.try_exists().map_err(|e| std::format!("desktop shares: {e}"))? {
        return Ok(());
    }
    std::fs::copy(&paths.desktop_shares, &paths.shares).map(|_| ())
        .map_err(|e| std::format!("activate desktop shares: {e}"))
}

/// Each suite starts from the state its own boot gives it. When this boot's PID 1 was
/// a suite rather than init, a later suite in [`AFTER_BOOT_WORK`] would find what init
/// clears in its own boot (the image's `/run` and `/tmp` fixtures), and the baseline
/// would keep it there. So the first owner does init's boot work before it records the
/// baseline. Only a PID 1 runner does ([`RUNNER_PID`], set by [`prepare`]): a scoped
/// sequence shares a running system's /tmp, /run and /etc, which init's own rule leaves
/// alone for a child, and init's desktop owner (RUNNER_PID 0) did this work itself.
fn boot_work(ids: &[String], root: &Path) -> Result<(), String> {
    let later = ids.get(1..).unwrap_or(&[]);
    if !later.iter().any(|id| AFTER_BOOT_WORK.contains(&id.as_str())) { return Ok(()); }
    if RUNNER_PID.load(Ordering::Relaxed) != 1 { return Ok(()); }
    crate::etc_reconcile::prepare(root).map(|_| ()).map_err(|why| std::format!("init boot work: {why}"))
}

/// Prepare the filesystem as the PID 1 owner, before starting services.
pub fn prepare_owner(ids: &[String], index: usize) {
    configure(ids, index);
    let failed_memory = take_memory_failure(&ids[index]);
    if index == 0 {
        if let Err(error) = park_desktop_shares() {
            emit(&std::format!("SUITE_SEQUENCE RESET {} FAIL {error}", ids[index]));
            return;
        }
        if let Err(error) = boot_work(ids, Path::new("/")) {
            emit(&std::format!("SUITE_SEQUENCE RESET {} FAIL {error}", ids[index]));
            return;
        }
        let entries = record_baseline("/");
        emit(&std::format!("SUITE_SEQUENCE BEGIN suites={} baseline={}{}", ids.join(","), entries, memory()));
        frames(&ids[index]);
    } else {
        match reset("/") {
            Ok(reset) => {
                // The wait is bounded below the watchdog's period, which restarts first.
                progress();
                let id = &ids[index];
                emit(&(reset.record(id) + &drain_tcp() + &memory()));
                for path in &reset.retained {
                    emit(&std::format!("SUITE_SEQUENCE RESET_KEEP {id} {}", path.escape_debug()));
                }
            }
            Err(why) => emit(&std::format!("SUITE_SEQUENCE RESET {} FAIL {why}", ids[index])),
        }
        frames(&ids[index]);
        if failed_memory { mapping_cache(&ids[index]); }
    }
}

/// Arm the case watchdog and prepare the owner filesystem unless this is a member.
pub fn prepare(ids: &[String], index: usize, total: usize) {
    let member = is_member();
    MEMBER.store(member, Ordering::Relaxed);
    RUNNER_PID.store(process::getpid().map_or(0, |pid| pid.raw()), Ordering::Relaxed);
    configure(ids, index);
    TOTAL.store(total as u32, Ordering::Relaxed);
    ACTIVE.store(true, Ordering::Relaxed);
    let _ = signal::sigaction(SIGALRM, Some(&Sigaction::new(on_alarm)), None);
    progress();
    if !member { prepare_owner(ids, index); }
    // The walk is not the suite's progress: its own watchdog period starts at START.
    progress();
}

/// Wait until `/proc/net/tcp` lists no listener or connection, up to [`TCP_DRAIN_MS`]:
/// ` tcp=<rows left> tcpwait=<ms>`, or an explicit FAIL when TCP state cannot be read.
pub(super) fn drain_tcp() -> String {
    let start = monotonic_ns();
    loop {
        let Ok(text) = std::fs::read_to_string("/proc/net/tcp") else { return String::from(" FAIL cannot read /proc/net/tcp") };
        let rows = text.lines().skip(1).filter(|line| !line.trim().is_empty()).count();
        let waited = (monotonic_ns() - start) / 1_000_000;
        if rows == 0 || waited >= TCP_DRAIN_MS {
            return std::format!(" tcp={rows} tcpwait={waited}");
        }
        let _ = crate::time::sleep_ms(250);
    }
}

/// ` memfree=<kB> heapfree=<kB>` from `/proc/meminfo` (MemFree, KernelHeapFree), or
/// an empty string when it cannot be read.
fn memory() -> String {
    let Ok(text) = std::fs::read_to_string("/proc/meminfo") else { return String::new() };
    let field = |name: &str| text.lines()
        .find_map(|line| line.strip_prefix(name)?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok());
    match (field("MemFree:"), field("KernelHeapFree:")) {
        (Some(free), Some(heap)) => std::format!(" memfree={free}kB heapfree={heap}kB"),
        _ => String::new(),
    }
}

/// `SUITE_SEQUENCE FRAMES <id> ...`: the frames in use as the suite starts and the code
/// that allocated them, one record per line of `/proc/breenix/frames`.
fn frames(id: &str) {
    let Ok(text) = std::fs::read_to_string("/proc/breenix/frames") else { return };
    for line in text.lines() {
        emit(&std::format!("SUITE_SEQUENCE FRAMES {id} {line}"));
    }
}

fn memory_failure_path() -> std::path::PathBuf {
    sequence_paths().baseline.with_file_name("suite-memory-failure")
}

/// Pass the failure to the next sequence owner, including across the desktop
/// member's exit and init's subsequent exec.
pub(super) fn record_memory_failure(id: &str) {
    use std::io::Write;

    let Some(next) = AFTER.get().and_then(|commands| commands.first()) else { return };
    let result = std::fs::OpenOptions::new().write(true).create_new(true)
        .open(memory_failure_path()).and_then(|mut file| file.write_all(next.id.as_bytes()));
    if let Err(error) = result {
        emit(&std::format!("SUITE_MEMORY_DETAIL {id} after reset_cache_unavailable={error}"));
    }
}

fn take_memory_failure(id: &str) -> bool {
    let path = memory_failure_path();
    let Ok(next) = std::fs::read_to_string(&path) else { return false };
    let _ = std::fs::remove_file(path);
    next == id
}

fn mapping_cache(id: &str) {
    match std::fs::read_to_string("/proc/breenix/mapping-cache") {
        Ok(text) => {
            for line in text.lines() {
                emit(&std::format!("SUITE_SEQUENCE RESET_CACHE {id} {line}"));
            }
        }
        Err(error) => emit(&std::format!("SUITE_SEQUENCE RESET_CACHE {id} unavailable={error}")),
    }
}

/// The suite started or finished a case: restart the watchdog. Counts a finished case
/// when `reported` is set.
pub fn progress_after(reported: usize) {
    REPORTED.store(reported as u32, Ordering::Relaxed);
    progress();
}

/// Allow a long case's own watchdog and teardown to finish before ending its suite.
pub(super) fn case_started(window_ms: u64) {
    if window_ms > STALL_MS {
        arm_progress(window_ms);
    }
}

fn progress() {
    arm_progress(STALL_MS);
}

fn arm_progress(ms: u64) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let due = monotonic_ns().saturating_add(ms.saturating_mul(1_000_000));
    STALL_AT_NS.store(due, Ordering::Relaxed);
    arm(ms);
}

/// In a case's child: SIGALRM back to its default action, as a case run alone finds it.
pub fn in_child() {
    if ACTIVE.load(Ordering::Relaxed) {
        let _ = signal::sigaction(SIGALRM, Some(&Sigaction::default()), None);
    }
}

/// After the suite's DONE: run the next suite in PID 1. Returns only after the last suite,
/// once DONE for the whole sequence is printed.
pub fn finish() {
    if MEMBER.load(Ordering::Relaxed) {
        arm(0);
        ACTIVE.store(false, Ordering::Relaxed);
        return;
    }
    hand_off();
}

extern "C" fn on_alarm(_: i32) {
    // A case's child before it reset SIGALRM, or a SIGALRM some case sent PID 1, is
    // not the watchdog.
    if !process::getpid().is_ok_and(|pid| pid.raw() == RUNNER_PID.load(Ordering::Relaxed)
        && (pid.raw() == 1 || MEMBER.load(Ordering::Relaxed))) {
        return;
    }
    let now = monotonic_ns();
    let due = STALL_AT_NS.load(Ordering::Relaxed);
    if now < due {
        arm((due - now).div_ceil(1_000_000));
        return;
    }
    let mut line = Line::new();
    line.text("SUITE_SEQUENCE STALLED ").text(ID.get().map_or("", String::as_str)).text(" cases=")
        .number(REPORTED.load(Ordering::Relaxed) as u64).text("/").number(TOTAL.load(Ordering::Relaxed) as u64);
    line.emit();
    if MEMBER.load(Ordering::Relaxed) { process::exit(1); }
    hand_off();
    // The last suite stalled: DONE is out, and PID 1 stays, reaping.
    loop {
        let mut status = 0;
        while process::waitpid(-1, &mut status, WNOHANG).is_ok_and(|pid| pid.raw() != 0) {}
        let _ = crate::time::sleep_ms(250);
    }
}

/// Clean PID 1 and exec the next suite that starts; system calls only, so it is safe
/// from the watchdog's handler. Returns after printing DONE when no suite is left.
fn hand_off() {
    arm(0);
    ACTIVE.store(false, Ordering::Relaxed);
    let after = AFTER.get().map_or(&[][..], Vec::as_slice);
    if let Some(next) = after.first() {
        if !reap_all() {
            let mut line = Line::new();
            line.text("SUITE_SEQUENCE RESET ").text(&next.id).text(" FAIL processes outlived SIGKILL");
            line.emit();
        }
        let default = Sigaction::default();
        for sig in 1..=64 {
            if sig != SIGKILL && sig != SIGSTOP {
                let _ = signal::sigaction(sig, Some(&default), None);
            }
        }
        for fd in 3..MAX_FDS {
            let _ = io::close(Fd::from_raw(fd));
        }
        let none = 0u64;
        let _ = signal::sigprocmask(SIG_SETMASK, Some(&none), None);
    }
    for command in after {
        // Exec returns only when the next suite could not start; try the one after it.
        let mut argv = [core::ptr::null(); 6];
        for (slot, arg) in argv.iter_mut().zip(&command.args) {
            *slot = arg.as_ptr();
        }
        let _ = process::execv(&command.path, argv.as_ptr());
        let mut line = Line::new();
        line.text("SUITE_SEQUENCE FAIL exec ").text(&command.id);
        line.emit();
    }
    let mut line = Line::new();
    line.text("SUITE_SEQUENCE DONE suites=").number(COUNT.load(Ordering::Relaxed) as u64);
    line.emit();
}

/// The argument that starts a suite binary as the exited-runner census (DEV-351(3)(ii)).
pub(super) const EXITED_CENSUS_ARG: &str = "--memory-exited-census";

/// DIAGNOSTIC (DEV-351(3)(ii)): after the last suite's failed memory verdict, replace
/// PID 1's image with the suite binary in its census mode, cleaned as [`hand_off`]
/// cleans PID 1 for a next suite, so the census reads memory with the runner's image,
/// threads and descriptors gone. `suites` is the sequence's length, 0 for a suite booted
/// alone. Returns only when exec fails.
pub(super) fn exec_exited_census(id: &str, suites: usize) {
    arm(0);
    ACTIVE.store(false, Ordering::Relaxed);
    let _ = reap_all();
    let default = Sigaction::default();
    for sig in 1..=64 {
        if sig != SIGKILL && sig != SIGSTOP {
            let _ = signal::sigaction(sig, Some(&default), None);
        }
    }
    for fd in 3..MAX_FDS {
        let _ = io::close(Fd::from_raw(fd));
    }
    let none = 0u64;
    let _ = signal::sigprocmask(SIG_SETMASK, Some(&none), None);
    let path = std::format!("{}/suite-{id}\0", sequence_paths().executables.display()).into_bytes();
    let flag = std::format!("{EXITED_CENSUS_ARG}\0").into_bytes();
    let count = std::format!("{suites}\0").into_bytes();
    let argv = [path.as_ptr(), flag.as_ptr(), count.as_ptr(), core::ptr::null()];
    let _ = process::execv(&path, argv.as_ptr());
    emit(&std::format!("SUITE_MEMORY_EXITED {id} VALUE exec_failed=1"));
}

/// Kill each process but PID 1 and reap them; false when some outlived SIGKILL.
fn reap_all() -> bool {
    if process::getpid().is_ok_and(|pid| pid.raw() != 1) {
        return super::descendants::sweep_descendants().is_none();
    }
    reap_all_pid_one()
}

fn reap_all_pid_one() -> bool {
    let start = monotonic_ns();
    let mut killed_at = 0;
    loop {
        let now = monotonic_ns();
        if killed_at == 0 || now >= killed_at + 250_000_000 {
            let _ = signal::kill(-1, SIGKILL);
            killed_at = now;
        }
        let mut status = 0;
        match process::waitpid(-1, &mut status, WNOHANG) {
            Err(_) => return true,
            Ok(pid) if pid.raw() != 0 => continue,
            Ok(_) => {}
        }
        if now >= start + REAP_MS * 1_000_000 {
            return false;
        }
        let _ = process::yield_now();
    }
}

/// Arm ITIMER_REAL to fire once after `ms`, or disarm it with 0.
fn arm(ms: u64) {
    let value = Itimerval {
        it_interval: Timeval { tv_sec: 0, tv_usec: 0 },
        it_value: Timeval { tv_sec: (ms / 1000) as i64, tv_usec: (ms % 1000 * 1000) as i64 },
    };
    let _ = signal::setitimer(ITIMER_REAL, &value, None);
}

fn monotonic_ns() -> u64 {
    crate::time::now_monotonic().map_or(0, |ts| ts.as_nanos() as u64)
}

fn emit(line: &str) {
    let mut out = Line::new();
    out.text(line);
    out.emit();
}

/// One serial record built without allocating, written with one write that starts
/// with a newline (as the suite's own records are). Longer text is cut.
struct Line {
    bytes: [u8; 512],
    len: usize,
}

impl Line {
    fn new() -> Line {
        let mut line = Line { bytes: [0; 512], len: 1 };
        line.bytes[0] = b'\n';
        line
    }

    fn text(&mut self, text: &str) -> &mut Line {
        let room = self.bytes.len() - 1 - self.len;
        let take = text.len().min(room);
        self.bytes[self.len..self.len + take].copy_from_slice(&text.as_bytes()[..take]);
        self.len += take;
        self
    }

    fn number(&mut self, mut value: u64) -> &mut Line {
        let mut digits = [0u8; 20];
        let mut at = digits.len();
        loop {
            at -= 1;
            digits[at] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        self.text(core::str::from_utf8(&digits[at..]).unwrap_or("0"))
    }

    fn emit(&mut self) {
        self.bytes[self.len] = b'\n';
        super::write_record(Fd::STDOUT, &self.bytes[..self.len + 1]);
    }
}

/// One recorded path: its type (`d`, `f`, `l` or `o`), permission bits, owner, size,
/// and the content hash or modification time that stands for its content.
#[derive(PartialEq)]
struct Entry {
    kind: char,
    mode: u32,
    uid: u32,
    gid: u32,
    size: u64,
    stamp: u64,
}

fn describe(path: &Path, meta: &std::fs::Metadata) -> Entry {
    let kind = if meta.is_dir() { 'd' } else if meta.file_type().is_symlink() { 'l' } else if meta.is_file() { 'f' } else { 'o' };
    let stamp = match kind {
        'f' if meta.size() <= HASHED_BYTES => std::fs::read(path).map_or(0, |bytes| fnv(&bytes)),
        'f' => (meta.mtime() as u64).wrapping_mul(1_000_000_000).wrapping_add(meta.mtime_nsec() as u64),
        'l' => std::fs::read_link(path).map_or(0, |target| fnv(target.as_os_str().as_encoded_bytes())),
        _ => 0,
    };
    // A directory's size and times change with its entries, which are compared themselves.
    let size = if kind == 'd' { 0 } else { meta.size() };
    Entry { kind, mode: meta.mode() & 0o7777, uid: meta.uid(), gid: meta.gid(), size, stamp }
}

enum Comparison { Same, Changed, Appended }

fn compare(path: &str, recorded: &Entry, meta: Option<&std::fs::Metadata>) -> Comparison {
    let file = Path::new(path).to_path_buf();
    let now = meta.map(|meta| describe(&file, meta));
    if now.as_ref() == Some(recorded) {
        return Comparison::Same;
    }
    if let Some(now) = now {
        if path.starts_with("/var/log/") && recorded.kind == 'f' && now.kind == 'f'
            && recorded.mode == now.mode && recorded.uid == now.uid && recorded.gid == now.gid
            && recorded.size <= HASHED_BYTES && now.size >= recorded.size
            && prefix_hash(&file, recorded.size) == Some(recorded.stamp)
        {
            return Comparison::Appended;
        }
    }
    Comparison::Changed
}

/// Hash the recorded prefix, rejecting short reads and I/O errors.
fn prefix_hash(path: &Path, mut remaining: u64) -> Option<u64> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut buf = [0u8; 4096];
    while remaining > 0 {
        let limit = remaining.min(buf.len() as u64) as usize;
        let count = file.read(&mut buf[..limit]).ok()?;
        if count == 0 { return None; }
        for &byte in &buf[..count] {
            hash = (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
        remaining -= count as u64;
    }
    Some(hash)
}

/// 64-bit FNV-1a.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &b| (hash ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Whether the walk leaves `path` out: the kernel's pseudo-filesystems (but for the
/// IPC names, walked as roots of their own) and the baseline itself.
fn skipped(path: &str) -> bool {
    path == "/proc" || path == "/dev" || Path::new(path) == sequence_paths().baseline
}

/// Visit each path beneath the root, leaving foreign filesystems at their mount point.
/// The IPC directories are walked separately when the root is `/`.
fn walk(root: &str, visit: &mut dyn FnMut(&str, Option<std::fs::Metadata>, bool) -> bool) {
    fn under(dir: &str, device: u64,
             visit: &mut dyn FnMut(&str, Option<std::fs::Metadata>, bool) -> bool) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let mut names: Vec<String> = entries.filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        for name in names {
            let path = if dir == "/" { std::format!("/{name}") } else { std::format!("{dir}/{name}") };
            if skipped(&path) { continue; }
            let meta = std::fs::symlink_metadata(&path).ok();
            let is_dir = meta.as_ref().is_some_and(|meta| meta.is_dir());
            let mounted = meta.as_ref().is_some_and(|meta| is_dir && meta.dev() != device);
            if visit(&path, meta, mounted) && is_dir && !mounted {
                under(&path, device, visit);
            }
        }
    }
    let roots: &[&str] = if root == "/" { &[root, "/dev/shm", "/dev/mqueue"] } else { &[root] };
    for root in roots {
        if let Ok(meta) = std::fs::symlink_metadata(root) {
            under(root, meta.dev(), visit);
        }
    }
}

/// Write the baseline; returns how many paths it holds.
fn record_baseline(root: &str) -> usize {
    let mut text = String::new();
    let mut count = 0;
    walk(root, &mut |path, meta, mounted| {
        // A name that cannot be written on one line is not part of the image.
        if path.contains(['\n', '\r']) {
            return false;
        }
        let entry = meta.map_or(Entry { kind: '?', mode: 0, uid: 0, gid: 0, size: 0, stamp: 0 },
                                |meta| describe(Path::new(path), &meta));
        let entry = if mounted { Entry { kind: 'm', ..entry } } else { entry };
        text.push_str(&std::format!("{} {:o} {} {} {} {:x} {path}\n",
            entry.kind, entry.mode, entry.uid, entry.gid, entry.size, entry.stamp));
        count += 1;
        true
    });
    match std::fs::write(&sequence_paths().baseline, text) {
        Ok(()) => count,
        Err(_) => 0,
    }
}

fn load_baseline() -> Result<BTreeMap<String, Entry>, String> {
    let text = std::fs::read_to_string(&sequence_paths().baseline).map_err(|error| std::format!("cannot read {}: {error}", sequence_paths().baseline.display()))?;
    let mut entries = BTreeMap::new();
    for line in text.lines() {
        let mut fields = line.splitn(7, ' ');
        let mut next = || fields.next().ok_or_else(|| std::format!("malformed baseline line {line:?}"));
        let kind = next()?.chars().next().unwrap_or('?');
        let mode = u32::from_str_radix(next()?, 8).map_err(|_| std::format!("malformed baseline line {line:?}"))?;
        let uid = next()?.parse().map_err(|_| std::format!("malformed baseline line {line:?}"))?;
        let gid = next()?.parse().map_err(|_| std::format!("malformed baseline line {line:?}"))?;
        let size = next()?.parse().map_err(|_| std::format!("malformed baseline line {line:?}"))?;
        let stamp = u64::from_str_radix(next()?, 16).map_err(|_| std::format!("malformed baseline line {line:?}"))?;
        let path = next()?;
        entries.insert(String::from(path), Entry { kind, mode, uid, gid, size, stamp });
    }
    if entries.is_empty() {
        return Err(String::from("the baseline is empty"));
    }
    Ok(entries)
}

/// What a reset removed, kept, or could not put back.
struct Reset {
    removed: usize,
    changed: Vec<String>,
    appended: Vec<String>,
    retained: Vec<String>,
}

impl Reset {
    fn record(&self, id: &str) -> String {
        let mut line = std::format!("SUITE_SEQUENCE RESET {id} removed={} changed={}", self.removed, self.changed.len());
        if !self.changed.is_empty() {
            let shown: Vec<&str> = self.changed.iter().take(PATHS_SHOWN).map(String::as_str).collect();
            line.push_str(&std::format!(" paths={}", shown.join(",")));
        }
        line.push_str(&std::format!(" appended={}", self.appended.len()));
        if !self.appended.is_empty() {
            let shown: Vec<&str> = self.appended.iter().take(PATHS_SHOWN).map(String::as_str).collect();
            line.push_str(&std::format!(" logs={}", shown.join(",")));
        }
        if !self.retained.is_empty() {
            line.push_str(&std::format!(" retained={}", self.retained.len()));
        }
        line
    }
}

/// Remove what earlier suites created; name recorded paths that are missing or differ.
fn reset(root: &str) -> Result<Reset, String> {
    let baseline = load_baseline()?;
    let mut seen = BTreeSet::new();
    let mut result = Reset { removed: 0, changed: Vec::new(), appended: Vec::new(), retained: Vec::new() };
    let ui_artifacts = Path::new(root).join("var/uitest");
    let mut new_dirs = Vec::new();
    walk(root, &mut |path, meta, mounted| {
        if mounted {
            seen.insert(String::from(path));
            let current = meta.as_ref().map(|meta| Entry { kind: 'm', ..describe(Path::new(path), meta) });
            if baseline.get(path).is_none_or(|recorded| current.as_ref() != Some(recorded)) {
                result.changed.push(std::format!("{path}(mounted)"));
            }
            return false;
        }
        let Some(recorded) = baseline.get(path) else {
            if meta.as_ref().is_some_and(|meta| meta.is_dir()) {
                new_dirs.push(String::from(path));
                return true;
            }
            let file = Path::new(path);
            if let Some(meta) = meta.filter(|meta| {
                meta.is_file() && file.strip_prefix(&ui_artifacts)
                    .is_ok_and(|relative| relative.components().count() == 4)
            }) {
                if file.ends_with(RETENTION_BUNDLE)
                    && std::fs::symlink_metadata(file.with_file_name(DISK_ONLY_MARKER))
                        .is_ok_and(|marker| marker.is_file() && marker.len() == 0)
                {
                    result.retained.push(String::from(path));
                    return false;
                }
                if file.ends_with(DISK_ONLY_MARKER) && meta.len() == 0
                    && std::fs::symlink_metadata(file.with_file_name(RETENTION_BUNDLE))
                        .is_ok_and(|bundle| bundle.is_file())
                {
                    return false;
                }
            }
            match std::fs::remove_file(path) {
                Ok(()) => result.removed += 1,
                Err(_) => result.changed.push(std::format!("{path}(left)")),
            }
            return false;
        };
        seen.insert(String::from(path));
        match compare(path, recorded, meta.as_ref()) {
            Comparison::Same => {},
            Comparison::Changed => result.changed.push(String::from(path)),
            Comparison::Appended => result.appended.push(String::from(path)),
        }
        true
    });
    let bundle_dirs: BTreeSet<&Path> = result.retained.iter()
        .flat_map(|path| Path::new(path).ancestors().skip(1))
        .collect();
    for path in new_dirs.iter().rev().filter(|path| !bundle_dirs.contains(Path::new(path))) {
        match std::fs::remove_dir(path) {
            Ok(()) => result.removed += 1,
            Err(_) => result.changed.push(std::format!("{path}(left)")),
        }
    }
    for path in baseline.keys() {
        if !seen.contains(path) && !result.changed.iter().any(|changed| {
            let ancestor = changed.strip_suffix("(mounted)").unwrap_or(changed);
            path.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('/'))
        }) {
            result.changed.push(std::format!("{path}(missing)"));
        }
    }
    Ok(result)
}
