//! Signal names and sets use the active backend's numbers.
#[cfg(target_os = "linux")]
use crate::os::abi as numbers;
#[cfg(target_os = "linux")]
pub use crate::os::abi::signals::{sigaction, sigprocmask};
#[cfg(target_os = "linux")]
pub use crate::os::abi::{ITIMER_REAL, SA_RESTART, SIG_BLOCK, SIG_SETMASK};
#[cfg(target_os = "linux")]
pub use crate::os::posix::usage::{getitimer, setitimer};
#[cfg(target_os = "breenix")]
use crate::os::signal as native;
#[cfg(target_os = "breenix")]
use crate::os_error;
#[cfg(target_os = "breenix")]
use native as numbers;
#[cfg(target_os = "breenix")]
pub use native::{ITIMER_REAL, SA_RESTART, SIG_BLOCK, SIG_SETMASK};
use std::io;

use crate::{Handler, Restorer};
pub const SIG_DFL: Handler = Handler(numbers::SIG_DFL);
pub const SIG_IGN: Handler = Handler(numbers::SIG_IGN);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Signal(i32);

macro_rules! names {
    ($($short:ident = $name:ident),+ $(,)?) => {
        $(pub const $name:i32=numbers::$name;)+
        impl Signal {
            $(pub const $short:Self=Self($name);)+
        }
        #[cfg(target_os = "linux")]
        pub fn signame(n: i32) -> &'static str {
            match n {
                $($name => stringify!($name),)+
                _ => "UNKNOWN",
            }
        }
    }
}
names! {
    HUP = SIGHUP, INT = SIGINT, QUIT = SIGQUIT, ILL = SIGILL,
    TRAP = SIGTRAP, ABRT = SIGABRT, BUS = SIGBUS, FPE = SIGFPE,
    KILL = SIGKILL, USR1 = SIGUSR1, SEGV = SIGSEGV, USR2 = SIGUSR2,
    PIPE = SIGPIPE, ALRM = SIGALRM, TERM = SIGTERM, STKFLT = SIGSTKFLT,
    CHLD = SIGCHLD, CONT = SIGCONT, STOP = SIGSTOP, TSTP = SIGTSTP,
    TTIN = SIGTTIN, TTOU = SIGTTOU, URG = SIGURG, XCPU = SIGXCPU,
    XFSZ = SIGXFSZ, VTALRM = SIGVTALRM, PROF = SIGPROF, WINCH = SIGWINCH,
    IO = SIGIO, PWR = SIGPWR, SYS = SIGSYS,
}

pub use self::SIGSYS as LAST_NAMED;

impl Signal {
    pub fn from_number(number: i32) -> Option<Self> {
        (sigmask(number) != 0).then_some(Self(number))
    }
    pub fn number(self) -> i32 {
        self.0
    }
    pub fn name(self) -> &'static str {
        signame(self.0)
    }
}

#[cfg(target_os = "breenix")]
pub use native::signame;
#[cfg(target_os = "breenix")]
pub use native::{
    sigmask, ITIMER_PROF, ITIMER_VIRTUAL, SA_NODEFER, SA_ONSTACK, SA_RESETHAND, SA_RESTORER,
    SA_SIGINFO, SIG_UNBLOCK,
};

/// Bit in the command mask. The POSIX backend converts it to a native set.
#[cfg(target_os = "linux")]
pub const fn sigmask(number: i32) -> u64 {
    if number > 0 && number <= u64::BITS as i32 {
        1 << (number - 1)
    } else {
        0
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SignalSet(pub(crate) u64);
impl SignalSet {
    pub fn insert(&mut self, signal: Signal) {
        self.0 |= sigmask(signal.number());
    }
    pub fn contains(self, signal: Signal) -> bool {
        self.0 & sigmask(signal.number()) != 0
    }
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

    /// Atomically unblock the selected notifications for the duration of the wait.
    pub fn suspend_without(self, notifications: Self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        return crate::os::abi::signals::suspend(self.0 & !notifications.0);
        #[cfg(target_os = "breenix")]
        native::sigsuspend(&(self.0 & !notifications.0)).map_err(os_error)
    }
}
#[cfg(target_os = "breenix")]
pub fn sigprocmask(how: i32, set: Option<&u64>, old: Option<&mut u64>) -> io::Result<()> {
    native::sigprocmask(how, set, old).map_err(os_error)
}
pub fn kill(pid: i32, signal: i32) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return crate::os::posix::kill(pid, signal);
    #[cfg(target_os = "breenix")]
    native::kill(pid, signal).map_err(os_error)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Sigaction {
    pub handler: Handler,
    pub flags: u64,
    pub restorer: Restorer,
    pub mask: u64,
}
impl Sigaction {
    #[cfg(target_os = "linux")]
    pub fn new(handler: extern "C" fn(i32)) -> Self {
        Self {
            handler: Handler::call(handler),
            ..Self::default()
        }
    }
    #[cfg(target_os = "linux")]
    pub fn new_without_restorer(handler: extern "C" fn(i32)) -> Self {
        Self::new(handler)
    }
    #[cfg(target_os = "linux")]
    pub fn ignore() -> Self {
        Self {
            handler: SIG_IGN,
            ..Self::default()
        }
    }
    #[cfg(target_os = "breenix")]
    fn from_native(a: native::Sigaction) -> Self {
        Self {
            handler: Handler(a.handler),
            flags: a.flags,
            restorer: Restorer(a.restorer),
            mask: a.mask,
        }
    }
    #[cfg(target_os = "breenix")]
    fn native(&self) -> native::Sigaction {
        native::Sigaction {
            handler: self.handler.0,
            flags: self.flags,
            restorer: self.restorer.0,
            mask: self.mask,
        }
    }
    #[cfg(target_os = "breenix")]
    pub fn new(handler: extern "C" fn(i32)) -> Self {
        Self::from_native(native::Sigaction::new(handler))
    }
    #[cfg(target_os = "breenix")]
    pub fn new_without_restorer(handler: extern "C" fn(i32)) -> Self {
        Self::from_native(native::Sigaction::new_without_restorer(handler))
    }
    #[cfg(target_os = "breenix")]
    pub fn ignore() -> Self {
        Self::from_native(native::Sigaction::ignore())
    }
    pub fn default_action() -> Self {
        Self::default()
    }
}
#[cfg(target_os = "breenix")]
pub fn sigaction(
    sig: i32,
    action: Option<&Sigaction>,
    old: Option<&mut Sigaction>,
) -> io::Result<()> {
    let mut saved = native::Sigaction::default();
    native::sigaction(
        sig,
        action.map(Sigaction::native).as_ref(),
        old.as_ref().map(|_| &mut saved),
    )
    .map_err(os_error)?;
    if let Some(out) = old {
        *out = Sigaction::from_native(saved);
    }
    Ok(())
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

#[cfg(target_os = "breenix")]
fn timer(t: native::Itimerval) -> Itimerval {
    let convert = |v: native::Timeval| Timeval {
        tv_sec: v.tv_sec,
        tv_usec: v.tv_usec,
    };
    Itimerval {
        it_interval: convert(t.it_interval),
        it_value: convert(t.it_value),
    }
}
#[cfg(target_os = "breenix")]
pub fn getitimer(which: i32, current: &mut Itimerval) -> io::Result<()> {
    let mut saved = native::Itimerval::default();
    native::getitimer(which, &mut saved).map_err(os_error)?;
    *current = timer(saved);
    Ok(())
}
#[cfg(target_os = "breenix")]
pub fn setitimer(which: i32, t: &Itimerval, old: Option<&mut Itimerval>) -> io::Result<()> {
    let convert = |v: Timeval| native::Timeval {
        tv_sec: v.tv_sec,
        tv_usec: v.tv_usec,
    };
    let next = native::Itimerval {
        it_interval: convert(t.it_interval),
        it_value: convert(t.it_value),
    };
    let mut saved = native::Itimerval::default();
    native::setitimer(which, &next, old.as_ref().map(|_| &mut saved)).map_err(os_error)?;
    if let Some(out) = old {
        *out = timer(saved);
    }
    Ok(())
}
