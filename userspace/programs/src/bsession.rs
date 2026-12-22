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
use libbreenix::io;
use libbreenix::signal::{self, Sigaction};
use libbreenix::types::Fd;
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
/// Where bwm finds the write end of its readiness pipe, and the variable naming it.
/// bwm writes one byte there once its first desktop is presented and its sockets
/// are open. COMPOSITOR_STATUS answers only root, the claim's holder, and owners
/// of registered windows, so bsession cannot read bwm's readiness from it.
const READY_FD: u64 = 3;
const READY_ENV: &str = "BREENIX_READY_FD";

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
/// With `ready`, the child gets that pipe's write end as `READY_FD`, named by
/// `BREENIX_READY_FD`; the pipe's ends close on exec in the other children.
fn spawn(argv: &[Vec<u8>], ready: Option<Fd>) -> Result<u64, String> {
    let strings: Vec<CString> = argv.iter().map(|word| CString::new(word.as_slice()))
        .collect::<Result<_, _>>().map_err(|_| "a NUL byte in an argument")?;
    let mut pointers: Vec<*const u8> = strings.iter().map(|s| s.as_ptr().cast()).collect();
    pointers.push(core::ptr::null());
    match process::fork().map_err(|e| format!("fork: {e:?}"))? {
        ForkResult::Child => {
            let _ = signal::sigaction(signal::SIGTERM, Some(&Sigaction::default_action()), None);
            if let Some(write) = ready {
                // dup2 onto itself keeps close-on-exec, so that case clears it instead.
                let placed = if write.raw() == READY_FD {
                    io::fcntl_setfd(write, 0).map(|_| ())
                } else {
                    io::dup2(write, Fd::from_raw(READY_FD)).map(|_| ())
                };
                if let Err(e) = placed {
                    eprintln!("[bsession] readiness descriptor: {e:?}");
                    process::exit(127);
                }
                std::env::set_var(READY_ENV, READY_FD.to_string());
            }
            let _ = process::execv(strings[0].as_bytes_with_nul(), pointers.as_ptr());
            eprintln!("[bsession] exec {} failed", String::from_utf8_lossy(&argv[0]));
            process::exit(127)
        }
        ForkResult::Parent(pid) => Ok(pid.raw()),
    }
}

/// What `wait_ready` saw.
enum Readiness {
    /// bwm wrote its readiness byte.
    Presented,
    /// The bound passed, SIGTERM arrived, or bwm closed the pipe without the byte.
    Missing,
    /// bwm exited first, with this wait status, which the main loop then handles.
    Exited(i32),
}

/// Wait for bwm's readiness byte on `ready`, so the first clients do not contend
/// with the desktop's own start.
fn wait_ready(ready: Fd) -> Readiness {
    let began = now_ms();
    loop {
        let mut exit = 0;
        // bwm is the only child yet, so any child that has exited is bwm.
        if matches!(process::waitpid(-1, &mut exit, process::WNOHANG), Ok(pid) if pid.raw() != 0) {
            return Readiness::Exited(exit);
        }
        let waited = now_ms().saturating_sub(began);
        if STOP.load(Ordering::SeqCst) || waited >= READY_MS {
            return Readiness::Missing;
        }
        let mut fds = [io::PollFd { fd: ready.raw() as i32, events: io::poll_events::POLLIN, revents: 0 }];
        let slice = (READY_MS - waited).min(50) as i32;
        if !matches!(io::poll(&mut fds, slice), Ok(n) if n > 0) {
            continue;
        }
        let mut byte = [0u8; 1];
        match io::read(ready, &mut byte) {
            Ok(1) => return Readiness::Presented,
            Err(Error::Os(Errno::EINTR)) => continue,
            // End of file: bwm closed the pipe without the byte; its exit reaches the main loop.
            _ => return Readiness::Missing,
        }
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
    let start_bwm = |ready| spawn(&[BWM.as_bytes().to_vec()], ready).map(|pid| (pid, now_ms()));
    // Both ends close on exec; spawn places the write end at READY_FD for bwm alone.
    let (ready, ready_write) = match io::pipe2(io::status_flags::O_CLOEXEC) {
        Ok(pipe) => pipe,
        Err(e) => {
            println!("[bsession] readiness pipe: {e:?}");
            std::process::exit(1);
        }
    };
    let first = start_bwm(Some(ready_write));
    let _ = io::close(ready_write);
    let (mut bwm, mut started) = match first {
        Ok(started) => started,
        Err(why) => {
            println!("[bsession] bwm: {why}");
            std::process::exit(1);
        }
    };
    println!("[bsession] bwm {bwm}");
    let mut early_exit = None;
    match wait_ready(ready) {
        Readiness::Presented => {
            for argv in autostart() {
                match spawn(&argv, None) {
                    Ok(pid) => println!("[bsession] started {} ({pid})", String::from_utf8_lossy(&argv[0])),
                    Err(why) => println!("[bsession] {}: {why}", String::from_utf8_lossy(&argv[0])),
                }
            }
        }
        Readiness::Missing => println!("[bsession] bwm did not report a presented desktop within {READY_MS} ms; no autostart"),
        Readiness::Exited(status) => {
            println!("[bsession] bwm exited before its desktop was ready; no autostart");
            early_exit = Some(status);
        }
    }
    let _ = io::close(ready);
    let mut quick_failures = 0;
    while !STOP.load(Ordering::SeqCst) {
        let (pid, status) = match early_exit.take() {
            Some(status) => (bwm, status),
            None => {
                let mut status = 0;
                match process::waitpid(-1, &mut status, 0) {
                    Ok(pid) => (pid.raw(), status),
                    Err(Error::Os(Errno::EINTR)) => continue,
                    Err(e) => {
                        println!("[bsession] wait: {e:?}");
                        break;
                    }
                }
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
        match start_bwm(None) {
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
