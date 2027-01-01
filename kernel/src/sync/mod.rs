//! The kernel's lock types (E2.6a, docs/plans/e2-sleepable-contexts.md §4.1,
//! §4.2).
//!
//! | Type | Acquire does | For |
//! |---|---|---|
//! | [`SpinLock`] | raises the preemption depth, then spins | short sections not taken in hard IRQ |
//! | [`IrqSpinLock`] | masks local interrupts, raises the depth, spins; releases before restoring the mask | sections shared with hard IRQ |
//! | [`SleepLock`], [`SleepRwLock`] | parks on contention through `park::wait`; holding one does not raise the depth | sections that may block |
//!
//! `IrqSafeMutex` is `IrqSpinLock` under its old name, and BreenFS's
//! `MountLock` is a `SleepLock`. Raw `spin::Mutex` and `spin::RwLock` stay
//! only where `tests/sync_lock_types_structure.rs` lists them, until E2.6b
//! onward migrates each subsystem.
//!
//! The types are `lock_core` and `sleep_lock`, bound here to the per-CPU
//! preemption count and the interrupt mask ([`KernelCpu`]). Testing kernels
//! also run the lock validator (`validator`, §4.2) from the acquisition and
//! release hooks.

pub mod line;
pub mod lock_core;
pub mod sleep_lock;
pub mod tally;
pub mod validator;

pub use lock_core::Class;
pub use sleep_lock::{Interrupted, Progress, ProgressEnd, SleepGuard, SleepLock, SleepReadGuard, SleepRwLock, SleepWriteGuard};
pub use validator::{Kind, ValidatorReceipt, Violation};

use core::panic::Location;

pub type SpinLock<T> = lock_core::SpinLock<T, KernelCpu>;
pub type SpinLockGuard<'a, T> = lock_core::SpinLockGuard<'a, T, KernelCpu>;
pub type IrqSpinLock<T> = lock_core::IrqSpinLock<T, KernelCpu>;
pub type IrqSpinLockGuard<'a, T> = lock_core::IrqSpinLockGuard<'a, T, KernelCpu>;

/// The local interrupt state saved by a mask, restored by [`IrqState::restore`].
pub struct IrqState {
    #[cfg(target_arch = "aarch64")]
    daif: u64,
    /// The interval's start when it is timed for `gpu_irq_masked_max_us`, else 0.
    gauge: u64,
    #[cfg(target_arch = "x86_64")]
    interrupts_were_enabled: bool,
}

impl IrqState {
    #[inline(always)]
    #[track_caller]
    pub(crate) fn save_and_mask() -> Self {
        #[cfg(target_arch = "aarch64")]
        {
            let daif: u64;
            unsafe {
                core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack));
                core::arch::asm!("msr daifset, #3", options(nomem, nostack));
            }
            crate::arch_impl::aarch64::irq_mask_account::opened();
            Self { daif, gauge: crate::tracing::providers::gpu::masked_begin(daif) }
        }
        #[cfg(target_arch = "x86_64")]
        {
            let interrupts_were_enabled = crate::arch_interrupts_enabled();
            unsafe {
                crate::arch_disable_interrupts();
            }
            Self {
                interrupts_were_enabled,
                gauge: crate::tracing::providers::gpu::masked_begin(if interrupts_were_enabled { 0 } else { 1 << 7 }),
            }
        }
    }

    #[inline(always)]
    pub(crate) fn restore(&self) {
        crate::tracing::providers::gpu::masked_end(self.gauge);
        #[cfg(target_arch = "aarch64")]
        {
            unsafe {
                crate::arch_impl::aarch64::irq_mask_account::restoring(self.daif);
                core::arch::asm!("msr daif, {}", in(reg) self.daif, options(nomem, nostack));
            }
        }
        #[cfg(target_arch = "x86_64")]
        if self.interrupts_were_enabled {
            unsafe {
                crate::arch_enable_interrupts();
            }
        }
    }
}

/// The kernel's [`lock_core::LockCpu`]: this CPU's preemption count and
/// interrupt mask.
pub struct KernelCpu;

impl lock_core::LockCpu for KernelCpu {
    type Mask = IrqState;

    /// This CPU's per-CPU area is installed. ARM64 runs `drivers::init()`,
    /// which takes the VirtIO network queue locks, before `per_cpu_aarch64::init`,
    /// and a secondary CPU installs its own TPIDR_EL1 after the boot CPU sets
    /// the machine-wide flag, so ARM64 also checks this CPU's base. An x86
    /// processor loads its GS base (`per_cpu::load_cpu`) in `cpu_init` before
    /// it takes any lock.
    #[inline(always)]
    fn depth_ready() -> bool {
        #[cfg(target_arch = "x86_64")]
        {
            crate::per_cpu::is_initialized()
        }
        #[cfg(target_arch = "aarch64")]
        {
            crate::per_cpu_aarch64::is_initialized() && crate::arch_impl::aarch64::percpu::percpu_initialized()
        }
    }

    #[inline(always)]
    fn raise() {
        crate::per_cpu::preemption_hold();
    }

    #[inline(always)]
    fn lower() {
        crate::per_cpu::preemption_release();
    }

    #[inline(always)]
    fn lower_masked() {
        #[cfg(target_arch = "x86_64")]
        crate::per_cpu::preemption_release_quiet();
        #[cfg(target_arch = "aarch64")]
        crate::per_cpu::preemption_release();
    }

    #[inline(always)]
    #[track_caller]
    fn mask() -> IrqState {
        IrqState::save_and_mask()
    }

    #[inline(always)]
    fn restore(mask: &IrqState) {
        mask.restore();
    }

    #[cfg(feature = "testing")]
    #[inline(always)]
    fn check_irq_restore(class: &Class, mask: &IrqState) {
        #[cfg(target_arch = "aarch64")]
        let unmasks = mask.daif & 0xc0 != 0xc0; // DAIF.I or DAIF.F was clear.
        #[cfg(target_arch = "x86_64")]
        let unmasks = mask.interrupts_were_enabled;
        if unmasks {
            check::irq_restore(class);
        }
    }

    #[inline(always)]
    fn acquired(class: &Class, kind: Kind, site: &'static Location<'static>) {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        crate::profile::tally(crate::profile::TALLY_LOCK);
        #[cfg(feature = "testing")]
        check::acquired(class, kind, site);
        #[cfg(not(feature = "testing"))]
        let _ = (class, kind, site);
    }

    #[inline(always)]
    fn released(class: &Class, kind: Kind) {
        #[cfg(feature = "testing")]
        check::released(class, kind);
        #[cfg(not(feature = "testing"))]
        let _ = (class, kind);
    }
}

/// A sleeping lock was acquired at `site` (`sleep_lock`).
#[inline(always)]
pub(crate) fn note_sleep_acquired(class: &Class, site: &'static Location<'static>) {
    <KernelCpu as lock_core::LockCpu>::acquired(class, Kind::Sleep, site);
}

/// A sleeping lock is about to be released (`sleep_lock`).
#[inline(always)]
pub(crate) fn note_sleep_released(class: &Class) {
    <KernelCpu as lock_core::LockCpu>::released(class, Kind::Sleep);
}

/// Report a blocking sleep-lock attempt in hard IRQ, before the fast path.
#[inline(always)]
fn sleep_in_hardirq(class: &Class, site: &'static Location<'static>) -> bool {
    use lock_core::LockCpu;

    let hardirq = KernelCpu::depth_ready() && crate::per_cpu::in_device_irq();
    #[cfg(feature = "testing")]
    if hardirq && !crate::per_cpu::in_nmi_context() {
        check::VALIDATOR.sleep_in_hardirq(class, site);
    }
    #[cfg(not(feature = "testing"))]
    let _ = (class, site);
    hardirq
}

/// The current context is about to park at `site` (`task::park::wait`).
#[inline(always)]
pub(crate) fn note_park(site: u64) {
    #[cfg(feature = "testing")]
    check::park(site);
    #[cfg(not(feature = "testing"))]
    let _ = site;
}

/// Validator receipts, newest first into `out`; testing kernels only. Read
/// out when something fails, as the park receipts are.
#[cfg(feature = "testing")]
pub fn validator_receipts(out: &mut [ValidatorReceipt]) -> usize {
    check::VALIDATOR.receipts(out)
}

/// How many validator receipts were recorded; testing kernels only.
#[cfg(feature = "testing")]
pub fn validator_receipt_count() -> u64 {
    check::VALIDATOR.written()
}

/// The construction site of validator class `id`; testing kernels only.
#[cfg(feature = "testing")]
pub fn validator_class_site(id: u16) -> Option<&'static Location<'static>> {
    check::VALIDATOR.class_site(id)
}

/// The validator, bound to this CPU's and this thread's held stacks.
#[cfg(feature = "testing")]
mod check {
    use super::validator::{Acquisition, Held, HeldStack, Kind, Validator};
    use super::Class;
    use core::panic::Location;

    pub(super) static VALIDATOR: Validator = Validator::new();

    const CPUS: usize = crate::memory::layout::MAX_CPUS;
    static CPU_HELD: [HeldStack; CPUS] = [const { HeldStack::new() }; CPUS];
    /// Before per-CPU init: one CPU, no attribution (§8, E2.6).
    static EARLY_HELD: HeldStack = HeldStack::new();

    fn cpu() -> usize {
        #[cfg(target_arch = "x86_64")]
        let cpu = crate::per_cpu::cpu_id();
        #[cfg(target_arch = "aarch64")]
        let cpu = crate::arch_impl::aarch64::cpu::cpu_id() as usize;
        cpu % CPUS
    }

    /// The context's held stacks, and whether it is NMI context (unchecked:
    /// an NMI can land inside the validator itself) and hard IRQ.
    fn context() -> Option<(Held<'static>, bool)> {
        if !<super::KernelCpu as super::lock_core::LockCpu>::depth_ready() {
            return Some((Held { cpu: &EARLY_HELD, thread: None, fallback: None }, false));
        }
        if crate::per_cpu::in_nmi_context() {
            return None;
        }
        let hardirq = crate::per_cpu::in_device_irq();
        let interrupt = hardirq || crate::per_cpu::deferred_held();
        let thread = if interrupt { None } else { crate::task::park::current_lock_stack() };
        Some((Held { cpu: &CPU_HELD[cpu()], thread, fallback: Some(&EARLY_HELD) }, hardirq))
    }

    pub(super) fn acquired(class: &Class, kind: Kind, site: &'static Location<'static>) {
        let Some((held, hardirq)) = context() else {
            return;
        };
        let acquisition = Acquisition {
            kind,
            hardirq,
            irqs_on: crate::arch_interrupts_enabled(),
            site: site as *const Location<'static> as u64,
        };
        VALIDATOR.acquire(held, class, acquisition);
    }

    pub(super) fn released(class: &Class, kind: Kind) {
        if let Some((held, _)) = context() {
            VALIDATOR.release(held, class, kind);
        }
    }

    pub(super) fn irq_restore(class: &Class) {
        if let Some((held, _)) = context() {
            VALIDATOR.irq_restore(held, class);
        }
    }

    pub(super) fn park(site: u64) {
        if let Some((held, _)) = context() {
            VALIDATOR.park(held, site);
        }
    }
}
