//! Process management for Breenix
//!
//! This module handles process creation, scheduling, and lifecycle management.
//! A process is a running instance of a program with its own address space.

use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

pub mod acct;
pub mod acct_queue;
pub mod acct_record;
pub mod capability;
pub mod child_list;
pub mod comm;
pub mod creation;
pub mod credentials;
pub mod fork;
pub mod limits;
pub mod login_tag;
pub mod manager;
pub mod namespace;
pub mod namespaces;
pub mod ns_limits;
pub mod persona;
pub mod pid_ns;
pub mod privilege;
pub mod process;
pub mod ptrace;
mod rows;
pub mod seccomp;
pub mod taskstats;
#[cfg(target_arch = "aarch64")]
pub(crate) mod stage;
pub(crate) mod unpublished;
pub mod user_ns;
pub mod vfork;
mod wait_epoch;

pub use manager::ProcessManager;
pub use manager::{InitDesignationTicket, InitPublication, FIRST_ORDINARY_PID, RESERVED_INIT_PID};
pub use process::{LogName, Process, ProcessId, ProcessState, StartArea};

/// Result of entering process teardown through the receipt-custody wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitOutcome {
    Missing,
    FirstCommit,
    RepeatCommit,
}

/// Crate-private custody object for a deferred process root. There is no
/// public constructor and no public API that can hand one to a caller.
pub(crate) struct RetirementReceipt {
    reclaim: Option<crate::task::process_task::PendingProcessReclaim>,
}

impl RetirementReceipt {
    pub(crate) fn from_reclaim(reclaim: crate::task::process_task::PendingProcessReclaim) -> Self {
        Self {
            reclaim: Some(reclaim),
        }
    }

    pub(crate) fn take_contents(
        &mut self,
    ) -> Option<crate::task::process_task::PendingProcessReclaim> {
        self.reclaim.take()
    }
}

impl Drop for RetirementReceipt {
    fn drop(&mut self) {
        if let Some(reclaim) = self.take_contents() {
            crate::trace_count!(crate::tracing::providers::teardown::RECEIPT_DROPPED_UNRETIRED);
            crate::task::process_task::enqueue_process_reclaim(reclaim);
        }
    }
}

pub(crate) const PM_LOCK_OWNER_NONE: u64 = u64::MAX;
pub(crate) const PM_LOCK_OWNER_TID_UNKNOWN: u64 = u64::MAX - 1;

/// Best-effort owner snapshot for PROCESS_MANAGER lock contention analysis.
static PROCESS_MANAGER_OWNER_CPU: AtomicU64 = AtomicU64::new(PM_LOCK_OWNER_NONE);
static PROCESS_MANAGER_OWNER_TID: AtomicU64 = AtomicU64::new(PM_LOCK_OWNER_NONE);

/// Wrapper that holds the process manager lock and restores interrupt state on drop.
///
/// On ARM64, acquiring PROCESS_MANAGER must disable interrupts to prevent
/// a single-CPU deadlock: if a timer interrupt fires while this lock is held,
/// the exception return path calls `set_next_ttbr0_for_thread()` → `manager()`
/// which would spin forever waiting for the lock we already hold.
///
/// Drop order is critical: release the lock FIRST, then restore interrupts.
/// We use ManuallyDrop to control this ordering explicitly.
pub struct ProcessManagerGuard {
    _guard: core::mem::ManuallyDrop<spin::MutexGuard<'static, Option<ProcessManager>>>,
    mutated: bool,
    /// Saved DAIF register value (ARM64 only) - restored on drop to re-enable interrupts
    #[cfg(target_arch = "aarch64")]
    saved_daif: u64,
    /// Whether `manager()` raised the preempt count (x86_64 only). It does so
    /// whenever per-CPU data is up, so that a holder is never switched out
    /// while it owns the lock; the guard drops the brake after the release.
    #[cfg(target_arch = "x86_64")]
    preempt_braked: bool,
}

/// Non-blocking process-manager guard with the same owner instrumentation as
/// `manager()`, and the same local-interrupt masking: the two acquisition modes
/// differ only in whether they block (#812).
///
/// The saved state is the interrupt-enable state the acquisition found, and it
/// is restored only after the mutex has been released, so the lock is out of
/// this CPU's hands before an interrupt can be taken on it again.
pub struct TryProcessManagerGuard {
    guard: core::mem::ManuallyDrop<spin::MutexGuard<'static, Option<ProcessManager>>>,
    mutated: bool,
    /// Saved DAIF register value (ARM64 only) - restored on drop.
    #[cfg(target_arch = "aarch64")]
    saved_daif: u64,
    /// Saved RFLAGS.IF state (x86_64 only) - restored on drop.
    #[cfg(target_arch = "x86_64")]
    interrupts_were_enabled: bool,
}

impl Drop for TryProcessManagerGuard {
    fn drop(&mut self) {
        if let Some(manager) = self.guard.as_mut() {
            manager.finish_group_resets();
        }
        note_process_manager_lock_released(self.mutated);

        // Same ordering rule as ProcessManagerGuard::drop: release the lock
        // BEFORE restoring interrupts. Restoring first would re-open exactly
        // the window this guard exists to close.
        unsafe {
            core::mem::ManuallyDrop::drop(&mut self.guard);
        }
        #[cfg(target_arch = "x86_64")]
        crate::task::scheduler::send_deferred_resched_ipis();

        #[cfg(target_arch = "aarch64")]
        unsafe {
            crate::arch_impl::aarch64::irq_mask_account::restoring(self.saved_daif);
            core::arch::asm!(
                "msr daif, {}",
                in(reg) self.saved_daif,
                options(nomem, nostack)
            );
        }

        #[cfg(target_arch = "x86_64")]
        if self.interrupts_were_enabled {
            unsafe {
                crate::arch_enable_interrupts();
            }
        }
    }
}

impl core::ops::Deref for TryProcessManagerGuard {
    type Target = Option<ProcessManager>;

    fn deref(&self) -> &Self::Target {
        &*self.guard
    }
}

impl core::ops::DerefMut for TryProcessManagerGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.mutated = true;
        &mut *self.guard
    }
}

impl Drop for ProcessManagerGuard {
    fn drop(&mut self) {
        if let Some(manager) = self._guard.as_mut() {
            manager.finish_group_resets();
        }
        // Clear owner metadata before the mutex becomes available to another CPU.
        note_process_manager_lock_released(self.mutated);

        // CRITICAL: Release the lock BEFORE restoring interrupts.
        // If we restored DAIF first, there'd be a window where interrupts are enabled
        // but the lock is still held, allowing the exact deadlock we're preventing.
        unsafe {
            core::mem::ManuallyDrop::drop(&mut self._guard);
        }
        #[cfg(target_arch = "x86_64")]
        crate::task::scheduler::send_deferred_resched_ipis();

        #[cfg(target_arch = "aarch64")]
        unsafe {
            crate::arch_impl::aarch64::irq_mask_account::restoring(self.saved_daif);
            core::arch::asm!(
                "msr daif, {}",
                in(reg) self.saved_daif,
                options(nomem, nostack)
            );
        }

        // Same ordering on x86_64: the brake comes off only once the lock is
        // out of this thread's hands.
        #[cfg(target_arch = "x86_64")]
        if self.preempt_braked {
            crate::per_cpu::preemption_release();
        }
    }
}

impl core::ops::Deref for ProcessManagerGuard {
    type Target = Option<ProcessManager>;

    fn deref(&self) -> &Self::Target {
        &*self._guard
    }
}

impl core::ops::DerefMut for ProcessManagerGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.mutated = true;
        &mut *self._guard
    }
}

/// Global process manager
static PROCESS_MANAGER: Mutex<Option<ProcessManager>> = Mutex::new(None);

/// The hold of PROCESS_MANAGER in progress, numbered from 1, or 0 while the
/// lock is free. A file-descriptor table changed in a hold is closed to
/// readers that do not take the lock until that hold ends (`FdTable`).
static PM_HOLD: AtomicU64 = AtomicU64::new(0);
static PM_HOLDS: AtomicU64 = AtomicU64::new(0);

/// The PROCESS_MANAGER hold in progress (`PM_HOLD`).
pub fn process_manager_hold() -> u64 {
    PM_HOLD.load(Ordering::Acquire)
}

#[inline(always)]
fn note_process_manager_lock_acquired() {
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    crate::profile::tally(crate::profile::TALLY_PM_LOCK);
    // Written only here, by the lock's holder.
    let hold = PM_HOLDS.load(Ordering::Relaxed) + 1;
    PM_HOLDS.store(hold, Ordering::Relaxed);
    PM_HOLD.store(hold, Ordering::Release);
    let cpu = current_process_manager_cpu();
    PROCESS_MANAGER_OWNER_TID.store(current_process_manager_tid(), Ordering::Relaxed);
    PROCESS_MANAGER_OWNER_CPU.store(cpu, Ordering::Release);
    crate::tracing::providers::teardown::note_process_manager_acquire();
    #[cfg(target_arch = "x86_64")]
    if (cpu as usize) < crate::task::scheduler::MAX_CPUS
        && crate::per_cpu::is_initialized()
        && !crate::arch_interrupts_enabled()
    {
        PM_MASKED_HOLD[cpu as usize].store(masked_hold_context(), Ordering::Relaxed);
    }
}

#[inline(always)]
fn note_process_manager_lock_released(mutated: bool) {
    PROCESS_MANAGER_MUTATIONS.release(mutated);
    #[cfg(target_arch = "x86_64")]
    if let Some(cpu) = process_manager_owner_snapshot().map(|(cpu, _)| cpu as usize) {
        if cpu < crate::task::scheduler::MAX_CPUS {
            PM_MASKED_HOLD[cpu].store(0, Ordering::Relaxed);
        }
    }
    PROCESS_MANAGER_OWNER_TID.store(PM_LOCK_OWNER_NONE, Ordering::Relaxed);
    PROCESS_MANAGER_OWNER_CPU.store(PM_LOCK_OWNER_NONE, Ordering::Release);
    PM_HOLD.store(0, Ordering::Release);
}

/// x86_64: per CPU, nonzero while it holds PROCESS_MANAGER taken with
/// interrupts masked, so that until the release nothing but the holder runs
/// there: 1 for a holder in thread context, 2 for one in interrupt context.
/// A reschedule IPI the holder asks for is sent once the lock is released
/// (`defers_resched_ipis`). Sent under the lock, a slow APIC write held every
/// CPU waiting for it, for up to 30 ms when forced.
#[cfg(target_arch = "x86_64")]
static PM_MASKED_HOLD: [core::sync::atomic::AtomicU8; crate::task::scheduler::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU8::new(0) }; crate::task::scheduler::MAX_CPUS];

#[cfg(target_arch = "x86_64")]
fn masked_hold_context() -> u8 {
    1 + crate::per_cpu::in_irq_context() as u8
}

/// x86_64: whether a reschedule IPI asked for now on CPU `cpu` comes from
/// the context holding PROCESS_MANAGER there with interrupts masked, and so
/// is sent after the release. An interrupt handler that runs on a holder
/// which unmasked interrupts is a different context and sends at once.
#[cfg(target_arch = "x86_64")]
pub fn defers_resched_ipis(cpu: usize) -> bool {
    let hold = PM_MASKED_HOLD[cpu].load(Ordering::Relaxed);
    hold != 0 && hold == masked_hold_context()
}

/// Releases of holders that exposed mutable access. Read-only holders cannot
/// change child wait state and must not invalidate an empty WNOHANG scan.
static PROCESS_MANAGER_MUTATIONS: wait_epoch::WaitEpoch = wait_epoch::WaitEpoch::new();

pub fn process_manager_mutations() -> u64 {
    PROCESS_MANAGER_MUTATIONS.load()
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub(crate) fn current_process_manager_cpu() -> u64 {
    crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id()
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn current_process_manager_cpu() -> u64 {
    use crate::arch_impl::current::percpu::X86PerCpu;
    use crate::arch_impl::PerCpuOps;

    X86PerCpu::cpu_id()
}

// The holder and the block assertion call this with migration excluded.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub(crate) fn current_process_manager_tid() -> u64 {
    let thread = crate::per_cpu::current_thread_ptr().cast::<crate::task::thread::Thread>();
    if thread.is_null() {
        PM_LOCK_OWNER_TID_UNKNOWN
    } else {
        // The running thread keeps its own scheduler object live.
        unsafe { (*thread).id }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn current_process_manager_tid() -> u64 {
    crate::per_cpu::current_thread_id_lock_free().unwrap_or(PM_LOCK_OWNER_TID_UNKNOWN)
}

mod owner_query;
pub use owner_query::{process_manager_held_on_current_cpu, process_manager_owner_snapshot};

/// #821: a scope, entered on the CPU that takes an interrupt, inside which no
/// BLOCKING `PROCESS_MANAGER` acquisition may happen.
///
/// The TTY input IRQ entry is the first member. `manager()` and
/// `with_process_manager()` wait for a lock a thread-context holder can own
/// with interrupts live -- on x86_64 `manager()` performs no mask operation at
/// all -- so an acquisition taken from inside such a scope is the #821 defect
/// itself rather than a symptom of it. The depth is kept per CPU because the
/// scope belongs to the CPU taking the interrupt; the violation counter is
/// global because a violation on any CPU is the same fact.
///
/// `try_manager()` is deliberately NOT counted. It does not wait, and since
/// PR #833 it masks around its hold on both arches, so the IRQ side is allowed
/// to use it.
const NO_BLOCKING_PM_CPUS: usize = crate::tracing::MAX_CPUS;

#[allow(clippy::declare_interior_mutable_const)]
const NO_BLOCKING_PM_DEPTH_INIT: AtomicU64 = AtomicU64::new(0);
static NO_BLOCKING_PM_DEPTH: [AtomicU64; NO_BLOCKING_PM_CPUS] =
    [NO_BLOCKING_PM_DEPTH_INIT; NO_BLOCKING_PM_CPUS];
static NO_BLOCKING_PM_ACQUISITIONS: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
fn no_blocking_pm_slot_index() -> usize {
    (current_process_manager_cpu() as usize).min(NO_BLOCKING_PM_CPUS - 1)
}

/// RAII marker for a region that must take no blocking `PROCESS_MANAGER`
/// acquisition. The slot index is captured at entry and released on the same
/// slot, so a region that is entered on one CPU and left on another cannot
/// leave a permanent depth behind.
pub struct NoBlockingProcessManagerScope {
    slot: usize,
}

impl NoBlockingProcessManagerScope {
    #[inline(always)]
    pub fn enter() -> Self {
        let slot = no_blocking_pm_slot_index();
        NO_BLOCKING_PM_DEPTH[slot].fetch_add(1, Ordering::Relaxed);
        Self { slot }
    }
}

impl Drop for NoBlockingProcessManagerScope {
    #[inline(always)]
    fn drop(&mut self) {
        let _ = NO_BLOCKING_PM_DEPTH[self.slot].fetch_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |depth| depth.checked_sub(1),
        );
    }
}

/// Count of blocking `PROCESS_MANAGER` acquisitions taken inside a
/// `NoBlockingProcessManagerScope`. A reading of 0 is the property; a reading
/// above 0 is the #821 defect class, live.
pub fn no_blocking_pm_acquisitions() -> u64 {
    NO_BLOCKING_PM_ACQUISITIONS.load(Ordering::Relaxed)
}

/// Whether a `NoBlockingProcessManagerScope` is open on this CPU.
///
/// #822 reads this. The scope is entered at exactly one place --
/// `TtyDevice::input_char_nonblock`, the body both architectures' input
/// interrupts reach -- so an acquisition taken while it reads true was taken
/// inside a TTY interrupt entry. #821 uses the same depth to count blocking
/// `PROCESS_MANAGER` acquisitions; #822 uses it to count acquisitions of the
/// console TTY's own `foreground_pgrp` mutex, which is a lock a thread holds
/// with interrupts unmasked.
#[inline(always)]
pub fn in_no_blocking_process_manager_scope() -> bool {
    NO_BLOCKING_PM_DEPTH[no_blocking_pm_slot_index()].load(Ordering::Relaxed) != 0
}

#[inline(always)]
fn note_blocking_process_manager_acquisition() {
    if NO_BLOCKING_PM_DEPTH[no_blocking_pm_slot_index()].load(Ordering::Relaxed) != 0 {
        NO_BLOCKING_PM_ACQUISITIONS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Initialize the process management system
pub fn init() {
    // Made now, so that no exit has to allocate it.
    let _ = crate::ipc::fd::FdTable::closed();
    let manager = ProcessManager::new();
    *PROCESS_MANAGER.lock() = Some(manager);
    log::info!("Process management initialized");
}

/// Get a reference to the global process manager.
///
/// On ARM64, this disables interrupts before acquiring the lock to prevent
/// single-CPU deadlocks where a timer interrupt tries to re-acquire the lock
/// from the context switch path.
///
/// On x86_64 interrupts stay enabled, so this raises the preempt count before
/// acquiring and the guard lowers it after releasing. The timer's return path
/// does not switch away from kernel code with a non-zero count, so a holder is
/// always running: nothing on this CPU can observe PROCESS_MANAGER held by a
/// thread that has been switched out. `try_manager()` and
/// `with_process_manager()` already hold the lock with interrupts masked,
/// which gives them the same property.
pub fn manager() -> ProcessManagerGuard {
    // #821. Recorded BEFORE the acquisition, so a call that wedges on a lock
    // this CPU already owns, and so does not return, is still counted.
    note_blocking_process_manager_acquisition();
    #[cfg(target_arch = "aarch64")]
    {
        let saved_daif: u64;
        unsafe {
            core::arch::asm!("mrs {}, daif", out(reg) saved_daif, options(nomem, nostack));
            core::arch::asm!("msr daifset, #0xf", options(nomem, nostack));
        }
        crate::arch_impl::aarch64::irq_mask_account::opened();
        let guard = PROCESS_MANAGER.lock();
        note_process_manager_lock_acquired();
        ProcessManagerGuard {
            _guard: core::mem::ManuallyDrop::new(guard),
            mutated: false,
            saved_daif,
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        let preempt_braked = crate::per_cpu::is_initialized();
        if preempt_braked {
            crate::per_cpu::preemption_hold();
        }
        let guard = lock_process_manager();
        note_process_manager_lock_acquired();
        ProcessManagerGuard {
            _guard: core::mem::ManuallyDrop::new(guard),
            mutated: false,
            preempt_braked,
        }
    }
}

/// x86_64: PROCESS_MANAGER, waited for. The waiting CPU dispatches nothing
/// meanwhile, so past a few microseconds its peers take what is queued on it
/// (`task::scheduler::LockSpin`): a holder whose vCPU has stopped then holds
/// up the waiter alone, not every thread queued behind it (#1650).
#[cfg(target_arch = "x86_64")]
fn lock_process_manager() -> spin::MutexGuard<'static, Option<ProcessManager>> {
    if let Some(guard) = PROCESS_MANAGER.try_lock() {
        return guard;
    }
    let mut spin = crate::task::scheduler::LockSpin::new();
    loop {
        if let Some(guard) = PROCESS_MANAGER.try_lock() {
            return guard;
        }
        spin.tick();
        core::hint::spin_loop();
    }
}

/// PROCESS_MANAGER, taken once no fork is copying the address space `thread`
/// runs in (`memory::fork_copy`): the acquisition for a syscall that changes
/// its caller's mappings, or reads its tables (`manager_once_copied`).
/// Called from syscall context holding no lock.
pub fn manager_for_address_space(thread: u64) -> ProcessManagerGuard {
    manager_once_copied(|manager| {
        manager
            .find_process_by_thread(thread)
            .and_then(|(_, process)| process.cr3_value())
    })
}

/// PROCESS_MANAGER, taken once no fork is copying the address space `root_of`
/// names under it (`memory::fork_copy`). With a copy in progress the lock is
/// released and the copy waited for, with interrupts enabled, so a section
/// that would change or read that address space holds neither the lock nor
/// its CPU's interrupts while the fork copies. Called holding no lock.
pub fn manager_once_copied(root_of: impl Fn(&ProcessManager) -> Option<u64>) -> ProcessManagerGuard {
    manager().after_fork_copy(root_of)
}

impl ProcessManagerGuard {
    /// Keep this guard if a fork may claim the address space. Otherwise release it,
    /// wait for the copy, and acquire it again before rechecking the root.
    pub(crate) fn after_fork_copy(
        mut self,
        root_of: impl Fn(&ProcessManager) -> Option<u64>,
    ) -> Self {
        loop {
            let root = self.as_ref().and_then(&root_of);
            let Some(root) = root.filter(|&root| crate::memory::fork_copy::must_wait(root)) else {
                return self;
            };
            drop(self);
            let masked = !crate::arch_interrupts_enabled();
            // SAFETY: no lock is held; the mask is restored below.
            unsafe { crate::arch_enable_interrupts() };
            crate::memory::fork_copy::wait_for_claim(root);
            if masked {
                // SAFETY: restores the caller's masked state.
                unsafe { crate::arch_disable_interrupts() };
            }
            self = manager();
        }
    }
}

/// Proof that PROCESS_MANAGER is held on this CPU, by the code a fault
/// interrupted, without a guard in hand. The only way to obtain one is
/// `pm_held_on_this_cpu()`.
///
/// No x86_64 holder can be switched out (see `manager()`), so a lock owned by
/// this CPU belongs to the code running on it when the fault was taken. That
/// code is not always the per-CPU current thread: `switch_to_thread` installs
/// the incoming thread and then delivers its signals, writing its user stack,
/// under the lock the outgoing thread's dispatch took. A fault inside such a
/// section cannot take the lock again, but it may edit the faulting process's
/// page table, because the section the edit would otherwise wait for is the one
/// it interrupted.
#[cfg(target_arch = "x86_64")]
pub struct PmHeldOnThisCpu(());

/// Returns the proof that PROCESS_MANAGER is held on this CPU, or `None` when
/// the lock is free or held on another CPU.
#[cfg(target_arch = "x86_64")]
pub fn pm_held_on_this_cpu() -> Option<PmHeldOnThisCpu> {
    process_manager_held_on_current_cpu().then_some(PmHeldOnThisCpu(()))
}

/// Execute a function with the process manager while interrupts are disabled
/// This prevents deadlock when the timer interrupt tries to access the process manager
#[cfg(target_arch = "x86_64")]
pub fn with_process_manager<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&mut ProcessManager) -> R,
{
    // #821, for the same reason as `manager()`.
    note_blocking_process_manager_acquisition();
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut manager_lock = lock_process_manager();
        note_process_manager_lock_acquired();
        let result = manager_lock.as_mut().map(|manager| {
            let result = f(manager);
            manager.finish_group_resets();
            result
        });
        note_process_manager_lock_released(true);
        drop(manager_lock);
        crate::task::scheduler::send_deferred_resched_ipis();
        result
    })
}

/// The only public process-exit entry point. The locked half can return a
/// receipt only into this function; PM is out of scope before the receipt is
/// enqueued and before notification redemption enters scheduler/SERIAL code.
pub fn exit_process_and_retire(pid: ProcessId, exit_code: i32) -> ExitOutcome {
    // SEM_UNDO adjustments are applied, and the working directory, the
    // namespaces, and the program's file released, before the commit below
    // makes the row a zombie its parent can reap.
    crate::ipc::sysv::row_exit(pid);
    crate::window::row_exit(pid);
    let released = with_process_manager(|pm| {
        pm.get_process_mut(pid).map(|process| (process.cwd.release(), process.namespaces.release(), process.exe.take()))
    });
    drop(released);
    namespaces::kick();
    // Captured before PM, as `handle_thread_exit` does: no scheduler state is
    // consulted while PM is held.
    let report_claimer = crate::task::scheduler::current_thread_id().unwrap_or(0);
    let mut fifo_opens = alloc::vec::Vec::new();
    let mut gpu_owner = None;
    let locked = with_process_manager(|pm| {
        // A FIFO open the row's thread was parked in when a kill terminated
        // it still holds its reader or writer reference; take it here and
        // give it back below, outside PROCESS_MANAGER.
        if let Some(process) = pm.get_process_mut(pid) {
            fifo_opens = core::mem::take(&mut process.pending_fifo_opens);
        }
        let Some(process) = pm.get_process(pid) else {
            return (
                ExitOutcome::Missing,
                None,
                None,
                exit_code,
                false,
                None,
                None,
                false,
            );
        };
        let outcome = if process.is_terminated() {
            ExitOutcome::RepeatCommit
        } else {
            ExitOutcome::FirstCommit
        };
        let thread_id = process.main_thread.as_ref().map(|thread| thread.id);
        // acct(5) ac_tty: the terminal before a session leader's exit gives it up.
        let acct_ctty = acct::exit_ctty(pm, pid);
        let terminal_exit = crate::tty::ctty::on_exit_locked(pm, pid);
        // The exit's children go to their reaper there, and the groups it
        // orphans with a stopped member are marked, asked once per row
        // whichever exit path gets there first (E1-13b).
        let (receipt, orphaned) = pm.exit_process_locked(pid, exit_code);
        // acct(2): the process's record, if this was its last row.
        acct::note_exit(pm, pid, acct_ctty);
        crate::syscall::pidfd::ended_or_reaped();
        {
            gpu_owner = crate::gpu::exited_locked(pm, pid);
        }
        let reported_exit_code = pm
            .get_process(pid)
            .and_then(|process| process.exit_code)
            .unwrap_or(exit_code);
        // The row is reapable once PM is released, and a reaped row is gone
        // from `handle_thread_exit`'s lookup: claim the report in this same
        // hold, so a parent that reaps first cannot leave it unredeemed.
        let report_claimed = pm
            .get_process_mut(pid)
            .is_some_and(|process| process.exit_notifications.claim_report(report_claimer));
        // Last, as a parent that declines zombies has the row reaped here.
        let _ = pm.signal_tracer(pid);
        let leader = pm.thread_group_of(pid).map(ProcessId::new);
        let told = leader.and_then(|leader| pm.process_ended(leader));
        (
            outcome,
            receipt,
            thread_id,
            reported_exit_code,
            orphaned,
            told,
            terminal_exit,
            report_claimed,
        )
    });

    if let Some(owner) = gpu_owner {
        crate::gpu::owner_ended(owner);
    }

    for open in &fifo_opens {
        crate::ipc::fifo::abandon_fifo_open(open);
    }

    let Some((outcome, receipt, thread_id, reported_exit_code, orphaned, told, terminal_exit, report_claimed)) = locked else {
        return ExitOutcome::Missing;
    };
    if let Some(exit) = terminal_exit {
        crate::tty::ctty::finish_exit(exit);
    }
    if outcome == ExitOutcome::FirstCommit {
        crate::ipc::sysv::row_exited(pid);
    }
    acct::kick();

    if let Some(mut receipt) = receipt {
        if let Some(reclaim) = receipt.take_contents() {
            crate::task::process_task::enqueue_process_reclaim(reclaim);
        }
    }
    #[cfg(target_arch = "x86_64")]
    crate::task::process_task::reclaim_deferred_process_resources();

    if let Some(told) = told {
        crate::task::process_task::wake_group_parent(told, pid);
    }
    if orphaned {
        crate::syscall::signal::signal_survivors();
    }

    if report_claimed {
        crate::task::process_task::redeem_exit_report(pid, reported_exit_code, report_claimer);
    }

    #[cfg(all(target_arch = "aarch64", feature = "force_exit_report_reap_race"))]
    force_exit_report_reap_race(pid);

    // The two-phase path finishes the thread's exit. Its report claim finds
    // the report already claimed, here or by a natural exit that committed
    // first, and leaves it to that claimer.
    if let Some(thread_id) = thread_id {
        crate::task::process_task::ProcessScheduler::handle_thread_exit(
            thread_id,
            reported_exit_code,
        );
    }

    outcome
}

/// Hold the first killed `sigkill_teardown_test` row's exit, after its parent
/// was woken and before `handle_thread_exit`, until the parent has reaped it.
/// A row killed by its own parent is skipped: holding that killer holds the
/// reaper. This changes only when the killer runs; the parent reaps through the
/// production wait path and the userspace test keeps its report requirement.
#[cfg(all(target_arch = "aarch64", feature = "force_exit_report_reap_race"))]
fn force_exit_report_reap_race(pid: ProcessId) {
    use core::sync::atomic::AtomicBool;
    static ARMED: AtomicBool = AtomicBool::new(true);
    fn counter() -> u64 {
        let value: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack));
        }
        value
    }
    let killer_thread = crate::task::scheduler::current_thread_id();
    let victim = with_process_manager(|pm| {
        let killer = killer_thread
            .and_then(|thread| pm.find_process_by_thread(thread))
            .map(|(killer, _)| killer);
        pm.get_process(pid).is_some_and(|row| {
            row.name.contains("sigkill_teardown_test") && row.parent != killer
        })
    })
    .unwrap_or(false);
    if !victim || !ARMED.swap(false, Ordering::AcqRel) {
        return;
    }
    let limit = crate::arch_impl::aarch64::timer::frequency_hz() / 20;
    let start = counter();
    while counter().wrapping_sub(start) < limit {
        if with_process_manager(|pm| pm.get_process(pid).is_none()).unwrap_or(true) {
            crate::serial_println!(
                "FORCED_EXIT_REPORT_REAP_RACE: pid={} was reaped while its killer was held",
                pid.as_u64()
            );
            return;
        }
        core::hint::spin_loop();
    }
    panic!("parent did not reap the held victim within 50 ms");
}

/// Execute a function with the process manager while interrupts are disabled (ARM64)
/// This prevents deadlock when timer interrupts try to access the process manager
///
/// A caller that runs with interrupts enabled waits for a busy lock with them enabled, and
/// masks them only to take the lock and for its own hold, so this CPU does not wait out
/// another CPU's hold with its interrupts masked (`gpu_irq_masked_max_us`, #2003). A caller
/// that already masked interrupts may hold an interrupt-safe lock, so it keeps waiting
/// masked.
#[cfg(target_arch = "aarch64")]
pub fn with_process_manager<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&mut ProcessManager) -> R,
{
    // #821, for the same reason as `manager()`.
    note_blocking_process_manager_acquisition();
    let locked = |mut manager_lock: spin::MutexGuard<'static, Option<ProcessManager>>, f: F| {
        note_process_manager_lock_acquired();
        let result = manager_lock.as_mut().map(|manager| {
            let result = f(manager);
            manager.finish_group_resets();
            result
        });
        note_process_manager_lock_released(true);
        drop(manager_lock);
        result
    };
    if crate::arch_interrupts_enabled() {
        let mut f = Some(f);
        loop {
            let done = crate::arch_impl::aarch64::cpu::without_interrupts(|| {
                PROCESS_MANAGER
                    .try_lock()
                    .map(|manager_lock| locked(manager_lock, f.take().expect("process-manager section runs once")))
            });
            if let Some(result) = done {
                return result;
            }
            while PROCESS_MANAGER.is_locked() {
                core::hint::spin_loop();
            }
        }
    }
    crate::arch_impl::aarch64::cpu::without_interrupts(|| locked(PROCESS_MANAGER.lock(), f))
}

/// Try to get the process manager without blocking (for interrupt contexts).
///
/// The acquisition masks local interrupts first and the guard restores the
/// saved state after the release, so a holder cannot be interrupted on its own
/// CPU while it owns the lock. A failed `try_lock` restores immediately and
/// leaves interrupt state exactly as it found it.
///
/// #812: without the mask, a thread-context holder here could take an IRQ whose
/// exit path runs the NetRx softirq on the same CPU, and that softirq acquires
/// PROCESS_MANAGER through the blocking `with_process_manager`. `spin::Mutex`
/// is not reentrant, so the CPU waits on a lock it already owns. The mask makes
/// this accessor differ from `manager()` only in whether it blocks.
pub fn try_manager() -> Option<TryProcessManagerGuard> {
    #[cfg(target_arch = "aarch64")]
    {
        let saved_daif: u64;
        unsafe {
            core::arch::asm!("mrs {}, daif", out(reg) saved_daif, options(nomem, nostack));
            core::arch::asm!("msr daifset, #0xf", options(nomem, nostack));
        }
        crate::arch_impl::aarch64::irq_mask_account::opened();
        let Some(guard) = PROCESS_MANAGER.try_lock() else {
            crate::arch_impl::aarch64::irq_mask_account::restoring(saved_daif);
            unsafe {
                core::arch::asm!(
                    "msr daif, {}",
                    in(reg) saved_daif,
                    options(nomem, nostack)
                );
            }
            return None;
        };
        note_process_manager_lock_acquired();
        Some(TryProcessManagerGuard {
            guard: core::mem::ManuallyDrop::new(guard),
            mutated: false,
            saved_daif,
        })
    }
    #[cfg(target_arch = "x86_64")]
    {
        let interrupts_were_enabled = crate::arch_interrupts_enabled();
        unsafe {
            crate::arch_disable_interrupts();
        }
        let Some(guard) = PROCESS_MANAGER.try_lock() else {
            if interrupts_were_enabled {
                unsafe {
                    crate::arch_enable_interrupts();
                }
            }
            return None;
        };
        note_process_manager_lock_acquired();
        Some(TryProcessManagerGuard {
            guard: core::mem::ManuallyDrop::new(guard),
            mutated: false,
            interrupts_were_enabled,
        })
    }
}

/// How long an interrupt return polls a busy process manager before it gives
/// up and retries after a self-IPI.
#[cfg(target_arch = "x86_64")]
const INTERRUPT_RETURN_PM_POLL_US: u64 = 200;

/// x86_64: `try_manager` for an interrupt return to Ring 3, an idle CPU's
/// dispatch or a page fault (`interrupts::fault_manager`), polling the lock
/// for up to `INTERRUPT_RETURN_PM_POLL_US` while another CPU holds it.
///
/// Those paths cannot wait indefinitely: the holder may be waiting for an
/// interrupt routed to this CPU, which is why a failure is retried after a
/// self-IPI, once pending interrupts have been taken. A single attempt per
/// retry lost to a CPU taking the lock back to back -- a process polling
/// `waitpid`, or one whose small allocations are each an mmap or munmap -- and
/// with four CPUs online a thread went 4 to 13 ms without reaching Ring 3,
/// every attempt landing inside a hold. Polling takes the lock at the holder's
/// next release, and the bound keeps the interrupt the holder may need from
/// waiting longer than that.
#[cfg(target_arch = "x86_64")]
pub fn poll_manager() -> Option<TryProcessManagerGuard> {
    if process_manager_held_on_current_cpu() {
        return None;
    }
    let budget = crate::time::tsc::frequency_hz() / 1_000_000 * INTERRUPT_RETURN_PM_POLL_US;
    let start = crate::time::tsc::read_tsc();
    loop {
        if let Some(guard) = try_manager() {
            return Some(guard);
        }
        if crate::time::tsc::read_tsc().wrapping_sub(start) >= budget {
            return None;
        }
        core::hint::spin_loop();
    }
}

/// Create a new user process using the new architecture
/// Note: Uses architecture-specific ELF loader and process creation
#[allow(dead_code)]
pub fn create_user_process(
    name: alloc::string::String,
    elf_data: &[u8],
) -> Result<ProcessId, &'static str> {
    creation::create_user_process(name, elf_data)
}

/// Get the current process ID
#[allow(dead_code)]
pub fn current_pid() -> Option<ProcessId> {
    let manager_guard = manager();
    let manager = manager_guard.as_ref()?;
    manager.current_pid()
}

/// Exit the current process
#[allow(dead_code)]
pub fn exit_current(exit_code: i32) {
    log::debug!("exit_current called with code {}", exit_code);

    if let Some(pid) = current_pid() {
        log::debug!("Current PID is {}", pid.as_u64());
        exit_process_by_pid(pid, exit_code);
    } else {
        log::error!("No current PID set!");
    }
}

fn exit_process_by_pid(pid: ProcessId, exit_code: i32) {
    let _ = exit_process_and_retire(pid, exit_code);
}

#[cfg(feature = "boot_tests")]
pub(crate) fn exit_process_for_teardown_test(pid: ProcessId, exit_code: i32) {
    exit_process_by_pid(pid, exit_code);
}
