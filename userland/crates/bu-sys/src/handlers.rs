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

/// Read until a time, and leave what comes later. The caller waits for input
/// with poll(2). Another process can take that input first, and then the alarm
/// clock of the process ends the read. A shared descriptor keeps its flags.
pub mod time_limit {
    use super::*;
    use crate::{
        shell,
        signal::{
            getitimer, kill, setitimer, sigmask, sigprocmask, Itimerval, Timeval, ITIMER_REAL,
            SIGALRM, SIG_BLOCK, SIG_IGN, SIG_SETMASK,
        },
    };
    use std::{
        os::fd::{AsRawFd, BorrowedFd, OwnedFd},
        sync::atomic::{AtomicBool, AtomicI32},
        time::{Duration, Instant},
    };

    /// macOS refuses a longer time, setitimer(2) and select(2).
    const LONGEST: Duration = Duration::from_secs(100_000_000);

    /// Whether the interval timer is the limit's own.
    static OWN: AtomicBool = AtomicBool::new(false);
    /// Whether the process did not want to see SIGALRM.
    static QUIET: AtomicBool = AtomicBool::new(false);
    /// Whether a SIGALRM came that the limit did not cause.
    static OTHER: AtomicBool = AtomicBool::new(false);
    /// Whether the input is closed.
    static OVER: AtomicBool = AtomicBool::new(false);
    /// The limit's copy of the input, and a pipe without a writer.
    static INPUT: AtomicI32 = AtomicI32::new(-1);
    static EMPTY: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn ring(_: i32, info: *const i32, _: *const ()) {
        // siginfo_t begins with si_signo, si_errno, and si_code. Then BSD has
        // si_pid, which is 0 for a timer. Linux and our own kernel have
        // SI_KERNEL as the code of an interval timer.
        let (field, timer) = if cfg!(any(target_os = "macos", target_os = "freebsd")) {
            (3, 0)
        } else {
            (2, 0x80)
        };
        // SAFETY: sigaction(2) gives this handler a live siginfo_t, which is
        // longer than these four integers. Std has no signal handlers.
        let field = unsafe { info.add(field).read() };
        let other = field != timer || !OWN.load(Relaxed);
        if other {
            OTHER.store(true, Relaxed);
        }
        if !other || !QUIET.load(Relaxed) {
            // A blocked read fails now, and one that has not begun finds the
            // end of the empty pipe. dup2(2) is async-signal-safe, and it
            // leaves errno alone when it succeeds.
            OVER.store(true, Relaxed);
            let _ = shell::replace(EMPTY.load(Relaxed), INPUT.load(Relaxed));
        }
    }

    fn time(t: Timeval) -> Duration {
        let part = Duration::from_micros(t.tv_usec.try_into().unwrap_or(0));
        Duration::from_secs(t.tv_sec.try_into().unwrap_or(0)) + part
    }
    /// Rounded up, because setitimer(2) stops the clock for an empty time.
    fn timeval(time: Duration) -> Timeval {
        let micros = time.min(LONGEST).as_nanos().div_ceil(1000).max(1) as i64;
        Timeval {
            tv_sec: micros / 1_000_000,
            tv_usec: micros % 1_000_000,
        }
    }

    /// While this lives, `read` fails with EINTR from the deadline on. At the
    /// end, the action and mask of SIGALRM and the interval timer are as before.
    /// The process must run one thread, since the signal could go to another
    /// one, and it can have one limit at a time.
    pub struct TimeLimit {
        action: Sigaction,
        mask: u64,
        timer: Itimerval,
        start: Instant,
        deadline: Instant,
        quiet: bool,
        own: bool,
        input: OwnedFd,
        _empty: OwnedFd,
    }

    impl TimeLimit {
        pub fn new(input: BorrowedFd<'_>, deadline: Instant) -> io::Result<Self> {
            let start = Instant::now();
            let input = shell::duplicate_owned(input)?;
            let empty = OwnedFd::from(io::pipe()?.0);
            let (mut timer, mut mask) = (Itimerval::default(), 0);
            getitimer(ITIMER_REAL, &mut timer)?;
            sigprocmask(SIG_BLOCK, None, Some(&mut mask))?;
            let mut action = Sigaction::default();
            sigaction(SIGALRM, None, Some(&mut action))?;
            let quiet = action.handler == SIG_IGN || mask & sigmask(SIGALRM) != 0;
            for flag in [&OTHER, &OWN, &OVER] {
                flag.store(false, Relaxed);
            }
            QUIET.store(quiet, Relaxed);
            INPUT.store(input.as_raw_fd(), Relaxed);
            EMPTY.store(empty.as_raw_fd(), Relaxed);
            let ring = Sigaction {
                handler: Handler::call_with_info(ring),
                ..Sigaction::default()
            };
            sigaction(SIGALRM, Some(&ring), None)?;
            let left = deadline.saturating_duration_since(start);
            let theirs = time(timer.it_value);
            let limit = Self {
                action,
                mask,
                timer,
                start,
                deadline,
                quiet,
                // An alarm that was set before and comes first stays.
                own: quiet || theirs.is_zero() || theirs > left,
                input,
                _empty: empty,
            };
            if limit.own {
                OWN.store(true, Relaxed);
                let next = Itimerval {
                    it_value: timeval(left),
                    ..Itimerval::default()
                };
                setitimer(ITIMER_REAL, &next, None)?;
            }
            sigprocmask(SIG_SETMASK, Some(&(mask & !sigmask(SIGALRM))), None)?;
            Ok(limit)
        }

        /// The time that is left until the deadline, if any.
        pub fn left(&self) -> Option<Duration> {
            let left = self.deadline.saturating_duration_since(Instant::now());
            (!left.is_zero() && !OVER.load(Relaxed)).then(|| left.min(LONGEST))
        }

        /// Read what is there. The call fails with EINTR when the time is over.
        pub fn read(&self, bytes: &mut [u8]) -> io::Result<usize> {
            match shell::read(self.input.as_raw_fd(), bytes) {
                // This can be the end of the empty pipe.
                Ok(0) if OVER.load(Relaxed) => Err(io::ErrorKind::Interrupted.into()),
                result => result,
            }
        }

        /// Whether a SIGALRM came that is not the limit's and that the process
        /// wants to see. It gets the signal when the limit ends.
        pub fn interrupted(&self) -> bool {
            !self.quiet && OTHER.load(Relaxed)
        }
    }

    impl Drop for TimeLimit {
        fn drop(&mut self) {
            // These calls only fail for arguments that are not valid.
            if self.own {
                let _ = setitimer(ITIMER_REAL, &Itimerval::default(), None);
            }
            let _ = sigaction(SIGALRM, Some(&self.action), None);
            let _ = sigprocmask(SIG_SETMASK, Some(&self.mask), None);
            if OTHER.load(Relaxed) {
                let _ = kill(std::process::id() as i32, SIGALRM);
            }
            let theirs = time(self.timer.it_value);
            if self.own && !theirs.is_zero() {
                self.timer.it_value = timeval(theirs.saturating_sub(self.start.elapsed()));
                let _ = setitimer(ITIMER_REAL, &self.timer, None);
            }
        }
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
