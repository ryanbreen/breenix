//! The kernel log, clock discipline, scheduling, I/O priority, CPU affinity,
//! and the real-time clock: the platform calls behind dmesg, klogd, adjtimex,
//! ntpd, hwclock, chrt, ionice, and taskset.
//!
//! Breenix and Linux share syslog(2), adjtimex(2), the sched_* calls,
//! ioprio_get(2), ioprio_set(2), and rtc(4). macOS and FreeBSD lack them, so
//! their backend reports those calls as unsupported, and the suites declare
//! the affected cases in their hosts.tsv. A slew uses adjtime(2) there.

#[cfg(target_os = "breenix")]
mod breenix;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
mod macos;

#[cfg(target_os = "breenix")]
use breenix as backend;
#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
use macos as backend;

pub use backend::published_rate;

use crate::Timespec;
use std::{io, os::fd::BorrowedFd};

/// syslog(2) control actions that take no buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Control {
    Clear,
    ConsoleOff,
    ConsoleOn,
    ConsoleLevel(u8),
}

/// Apply one syslog(2) control action: 5, 6, 7, or 8 with its level.
pub fn control(op: Control) -> io::Result<()> {
    let (action, len) = match op {
        Control::Clear => (5, 0),
        Control::ConsoleOff => (6, 0),
        Control::ConsoleOn => (7, 0),
        Control::ConsoleLevel(level) => (8, usize::from(level)),
    };
    backend::syslog(action, &mut [], len).map(|_| ())
}

/// Read the kernel log ring with syslog(2) action 3, or 4 to clear it too.
/// The buffer is the ring's size (action 10), or `size` when that is smaller.
pub fn snapshot(clear: bool, size: Option<usize>) -> io::Result<Vec<u8>> {
    let capacity = backend::syslog(10, &mut [], 0)?;
    let mut data = vec![0; size.unwrap_or(capacity).min(capacity)];
    let len = data.len();
    let n = backend::syslog(if clear { 4 } else { 3 }, &mut data, len)?;
    data.truncate(n);
    Ok(data)
}

/// Position an open /dev/kmsg: SEEK_DATA starts at the last clear, and
/// SEEK_END skips the records already in the ring.
pub fn position(fd: BorrowedFd<'_>, new_only: bool) -> io::Result<()> {
    const SEEK_END: i32 = 2;
    const SEEK_DATA: i32 = 3;
    backend::seek(fd, if new_only { SEEK_END } else { SEEK_DATA })
}

/// The monotonic clock, which stamps the kernel's records.
pub fn monotonic() -> io::Result<Timespec> {
    let [[tv_sec, tv_nsec], _] = crate::util::clock(1)?;
    Ok(Timespec { tv_sec, tv_nsec })
}

/// An adjtimex(2) request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Request {
    Read,
    Rate {
        frequency: Option<i64>,
        tick: Option<i64>,
    },
    /// ADJ_OFFSET_SINGLESHOT: slew the clock by this many microseconds.
    Offset(i64),
}

/// The clock discipline's state after a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct State {
    pub offset: i64,
    pub frequency: i64,
    pub status: i32,
    pub tick: i64,
}

/// adjtimex(2). struct timex is 26 native words on both 64-bit hosts: modes in
/// word 0, offset 1, freq 2, status 5, and tick 11. ADJ_OFFSET_SS_READ
/// (0xa001) and ADJ_OFFSET_SINGLESHOT (0x8001) stand alone; ADJ_FREQUENCY
/// (0x0002) and ADJ_TICK (0x4000) combine.
pub fn adjust(request: Request) -> io::Result<State> {
    let mut tx = [0; 26];
    match request {
        Request::Read => tx[0] = 0xa001,
        Request::Offset(us) => {
            tx[0] = 0x8001;
            tx[1] = us;
        }
        Request::Rate { frequency, tick } => {
            if let Some(f) = frequency {
                tx[0] |= 0x0002;
                tx[2] = f;
            }
            if let Some(t) = tick {
                tx[0] |= 0x4000;
                tx[11] = t;
            }
        }
    }
    backend::adjtimex(&mut tx)?;
    Ok(State {
        offset: tx[1],
        frequency: tx[2],
        // The low half of word 5 holds the int.
        status: tx[5] as i32,
        tick: tx[11],
    })
}

/// Slew the system clock by `nanoseconds` without stepping it: an
/// ADJ_OFFSET_SINGLESHOT adjtimex(2) where the host has one, adjtime(2)
/// elsewhere. Both take whole microseconds.
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn slew(nanoseconds: i64) -> io::Result<()> {
    adjust(Request::Offset(nanoseconds / 1000)).map(drop)
}
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
pub fn slew(nanoseconds: i64) -> io::Result<()> {
    backend::slew(nanoseconds / 1000)
}

/// ioprio_get(2) for a query, ioprio_set(2) for a packed priority.
pub fn ioprio(which: u32, who: u32, priority: Option<u32>) -> io::Result<u32> {
    backend::ioprio(which, who, priority)
}

pub fn sched_getscheduler(pid: u32) -> io::Result<u32> {
    backend::sched_getscheduler(pid)
}

pub fn sched_getparam(pid: u32) -> io::Result<i32> {
    backend::sched_getparam(pid)
}

pub fn sched_setparam(pid: u32, priority: i32) -> io::Result<()> {
    backend::sched_setparam(pid, priority)
}

pub fn sched_setscheduler(pid: u32, policy: u32, priority: i32) -> io::Result<()> {
    backend::sched_setscheduler(pid, policy, priority)
}

/// The lowest and highest static priority for a policy.
pub fn sched_priority_range(policy: u32) -> io::Result<(i32, i32)> {
    backend::sched_priority_range(policy)
}

pub fn sched_rr_get_interval(pid: u32) -> io::Result<Timespec> {
    backend::sched_rr_get_interval(pid)
}

/// The raw sched_getaffinity(2) call: the number of mask bytes written.
pub fn sched_getaffinity(pid: u32, mask: &mut [u8]) -> io::Result<usize> {
    backend::sched_getaffinity(pid, mask)
}

pub fn sched_setaffinity(pid: u32, mask: &[u8]) -> io::Result<()> {
    backend::sched_setaffinity(pid, mask)
}

/// rtc(4) struct rtc_time: seconds, minutes, hours, day of the month, month
/// (0-11), years since 1900, day of the week, day of the year, and DST flag.
pub type RtcTime = [i32; 9];

/// RTC_RD_TIME, _IOR('p', 0x09, struct rtc_time).
const RTC_RD_TIME: u64 = 0x8024_7009;
/// RTC_SET_TIME, _IOW('p', 0x0a, struct rtc_time).
const RTC_SET_TIME: u64 = 0x4024_700a;

pub fn rtc_read(fd: BorrowedFd<'_>) -> io::Result<RtcTime> {
    let mut t = [0; 9];
    backend::rtc(fd, RTC_RD_TIME, &mut t)?;
    Ok(t)
}

pub fn rtc_set(fd: BorrowedFd<'_>, t: &RtcTime) -> io::Result<()> {
    let mut copy = *t;
    backend::rtc(fd, RTC_SET_TIME, &mut copy)
}

/// rtc(4) struct rtc_wkalrm: whether the alarm is enabled, whether it is
/// pending, and its time. In memory the two flags are the first two bytes,
/// then two bytes of padding align the struct rtc_time that follows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RtcAlarm {
    pub enabled: bool,
    pub pending: bool,
    pub time: RtcTime,
}

/// RTC_WKALM_SET, _IOW('p', 0x0f, struct rtc_wkalrm), and RTC_WKALM_RD,
/// _IOR('p', 0x10, struct rtc_wkalrm). rtc(4) names both; the numbers are
/// the published header's encoding of those definitions for the 40-byte
/// record (the libc crate has no binding for them).
const RTC_WKALM_SET: u64 = 0x4028_700f;
const RTC_WKALM_RD: u64 = 0x8028_7010;

impl RtcAlarm {
    fn record(&self) -> [i32; 10] {
        let mut words = [0; 10];
        words[0] = i32::from_ne_bytes([u8::from(self.enabled), u8::from(self.pending), 0, 0]);
        words[1..].copy_from_slice(&self.time);
        words
    }
}

/// Read the wake alarm (RTC_WKALM_RD).
pub fn rtc_alarm_read(fd: BorrowedFd<'_>) -> io::Result<RtcAlarm> {
    let mut words = [0; 10];
    backend::rtc_alarm(fd, RTC_WKALM_RD, &mut words)?;
    let flags = words[0].to_ne_bytes();
    let mut time = [0; 9];
    time.copy_from_slice(&words[1..]);
    Ok(RtcAlarm {
        enabled: flags[0] != 0,
        pending: flags[1] != 0,
        time,
    })
}

/// Set, or with `enabled` false clear, the wake alarm (RTC_WKALM_SET).
pub fn rtc_alarm_set(fd: BorrowedFd<'_>, alarm: &RtcAlarm) -> io::Result<()> {
    backend::rtc_alarm(fd, RTC_WKALM_SET, &mut alarm.record())
}

/// Store 0 to one byte per page of `buffer`, so its pages are resident before
/// a reader times or measures it. Callers pass a newly allocated buffer of 0
/// bytes; the store is volatile, so the compiler keeps it although the byte
/// already holds 0.
pub fn make_resident(buffer: &mut [u8]) {
    const PAGE: usize = 4096;
    let base = buffer.as_mut_ptr();
    for offset in (0..buffer.len())
        .step_by(PAGE)
        .chain(buffer.len().checked_sub(1))
    {
        // SAFETY: offset is below buffer.len(), inside the exclusive slice.
        unsafe { base.add(offset).write_volatile(0) };
    }
}
