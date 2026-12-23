//! macOS and FreeBSD backend. Neither host has syslog(2), adjtimex(2), the
//! Linux scheduling and I/O priority calls, CPU affinity, or rtc(4), so each
//! of those reports that it is unsupported, and the suites declare those
//! cases. A slew goes through adjtime(2), which both hosts have.
use crate::Timespec;
use std::{
    io::{ErrorKind, Result},
    os::fd::BorrowedFd,
};

fn unsupported<T>() -> Result<T> {
    Err(ErrorKind::Unsupported.into())
}

pub fn syslog(_: u64, _: &mut [u8], _: usize) -> Result<usize> {
    unsupported()
}

pub fn seek(_: BorrowedFd<'_>, _: i32) -> Result<()> {
    unsupported()
}

pub fn adjtimex(_: &mut [i64; 26]) -> Result<()> {
    unsupported()
}

/// struct timeval: suseconds_t is an int on macOS and a long on FreeBSD.
#[repr(C)]
struct Timeval {
    tv_sec: i64,
    #[cfg(target_os = "macos")]
    tv_usec: i32,
    #[cfg(not(target_os = "macos"))]
    tv_usec: i64,
}

extern "C" {
    fn adjtime(delta: *const Timeval, olddelta: *mut Timeval) -> i32;
}

/// adjtime(2), with the microseconds split so that both fields share a sign.
pub fn slew(microseconds: i64) -> Result<()> {
    let delta = Timeval {
        tv_sec: microseconds / 1_000_000,
        tv_usec: (microseconds % 1_000_000) as _,
    };
    // SAFETY: `delta` is a live timeval for the call, and a null olddelta
    // asks for no reply.
    if unsafe { adjtime(&delta, std::ptr::null_mut()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn ioprio(_: u32, _: u32, _: Option<u32>) -> Result<u32> {
    unsupported()
}

pub fn sched_getscheduler(_: u32) -> Result<u32> {
    unsupported()
}

pub fn sched_getparam(_: u32) -> Result<i32> {
    unsupported()
}

pub fn sched_setparam(_: u32, _: i32) -> Result<()> {
    unsupported()
}

pub fn sched_setscheduler(_: u32, _: u32, _: i32) -> Result<()> {
    unsupported()
}

pub fn sched_priority_range(_: u32) -> Result<(i32, i32)> {
    unsupported()
}

pub fn sched_rr_get_interval(_: u32) -> Result<Timespec> {
    unsupported()
}

pub fn sched_getaffinity(_: u32, _: &mut [u8]) -> Result<usize> {
    unsupported()
}

pub fn sched_setaffinity(_: u32, _: &[u8]) -> Result<()> {
    unsupported()
}

pub fn rtc(_: BorrowedFd<'_>, _: u64, _: &mut [i32; 9]) -> Result<()> {
    unsupported()
}

pub fn rtc_alarm(_: BorrowedFd<'_>, _: u64, _: &mut [i32; 10]) -> Result<()> {
    unsupported()
}

pub fn published_rate() -> Result<i64> {
    unsupported()
}
