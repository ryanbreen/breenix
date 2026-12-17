//! Interfaces waiting for their own host tables. Commands that request
//! setup through Command::pre_exec must fail at spawn, before exec.
#[cfg(target_os = "freebsd")]
use std::os::fd::BorrowedFd;
use std::{io, os::unix::process::CommandExt, process::Command};

pub(super) fn unsupported<T>() -> io::Result<T> {
    Err(io::ErrorKind::Unsupported.into())
}
pub(super) fn refuse_spawn(cmd: &mut Command) {
    // SAFETY: construct only the inline error kind between fork and exec.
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
#[cfg(target_os = "freebsd")]
pub fn wait_for_child<T>(_: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    unsupported()
}

#[cfg(target_os = "freebsd")]
pub mod terminal {
    use super::*;
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct Termios {
        pub c_iflag: u32,
        pub c_oflag: u32,
        pub c_cflag: u32,
        pub c_lflag: u32,
        pub c_line: u8,
        pub c_cc: [u8; 32],
        pub c_ispeed: u32,
        pub c_ospeed: u32,
    }
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct Winsize {
        pub ws_row: u16,
        pub ws_col: u16,
        pub ws_xpixel: u16,
        pub ws_ypixel: u16,
    }
    pub fn window_size(_: BorrowedFd<'_>) -> io::Result<Winsize> {
        unsupported()
    }
    pub fn set_window_size(_: BorrowedFd<'_>, _: &Winsize) -> io::Result<()> {
        unsupported()
    }
    pub fn cfmakeraw(_: &mut Termios) -> io::Result<()> {
        unsupported()
    }
}
#[cfg(target_os = "freebsd")]
pub fn terminal_attributes(_: BorrowedFd<'_>) -> io::Result<terminal::Termios> {
    unsupported()
}
#[cfg(target_os = "freebsd")]
pub fn set_terminal_attributes(_: BorrowedFd<'_>, _: i32, _: &terminal::Termios) -> io::Result<()> {
    unsupported()
}

pub mod signal {
    #[cfg(target_os = "macos")]
    pub use super::super::notifications::{sigaction, sigprocmask};
    pub use super::super::process::kill;
    #[cfg(target_os = "freebsd")]
    use super::*;
    #[cfg(target_os = "macos")]
    pub use crate::os::abi::SIGUSR2 as LAST_NAMED;
    #[cfg(target_os = "macos")]
    pub use crate::os::abi::{
        ITIMER_REAL, SA_RESTART, SIGABRT, SIGBUS, SIGCONT, SIGEMT, SIGFPE, SIGILL, SIGINFO, SIGIO,
        SIGPROF, SIGSEGV, SIGSTOP, SIGSYS, SIGTRAP, SIGTSTP, SIGTTIN, SIGTTOU, SIGURG, SIGUSR1,
        SIGUSR2, SIGVTALRM, SIGWINCH, SIG_BLOCK, SIG_SETMASK, SIG_UNBLOCK,
    };
    pub use crate::os::abi::{
        SIGALRM, SIGCHLD, SIGHUP, SIGINT, SIGKILL, SIGPIPE, SIGQUIT, SIGTERM, SIGXCPU, SIGXFSZ,
        SIG_IGN,
    };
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
        #[cfg(target_os = "macos")]
        ILL = SIGILL,
        #[cfg(target_os = "macos")]
        TRAP = SIGTRAP,
        #[cfg(target_os = "macos")]
        EMT = SIGEMT,
        #[cfg(target_os = "macos")]
        FPE = SIGFPE,
        #[cfg(target_os = "macos")]
        BUS = SIGBUS,
        #[cfg(target_os = "macos")]
        SEGV = SIGSEGV,
        #[cfg(target_os = "macos")]
        SYS = SIGSYS,
        #[cfg(target_os = "macos")]
        VTALRM = SIGVTALRM,
        #[cfg(target_os = "macos")]
        PROF = SIGPROF,
        #[cfg(target_os = "macos")]
        INFO = SIGINFO,
        #[cfg(target_os = "macos")]
        ABRT = SIGABRT,
        #[cfg(target_os = "macos")]
        IO = SIGIO,
        #[cfg(target_os = "macos")]
        USR2 = SIGUSR2,
        #[cfg(target_os = "macos")]
        CONT = SIGCONT,
        #[cfg(target_os = "macos")]
        URG = SIGURG,
        #[cfg(target_os = "macos")]
        STOP = SIGSTOP,
        #[cfg(target_os = "macos")]
        TSTP = SIGTSTP,
        #[cfg(target_os = "macos")]
        TTIN = SIGTTIN,
        #[cfg(target_os = "macos")]
        TTOU = SIGTTOU,
        #[cfg(target_os = "macos")]
        USR1 = SIGUSR1,
        #[cfg(target_os = "macos")]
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
            unsupported()
        }
        pub fn block(self) -> io::Result<Self> {
            unsupported()
        }
        pub fn restore(self) -> io::Result<()> {
            unsupported()
        }
        pub fn suspend_without(self, _: Self) -> io::Result<()> {
            unsupported()
        }
    }
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Sigaction {
        pub handler: u64,
        pub flags: u64,
        pub restorer: u64,
        pub mask: u64,
    }
    impl Sigaction {
        pub fn new(handler: extern "C" fn(i32)) -> Self {
            Self {
                handler: handler as *const () as u64,
                ..Self::default()
            }
        }
        pub fn new_without_restorer(handler: extern "C" fn(i32)) -> Self {
            Self::new(handler)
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
    #[cfg(target_os = "freebsd")]
    pub fn sigaction(_: i32, _: Option<&Sigaction>, _: Option<&mut Sigaction>) -> io::Result<()> {
        unsupported()
    }
    #[cfg(target_os = "freebsd")]
    pub fn sigprocmask(_: i32, _: Option<&u64>, _: Option<&mut u64>) -> io::Result<()> {
        unsupported()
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
    #[cfg(target_os = "macos")]
    pub use super::super::usage::{getitimer, setitimer};
    #[cfg(target_os = "freebsd")]
    pub fn getitimer(_: i32, _: &mut Itimerval) -> io::Result<()> {
        unsupported()
    }
    #[cfg(target_os = "freebsd")]
    pub fn setitimer(_: i32, _: &Itimerval, _: Option<&mut Itimerval>) -> io::Result<()> {
        unsupported()
    }
}
