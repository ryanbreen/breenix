//! The kernel's page-fault resolution step (E2.9, docs/plans/e2-sleepable-contexts.md
//! §5.2), shared by both architectures' fault handlers: each resolves through
//! `AddressSpace::resolve_fault` with a lookup run under the mapping lock
//! shared, and acts on the `Resolution`.
//!
//! A fault may park when it is a user-mode access, or a kernel access by the
//! user-copy routine (which has a fixup to unwind through), taken where
//! interrupts were enabled, and its context may park (`fault_mode`). The
//! handler holds a [`Regime`] while it resolves: for a user-mode fault one
//! `park::Braked` level, so the fault runs in a syscall's regime and an
//! interrupt taken meanwhile does not preempt the thread in kernel mode, and
//! the interrupted context's interrupt state restored. Any other kernel
//! access to user memory resolves as before E2.9, without parking.
use super::address_space::{AddressSpace, FaultMode, FaultSteps, KernelFaultEnv, Lookup, NoTarget, Resolution};
#[cfg(target_arch = "aarch64")]
use super::arch_stub::{Page, Size4KiB, VirtAddr};
use super::file_map::{Access, FaultOutcome};
use crate::task::thread::KillCustody;
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, Size4KiB},
    VirtAddr,
};

/// The context a fault resolves in, from the handler's entry to its
/// release, which comes before the handler raises a signal or returns. Each
/// of the handler's resolution steps runs through it (`resolve`).
pub(crate) struct Regime {
    mode: FaultMode,
    level: Option<crate::task::park::Braked>,
    unmasked: bool,
    atomic_level: bool,
    from_user: bool,
    /// The access is the user-copy routine's, or can fail in another way.
    copy: bool,
    steps: FaultSteps,
    /// A step ended `OutOfMemory`. That is the fault's end then: a later step would
    /// find no mapping for a page of the stack, or for one to copy.
    out_of_memory: core::cell::Cell<bool>,
}

impl Regime {
    /// Whether the fault got no memory, which ends its process with SIGKILL and
    /// not with the signal for an address without a mapping.
    pub(crate) fn out_of_memory(&self) -> bool {
        self.out_of_memory.get()
    }

    fn step(&self, step: impl FnOnce() -> Resolution) -> Resolution {
        if self.out_of_memory() {
            return Resolution::OutOfMemory;
        }
        let end = step();
        self.out_of_memory.set(end == Resolution::OutOfMemory);
        // Only a copy has an end other than its page. A raw access of the
        // kernel runs again, as a user access does.
        if end == Resolution::Held && !self.copy { Resolution::Busy } else { end }
    }

    /// Enter for a fault: `from_user` for a user-mode access, `copy` for a
    /// user-copy routine's, which may both sleep if the interrupted context had
    /// interrupts enabled (`unmasked`). `atomic_level` keeps the
    /// one preemption level x86's handler held before E2.9 around an atomic
    /// resolution.
    pub(crate) fn enter(from_user: bool, copy: bool, unmasked: bool, atomic_level: bool) -> Self {
        let may_sleep = (from_user || copy) && unmasked;
        let level = (from_user && may_sleep).then(crate::task::park::Braked::new);
        let mode = if may_sleep { super::address_space::fault_mode(true) } else { FaultMode::Atomic };
        let unmasked = mode == FaultMode::Sleepable;
        if unmasked {
            // SAFETY: the interrupted context had interrupts enabled, and the
            // fault runs on the faulting thread's own kernel stack.
            unsafe { crate::arch_enable_interrupts() };
        } else if atomic_level {
            crate::per_cpu::preemption_hold();
        }
        Self {
            mode,
            level,
            unmasked,
            atomic_level: !unmasked && atomic_level,
            from_user,
            copy,
            steps: FaultSteps::new(),
            out_of_memory: core::cell::Cell::new(false),
        }
    }

    /// For a system call that resolves what would be a fault in another
    /// process's memory (`memory::foreign`): no exception was taken, so there
    /// is nothing to restore, and the caller may wait.
    pub(crate) fn foreign() -> Self {
        Self {
            mode: super::address_space::fault_mode(true),
            level: None,
            unmasked: false,
            atomic_level: false,
            from_user: false,
            copy: true,
            steps: FaultSteps::new(),
            out_of_memory: core::cell::Cell::new(false),
        }
    }
}

impl Drop for Regime {
    /// Release the regime. A user-mode fault a kill ended (`FaultSteps`)
    /// arms an interrupt on this CPU last, with interrupts masked from here
    /// to the exception return: it is taken at the first instruction in user
    /// mode, whose return runs the continuation that carries out the kill
    /// (`signal::user_work`). Armed while the fault still had interrupts
    /// enabled, it could be taken in kernel mode, where no continuation runs.
    fn drop(&mut self) {
        if self.unmasked {
            // SAFETY: back to the exception's masked state for its return.
            unsafe { crate::arch_disable_interrupts() };
        }
        if self.atomic_level {
            crate::per_cpu::preemption_release();
        }
        drop(self.level.take());
        if self.from_user && self.steps.killed() {
            #[cfg(target_arch = "x86_64")]
            crate::task::scheduler::arm_user_work_x86();
            #[cfg(target_arch = "aarch64")]
            crate::arch_impl::aarch64::gic::send_sgi(
                crate::arch_impl::aarch64::constants::SGI_WAKE as u8,
                crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as u8,
            );
        }
    }
}

/// Resolve one step of a fault on `space` with `lookup`
/// (`AddressSpace::resolve_fault`), in the handler's `regime`.
pub(crate) fn resolve(
    regime: &Regime,
    space: &AddressSpace,
    from_user: bool,
    lookup: impl FnMut(&super::address_space::Mapping) -> Lookup<NoTarget>,
) -> Resolution {
    regime.step(|| regime.steps.step(|| space.resolve_fault(&KernelFaultEnv, from_user, regime.mode, lookup)))
}

/// A resolution step's `FaultOutcome` as a lookup result.
pub(crate) fn lookup_of(outcome: FaultOutcome) -> Lookup<NoTarget> {
    match outcome {
        FaultOutcome::NotFile => Lookup::Unhandled,
        FaultOutcome::Resolved => Lookup::Resolved,
        FaultOutcome::Signal(signal) => Lookup::Signal(signal),
        FaultOutcome::OutOfMemory => Lookup::NoMemory,
        FaultOutcome::Again => Lookup::Again,
        FaultOutcome::Moving => Lookup::Moving,
    }
}

/// What a write fault is that copy-on-write did not resolve: one without a
/// frame for the copy when the page still has the mark. The caller holds the
/// page-table lock.
pub(crate) fn cow_unresolved(table: &super::process_memory::ProcessPageTable, address: u64) -> Lookup<NoTarget> {
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    match table.leaf_under_mapping_lock(page) {
        Some((_, flags)) if super::process_memory::is_cow_page(flags) => Lookup::NoMemory,
        _ => Lookup::Unhandled,
    }
}

/// A fault in a private anonymous, shared-memory or file mapping of
/// `space` (`memory::anon_map`, then `memory::file_map`). A page of a VMA
/// an mmap is still installing (`Vma::reservation`) waits for the mmap's
/// next exclusive section, which installs pages, instead of refaulting.
///
/// A fault that may park fills an absent file page (docs/plans/e3-page-cache.md
/// 9.2, "Absent"): its lookup leaves the fill (`file_map::FaultFill`), which
/// runs here once `resolve` has dropped the mapping lock, and the access runs
/// again and maps the page. A fault that may not park takes `absent_bound`'s
/// SIGBUS, which a kernel copy turns into EFAULT through its fixup.
///
/// A page in swap is brought back the same way (`swap::SwapIn`). With no swap
/// on, that costs the fault one test.
///
/// Either can find no memory, and then waits for reclaim as a lookup does,
/// and the fault looks again (`AddressSpaceCore::resolve_fault_then`).
///
/// `absent` says the fault was taken on an absent entry (x86's P bit clear,
/// an ARM64 translation fault), so a page another fault has mapped since is
/// the access's to run again (`anon_map::handle_fault`).
pub(crate) fn mapping_fault(
    regime: &Regime,
    space: &AddressSpace,
    address: u64,
    access: Access,
    absent: bool,
    from_user: bool,
) -> Resolution {
    super::anon_map::stage::mark(super::anon_map::stage::ENTRY);
    crate::tracing::providers::counters::MAPPING_FAULT_TOTAL.increment();
    let may_fill = regime.mode == FaultMode::Sleepable;
    let lookup = |mapping: &super::address_space::Mapping, left: &mut Option<Left>| -> Lookup<NoTarget> {
        super::anon_map::stage::mark(super::anon_map::stage::LOCK);
        if super::anon_map::reserved_page_absent(space, mapping.vmas.find(address), address) {
            return Lookup::WaitMapping;
        }
        super::anon_map::stage::mark(super::anon_map::stage::LOOKUP);
        let mut limit = u64::MAX;
        if super::swap::on() {
            let mut swapped = None;
            let slot = if may_fill { Some(&mut swapped) } else { None };
            match super::swap::look(space, mapping, address, access, slot) {
                super::swap::Found::NotSwapped(next) => limit = next,
                super::swap::Found::Fault(outcome) => {
                    *left = swapped.map(Left::Swapped);
                    return lookup_of(outcome);
                }
            }
        }
        lookup_of(match super::anon_map::handle_fault(space, mapping, address, access, absent, limit) {
            FaultOutcome::NotFile => {
                let mut fill = None;
                let slot = if may_fill { Some(&mut fill) } else { None };
                let outcome = super::file_map::handle_fault(space, mapping, address, access, slot);
                *left = fill.map(Left::Fill);
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                if outcome == FaultOutcome::Resolved {
                    crate::profile::fault_kind(crate::profile::FAULT_FILE_CACHE);
                }
                outcome
            }
            outcome => {
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                if outcome == FaultOutcome::Resolved {
                    crate::profile::fault_kind(crate::profile::FAULT_ANON);
                }
                outcome
            }
        })
    };
    // A kernel copy's syscall has a section, and sees the kill at its end.
    let killed = || from_user && crate::task::park::kill_pending();
    let mut brought = false;
    // No VM lock is held here (section 15 of the design).
    let bring = |left: Left, waits: &mut u32| {
        let end = regime.steps.held_step(KillCustody::ensure, killed, || match left {
            Left::Swapped(page) => match page.run(space, waits) {
                Ok(()) => Resolution::Resolved,
                Err(super::swap::Failed::Killed) => Resolution::Killed,
                Err(super::swap::Failed::NoMemory) => Resolution::OutOfMemory,
                Err(super::swap::Failed::Io) => Resolution::Signal(crate::signal::constants::SIGBUS),
            },
            Left::Fill(fill) => match fill.run() {
                FaultOutcome::Resolved => Resolution::Resolved,
                FaultOutcome::Signal(signal) => Resolution::Signal(signal),
                FaultOutcome::OutOfMemory => Resolution::OutOfMemory,
                // The access finds what there is now.
                FaultOutcome::Again | FaultOutcome::Moving => Resolution::Busy,
                FaultOutcome::NotFile => Resolution::Unhandled,
            },
        });
        brought = end == Resolution::Resolved;
        end
    };
    let result = regime
        .step(|| space.resolve_fault_then(&KernelFaultEnv, &regime.steps, from_user, regime.mode, lookup, bring));
    if result == Resolution::Resolved {
        crate::task::usage::fault(brought);
    }
    result
}

/// What a lookup leaves for the time after the mapping lock.
enum Left {
    /// The page is in swap.
    Swapped(super::swap::SwapIn),
    /// The file's page is not in memory.
    Fill(super::file_map::FaultFill),
}

/// What a fault that found a lock busy and may not wait does: a user access
/// or a kernel access refaults; a copy that may not wait
/// (`write_user_bytes_nofault`) takes its fixup.
pub(crate) fn busy_refaults() -> bool {
    !crate::syscall::userptr::uaccess_nofault()
}

/// Whether a fault's resolution leaves the access to run again: resolved;
/// a fault that found a lock busy and may not wait (`busy_refaults`); or a
/// user-mode access a kill ended, which returns to user mode and is taken at
/// once by the interrupt its `Regime` arms on release. A kernel copy a kill
/// ended takes its fixup, so its syscall unwinds with EFAULT, and so does one
/// that waits for a thread that may need this CPU (`Resolution::Held`).
pub(crate) fn retried(from_user: bool, resolution: Resolution) -> bool {
    match resolution {
        Resolution::Resolved => true,
        Resolution::Busy => busy_refaults(),
        Resolution::Killed => from_user,
        Resolution::Unhandled | Resolution::Signal(_) | Resolution::OutOfMemory | Resolution::Held => false,
    }
}

/// The `FaultOutcome` a mapping fault's resolution reports to its handler:
/// `Resolved` when the access runs again (`retried`), and otherwise no
/// mapping, so a kernel copy takes its fixup.
pub(crate) fn outcome_of(from_user: bool, resolution: Resolution) -> FaultOutcome {
    match resolution {
        Resolution::Unhandled => FaultOutcome::NotFile,
        Resolution::Signal(signal) => FaultOutcome::Signal(signal),
        Resolution::OutOfMemory => FaultOutcome::OutOfMemory,
        other if retried(from_user, other) => FaultOutcome::Resolved,
        _ => FaultOutcome::NotFile,
    }
}
