//! POSIX process priority, descriptor inheritance, and terminal handoff.
use super::{
    abi::{FD_CLOEXEC, PRIO_PGRP, PRIO_PROCESS, PRIO_USER},
    checked,
};
pub use super::{
    abi::{LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN},
    usage::{reap, Usage},
};
use crate::signal::{sigaction, sigmask, Sigaction, Signal, SignalSet};
use crate::{
    flag_word,
    shell::{foreground_group, own_group, set_foreground_group},
    FlagWord,
};
use std::{
    io,
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::process::CommandExt,
    },
    process::Command,
};

#[derive(Clone, Copy)]
#[repr(i32)]
pub enum Scope {
    Process = PRIO_PROCESS,
    Group = PRIO_PGRP,
    User = PRIO_USER,
}

pub fn getpriority(scope: Scope, id: u32) -> io::Result<i32> {
    extern "C" {
        fn getpriority(which: i32, who: u32) -> i32;
    }
    // Only errno tells a failure from a nice value of -1.
    crate::errno::clear();
    // SAFETY: getpriority(2) takes two integers. Std has no priorities.
    let nice = unsafe { getpriority(scope as i32, id) };
    if nice == -1 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(0) {
            return Err(error);
        }
    }
    Ok(nice)
}

pub fn setpriority(scope: Scope, id: u32, nice: i32) -> io::Result<()> {
    extern "C" {
        fn setpriority(which: i32, who: u32, nice: i32) -> i32;
    }
    // SAFETY: setpriority(2) takes three integers. Std has no priorities.
    checked(unsafe { setpriority(scope as i32, id, nice) })
}

pub fn flock(fd: BorrowedFd<'_>, operation: i32) -> io::Result<()> {
    super::launch::lock_number(fd.as_raw_fd(), operation)
}

pub fn inherit(fd: i32, close: bool) -> io::Result<()> {
    // Preserve unrelated descriptor flags.
    let flags = flag_word(fd, FlagWord::GetDescriptor, 0)?;
    let next = if close {
        flags | FD_CLOEXEC
    } else {
        flags & !FD_CLOEXEC
    };
    flag_word(fd, FlagWord::SetDescriptor, next).map(|_| ())
}

/// Block before spawn. Only the foreground owner may lend its terminal
/// to the new group. The returned function also handles spawn failure.
pub fn monitor(cmd: &mut Command, mask: u64, foreground: bool) -> io::Result<impl FnOnce()> {
    let group = own_group();
    let tty = if foreground {
        None
    } else {
        cmd.process_group(0);
        (0..3).find(|&fd| foreground_group(fd) == group)
    };
    let mut blocked = SignalSet(mask);
    if tty.is_some() {
        blocked.insert(Signal::TTOU);
    }
    let old = blocked.block()?;
    for n in 1..=64 {
        if mask & sigmask(n) == 0 {
            continue;
        }
        // Both BSD hosts can discard default SIGCHLD before the wait.
        let action = Sigaction::default();
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let action = if n == crate::signal::SIGCHLD {
            Sigaction::counted()
        } else {
            action
        };
        if let Err(error) = sigaction(n, Some(&action), None) {
            old.restore()?;
            return Err(error);
        }
    }
    // Std joins the new group before it runs this callback.
    // SAFETY: the callback owns integers and makes only getpgrp, tcsetpgrp,
    // and signal-mask calls, so it neither allocates nor takes a lock after
    // the fork. Std has no safe hook between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if let Some(fd) = tty {
                set_foreground_group(fd, own_group())?;
            }
            old.restore()
        });
    }
    Ok(move || {
        if let Some(fd) = tty {
            // Keep TTOU blocked until the supervisor is back in the foreground.
            let _ = set_foreground_group(fd, group);
        }
        let _ = old.restore();
    })
}
