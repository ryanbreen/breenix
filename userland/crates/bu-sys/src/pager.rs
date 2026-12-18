//! Keep a parent alive across the keyboard signals meant for its child.
use crate::{
    set_disposition,
    signal::{sigaction, SIGINT, SIGQUIT, SIG_IGN},
    Handler,
};
use std::{
    io,
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::process::CommandExt,
    },
    process::{Child, Command},
};

/// Keep the reader alive until its pager has restored the terminal.
/// Catch before spawn to cover even a pager that runs before spawn returns.
/// POSIX exec resets caught signals and preserves inherited ignores.
pub fn with_pager_signals(run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    extern "C" fn catch(_: i32) {}

    fn protect(sig: i32, run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let old = set_disposition(sig, Handler::call(catch))?;
        let restore = || sigaction(sig, Some(&old), None);
        if old.handler == SIG_IGN {
            restore()?;
            return run();
        }
        let result = run();
        restore()?;
        result
    }

    protect(SIGINT, || protect(SIGQUIT, run))
}

/// Ignore the keyboard signals in this process from before the child can
/// run. Only the child gets the original dispositions, including signals
/// ignored by the caller.
pub fn spawn_shielded(command: &mut Command) -> io::Result<Child> {
    for sig in [SIGINT, SIGQUIT] {
        let old = set_disposition(sig, SIG_IGN)?;
        // SAFETY: the callback owns plain values and calls only sigaction(2)
        // and sigsetops(3), which are async-signal-safe, so it cannot meet a
        // lock held at the fork. Std cannot set a child's signal dispositions.
        unsafe { command.pre_exec(move || sigaction(sig, Some(&old), None)) };
    }
    command.spawn()
}

/// Leave this descriptor open in the next child. The caller's own copy
/// stays close-on-exec, so no other child inherits it.
pub fn share_descriptor(command: &mut Command, fd: BorrowedFd<'_>) {
    let fd = fd.as_raw_fd();
    // SAFETY: the callback owns one integer and calls only fcntl(2), which
    // is async-signal-safe and fails on a number that is no longer open.
    // Std passes only standard descriptors to a child.
    unsafe { command.pre_exec(move || crate::launch::inherit(fd, false)) };
}

/// Run `cleanup` when the process exits normally.
pub fn on_exit(cleanup: extern "C" fn()) -> io::Result<()> {
    extern "C" {
        fn atexit(f: extern "C" fn()) -> i32;
    }
    // SAFETY: atexit(3) keeps the pointer to a function with static lifetime
    // and the required ABI. Std has no exit hook.
    if unsafe { atexit(cleanup) } == 0 {
        Ok(())
    } else {
        Err(io::Error::other("atexit"))
    }
}
