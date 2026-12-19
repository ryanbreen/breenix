//! The signal handlers that commands can install. A handler interrupts
//! arbitrary code, so it may only use atomics and async-signal-safe calls.
//! Safe Rust cannot check that, so the handlers are in this crate and its
//! public functions do not accept one.
use crate::{
    signal::{sigaction, Sigaction, SA_RESTART, SIGCHLD, SIGUSR1, SIGUSR2},
    Handler,
};
use std::{
    io,
    sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed},
};

// Indexed by signal number, which ends at 64.
static CAUGHT: [AtomicU32; 65] = [const { AtomicU32::new(0) }; 65];

pub(crate) extern "C" fn count(sig: i32) {
    if let Some(caught) = CAUGHT.get(sig as usize) {
        caught.fetch_add(1, Relaxed);
    }
}

/// How often `Sigaction::counted` has caught this signal. The count wraps,
/// so compare it with an earlier one.
pub fn caught(sig: i32) -> u32 {
    CAUGHT
        .get(sig as usize)
        .map_or(0, |caught| caught.load(Relaxed))
}

/// xargs -P: USR1 raises the number of parallel jobs, and USR2 lowers it.
/// A limit of 0 turns it off.
pub mod job_limit {
    use super::*;

    static LIMIT: AtomicUsize = AtomicUsize::new(1);

    extern "C" fn adjust(sig: i32) {
        // SIGCHLD only has to interrupt a wait.
        if sig == SIGCHLD {
            return;
        }
        let _ = LIMIT.fetch_update(Relaxed, Relaxed, |n| {
            Some(match sig {
                SIGUSR1 if n != 0 => (n + 1).min(i32::MAX as usize),
                SIGUSR2 if n == 0 => i32::MAX as usize - 1,
                SIGUSR2 => n.saturating_sub(1).max(1),
                _ => n,
            })
        });
    }

    /// Set the limit, then catch USR1, USR2, and CHLD.
    pub fn install(limit: usize) -> io::Result<()> {
        LIMIT.store(limit, Relaxed);
        let action = Sigaction {
            flags: SA_RESTART,
            handler: Handler::call(adjust),
            ..Sigaction::default()
        };
        for sig in [SIGUSR1, SIGUSR2, SIGCHLD] {
            sigaction(sig, Some(&action), None)?;
        }
        Ok(())
    }

    pub fn get() -> usize {
        LIMIT.load(Relaxed)
    }
}

/// Restore the terminal's modes on a signal and at exit, for screen programs.
pub mod guard {
    use super::*;
    use crate::{
        screen::{reraise, restore_foreground},
        signal::*,
        terminal::cc,
        Termios,
    };
    use std::{
        os::fd::{AsRawFd, BorrowedFd},
        sync::{
            atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering},
            OnceLock,
        },
    };

    static RESIZED: AtomicBool = AtomicBool::new(false);
    static SUSPEND: AtomicBool = AtomicBool::new(false);
    static STOP: AtomicI32 = AtomicI32::new(0);
    // Publish a complete snapshot before entering raw mode. No locks,
    // allocation, or borrowed Rust pointers in signal context.
    static FD: AtomicI32 = AtomicI32::new(-1);
    static FLAGS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
    static SPEEDS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    static LINE: AtomicU8 = AtomicU8::new(0);
    static CC: [AtomicU8; cc::NCCS] = [const { AtomicU8::new(0) }; cc::NCCS];
    static EXIT: OnceLock<bool> = OnceLock::new();

    /// Restore these modes from now on.
    pub fn publish(fd: BorrowedFd<'_>, t: Termios) {
        SPEEDS[0].store(t.c_ispeed, Relaxed);
        SPEEDS[1].store(t.c_ospeed, Relaxed);
        for (word, value) in FLAGS
            .iter()
            .zip([t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag])
        {
            word.store(value, Relaxed);
        }
        LINE.store(t.c_line, Relaxed);
        for (slot, c) in CC.iter().zip(t.c_cc) {
            slot.store(c, Relaxed);
        }
        FD.store(fd.as_raw_fd(), Ordering::Release);
    }

    extern "C" fn restore() {
        let fd = FD.load(Ordering::Acquire);
        if fd < 0 {
            return;
        }
        let [c_iflag, c_oflag, c_cflag, c_lflag] = FLAGS.each_ref().map(|a| a.load(Relaxed));
        let t = Termios {
            c_iflag,
            c_oflag,
            c_cflag,
            c_lflag,
            c_line: LINE.load(Relaxed),
            c_cc: CC.each_ref().map(|a| a.load(Relaxed)),
            c_ispeed: SPEEDS[0].load(Relaxed),
            c_ospeed: SPEEDS[1].load(Relaxed),
        };
        restore_foreground(fd, &t);
    }

    extern "C" fn notify(sig: i32) {
        if sig == SIGWINCH {
            RESIZED.store(true, Relaxed)
        } else {
            restore();
            match sig {
                SIGTSTP | SIGTTIN => SUSPEND.store(true, Relaxed),
                SIGINT | SIGQUIT => {
                    // A later interrupt must not hide a pending hangup.
                    let _ = STOP.compare_exchange(0, sig, Relaxed, Relaxed);
                }
                SIGTERM | SIGHUP => STOP.store(sig, Relaxed),
                _ => {
                    // A synchronous fault cannot safely return to the event loop.
                    // The signal is blocked until sigreturn, then takes its default action.
                    let _ = sigaction(sig, Some(&Sigaction::default_action()), None);
                    reraise(sig);
                }
            }
        }
    }

    /// Forget earlier requests and return the action to install.
    pub fn action(mask: u64) -> Sigaction {
        RESIZED.store(false, Relaxed);
        SUSPEND.store(false, Relaxed);
        STOP.store(0, Relaxed);
        Sigaction {
            mask,
            handler: Handler::call(notify),
            ..Sigaction::default()
        }
    }

    /// Also restore the published modes when the process exits normally.
    pub fn restore_at_exit() -> io::Result<()> {
        extern "C" {
            fn atexit(f: extern "C" fn()) -> i32;
        }
        // SAFETY: atexit(3) keeps the pointer to a function with static lifetime
        // and the required ABI. Std has no exit hook.
        if *EXIT.get_or_init(|| unsafe { atexit(restore) } == 0) {
            Ok(())
        } else {
            Err(io::Error::other("cannot register terminal cleanup"))
        }
    }

    /// Restore the published modes, then forget them.
    pub fn release() {
        restore();
        FD.store(-1, Ordering::Release);
    }

    pub fn take_resize() -> bool {
        RESIZED.swap(false, Relaxed)
    }
    pub fn suspending() -> bool {
        SUSPEND.load(Relaxed)
    }
    pub fn take_suspend() -> bool {
        SUSPEND.swap(false, Relaxed)
    }
    pub fn stopping() -> bool {
        STOP.load(Relaxed) != 0
    }
    /// The signal that asked the program to stop.
    pub fn take_stop() -> Option<i32> {
        let sig = STOP.swap(0, Relaxed);
        (sig != 0).then_some(sig)
    }
}
