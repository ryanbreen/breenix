//! Wait queues: the kernel binding of the event queue (`task::event_queue`).
//!
//! Clean-room implementation (E2.1; rulings DEV-36(2), DEV-37(1a)), written
//! from brief B1 in `docs/cleanroom/derivation-assessment.md` and the E2
//! design. `event_queue` holds the queue and its protocol; this module supplies
//! its hooks from the scheduler and holds the sleep itself.

use super::event_queue::{EventQueue, Hooks};
use super::thread::ThreadState;

pub use super::event_queue::PrepareOutcome;

/// The scheduler and CPU operations the event queue uses. `task::park`
/// implements the park contract's hooks on the same type.
pub(crate) struct KernelHooks;

impl Hooks for KernelHooks {
    type Irq = crate::irq_safe_mutex::IrqState;

    #[inline(always)]
    fn mask_irqs(&self) -> Self::Irq {
        crate::irq_safe_mutex::IrqState::save_and_mask()
    }

    #[inline(always)]
    fn restore_irqs(&self, saved: Self::Irq) {
        saved.restore();
    }

    fn current_tid(&self) -> Option<u64> {
        crate::task::scheduler::current_thread_id()
    }

    fn publish_blocked(&self, tid: u64, deadline_ns: Option<u64>, queue: usize) -> bool {
        publish_unless(tid, deadline_ns, queue, || false)
    }

    fn end_wait(&self, tid: u64) {
        crate::task::scheduler::with_thread_mut(tid, |thread| {
            thread.blocked_in_syscall = false;
            if thread.state == ThreadState::BlockedOnIO {
                thread.set_running();
                thread.wake_time_ns = None;
            }
        });
    }

    /// The queue lock is held and `tid` is linked, so its wait word's current
    /// wait is the one this wake is for (`task::park_core`): end it as woken,
    /// then make the thread runnable.
    fn wake_task(&self, tid: u64) {
        super::park::arrive_woken_task(tid);
        crate::task::scheduler::wake_waitqueue_thread(tid);
    }

    /// As `wake_task`, without the scheduler lock.
    fn wake_from_interrupt(&self, tid: u64) {
        super::park::arrive_woken(tid);
        crate::task::scheduler::isr_unblock_for_io(tid);
    }
}

/// Publish the current thread `tid` blocked, unless its wait has `ended`, which
/// is asked under the lock that a wake takes to look at the thread's state.
/// ARM64 records `queue` in the thread's wait-site record for the lockup
/// capture.
#[cfg(target_arch = "aarch64")]
pub(super) fn publish_unless(tid: u64, deadline_ns: Option<u64>, queue: usize, ended: impl Fn() -> bool) -> bool {
    crate::task::scheduler::with_scheduler(|sched| {
        !ended() && sched.block_current_for_io_publish(deadline_ns, queue as u64) == Some(tid)
    })
    .unwrap_or(false)
}

/// x86-64 publishes under this CPU's run-queue lock. It keeps no
/// wait-site record, so the queue identity has no use here.
#[cfg(not(target_arch = "aarch64"))]
pub(super) fn publish_unless(tid: u64, deadline_ns: Option<u64>, _queue: usize, ended: impl Fn() -> bool) -> bool {
    crate::task::scheduler::with_current(|sched| {
        !ended()
            && sched.current_thread_id_inner() == Some(tid)
            && sched.block_current_for_io_with_timeout(deadline_ns)
    })
    .unwrap_or(false)
}

/// A queue of threads that wait for one event: an `EventQueue` on the kernel's
/// scheduler. A wake is a hint, so a waiter rechecks its condition.
///
/// No method logs. Each may be called with interrupts on or off.
pub struct WaitQueue {
    queue: EventQueue,
}

impl WaitQueue {
    pub const fn new() -> Self {
        Self { queue: EventQueue::new() }
    }

    /// The queue itself, for `task::park`.
    pub(crate) fn event_queue(&self) -> &EventQueue {
        &self.queue
    }

    /// Register the current thread and publish it blocked. Returns its TID, or
    /// no TID with nothing registered: `state` is not `BlockedOnIO`, the thread
    /// may not sleep, or there was no memory for the entry.
    pub fn begin_wait(&self, state: ThreadState) -> Option<u64> {
        if state != ThreadState::BlockedOnIO {
            return None;
        }
        self.queue.prepare(&KernelHooks, None)
    }

    /// `begin_wait` if `cond` holds, with an optional absolute deadline.
    /// `cond` runs under the queue lock, so a notifier that made it false first
    /// is seen here, and a later one finds this thread published.
    pub(crate) fn begin_wait_if<F: FnOnce() -> bool>(
        &self,
        state: ThreadState,
        wake_time_ns: Option<u64>,
        cond: F,
    ) -> PrepareOutcome {
        if state != ThreadState::BlockedOnIO {
            return PrepareOutcome::PublishFailed;
        }
        self.queue.prepare_checked(&KernelHooks, wake_time_ns, cond)
    }

    /// Make room for `additional` registrations, which then do not allocate.
    pub(crate) fn try_reserve_waiters(&self, additional: usize) -> bool {
        self.queue.try_reserve(&KernelHooks, additional)
    }

    /// End the current thread's wait, however it ended.
    pub fn leave(&self) {
        self.queue.finish(&KernelHooks);
    }

    /// `leave` for the calling thread, by the TID it registered with.
    pub(crate) fn leave_for(&self, tid: u64) {
        self.queue.finish_for(&KernelHooks, tid);
    }

    /// Wake each registered thread, oldest first. Task context, with no lock
    /// that the scheduler path takes.
    pub fn notify_all(&self) {
        self.queue.wake_all(&KernelHooks);
    }

    /// `notify_all` without the scheduler lock, for a caller that holds the
    /// process manager or another lock that the scheduler path takes.
    pub fn notify_all_deferred(&self) {
        self.queue.wake_all_deferred(&KernelHooks);
    }

    /// Wake the oldest registered thread. Returns how many there were to wake.
    /// The context of `notify_all`.
    pub fn notify_one(&self) -> u32 {
        self.queue.wake_n(&KernelHooks, 1)
    }

    /// Wake `tid`, if it is registered. The context of `notify_all`.
    pub fn notify_thread(&self, tid: u64) {
        self.queue.wake_thread(&KernelHooks, tid);
    }

    /// Wake up to `max` registered threads from a hard interrupt, without
    /// spinning. Returns 0 when the queue is busy; its holder then pays the
    /// wakes when it unlocks.
    pub(crate) fn try_notify_from_irq(&self, max: u32) -> u32 {
        self.queue.wake_n_from_irq(&KernelHooks, max)
    }

    /// Register `tid` without publishing it, for a wait on several queues.
    /// False when out of memory.
    pub(crate) fn add_waiter(&self, tid: u64) -> bool {
        self.queue.add(&KernelHooks, tid)
    }

    /// Unlink the oldest threads into `out` without waking them. Returns how
    /// many.
    pub(crate) fn take_waiters(&self, out: &mut [u64]) -> usize {
        self.queue.take_oldest(&KernelHooks, out)
    }

    /// Unlink `tid` without waking it. True when it was registered.
    pub fn take_waiter(&self, tid: u64) -> bool {
        self.queue.take(&KernelHooks, tid)
    }

    pub fn has_waiters(&self) -> bool {
        self.queue.has_waiters(&KernelHooks)
    }

    /// Whether `tid` is registered: a wake takes it off the queue.
    pub(crate) fn contains_waiter(&self, tid: u64) -> bool {
        self.queue.contains(&KernelHooks, tid)
    }
}

/// x86-64: sleep a thread that is published blocked. `arch_halt_while_blocked`
/// switches away whenever the thread may be switched and another thread is
/// queued here or the thread is not pinned here, so the reschedule this used
/// to request first is gone (E2.3: a committed park switches away). The
/// blocked check is redone with interrupts masked before any halt, so a wake
/// that lands after it ends the halt (B1 requirement 11). Callers loop until
/// they are no longer blocked.
#[cfg(not(target_arch = "aarch64"))]
#[track_caller]
pub(crate) fn halt_blocked_current() {
    crate::arch_halt_while_blocked();
}

/// Sleep while the current thread is published blocked, and return once it
/// is runnable. The caller holds one preemption level (a syscall's entry
/// level, or one it took); it is released for the sleep and taken back before
/// returning, and the entry interrupt state is restored (B1 requirement 9).
///
/// ARM64 enters through this stub so the caller's return address reaches
/// `sleep_from` before a Rust prologue can change it; the lockup capture then
/// names the blocked call site (B1 requirement 10).
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
pub extern "C" fn schedule_current_wait() {
    core::arch::naked_asm!("mov x0, x30", "b {}", sym sleep_from);
}

#[cfg(target_arch = "aarch64")]
extern "C" fn sleep_from(return_pc: u64) {
    sleep_while_blocked(return_pc);
}

/// Sleep while the current thread is published blocked (see the ARM64 entry).
#[cfg(not(target_arch = "aarch64"))]
pub fn schedule_current_wait() {
    sleep_while_blocked();
}

fn current_still_blocked() -> bool {
    crate::task::scheduler::with_current(|sched| {
        sched
            .current_thread_mut()
            .is_some_and(|thread| thread.state == ThreadState::BlockedOnIO)
    })
    .unwrap_or(false)
}

/// ARM64: name the blocked site in the wait-site record the publication made,
/// and return how many times the scheduler has saved this thread while it
/// was blocked on I/O, so the return can tell whether the wait parked.
#[cfg(target_arch = "aarch64")]
fn note_wait_site(return_pc: u64) -> u64 {
    crate::task::scheduler::with_scheduler(|sched| {
        sched.current_thread_mut().map(|thread| {
            thread.wait_site.set_pc(return_pc);
            thread.io_park_epoch.load(core::sync::atomic::Ordering::Relaxed)
        })
    })
    .flatten()
    .unwrap_or(0)
}

/// ARM64: count the wait's return in the thread's progress record, as parked
/// or as returning without a park.
#[cfg(target_arch = "aarch64")]
fn note_wait_return(parks_before: u64) {
    // SAFETY: the current thread's record stays live while it runs.
    if let Some(thread) = unsafe { super::thread::arm_current_thread_ptr().as_ref() } {
        let parks = thread.io_park_epoch.load(core::sync::atomic::Ordering::Relaxed);
        thread.lockup_progress.record_wait_return(parks != parks_before);
    }
}

fn sleep_while_blocked(#[cfg(target_arch = "aarch64")] return_pc: u64) {
    #[cfg(target_arch = "aarch64")]
    let parks_before = note_wait_site(return_pc);
    let irqs_were_enabled = crate::arch_interrupts_enabled();
    let released = super::park::release_for_sleep();
    switch_while_blocked();
    super::park::retake_after_sleep(released);
    if !irqs_were_enabled {
        // SAFETY: the caller entered with interrupts masked and expects them
        // masked on return.
        unsafe { crate::arch_disable_interrupts() };
    }
    #[cfg(target_arch = "aarch64")]
    note_wait_return(parks_before);
}

fn switch_while_blocked() {
    loop {
        if !current_still_blocked() {
            break;
        }
        // ARM64 switches away through the native scheduler whatever level
        // remains. No deferred reclamation runs here: it takes locks, and
        // with the blocked state published and preemption released, an
        // interrupt exit can switch the thread out while it holds one
        // (`arch_halt_while_blocked` omits reclamation for the same reason).
        #[cfg(target_arch = "aarch64")]
        crate::arch_impl::aarch64::context_switch::schedule_from_kernel();
        #[cfg(not(target_arch = "aarch64"))]
        halt_blocked_current();
    }
}

/// `task::park`'s switch: the wait has already released its levels and
/// restores them and the interrupt state itself. ARM64 keeps the wait-site
/// record the publication made and counts the return in the thread's
/// progress record.
pub(super) fn sleep_released() {
    #[cfg(target_arch = "aarch64")]
    let parks_before = park_epoch();
    switch_while_blocked();
    #[cfg(target_arch = "aarch64")]
    note_wait_return(parks_before);
}

#[cfg(target_arch = "aarch64")]
fn park_epoch() -> u64 {
    crate::task::scheduler::with_scheduler(|sched| {
        sched
            .current_thread_mut()
            .map(|thread| thread.io_park_epoch.load(core::sync::atomic::Ordering::Relaxed))
    })
    .flatten()
    .unwrap_or(0)
}
