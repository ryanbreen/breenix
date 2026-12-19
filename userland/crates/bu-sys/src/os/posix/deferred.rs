//! Interfaces waiting for their own host tables. Commands that request
//! setup through Command::pre_exec must fail at spawn, before exec.
use std::{io, os::unix::process::CommandExt, process::Command};

pub(super) fn unsupported<T>() -> io::Result<T> {
    Err(io::ErrorKind::Unsupported.into())
}
pub(super) fn refuse_spawn(cmd: &mut Command) {
    // SAFETY: the callback returns a constant error kind, so it neither
    // allocates nor takes a lock after the fork. Std has no safe hook
    // between fork and exec.
    unsafe {
        cmd.pre_exec(unsupported);
    }
}
#[derive(Clone, Copy)]
pub enum Resource {
    CpuSeconds,
    FileSize,
    ProcessCount,
    AddressSpace,
}
pub fn prepare_case_child(cmd: &mut Command, _: &[(Resource, u64)]) {
    refuse_spawn(cmd)
}

pub mod signal {
    #[cfg(target_os = "macos")]
    pub use super::super::notifications::{sigaction, sigprocmask};
    pub use super::super::process::kill;
    #[cfg(target_os = "freebsd")]
    pub use crate::os::abi::signals::{sigaction, sigprocmask};
    pub use crate::os::abi::SIGUSR2 as LAST_NAMED;
    pub use crate::os::abi::{
        ITIMER_REAL, SA_RESTART, SIGABRT, SIGBUS, SIGCONT, SIGEMT, SIGFPE, SIGILL, SIGINFO, SIGIO,
        SIGPROF, SIGSEGV, SIGSTOP, SIGSYS, SIGTRAP, SIGTSTP, SIGTTIN, SIGTTOU, SIGURG, SIGUSR1,
        SIGUSR2, SIGVTALRM, SIGWINCH, SIG_BLOCK, SIG_SETMASK, SIG_UNBLOCK,
    };
    pub use crate::os::abi::{
        SIGALRM, SIGCHLD, SIGHUP, SIGINT, SIGKILL, SIGPIPE, SIGQUIT, SIGTERM, SIGXCPU, SIGXFSZ,
    };
    use crate::Handler;
    /// The shell has no real-time signals on these hosts. macOS lacks them.
    #[allow(clippy::reversed_empty_ranges)]
    pub fn real_time() -> std::ops::RangeInclusive<i32> {
        1..=0
    }
    pub const SIG_DFL: Handler = Handler::named(crate::os::abi::SIG_DFL);
    pub const SIG_IGN: Handler = Handler::named(crate::os::abi::SIG_IGN);
    #[cfg(target_os = "freebsd")]
    use std::io;
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct Signal(i32);
    macro_rules! names {
        ($($(#[$meta:meta])* $short:ident = $name:ident),+) => {
            impl Signal {
                $($(#[$meta])* pub const $short:Self=Self($name);)+
                pub fn from_number(number:i32)->Option<Self>{
                    match number { $($(#[$meta])* $name=>Some(Self(number)),)+ _=>None }
                }
            }
            pub fn signame(n:i32)->&'static str {match n {$($(#[$meta])* $name=>stringify!($name),)+ _=>"SIGUNKNOWN"}}
        }
    }
    names!(
        ILL = SIGILL,
        TRAP = SIGTRAP,
        EMT = SIGEMT,
        FPE = SIGFPE,
        BUS = SIGBUS,
        SEGV = SIGSEGV,
        SYS = SIGSYS,
        VTALRM = SIGVTALRM,
        PROF = SIGPROF,
        INFO = SIGINFO,
        ABRT = SIGABRT,
        IO = SIGIO,
        USR2 = SIGUSR2,
        CONT = SIGCONT,
        URG = SIGURG,
        STOP = SIGSTOP,
        TSTP = SIGTSTP,
        TTIN = SIGTTIN,
        TTOU = SIGTTOU,
        USR1 = SIGUSR1,
        WINCH = SIGWINCH,
        HUP = SIGHUP,
        INT = SIGINT,
        QUIT = SIGQUIT,
        KILL = SIGKILL,
        PIPE = SIGPIPE,
        ALRM = SIGALRM,
        TERM = SIGTERM,
        CHLD = SIGCHLD,
        XCPU = SIGXCPU,
        XFSZ = SIGXFSZ
    );
    impl Signal {
        pub fn number(self) -> i32 {
            self.0
        }
        pub fn name(self) -> &'static str {
            signame(self.0)
        }
    }
    pub fn sigmask(n: i32) -> u64 {
        if (1..=64).contains(&n) {
            1 << (n - 1)
        } else {
            0
        }
    }
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct SignalSet(pub(crate) u64);
    impl SignalSet {
        pub fn insert(&mut self, s: Signal) {
            self.0 |= sigmask(s.0)
        }
        pub fn contains(self, s: Signal) -> bool {
            self.0 & sigmask(s.0) != 0
        }
    }
    #[cfg(target_os = "freebsd")]
    impl SignalSet {
        pub fn current() -> io::Result<Self> {
            let mut old = Self::default();
            sigprocmask(SIG_BLOCK, None, Some(&mut old.0))?;
            Ok(old)
        }
        pub fn block(self) -> io::Result<Self> {
            let mut old = Self::default();
            sigprocmask(SIG_BLOCK, Some(&self.0), Some(&mut old.0))?;
            Ok(old)
        }
        pub fn restore(self) -> io::Result<()> {
            sigprocmask(SIG_SETMASK, Some(&self.0), None)
        }
        pub fn suspend_without(self, excluded: Self) -> io::Result<()> {
            crate::os::abi::signals::suspend(self.0 & !excluded.0)
        }
    }
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Sigaction {
        pub handler: Handler,
        pub flags: u64,
        pub mask: u64,
    }
    impl Sigaction {
        /// Count deliveries for `handlers::caught`, and interrupt a wait.
        pub fn counted() -> Self {
            Self {
                handler: Handler::call(crate::handlers::count),
                ..Self::default()
            }
        }
        pub fn ignore() -> Self {
            Self {
                handler: SIG_IGN,
                ..Self::default()
            }
        }
        pub fn default_action() -> Self {
            Self::default()
        }
    }
    #[derive(Default, Clone, Copy)]
    pub struct Timeval {
        pub tv_sec: i64,
        pub tv_usec: i64,
    }
    #[derive(Default, Clone, Copy)]
    pub struct Itimerval {
        pub it_interval: Timeval,
        pub it_value: Timeval,
    }
    pub use super::super::usage::{getitimer, setitimer};
}
