//! Wait for console presentation before granting canvas ownership.
use super::*;

pub(super) fn wait_until_not_presenting() {
    use crate::task::waitqueue::PrepareOutcome;
    let busy = || PRESENTING.load(Ordering::SeqCst);
    while busy() {
        let (seconds, nanos) = crate::time::get_monotonic_time_ns();
        let recheck = seconds * 1_000_000_000 + nanos + 1_000_000;
        let outcome = PASS_ENDED.prepare_to_wait_checked(
            crate::task::thread::ThreadState::BlockedOnIO,
            Some(recheck),
            busy,
        );
        if outcome == PrepareOutcome::Mismatch {
            PASS_ENDED.finish_wait();
            continue;
        }
        if crate::syscall::blocking_io::wait_prepared(&PASS_ENDED, outcome).is_err() {
            // The wait cleaned up its publication. Yield before rechecking;
            // ownership must not escape this barrier on EINTR or a wait error.
            crate::task::scheduler::yield_current();
        }
    }
    display::wait_until_idle();
}
