//! Scheduling, I/O priorities, affinity, and the real-time clock.
use super::result;
use libbreenix::syscall::{
    nr,
    raw::{syscall1, syscall2, syscall3},
};
use std::{
    io::Result,
    os::fd::{AsRawFd, BorrowedFd},
};

/// ioprio_get(2) for a query, ioprio_set(2) for a packed priority.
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
    // SAFETY: scalar pid.
    result(unsafe { syscall1(nr::SCHED_GETSCHEDULER, pid.into()) }).map(|v| v as u32)
}
pub fn sched_getparam(pid: u32) -> Result<i32> {
    let mut priority = 0i32;
    // SAFETY: sched_param is a single writable int (sched_setparam(2)).
    result(unsafe {
        syscall2(
            nr::SCHED_GETPARAM,
            pid.into(),
            &mut priority as *mut _ as u64,
        )
    })?;
    Ok(priority)
}
pub fn sched_setparam(pid: u32, priority: i32) -> Result<()> {
    // SAFETY: the sched_param int remains live until return.
    result(unsafe { syscall2(nr::SCHED_SETPARAM, pid.into(), &priority as *const _ as u64) })?;
    Ok(())
}
pub fn sched_setscheduler(pid: u32, policy: u32, priority: i32) -> Result<()> {
    // SAFETY: sched_setscheduler(2) reads the live sched_param int.
    result(unsafe {
        syscall3(
            nr::SCHED_SETSCHEDULER,
            pid.into(),
            policy.into(),
            &priority as *const _ as u64,
        )
    })?;
    Ok(())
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
pub fn sched_rr_get_interval(pid: u32) -> Result<super::Timespec> {
    let mut ts = libbreenix::types::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the kernel writes one C-layout timespec.
    result(unsafe {
        syscall2(
            nr::SCHED_RR_GET_INTERVAL,
            pid.into(),
            &mut ts as *mut _ as u64,
        )
    })?;
    Ok(super::timestamp(ts))
}
// Breenix syscall numbers for sched_setaffinity(2) and sched_getaffinity(2).
#[cfg(target_arch = "aarch64")]
const SETAFFINITY: u64 = 122;
#[cfg(target_arch = "x86_64")]
const SETAFFINITY: u64 = 203;
const GETAFFINITY: u64 = SETAFFINITY + 1;

pub fn sched_getaffinity(pid: u32, mask: &mut [u8]) -> Result<usize> {
    // SAFETY: exact writable byte count as in sched_getaffinity(2).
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
    // SAFETY: exact readable byte count.
    result(unsafe {
        syscall3(
            SETAFFINITY,
            pid.into(),
            mask.len() as u64,
            mask.as_ptr() as u64,
        )
    })?;
    Ok(())
}

/// rtc(4) struct rtc_time, seconds through daylight-saving flag.
pub type RtcTime = [i32; 9];
pub fn rtc_read(fd: BorrowedFd<'_>) -> Result<RtcTime> {
    let mut t = [0; 9];
    // SAFETY: rtc(4) RTC_RD_TIME writes nine consecutive ints.
    result(unsafe {
        syscall3(
            nr::IOCTL,
            fd.as_raw_fd() as u64,
            0x80247009,
            t.as_mut_ptr() as u64,
        )
    })?;
    Ok(t)
}
pub fn rtc_set(fd: BorrowedFd<'_>, t: &RtcTime) -> Result<()> {
    // SAFETY: rtc(4) RTC_SET_TIME reads nine live ints.
    result(unsafe {
        syscall3(
            nr::IOCTL,
            fd.as_raw_fd() as u64,
            0x4024700a,
            t.as_ptr() as u64,
        )
    })?;
    Ok(())
}
