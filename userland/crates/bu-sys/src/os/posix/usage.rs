//! LP64 getrusage(2) and setitimer(2) share the host's timeval.
use super::{abi::Microseconds, checked};
use crate::signal::{Itimerval, Timeval};
use std::{
    io,
    os::unix::process::ExitStatusExt,
    process::{Child, ExitStatus},
};

// gettimeofday(2). On macOS the high half of the second word is padding.
// lock_timer checks both positions in itimerval. child_usage checks rusage.
#[repr(C)]
#[derive(Default)]
struct NativeTime {
    sec: i64,
    usec: Microseconds,
}
impl TryFrom<Timeval> for NativeTime {
    type Error = io::Error;
    fn try_from(t: Timeval) -> io::Result<Self> {
        if !(0..1_000_000).contains(&t.tv_usec) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            sec: t.tv_sec,
            usec: t.tv_usec as Microseconds,
        })
    }
}
impl From<NativeTime> for Timeval {
    fn from(t: NativeTime) -> Self {
        Self {
            tv_sec: t.sec,
            #[cfg(target_os = "macos")]
            tv_usec: i64::from(t.usec),
            #[cfg(not(target_os = "macos"))]
            tv_usec: t.usec,
        }
    }
}

// getitimer(2), setitimer(2), lock_timer.
#[derive(Default)]
#[repr(C)]
struct Timer {
    interval: NativeTime,
    value: NativeTime,
}
impl From<Timer> for Itimerval {
    fn from(t: Timer) -> Self {
        Self {
            it_interval: t.interval.into(),
            it_value: t.value.into(),
        }
    }
}

pub fn getitimer(which: i32, current: &mut Itimerval) -> io::Result<()> {
    extern "C" {
        fn getitimer(which: i32, current: *mut Timer) -> i32;
    }
    let mut timer = Timer::default();
    // SAFETY: getitimer fills one aligned output record on success.
    checked(unsafe { getitimer(which, &mut timer) })?;
    *current = timer.into();
    Ok(())
}
pub fn setitimer(which: i32, t: &Itimerval, old: Option<&mut Itimerval>) -> io::Result<()> {
    extern "C" {
        fn setitimer(which: i32, next: *const Timer, old: *mut Timer) -> i32;
    }
    let next = Timer {
        interval: t.it_interval.try_into()?,
        value: t.it_value.try_into()?,
    };
    let mut previous = Timer::default();
    // SAFETY: the records are disjoint and live through setitimer.
    checked(unsafe { setitimer(which, &next, &mut previous) })?;
    if let Some(out) = old {
        *out = previous.into();
    }
    Ok(())
}

/// Child CPU time in seconds and microseconds, peak RSS in KiB, and
/// counters in getrusage(2) order. child_usage verifies the wait4(2) output.
#[derive(Default)]
#[repr(C)]
pub struct Usage<T = [i64; 2]> {
    pub user: T,
    pub system: T,
    pub maxrss: i64,
    pub ixrss: i64,
    pub idrss: i64,
    pub isrss: i64,
    pub minflt: i64,
    pub majflt: i64,
    pub nswap: i64,
    pub inblock: i64,
    pub oublock: i64,
    pub msgsnd: i64,
    pub msgrcv: i64,
    pub nsignals: i64,
    pub nvcsw: i64,
    pub nivcsw: i64,
}

pub fn reap(child: Child) -> io::Result<(ExitStatus, Usage)> {
    extern "C" {
        fn wait4(pid: i32, status: *mut i32, options: i32, usage: *mut Usage<NativeTime>) -> i32;
    }
    let mut status = 0;
    let mut u = Usage::default();
    loop {
        // SAFETY: wait4 receives two distinct, writable outputs and the
        // PID of the child owned by this caller.
        if unsafe { wait4(child.id() as i32, &mut status, 0, &mut u) } > 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    #[cfg(target_os = "macos")]
    {
        u.maxrss /= 1024;
    }
    let fields = |time: NativeTime| {
        let t = Timeval::from(time);
        [t.tv_sec, t.tv_usec]
    };
    Ok((
        ExitStatus::from_raw(status),
        Usage {
            user: fields(u.user),
            system: fields(u.system),
            maxrss: u.maxrss,
            ixrss: u.ixrss,
            idrss: u.idrss,
            isrss: u.isrss,
            minflt: u.minflt,
            majflt: u.majflt,
            nswap: u.nswap,
            inblock: u.inblock,
            oublock: u.oublock,
            msgsnd: u.msgsnd,
            msgrcv: u.msgrcv,
            nsignals: u.nsignals,
            nvcsw: u.nvcsw,
            nivcsw: u.nivcsw,
        },
    ))
}
