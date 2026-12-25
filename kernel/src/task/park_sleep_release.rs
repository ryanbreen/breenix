//! Preemption custody for prepared waits outside the core park protocol.
use super::depth;

/// What [`release_for_sleep`] released.
#[derive(Clone, Copy)]
#[must_use]
pub(crate) struct SleepRelease(bool);

/// For the sleeps not yet on [`wait`]: release the one level such a sleep
/// releases today, if a level is held (B1 requirement 9). Callers do no
/// arithmetic of their own; E2.4 and E2.10 move them onto [`wait`].
pub(crate) fn release_for_sleep() -> SleepRelease {
    let held = depth() != 0;
    if held {
        crate::per_cpu::preemption_release();
    }
    SleepRelease(held)
}

/// Take back what [`release_for_sleep`] released.
pub(crate) fn retake_after_sleep(released: SleepRelease) {
    if released.0 {
        crate::per_cpu::preemption_hold();
    }
}
