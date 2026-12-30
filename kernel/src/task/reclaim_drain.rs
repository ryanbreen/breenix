//! The process reclaimer's drain claim and preemption bracket.
#[cfg(feature = "boot_tests")]
use super::BOOT_RECLAIM_TEST_OWNER;
use super::{
    next_reclaim_pass_id, reclaim_deferred_process_resources_for_pass, reclaim_preempt_disable,
    reclaim_preempt_enable, RECLAIM_DRAIN_ACTIVE, RECLAIM_PASS_ID,
};
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_arch = "x86_64")]
#[path = "idle_reclaim.rs"]
mod idle_reclaim;

/// Whether a close left work for the next pass, besides receipts.
static RELEASE_DEFERRED: AtomicBool = AtomicBool::new(false);

/// A close that may not finish where it was made has queued the rest: a socket's
/// release, the wakes of a UFS mount or an flock, a tunnel, or a namespace's end. Wakes the
/// reclaim daemon, for a machine with no idle CPU to make the pass. The caller may
/// hold any lock, or be an interrupt handler.
pub(crate) fn release_deferred() {
    RELEASE_DEFERRED.store(true, Ordering::SeqCst);
    super::wake_idle_reclaim_daemon();
}

/// Whether `release_deferred` was called since the last pass began.
pub(super) fn release_waits() -> bool {
    RELEASE_DEFERRED.load(Ordering::SeqCst)
}

/// An idle CPU's drain (DEV-359(3)(b)): bounded passes, one after another,
/// until a pass makes no progress or `work_waiting` reports work for this
/// CPU (`idle_reclaim::drain_while_idle`). Each pass is the bounded,
/// non-preemptible step `reclaim_deferred_process_resources` takes.
#[cfg(target_arch = "x86_64")]
pub fn reclaim_while_idle(work_waiting: impl Fn() -> bool) {
    use idle_reclaim::PassOutcome;
    let _ = idle_reclaim::drain_while_idle(
        || {
            if reclaim_deferred_process_resources() {
                PassOutcome::Progressed
            } else {
                PassOutcome::Idle
            }
        },
        work_waiting,
    );
}

/// Reclaim process frames whose cross-CPU TTBR0 retention has quiesced: one
/// bounded pass. Returns whether it retired a receipt or released a step's
/// frames, so that another pass may find more to do.
pub fn reclaim_deferred_process_resources() -> bool {
    let my_pass = next_reclaim_pass_id(
        RECLAIM_PASS_ID
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1),
    );
    if crate::process::process_manager_held_on_current_cpu()
        || crate::tracing::providers::teardown::scheduler_scope_active()
    {
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_CONTEXT_VIOLATIONS);
        return false;
    }
    #[cfg(feature = "boot_tests")]
    if BOOT_RECLAIM_TEST_OWNER.load(Ordering::Acquire) != 0 {
        return false;
    }
    crate::proof_cover!(ReclaimBracket);
    // #653: the bracket opens BEFORE the compare-exchange on purpose. The gap
    // between a successful claim and a later disable is itself an abandonment
    // window, and it is the window the strand was taken in.
    //
    // CORE-PROOF MUTATION LEG `coreproof_mut_reclaim_bracket` (#653, fixed by PR
    // #655): the mutation opens the bracket AFTER the claim instead, restoring
    // exactly that window. Both legs stay balanced on every path — the mutation
    // leg has nothing to release on the refusal return. Test profiles only.
    #[cfg(not(feature = "coreproof_mut_reclaim_bracket"))]
    reclaim_preempt_disable();
    if RECLAIM_DRAIN_ACTIVE
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        // Refusing benign nesting is correct: the receipt is already queued; the owning drain will take it.
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_DRAIN_NESTED_REFUSED);
        #[cfg(not(feature = "coreproof_mut_reclaim_bracket"))]
        reclaim_preempt_enable();
        return false;
    }
    #[cfg(feature = "coreproof_mut_reclaim_bracket")]
    reclaim_preempt_disable();

    // Keep deferred socket, UFS and flock releases inside the
    // existing preemption/ownership bracket, after PM and scheduler-scope
    // refusal. The mark goes first: a close from here on makes another pass.
    RELEASE_DEFERRED.store(false, Ordering::SeqCst);
    crate::socket::object::drain_release_queue();
    crate::fs::ufs::wake_deferred();
    crate::fs::flock::wake_deferred();
    crate::net::tunnel::drain_abandoned();
    crate::process::namespaces::kick();
    let progressed = reclaim_deferred_process_resources_for_pass(my_pass, false);
    RECLAIM_DRAIN_ACTIVE.store(false, Ordering::Release);
    reclaim_preempt_enable();
    progressed
}
