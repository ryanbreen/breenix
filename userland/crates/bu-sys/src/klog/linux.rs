//! Linux backend, through the C library. klogctl(3) is syslog(2), and the
//! scheduling calls go through syscall(2) so that each returns what the
//! kernel returns, as on Breenix (sched_getaffinity(2) returns the mask size).
use crate::Timespec;
use std::{
    io::{Error, ErrorKind, Result},
    os::fd::{AsRawFd, BorrowedFd},
};

mod c {
    extern "C" {
        pub fn klogctl(action: i32, buf: *mut u8, len: i32) -> i32;
        pub fn adjtimex(tx: *mut i64) -> i32;
        pub fn lseek(fd: i32, offset: i64, whence: i32) -> i64;
        pub fn ioctl(fd: i32, request: usize, ...) -> i32;
        pub fn syscall(number: i64, ...) -> i64;
    }
}
use c::{ioctl, klogctl, lseek, syscall};

// Linux system call numbers from its published per-architecture tables.
#[cfg(target_arch = "aarch64")]
mod numbers {
    pub const IOPRIO_SET: i64 = 30;
    pub const IOPRIO_GET: i64 = 31;
    pub const SCHED_SETPARAM: i64 = 118;
    pub const SCHED_SETSCHEDULER: i64 = 119;
    pub const SCHED_GETSCHEDULER: i64 = 120;
    pub const SCHED_GETPARAM: i64 = 121;
    pub const SCHED_SETAFFINITY: i64 = 122;
    pub const SCHED_GETAFFINITY: i64 = 123;
    pub const SCHED_GET_PRIORITY_MAX: i64 = 125;
    pub const SCHED_GET_PRIORITY_MIN: i64 = 126;
    pub const SCHED_RR_GET_INTERVAL: i64 = 127;
}
#[cfg(target_arch = "x86_64")]
mod numbers {
    pub const SCHED_SETPARAM: i64 = 142;
    pub const SCHED_GETPARAM: i64 = 143;
    pub const SCHED_SETSCHEDULER: i64 = 144;
    pub const SCHED_GETSCHEDULER: i64 = 145;
    pub const SCHED_GET_PRIORITY_MAX: i64 = 146;
    pub const SCHED_GET_PRIORITY_MIN: i64 = 147;
    pub const SCHED_RR_GET_INTERVAL: i64 = 148;
    pub const SCHED_SETAFFINITY: i64 = 203;
    pub const SCHED_GETAFFINITY: i64 = 204;
    pub const IOPRIO_SET: i64 = 251;
    pub const IOPRIO_GET: i64 = 252;
}
use numbers::*;

fn result(value: i64) -> Result<u64> {
    if value < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(value as u64)
    }
}

/// klogctl(3). Only the read actions 2 to 4 dereference the buffer, and mod.rs
/// passes them `len == buf.len()`. The others ignore the pointer.
pub fn syslog(action: u64, buf: &mut [u8], len: usize) -> Result<usize> {
    if matches!(action, 2..=4) && len > buf.len() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let len = i32::try_from(len).map_err(|_| Error::from(ErrorKind::InvalidInput))?;
    // SAFETY: a read action writes at most len bytes, which the check above
    // keeps within the exclusive slice; other actions ignore the pointer.
    result(unsafe { klogctl(action as i32, buf.as_mut_ptr(), len) }.into()).map(|n| n as usize)
}

pub fn seek(fd: BorrowedFd<'_>, whence: i32) -> Result<()> {
    // SAFETY: lseek takes scalar arguments.
    result(unsafe { lseek(fd.as_raw_fd(), 0, whence) }).map(|_| ())
}

pub fn adjtimex(tx: &mut [i64; 26]) -> Result<()> {
    // SAFETY: struct timex is 26 native words on 64-bit Linux, the exclusive array.
    result(unsafe { c::adjtimex(tx.as_mut_ptr()) }.into()).map(|_| ())
}

pub fn ioprio(which: u32, who: u32, priority: Option<u32>) -> Result<u32> {
    let (which, who) = (i64::from(which), i64::from(who));
    // SAFETY: both calls take only scalar arguments.
    let raw = unsafe {
        match priority {
            Some(value) => syscall(IOPRIO_SET, which, who, i64::from(value)),
            None => syscall(IOPRIO_GET, which, who),
        }
    };
    result(raw).map(|value| value as u32)
}

pub fn sched_getscheduler(pid: u32) -> Result<u32> {
    // SAFETY: a scalar pid.
    result(unsafe { syscall(SCHED_GETSCHEDULER, i64::from(pid)) }).map(|v| v as u32)
}

pub fn sched_getparam(pid: u32) -> Result<i32> {
    let mut priority = 0i32;
    // SAFETY: struct sched_param is one writable int, live until return.
    result(unsafe { syscall(SCHED_GETPARAM, i64::from(pid), &mut priority as *mut i32) })?;
    Ok(priority)
}

pub fn sched_setparam(pid: u32, priority: i32) -> Result<()> {
    // SAFETY: the kernel reads the one live sched_param int.
    result(unsafe { syscall(SCHED_SETPARAM, i64::from(pid), &priority as *const i32) }).map(|_| ())
}

pub fn sched_setscheduler(pid: u32, policy: u32, priority: i32) -> Result<()> {
    // SAFETY: the kernel reads the one live sched_param int.
    result(unsafe {
        syscall(
            SCHED_SETSCHEDULER,
            i64::from(pid),
            i64::from(policy),
            &priority as *const i32,
        )
    })
    .map(|_| ())
}

pub fn sched_priority_range(policy: u32) -> Result<(i32, i32)> {
    let policy = i64::from(policy);
    // SAFETY: both queries take only the policy number.
    unsafe {
        Ok((
            result(syscall(SCHED_GET_PRIORITY_MIN, policy))? as i32,
            result(syscall(SCHED_GET_PRIORITY_MAX, policy))? as i32,
        ))
    }
}

pub fn sched_rr_get_interval(pid: u32) -> Result<Timespec> {
    let mut ts = [0i64; 2];
    // SAFETY: the kernel writes one 64-bit struct timespec, two native words.
    result(unsafe { syscall(SCHED_RR_GET_INTERVAL, i64::from(pid), ts.as_mut_ptr()) })?;
    Ok(Timespec {
        tv_sec: ts[0],
        tv_nsec: ts[1],
    })
}

pub fn sched_getaffinity(pid: u32, mask: &mut [u8]) -> Result<usize> {
    // SAFETY: the kernel writes at most mask.len() bytes into the slice.
    result(unsafe {
        syscall(
            SCHED_GETAFFINITY,
            i64::from(pid),
            mask.len(),
            mask.as_mut_ptr(),
        )
    })
    .map(|v| v as usize)
}

pub fn sched_setaffinity(pid: u32, mask: &[u8]) -> Result<()> {
    // SAFETY: the kernel reads exactly mask.len() bytes from the slice.
    result(unsafe { syscall(SCHED_SETAFFINITY, i64::from(pid), mask.len(), mask.as_ptr()) })
        .map(|_| ())
}

/// RTC_RD_TIME writes, and RTC_SET_TIME reads, the nine ints of `t`.
pub fn rtc(fd: BorrowedFd<'_>, request: u64, t: &mut [i32; 9]) -> Result<()> {
    // SAFETY: both requests touch exactly one struct rtc_time, the exclusive array.
    result(unsafe { ioctl(fd.as_raw_fd(), request as usize, t.as_mut_ptr()) }.into()).map(|_| ())
}

/// RTC_WKALM_RD writes, and RTC_WKALM_SET reads, the ten ints of `a`.
pub fn rtc_alarm(fd: BorrowedFd<'_>, request: u64, a: &mut [i32; 10]) -> Result<()> {
    // SAFETY: both requests touch exactly one struct rtc_wkalrm, the exclusive array.
    result(unsafe { ioctl(fd.as_raw_fd(), request as usize, a.as_mut_ptr()) }.into()).map(|_| ())
}

/// Breenix's shared clock page has no Linux counterpart.
pub fn published_rate() -> Result<i64> {
    Err(ErrorKind::Unsupported.into())
}
