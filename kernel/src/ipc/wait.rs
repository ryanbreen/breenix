//! Interruptible IPC waits. Callers retry their operation after `Woken`.
use crate::syscall::{errno, userptr::copy_from_user};
use crate::syscall::sleep::WallClockWait;
use crate::task::{thread::ThreadState, waitqueue::{PrepareOutcome, WaitQueue}};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpcDeadline {
    Never,
    Monotonic(u64),
    Realtime(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitEnd {
    Woken,
    TimedOut,
    Interrupted(u64),
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Timespec {
    sec: i64,
    nsec: i64,
}

fn nanoseconds(ts: Timespec, relative: bool) -> Result<u64, u64> {
    if !(0..1_000_000_000).contains(&ts.nsec) || (relative && ts.sec < 0) {
        return Err(errno::EINVAL as u64);
    }
    // An absolute date before the epoch has already expired. Large dates
    // saturate rather than wrapping into an early deadline.
    Ok(
        (i128::from(ts.sec) * 1_000_000_000 + i128::from(ts.nsec)).clamp(0, i128::from(u64::MAX))
            as u64,
    )
}

pub(crate) fn monotonic_ns() -> u64 {
    let (sec, nsec) = crate::time::get_monotonic_time_ns();
    sec.saturating_mul(1_000_000_000).saturating_add(nsec)
}

fn realtime_ns() -> u64 {
    let (sec, nsec) = crate::time::get_real_time_ns();
    (i128::from(sec) * 1_000_000_000 + i128::from(nsec)).clamp(0, i128::from(u64::MAX)) as u64
}

pub fn abs_realtime(ts: u64) -> Result<IpcDeadline, u64> {
    if ts == 0 {
        return Ok(IpcDeadline::Never);
    }
    let value = copy_from_user(ts as *const Timespec)?;
    nanoseconds(value, false).map(IpcDeadline::Realtime)
}

pub fn relative(ts: u64) -> Result<IpcDeadline, u64> {
    if ts == 0 {
        return Ok(IpcDeadline::Never);
    }
    let value = copy_from_user(ts as *const Timespec)?;
    nanoseconds(value, true).map(|ns| IpcDeadline::Monotonic(crate::syscall::timed_from(monotonic_ns()).saturating_add(ns)))
}

/// One look at the clocks that a deadline can name, by which several of them
/// can be judged alike.
pub struct Moment {
    monotonic: u64,
    realtime: u64,
}

impl Moment {
    pub fn now() -> Self {
        Self { monotonic: monotonic_ns(), realtime: realtime_ns() }
    }
}

impl IpcDeadline {
    /// Whether the time had run out at `now`.
    pub(crate) fn reached_at(&self, now: &Moment) -> bool {
        match *self {
            Self::Never => false,
            Self::Monotonic(at) => now.monotonic >= at,
            Self::Realtime(at) => now.realtime >= at,
        }
    }

    pub(crate) fn reached(&self) -> bool {
        match *self {
            Self::Never => false,
            Self::Monotonic(at) => monotonic_ns() >= at,
            Self::Realtime(at) => realtime_ns() >= at,
        }
    }

    /// The time of CLOCK_MONOTONIC to wake at.
    pub(crate) fn wake_ns(&self) -> Option<u64> {
        match *self {
            Self::Never => None,
            Self::Monotonic(at) => Some(at),
            // For the clock as it goes now. A set of it wakes the waiter.
            Self::Realtime(at) => Some(crate::time::wall_sample().wake_ns(i128::from(at))),
        }
    }
}

/// `cond` checks whether the operation still needs to wait under the queue
/// lock. Producers release their object lock before waking this queue.
/// Syscall entry already disables preemption; wait_prepared restores that
/// invariant after sleeping. No caller guard may survive entry here; the caller retries after a wake,
/// including a set of the wall clock, and checks timeout validity only if blocked.
pub fn wait_on(q: &WaitQueue, d: &IpcDeadline, cond: impl FnOnce() -> bool) -> WaitEnd {
    let mut expired = false;
    let mut needed = false;
    let wall_clock = matches!(d, IpcDeadline::Realtime(_)).then(WallClockWait::begin);
    let outcome = q.begin_wait_if(ThreadState::BlockedOnIO, d.wake_ns(), || {
        if !cond() {
            return false;
        }
        needed = true;
        expired = d.reached();
        !expired
    });
    let outcome = if wall_clock.as_ref().is_some_and(WallClockWait::moved) { PrepareOutcome::Mismatch } else { outcome };
    let result = crate::syscall::blocking_io::wait_prepared(q, outcome);
    match result {
        Err(error) => WaitEnd::Interrupted(error as u64),
        Ok(()) if needed && (expired || d.reached()) => WaitEnd::TimedOut,
        Ok(()) => WaitEnd::Woken,
    }
}

crate::syscall::plain_data::plain_data! {
    Timespec { sec, nsec }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timespec_validation_and_saturation() {
        assert_eq!(
            nanoseconds(
                Timespec {
                    sec: 1,
                    nsec: 999_999_999
                },
                true
            ),
            Ok(1_999_999_999)
        );
        for nsec in [-1, 1_000_000_000] {
            assert_eq!(
                nanoseconds(Timespec { sec: 0, nsec }, false),
                Err(errno::EINVAL as u64)
            );
        }
        assert_eq!(
            nanoseconds(Timespec { sec: -1, nsec: 0 }, true),
            Err(errno::EINVAL as u64)
        );
        assert_eq!(nanoseconds(Timespec { sec: -1, nsec: 0 }, false), Ok(0));
        assert_eq!(
            nanoseconds(
                Timespec {
                    sec: i64::MAX,
                    nsec: 0
                },
                false
            ),
            Ok(u64::MAX)
        );
    }

    #[test]
    fn null_timeout_means_no_deadline() {
        assert_eq!(abs_realtime(0), Ok(IpcDeadline::Never));
        assert_eq!(relative(0), Ok(IpcDeadline::Never));
    }
}
