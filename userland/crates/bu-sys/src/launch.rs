//! Descriptor and signal setup for single-threaded command launchers.
#[cfg(target_os = "breenix")]
use super::process;
use super::{descriptor, os_error, signal::*};
#[cfg(target_os = "linux")]
pub use crate::os::abi::{
    signals::wait_signal,
    tty::{controlling_stdout, inherit, session},
};
use libbreenix::{io as fd, types::Fd};
#[cfg(target_os = "breenix")]
use std::time::Duration;
use std::{
    io,
    os::{fd::AsFd, unix::process::CommandExt},
    process::Command,
};
pub fn redirect(from: &impl AsFd, to: u32) -> io::Result<()> {
    fd::dup2(descriptor(from.as_fd()), Fd::from_raw(to.into()))
        .map(|_| ())
        .map_err(os_error)
}
pub fn ignore_hangup() -> io::Result<()> {
    sigaction(
        SIGHUP,
        Some(&Sigaction {
            handler: SIG_IGN,
            ..Default::default()
        }),
        None,
    )
}

/// Keep the reader alive until its pager has restored the terminal.
/// Catch before spawn to cover even a pager that runs before spawn returns.
/// POSIX exec resets caught signals and preserves inherited ignores.
pub fn with_pager_signals(run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    extern "C" fn catch(_: i32) {}

    fn protect(sig: i32, run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        // SAFETY: catch is a static C signal handler and does no work.
        let old = unsafe { super::signal(sig, catch as *const () as usize) };
        if old == super::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
        let restore = || {
            // SAFETY: restore this signal's previous disposition.
            if unsafe { super::signal(sig, old) } == super::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        };
        if old == SIG_IGN as usize {
            restore()?;
            return run();
        }
        let result = run();
        restore()?;
        result
    }

    protect(SIGINT, || protect(SIGQUIT, run))
}

pub fn group_leader() -> io::Result<bool> {
    Ok(libbreenix::process::getpgrp().map_err(os_error)?.raw() == u64::from(std::process::id()))
}
#[cfg(target_os = "breenix")]
pub fn session(ctty: bool) -> io::Result<()> {
    process::setsid()?;
    if ctty {
        use libbreenix::{
            error::Error,
            syscall::{nr, raw},
        };
        // SAFETY: TIOCSCTTY takes a scalar. Request takeover for setsid -c,
        // leaving permission and ownership checks to the kernel.
        let result = unsafe { raw::syscall3(nr::IOCTL, 0, super::os::tty::request::TIOCSCTTY, 1) };
        Error::from_syscall(result as i64).map_err(os_error)?;
    }
    Ok(())
}
pub fn new_session(cmd: &mut Command, ctty: bool) {
    // SAFETY: only scalar system calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || session(ctty));
    }
}
#[cfg(target_os = "breenix")]
pub fn inherit(fd: i32, close: bool) -> io::Result<()> {
    let fd = Fd::from_raw(fd as u64);
    let flags = fd::fcntl_getfd(fd).map_err(os_error)? as i32;
    let bit = fd::fd_flags::FD_CLOEXEC;
    fd::fcntl_setfd(fd, if close { flags | bit } else { flags & !bit })
        .map(|_| ())
        .map_err(os_error)
}
pub fn lock_number(number: i32, op: i32) -> io::Result<()> {
    // SAFETY: flock(2) checks even an unopened descriptor. No Rust borrow is forged.
    if unsafe { super::flock(number, op) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
/// Block before spawn so even an immediately exiting child is observable.
pub fn monitor(cmd: &mut Command, mask: u64, foreground: bool) -> io::Result<impl FnOnce()> {
    use super::os::tty::{tcgetpgrp, tcsetpgrp};
    let group = libbreenix::process::getpgrp().map_err(os_error)?.raw() as i32;
    let tty = if foreground {
        None
    } else {
        cmd.process_group(0);
        // Never take the terminal from a different foreground job.
        (0..3)
            .map(Fd::from_raw)
            .find(|&fd| tcgetpgrp(fd).ok() == Some(group))
    };
    // Both the child taking the terminal and the parent reclaiming it
    // call tcsetpgrp from a background group.
    let mut blocked = SignalSet(mask);
    if tty.is_some() {
        blocked.insert(Signal::TTOU);
    }
    let old = blocked.block()?;
    // An ignored disposition survives exec. Reset monitored signals while
    // blocked so the supervisor can wait for them and COMMAND receives them.
    for signal in 1..=64 {
        if mask & (1 << (signal - 1)) != 0 {
            sigaction(signal, Some(&Sigaction::default()), None)?;
        }
    }
    // SAFETY: only process, terminal, and signal syscalls before exec.
    unsafe {
        cmd.pre_exec(move || {
            if let Some(fd) = tty {
                let child = libbreenix::process::getpid().map_err(os_error)?;
                tcsetpgrp(fd, child.raw() as i32).map_err(os_error)?;
            }
            old.restore()
        });
    }
    Ok(move || {
        if let Some(fd) = tty {
            let _ = tcsetpgrp(fd, group);
        }
    })
}
#[cfg(target_os = "breenix")]
pub fn wait_signal(mask: u64, remaining: Option<Duration>) -> io::Result<Option<i32>> {
    use libbreenix::{
        error::Error,
        syscall::{nr, raw},
    };
    let ts = remaining.map(|d| libbreenix::types::Timespec {
        tv_sec: i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: d.subsec_nanos().into(),
    });
    let ptr = ts.as_ref().map_or(0, |t| t as *const _ as u64);
    // SAFETY: rt_sigtimedwait(2), live mask and optional timespec, no siginfo.
    let r = unsafe { raw::syscall4(nr::SIGTIMEDWAIT, &mask as *const _ as u64, 0, ptr, 8) };
    match Error::from_syscall(r as i64).map_err(os_error) {
        Ok(n) => Ok(Some(n as i32)),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e),
    }
}

/// After prepare_case_child's setsid, stdout is the new PTY slave even
/// when stdin is a pipe. TIOCSCTTY does not request a takeover.
#[cfg(target_os = "breenix")]
pub fn controlling_stdout(cmd: &mut Command) {
    // SAFETY: only an ioctl and scalar errno conversion after fork.
    unsafe {
        cmd.pre_exec(|| super::os::tty::set_controlling_terminal(Fd::STDOUT).map_err(os_error));
    }
}

pub fn on_exit(cleanup: extern "C" fn()) -> io::Result<()> {
    extern "C" {
        fn atexit(f: extern "C" fn()) -> i32;
    }
    // SAFETY: the callback has the atexit(3) ABI and static lifetime.
    if unsafe { atexit(cleanup) } == 0 {
        Ok(())
    } else {
        Err(io::Error::other("atexit"))
    }
}
