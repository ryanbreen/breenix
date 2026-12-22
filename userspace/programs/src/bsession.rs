//! bsession, a desktop session's leader (`docs/users/login.md`, "Desktop logins").
//!
//! bdm starts it as the logged-in account, in a new session, with the session's
//! environment. It starts bwm, waits for bwm's first composed desktop, then starts
//! each program of the autostart list (`~/.config/breenix/autostart`, or
//! `/etc/session-autostart` when the user has no list). It restarts bwm after
//! a crash, keeping the clients' windows, and ends the session when bwm exits to
//! log out, when bwm crashes three times running within five seconds of starting,
//! or on SIGTERM: it sends SIGTERM to its process group, waits up to five seconds
//! for its children, and exits. bdm then ends whatever is left.
#[path = "bsession/autostart.rs"]
mod autostart;
#[path = "session_exit.rs"]
mod session_exit;

use libbreenix::errno::Errno;
use libbreenix::error::Error;
use libbreenix::process::{self, ForkResult};
use libbreenix::signal::{self, Sigaction};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};

const BWM: &str = "/usr/bin/bwm";
const SYSTEM_LIST: &str = "/etc/session-autostart";
const USER_LIST: &str = ".config/breenix/autostart";
/// A bwm that ends this soon after starting has failed quickly.
const QUICK_MS: u64 = 5_000;
/// Quick failures in a row that end the session.
const CRASH_LOOP: u32 = 3;
const GRACE_MS: u64 = 5_000;
const READY_MS: u64 = 5_000;

static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn geteuid() -> u32;
}

/// The first SIGTERM passes to the process group, so bwm ending wakes the wait
/// even when the signal lands just before it; the copy bsession receives itself
/// finds STOP set and goes no further.
extern "C" fn on_term(_: i32) {
    if !STOP.swap(true, Ordering::SeqCst) {
        let _ = signal::kill(0, signal::SIGTERM);
    }
}

fn now_ms() -> u64 {
    libbreenix::time::now_monotonic().map_or(0, |t| (t.as_nanos() / 1_000_000) as u64)
}

/// Start `argv` (an absolute path first) as a child with bsession's environment.
fn spawn(argv: &[Vec<u8>]) -> Result<u64, String> {
    let strings: Vec<CString> = argv.iter().map(|word| CString::new(word.as_slice()))
        .collect::<Result<_, _>>().map_err(|_| "a NUL byte in an argument")?;
    let mut pointers: Vec<*const u8> = strings.iter().map(|s| s.as_ptr().cast()).collect();
    pointers.push(core::ptr::null());
    match process::fork().map_err(|e| format!("fork: {e:?}"))? {
        ForkResult::Child => {
            let _ = signal::sigaction(signal::SIGTERM, Some(&Sigaction::default_action()), None);
            let _ = process::execv(strings[0].as_bytes_with_nul(), pointers.as_ptr());
            eprintln!("[bsession] exec {} failed", String::from_utf8_lossy(&argv[0]));
            process::exit(127)
        }
        ForkResult::Parent(pid) => Ok(pid.raw()),
    }
}

/// Wait until `bwm` holds the compositor claim and has presented a frame, so the
/// first clients do not contend with the desktop's own start.
fn wait_ready(bwm: u64) -> bool {
    let began = now_ms();
    loop {
        let mut status = libbreenix::window::abi::CompositorStatus::default();
        if libbreenix::window::call(libbreenix::window::abi::op::COMPOSITOR_STATUS, &mut status).is_ok()
            && u64::from(status.owner) == bwm && status.presented != 0 {
            return true;
        }
        let mut exit = 0;
        // bwm is the only child yet, so any child that has exited is bwm.
        if matches!(process::waitpid(-1, &mut exit, process::WNOHANG), Ok(pid) if pid.raw() != 0) {
            return false;
        }
        if STOP.load(Ordering::SeqCst) || now_ms().saturating_sub(began) >= READY_MS {
            return false;
        }
        let _ = libbreenix::time::sleep_ms(50);
    }
}

/// The autostart list: the user's own when it exists, else the system's.
fn autostart() -> Vec<Vec<Vec<u8>>> {
    let user = std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(USER_LIST));
    let (path, text) = match user.as_ref().and_then(|path| std::fs::read(path).ok().map(|t| (path.clone(), t))) {
        Some(found) => found,
        None => match std::fs::read(SYSTEM_LIST) {
            Ok(text) => (SYSTEM_LIST.into(), text),
            Err(why) => {
                println!("[bsession] {SYSTEM_LIST}: {why}");
                return Vec::new();
            }
        },
    };
    autostart::parse(&text).into_iter().filter_map(|line| match line {
        autostart::Line::Command(argv) => Some(argv),
        autostart::Line::Skipped { line, why } => {
            println!("[bsession] {}:{line}: skipped: {why}", path.display());
            None
        }
    }).collect()
}

/// SIGTERM to the process group (bsession's own handler only notes it), then
/// reap children for up to `GRACE_MS`, a bound kept by the clock alone.
fn end_session() {
    STOP.store(true, Ordering::SeqCst);
    let _ = signal::kill(0, signal::SIGTERM);
    let end = now_ms() + GRACE_MS;
    loop {
        let mut status = 0;
        match process::waitpid(-1, &mut status, process::WNOHANG) {
            Ok(pid) if pid.raw() != 0 => continue,
            Err(Error::Os(Errno::EINTR)) => continue,
            Err(_) => break,
            Ok(_) if now_ms() >= end => {
                println!("[bsession] children outlived SIGTERM; bdm ends them");
                break;
            }
            Ok(_) => {
                let _ = libbreenix::time::sleep_ms(20);
            }
        }
    }
}

fn main() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { geteuid() } == 0 {
        eprintln!("bsession: a desktop session never runs as root");
        std::process::exit(1);
    }
    if let Err(e) = signal::sigaction(signal::SIGTERM, Some(&Sigaction::new(on_term)), None) {
        eprintln!("bsession: sigaction SIGTERM: {e:?}");
        std::process::exit(1);
    }
    let start_bwm = || spawn(&[BWM.as_bytes().to_vec()]).map(|pid| (pid, now_ms()));
    let (mut bwm, mut started) = match start_bwm() {
        Ok(started) => started,
        Err(why) => {
            println!("[bsession] bwm: {why}");
            std::process::exit(1);
        }
    };
    println!("[bsession] bwm {bwm}");
    if wait_ready(bwm) {
        for argv in autostart() {
            match spawn(&argv) {
                Ok(pid) => println!("[bsession] started {} ({pid})", String::from_utf8_lossy(&argv[0])),
                Err(why) => println!("[bsession] {}: {why}", String::from_utf8_lossy(&argv[0])),
            }
        }
    } else {
        println!("[bsession] bwm did not present a desktop within {READY_MS} ms; no autostart");
    }
    let mut quick_failures = 0;
    while !STOP.load(Ordering::SeqCst) {
        let mut status = 0;
        let pid = match process::waitpid(-1, &mut status, 0) {
            Ok(pid) => pid.raw(),
            Err(Error::Os(Errno::EINTR)) => continue,
            Err(e) => {
                println!("[bsession] wait: {e:?}");
                break;
            }
        };
        if pid != bwm {
            continue;
        }
        let exited = status & 0x7f == 0;
        if exited && (status >> 8) & 0xff == session_exit::LOGOUT {
            println!("[bsession] log out");
            break;
        }
        quick_failures = if now_ms().saturating_sub(started) < QUICK_MS { quick_failures + 1 } else { 0 };
        if quick_failures >= CRASH_LOOP {
            println!("[bsession] bwm failed {quick_failures} times in a row within {QUICK_MS} ms of starting; ending the session");
            break;
        }
        println!("[bsession] bwm ended (wait status {status}); restarting it");
        match start_bwm() {
            Ok(next) => (bwm, started) = next,
            Err(why) => {
                println!("[bsession] bwm: {why}");
                break;
            }
        }
    }
    end_session();
    println!("[bsession] session over");
}
