//! POSIX process priority, descriptor inheritance, and terminal handoff.
use super::{
    abi::{FD_CLOEXEC, F_GETFD, F_SETFD, PRIO_PGRP, PRIO_PROCESS, PRIO_USER},
    checked,
    directory::errno_slot,
};
pub use super::{
    abi::{LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN},
    usage::{reap, Usage},
};
use crate::signal::{sigaction, sigmask, Sigaction, Signal, SignalSet};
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
    // SAFETY: getpriority(2) takes scalar arguments. Clear the calling
    // thread's errno because -1 is also a valid nice value.
    unsafe {
        let errno = errno_slot();
        *errno = 0;
        let nice = getpriority(scope as i32, id);
        if nice == -1 && *errno != 0 {
            Err(io::Error::from_raw_os_error(*errno))
        } else {
            Ok(nice)
        }
    }
}

pub fn setpriority(scope: Scope, id: u32, nice: i32) -> io::Result<()> {
    extern "C" {
        fn setpriority(which: i32, who: u32, nice: i32) -> i32;
    }
    // SAFETY: setpriority(2) takes only scalar arguments.
    checked(unsafe { setpriority(scope as i32, id, nice) })
}

pub fn flock(fd: BorrowedFd<'_>, operation: i32) -> io::Result<()> {
    super::launch::lock_number(fd.as_raw_fd(), operation)
}

pub fn inherit(fd: i32, close: bool) -> io::Result<()> {
    // SAFETY: fcntl(2) validates fd. Preserve unrelated descriptor flags.
    unsafe {
        let flags = crate::fcntl(fd, F_GETFD);
        checked(flags)?;
        let next = if close {
            flags | FD_CLOEXEC
        } else {
            flags & !FD_CLOEXEC
        };
        checked(crate::fcntl(fd, F_SETFD, next))
    }
}

/// Block before spawn. Only the foreground owner may lend its terminal
/// to the new group. The returned function also handles spawn failure.
pub fn monitor(cmd: &mut Command, mask: u64, foreground: bool) -> io::Result<impl FnOnce()> {
    extern "C" {
        fn getpgrp() -> i32;
        fn tcgetpgrp(fd: i32) -> i32;
        fn tcsetpgrp(fd: i32, group: i32) -> i32;
    }
    // SAFETY: getpgrp(2) and tcgetpgrp(3) use no pointers.
    let group = unsafe { getpgrp() };
    let tty = if foreground {
        None
    } else {
        cmd.process_group(0);
        (0..3).find(|&fd| unsafe { tcgetpgrp(fd) } == group)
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
        // An inherited ignore would survive exec. On macOS a default
        // SIGCHLD can be discarded before the first wait registers.
        let action = Sigaction::default();
        #[cfg(target_os = "macos")]
        let action = if n == crate::signal::SIGCHLD {
            extern "C" fn child_exited(_: i32) {}
            Sigaction::new(child_exited)
        } else {
            action
        };
        if let Err(error) = sigaction(n, Some(&action), None) {
            old.restore()?;
            return Err(error);
        }
    }
    // SAFETY: process_group has run before pre_exec. Only async-signal-safe
    // process, terminal, and signal-mask calls run in the child.
    unsafe {
        cmd.pre_exec(move || {
            if let Some(fd) = tty {
                checked(tcsetpgrp(fd, getpgrp()))?;
            }
            old.restore()
        });
    }
    Ok(move || {
        if let Some(fd) = tty {
            // SAFETY: tcsetpgrp(3) validates both numbers. Keep TTOU
            // blocked until the supervisor is back in the foreground.
            unsafe {
                tcsetpgrp(fd, group);
            }
        }
        let _ = old.restore();
    })
}
