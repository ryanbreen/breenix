//! Interruptible sleep, separate from the precision clock syscall path.
use super::{time::Timespec, userptr, SyscallResult};
use crate::signal::types::Again;
use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_arch = "aarch64")]
fn ensure_current_address_space() {
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return,
    };

    let manager_guard = crate::process::manager();
    if let Some(ref manager) = *manager_guard {
        if let Some((_pid, process)) = manager.find_process_by_thread(thread_id) {
            // The table of the address space the thread runs on (E2.8).
            let ttbr0_value = process.cr3_value();
            if let Some(ttbr0_value) = ttbr0_value {
                crate::arch_impl::aarch64::ttbr0::restore_process_ttbr0(ttbr0_value);
            }
        }
    }
}

/// How many times the wall clock was set.
static CLOCK_SETS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn clock_sets() -> u64 {
    CLOCK_SETS.load(Ordering::SeqCst)
}

// The scheduler owns both wait publication and clock-change wakeups.
pub fn realtime_changed() {
    CLOCK_SETS.fetch_add(1, Ordering::SeqCst);
    crate::task::scheduler::wake_realtime_sleepers();
}

/// A wait to a time of the wall clock that publishes itself blocked outside the
/// scheduler lock. A set of the clock wakes it, as it does the sleeps below, and
/// `moved` tells of one that came before it was blocked.
pub(crate) struct WallClockWait(u64);

impl WallClockWait {
    /// Before the caller reads the clock.
    pub(crate) fn begin() -> Self {
        Self::follow(true);
        Self(CLOCK_SETS.load(Ordering::SeqCst))
    }

    /// Asked once the thread is published blocked: a set not counted here yet
    /// finds the thread blocked, and wakes it.
    pub(crate) fn moved(&self) -> bool {
        CLOCK_SETS.load(Ordering::SeqCst) != self.0
    }

    fn follow(follows: bool) {
        crate::task::scheduler::with_current(|sched| {
            if let Some(thread) = sched.current_thread_mut() {
                thread.realtime_sleep = follows;
            }
        });
    }
}

impl Drop for WallClockWait {
    fn drop(&mut self) {
        Self::follow(false);
    }
}

pub fn nanosleep(req_ptr: u64, rem_ptr: u64) -> SyscallResult {
    clock_nanosleep(1, 0, req_ptr, rem_ptr)
}

/// Relative sleeps use monotonic elapsed time even for CLOCK_REALTIME.
/// Absolute realtime sleeps are re-evaluated when the wall clock is set.
pub fn clock_nanosleep(clock: u32, flags: u64, req_ptr: u64, rem_ptr: u64) -> SyscallResult {
    if !matches!(clock, 0 | 1 | 7) {
        return SyscallResult::Err(22);
    }
    let req: Timespec = match userptr::copy_from_user(req_ptr as *const Timespec) {
        Ok(ts) => ts,
        Err(e) => return SyscallResult::Err(e),
    };
    if req.tv_sec < 0 || req.tv_nsec < 0 || req.tv_nsec >= 1_000_000_000 {
        return SyscallResult::Err(22);
    }
    let requested = i128::from(req.tv_sec) * 1_000_000_000 + i128::from(req.tv_nsec);
    let absolute = flags as u32 & 1 != 0;
    let realtime = absolute && clock == 0;
    let deadline = if absolute {
        requested
    } else {
        // Made once more after a stop for a tracer, it still ends when it would have.
        super::kept_time().map_or_else(|| i128::from(crate::signal::monotonic_nanos()) + requested, i128::from)
    };
    let now = if realtime {
        crate::time::wall_sample().realtime()
    } else {
        i128::from(crate::signal::monotonic_nanos())
    };
    if now >= deadline {
        return SyscallResult::Ok(0);
    }
    let interrupted = loop {
        if super::check_signals_for_wait().is_some() {
            break true;
        }
        let expired = crate::task::scheduler::with_current(|sched| {
            let (mono, wake) = if realtime {
                let sample = crate::time::wall_sample();
                (sample.monotonic, sample.wake_ns(deadline))
            } else {
                (crate::signal::monotonic_nanos(), deadline.min(i128::from(u64::MAX)) as u64)
            };
            if mono >= wake {
                return true;
            }
            if let Some(thread) = sched.current_thread_mut() {
                thread.realtime_sleep = realtime;
            }
            sched.block_current_for_timer(wake);
            false
        }).unwrap_or(true);
        if expired {
            break false;
        }
        // A signal generated before publication has already spent its wake.
        if super::check_signals_for_wait().is_some() {
            break true;
        }
        crate::per_cpu::preemption_release();
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
        crate::per_cpu::preemption_hold();
    };
    crate::task::scheduler::with_current(|sched| {
        if let Some(thread) = sched.current_thread_mut() {
            thread.realtime_sleep = false;
            thread.blocked_in_syscall = false;
            thread.wake_time_ns = None;
            thread.set_running();
        }
    });
    #[cfg(target_arch = "aarch64")]
    ensure_current_address_space();
    if interrupted {
        if !absolute && rem_ptr != 0 {
            let left = (deadline - i128::from(crate::signal::monotonic_nanos())).max(0);
            let rem = Timespec {
                tv_sec: (left / 1_000_000_000) as i64,
                tv_nsec: (left % 1_000_000_000) as i64,
            };
            if let Err(e) = userptr::copy_to_user(rem_ptr as *mut Timespec, &rem) {
                return SyscallResult::Err(e);
            }
        }
        SyscallResult::Err(if absolute {
            super::interrupted(Again::NoHandler, None)
        } else {
            super::interrupted(Again::Rest, Some(u64::try_from(deadline).unwrap_or(u64::MAX)))
        })
    } else {
        SyscallResult::Ok(0)
    }
}

crate::syscall::plain_data::plain_data! {
    Timespec { tv_sec, tv_nsec }
}
