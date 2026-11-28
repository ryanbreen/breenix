//! The process reclaimer's drain claim and preemption bracket.
#[cfg(feature = "boot_tests")]
use super::BOOT_RECLAIM_TEST_OWNER;
use super::{
    next_reclaim_pass_id, reclaim_deferred_process_resources_for_pass, reclaim_preempt_disable,
    reclaim_preempt_enable, RECLAIM_DRAIN_ACTIVE, RECLAIM_PASS_ID,
};
use core::sync::atomic::Ordering;

/// Reclaim process frames whose cross-CPU TTBR0 retention has quiesced.
pub fn reclaim_deferred_process_resources() {
    let my_pass = next_reclaim_pass_id(
        RECLAIM_PASS_ID
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1),
    );
    if crate::process::process_manager_held_on_current_cpu()
        || crate::tracing::providers::teardown::scheduler_scope_active()
    {
        crate::trace_count!(crate::tracing::providers::teardown::RECLAIM_CONTEXT_VIOLATIONS);
        return;
    }
    crate::ipc::shmem::drain_signal_pages();
    #[cfg(feature = "boot_tests")]
    if BOOT_RECLAIM_TEST_OWNER.load(Ordering::Acquire) != 0 {
        return;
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
        return;
    }
    #[cfg(feature = "coreproof_mut_reclaim_bracket")]
    reclaim_preempt_disable();

    // Keep deferred socket, UFS and flock releases inside the
    // existing preemption/ownership bracket, after PM and scheduler-scope
    // refusal.
    crate::socket::object::drain_release_queue();
    crate::fs::ufs::wake_deferred();
    crate::fs::flock::wake_deferred();
    reclaim_deferred_process_resources_for_pass(my_pass, false);
    RECLAIM_DRAIN_ACTIVE.store(false, Ordering::Release);
    reclaim_preempt_enable();
}
