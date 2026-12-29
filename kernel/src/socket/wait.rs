//! Blocking socket operations: one wait for every protocol.
//!
//! A protocol hands `wait_until` a `check` that takes its own locks and says
//! whether the operation can finish.
//! Every state change that can satisfy a check (data in, space freed, a peer's
//! FIN or RST, an error, a queued connection) calls `notify` after releasing
//! its protocol lock, so the queue lock is never held while a protocol lock is
//! taken.
//!
//! No wake is lost between a check that says "not yet" and the sleep. Each
//! notification moves the socket's change count before it takes the queue
//! lock, and the waiter reads the count before it checks. It then registers
//! only if the count, read again under the queue lock, has not moved. A change
//! the check missed has either moved the count by then, and the waiter checks
//! again, or its notification finds the waiter on the queue.

use super::object::Socket;
use crate::syscall::{check_signals_for_restartable_wait, errno};
use crate::task::thread::ThreadState;
use crate::task::waitqueue::PrepareOutcome;
use crate::tracing::providers::counters::{
    RECV_WAIT_STILL_BLOCKED_FALSE, RECV_WAIT_STILL_BLOCKED_TRUE,
};

/// Monotonic time in nanoseconds, the clock the scheduler's timed waits use.
pub fn now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    (seconds as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos as u64)
}

/// Run `check` until it finishes the operation, sleeping on the socket's
/// queue between two runs, and return what it returned.
///
/// The other ends, each after a check that could not finish:
/// - EAGAIN: the operation does not block, or `deadline_ns` has passed (POSIX
///   recv and send; setsockopt, SO_RCVTIMEO and SO_SNDTIMEO).
/// - EINTR: a signal or a job-control stop, and the wait has a deadline.
///   signal(7) names a socket operation with a timeout among the calls that
///   SA_RESTART never restarts, and among those that a stop can end. Without a
///   deadline the signal's disposition decides between EINTR and a restart of
///   the call, and a stopped process makes the call again once it continues.
/// - ENOMEM: no memory to register on the queue, also after a wait for some.
/// - ESRCH: the thread may not sleep.
///
/// Task context, in a system call or a kernel thread, with no protocol lock
/// and no PROCESS_MANAGER held. `check` runs while the thread is running, not
/// published blocked, so it may take locks and drop references.
pub fn wait_until<R>(
    sk: &Socket,
    nonblock: bool,
    deadline_ns: Option<u64>,
    mut check: impl FnMut() -> Option<Result<R, i32>>,
) -> Result<R, i32> {
    loop {
        let seen = sk.common.seq();
        if let Some(finished) = check() {
            return finished;
        }
        if nonblock || deadline_ns.is_some_and(|deadline| now_ns() >= deadline) {
            return Err(errno::EAGAIN);
        }
        match sk
            .common
            .wq
            .begin_wait_if(ThreadState::BlockedOnIO, deadline_ns, || sk.common.seq() == seen)
        {
            PrepareOutcome::Mismatch => continue,
            PrepareOutcome::OutOfMemory => {
                crate::memory::oom::before_another_look(errno::ENOMEM).map_err(|error| {
                    // As in `sleep_until_woken`: a call with a time is not made again.
                    if deadline_ns.is_some() && error == errno::RESTART_CALL { errno::EINTR } else { error }
                })?;
                continue;
            }
            PrepareOutcome::PublishFailed => {
                sk.common.wq.leave();
                return Err(errno::ESRCH);
            }
            PrepareOutcome::Queued => {}
        }
        let interrupted = sleep_until_woken(deadline_ns.is_some());
        sk.common.wq.leave();
        if let Some(error) = interrupted {
            return Err(error);
        }
    }
}

/// Sleep while the current thread is published blocked: until a notification
/// or its deadline makes it runnable (None), or until a signal ends the wait
/// (the error the call returns).
///
/// The signal check comes before each sleep, because a signal that was
/// already pending when the thread published itself wakes nothing. One that
/// arrives after the check finds the thread blocked, and wakes it. The same
/// holds for a stop: one taken before the thread was blocked is reported to the
/// parent when the thread is held on its way to user mode, so it has to go there.
fn sleep_until_woken(timed: bool) -> Option<i32> {
    let mut slept = false;
    loop {
        if let Some(error) = check_signals_for_restartable_wait() {
            return Some(if timed { errno::EINTR } else { error });
        }
        let blocked = crate::task::scheduler::with_current(|sched| {
            sched
                .current_thread_mut()
                .is_some_and(|thread| thread.state == ThreadState::BlockedOnIO)
        })
        .unwrap_or(false);
        if slept {
            // Whether the turn on the CPU that just began had a wake behind it.
            if blocked {
                RECV_WAIT_STILL_BLOCKED_TRUE.increment();
            } else {
                RECV_WAIT_STILL_BLOCKED_FALSE.increment();
            }
        }
        if !blocked {
            return None;
        }
        let released = crate::task::park::release_for_sleep();
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
        crate::task::park::retake_after_sleep(released);
        slept = true;
    }
}
