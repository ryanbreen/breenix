//! Descriptor and signal setup for single-threaded command launchers.
#[cfg(target_os = "breenix")]
use super::process;
use super::{descriptor, os_error, signal::*};
use libbreenix::{io as fd, types::Fd};
#[cfg(target_os = "breenix")]
use std::time::Duration;
use std::{
    io,
    os::{fd::AsFd, unix::process::CommandExt},
    process::Command,
};
pub fn redirect(from: &impl AsFd, to: u32) -> io::Result<()> {
    // A higher number could belong to a File elsewhere in the process.
    if to > 2 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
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

pub use crate::pager::{share_descriptor, spawn_shielded, with_pager_signals};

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
        // Request takeover for setsid -c, leaving permission and ownership
        // checks to the kernel.
        // SAFETY: TIOCSCTTY takes an integer, not a pointer. Std cannot set a
        // controlling terminal.
        let result = unsafe { raw::syscall3(nr::IOCTL, 0, super::os::tty::request::TIOCSCTTY, 1) };
        Error::from_syscall(result as i64).map_err(os_error)?;
    }
    Ok(())
}
pub fn new_session(cmd: &mut Command, ctty: bool) {
    // SAFETY: the callback owns a bool and makes only the setsid and ioctl
    // system calls, so it neither allocates nor takes a lock after the fork.
    // Std can start a child's group but not its session.
    unsafe { cmd.pre_exec(move || session(ctty)) };
}
/// Make the child's working directory its root directory before exec
/// (chroot(2)), so the program and the paths it opens resolve inside that tree.
/// Set the working directory with `Command::current_dir`, which std applies
/// first. Needs a privileged parent.
#[cfg(target_os = "breenix")]
pub fn root_at_working_dir(cmd: &mut Command) {
    // SAFETY: the callback captures no state and makes one chroot system call
    // on a static path, so it neither allocates nor takes a lock after the
    // fork. Std has no hook between fork and exec without unsafe.
    unsafe { cmd.pre_exec(|| process::chroot(c".")) };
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
    crate::lock_descriptor(number, op)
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
    // SAFETY: the callback owns integers and makes only process, terminal,
    // and signal-mask system calls, so it neither allocates nor takes a lock
    // after the fork. Std has no safe hook between fork and exec.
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
    // SAFETY: rt_sigtimedwait(2) only reads the live mask, whose size is the
    // last argument, and a live timespec or null. The null record is skipped.
    // Std cannot wait for a signal.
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
    // SAFETY: the callback captures no state and makes one ioctl system call,
    // so it neither allocates nor takes a lock after the fork. Std cannot set a
    // child's terminal.
    unsafe {
        cmd.pre_exec(|| super::os::tty::set_controlling_terminal(Fd::STDOUT).map_err(os_error));
    }
}
