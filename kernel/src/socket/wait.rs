//! Blocking socket operations: one wait for every protocol.
//!
//! A protocol hands `wait_until` a `check` that takes its own locks and says
//! whether the operation can finish.
//! Every state change that can satisfy a check (data in, space freed, a peer's
//! FIN or RST, an error, a queued connection) calls `notify` after releasing
//! its protocol lock, so the queue lock is never held while a protocol lock is
//! taken.

use super::object::Socket;

/// Monotonic time in nanoseconds, the clock the scheduler's timed waits use.
pub fn now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    (seconds as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos as u64)
}

pub fn wait_until<R>(
    sk: &Socket,
    nonblock: bool,
    deadline_ns: Option<u64>,
    check: impl FnMut() -> Option<Result<R, i32>>,
) -> Result<R, i32> {
    todo!()
}
