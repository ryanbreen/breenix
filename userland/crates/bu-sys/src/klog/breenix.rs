//! Breenix backend: the kernel's syscalls, which take Linux's numbers and
//! layouts for these calls (kernel/src/syscall/mod.rs).
use crate::Timespec;
use libbreenix::syscall::{
    nr,
    raw::{syscall1, syscall2, syscall3},
};
use std::{
    io::{Error, ErrorKind, Result},
    os::fd::{AsRawFd, BorrowedFd},
};

fn result(raw: u64) -> Result<u64> {
    libbreenix::error::Error::from_syscall(raw as i64)
        .map_err(|libbreenix::error::Error::Os(errno)| Error::from_raw_os_error(errno as i32))
}

#[cfg(target_arch = "aarch64")]
mod numbers {
    pub const SYSLOG: u64 = 116;
    pub const ADJTIMEX: u64 = 171;
    pub const SETAFFINITY: u64 = 122;
}
#[cfg(target_arch = "x86_64")]
mod numbers {
    pub const SYSLOG: u64 = 103;
    pub const ADJTIMEX: u64 = 159;
    pub const SETAFFINITY: u64 = 203;
}
use numbers::*;
const GETAFFINITY: u64 = SETAFFINITY + 1;

/// syslog(2). Only the read actions 2 to 4 dereference the buffer, and mod.rs
/// passes them `len == buf.len()`. The others ignore the pointer.
pub fn syslog(action: u64, buf: &mut [u8], len: usize) -> Result<usize> {
    if matches!(action, 2..=4) && len > buf.len() {
        return Err(ErrorKind::InvalidInput.into());
    }
    // SAFETY: a read action writes at most len bytes, which the check above
    // keeps within the exclusive slice; other actions ignore the pointer.
    result(unsafe { syscall3(SYSLOG, action, buf.as_mut_ptr() as u64, len as u64) })
        .map(|n| n as usize)
}

pub fn seek(fd: BorrowedFd<'_>, whence: i32) -> Result<()> {
    libbreenix::fs::lseek(libbreenix::Fd::from_raw(fd.as_raw_fd() as u64), 0, whence)
        .map(|_| ())
        .map_err(|libbreenix::error::Error::Os(errno)| Error::from_raw_os_error(errno as i32))
}

pub fn adjtimex(tx: &mut [i64; 26]) -> Result<()> {
    // SAFETY: tx is the whole writable native timex for the duration of the call.
    result(unsafe { syscall1(ADJTIMEX, tx.as_mut_ptr() as u64) }).map(|_| ())
}

pub fn ioprio(which: u32, who: u32, priority: Option<u32>) -> Result<u32> {
    // SAFETY: both calls take only scalar arguments.
    let raw = unsafe {
        match priority {
            Some(value) => syscall3(nr::IOPRIO_SET, which.into(), who.into(), value.into()),
            None => syscall2(nr::IOPRIO_GET, which.into(), who.into()),
        }
    };
    result(raw).map(|value| value as u32)
}

pub fn sched_getscheduler(pid: u32) -> Result<u32> {
    // SAFETY: a scalar pid.
    result(unsafe { syscall1(nr::SCHED_GETSCHEDULER, pid.into()) }).map(|v| v as u32)
}

pub fn sched_getparam(pid: u32) -> Result<i32> {
    let mut priority = 0i32;
    // SAFETY: struct sched_param is one writable int, live until return.
    result(unsafe {
        syscall2(
            nr::SCHED_GETPARAM,
            pid.into(),
            &mut priority as *mut i32 as u64,
        )
    })?;
    Ok(priority)
}

pub fn sched_setparam(pid: u32, priority: i32) -> Result<()> {
    // SAFETY: the kernel reads the one live sched_param int.
    result(unsafe {
        syscall2(
            nr::SCHED_SETPARAM,
            pid.into(),
            &priority as *const i32 as u64,
        )
    })
    .map(|_| ())
}

pub fn sched_setscheduler(pid: u32, policy: u32, priority: i32) -> Result<()> {
    // SAFETY: the kernel reads the one live sched_param int.
    result(unsafe {
        syscall3(
            nr::SCHED_SETSCHEDULER,
            pid.into(),
            policy.into(),
            &priority as *const i32 as u64,
        )
    })
    .map(|_| ())
}

pub fn sched_priority_range(policy: u32) -> Result<(i32, i32)> {
    // SAFETY: both queries take only the policy number.
    unsafe {
        Ok((
            result(syscall1(nr::SCHED_GET_PRIORITY_MIN, policy.into()))? as i32,
            result(syscall1(nr::SCHED_GET_PRIORITY_MAX, policy.into()))? as i32,
        ))
    }
}

pub fn sched_rr_get_interval(pid: u32) -> Result<Timespec> {
    let mut ts = libbreenix::types::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the kernel writes one C-layout timespec into the live local.
    result(unsafe {
        syscall2(
            nr::SCHED_RR_GET_INTERVAL,
            pid.into(),
            &mut ts as *mut libbreenix::types::Timespec as u64,
        )
    })?;
    Ok(Timespec {
        tv_sec: ts.tv_sec,
        tv_nsec: ts.tv_nsec,
    })
}

pub fn sched_getaffinity(pid: u32, mask: &mut [u8]) -> Result<usize> {
    // SAFETY: the kernel writes at most mask.len() bytes into the slice.
    result(unsafe {
        syscall3(
            GETAFFINITY,
            pid.into(),
            mask.len() as u64,
            mask.as_mut_ptr() as u64,
        )
    })
    .map(|v| v as usize)
}

pub fn sched_setaffinity(pid: u32, mask: &[u8]) -> Result<()> {
    // SAFETY: the kernel reads exactly mask.len() bytes from the slice.
    result(unsafe {
        syscall3(
            SETAFFINITY,
            pid.into(),
            mask.len() as u64,
            mask.as_ptr() as u64,
        )
    })
    .map(|_| ())
}

/// RTC_RD_TIME writes, and RTC_SET_TIME reads, the nine ints of `t`.
pub fn rtc(fd: BorrowedFd<'_>, request: u64, t: &mut [i32; 9]) -> Result<()> {
    // SAFETY: both requests touch exactly one struct rtc_time, the exclusive array.
    result(unsafe {
        syscall3(
            nr::IOCTL,
            fd.as_raw_fd() as u64,
            request,
            t.as_mut_ptr() as u64,
        )
    })
    .map(|_| ())
}

/// RTC_WKALM_RD writes, and RTC_WKALM_SET reads, the ten ints of `a`.
pub fn rtc_alarm(fd: BorrowedFd<'_>, request: u64, a: &mut [i32; 10]) -> Result<()> {
    // SAFETY: both requests touch exactly one struct rtc_wkalrm, the exclusive array.
    result(unsafe {
        syscall3(
            nr::IOCTL,
            fd.as_raw_fd() as u64,
            request,
            a.as_mut_ptr() as u64,
        )
    })
    .map(|_| ())
}

/// Read the rate the userspace realtime fast path consumes, independently of
/// the parameters adjtimex returns. Only this one atomic is sampled.
pub fn published_rate() -> Result<i64> {
    use std::sync::atomic::{AtomicI64, Ordering};
    extern "C" {
        fn getauxval(kind: u64) -> u64;
    }
    // SAFETY: getauxval reads the process's own auxiliary vector.
    let address = unsafe { getauxval(libbreenix::auxv::AT_BREENIX_CLOCK) };
    if address == 0 {
        return Err(Error::other("no shared clock page"));
    }
    // SAFETY: the kernel maps AT_BREENIX_CLOCK read-only for the process
    // lifetime; the rate is its eighth aligned word (libbreenix clock_page.rs).
    let rate = unsafe { &*(address as *const AtomicI64).add(7) };
    Ok(rate.load(Ordering::Acquire))
}
