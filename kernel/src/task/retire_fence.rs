//! The arithmetic of a retirement fence on a set of CPUs, free of kernel
//! state so that `tools/asid-host-tests` checks it on the host.
//!
//! A fence holds, per online CPU, the scheduling epoch that CPU must reach
//! (`scheduler::RetirementFence`). Exit-time retirement needs it only on the
//! other CPUs that bound a root (`process_task::await_fence_on`).

/// Whether a wrapping epoch counter at `now` has reached `target`.
#[inline]
pub fn epoch_reached(now: u64, target: u64) -> bool {
    now.wrapping_sub(target) < (1u64 << 63)
}

/// The CPUs of `cpus` (one bit per CPU) that have not reached their target:
/// `epochs[cpu]` short of `targets[cpu]`. A CPU of `cpus` that has no target
/// (outside `online_mask`, or beyond the arrays) is reported short, so a
/// caller can never pass it.
/// claim-lint:ok: tools/asid-host-tests/tests/retire_fence.rs `a_bound_cpu_with_no_target_is_never_passed` (3 of 3 tests pass).
pub fn short_of(epochs: &[u64], targets: &[u64], online_mask: u64, cpus: u64) -> u64 {
    let tracked = epochs.len().min(targets.len()).min(64);
    let mut short = if tracked == 64 { 0 } else { cpus & !((1u64 << tracked) - 1) };
    for cpu in 0..tracked {
        let bit = 1u64 << cpu;
        if cpus & bit != 0 && (online_mask & bit == 0 || !epoch_reached(epochs[cpu], targets[cpu])) {
            short |= bit;
        }
    }
    short
}
