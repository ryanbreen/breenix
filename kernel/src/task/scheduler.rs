//! Preemptive scheduler implementation
//!
//! This module implements a round-robin scheduler for kernel threads.
//!
//! # Lock Ordering Discipline
//!
//! The kernel uses a strict lock ordering hierarchy to prevent deadlocks.
//! Locks must ALWAYS be acquired in the order listed below. Never acquire a
//! higher-priority (lower-numbered) lock while holding a lower-priority
//! (higher-numbered) lock.
//!
//! ```text
//! Level 1: SCHEDULER       (kernel/src/task/scheduler.rs)     — highest priority
//! Level 2: PROCESS_MANAGER (kernel/src/process/mod.rs)
//! Level 3: STDIN_BUFFER / BLOCKED_READERS (kernel/src/ipc/stdin.rs)
//! Level 4: SERIAL1         (kernel/src/serial.rs, x86_64)     — lowest priority
//! ```
//!
//! ## Serial output on aarch64
//!
//! Aarch64 serial output takes no lock. Every writer goes through
//! `crate::serial_line`, which owns the UART only while a record's bytes are
//! written, with IRQs masked, and is reentrant on the owning CPU, so output is
//! safe while holding SCHEDULER or PROCESS_MANAGER and from interrupt context.
//! The rules below are about the x86_64 SERIAL1 lock.
//!
//! ## Key Rules (x86_64)
//!
//! - **Never acquire SERIAL1 while holding SCHEDULER or PROCESS_MANAGER.**
//!   This means no `serial_println!`, `log_serial_println!`, or `write_byte()`
//!   calls from code that holds the scheduler lock. Use `raw_serial_char()` /
//!   `raw_serial_str()` from `interrupts/context_switch.rs` for lock-free
//!   debug output instead.
//!
//! - **Never acquire SCHEDULER while holding SERIAL1.** Timer interrupts that
//!   fire while SERIAL1 is held must not try to acquire SCHEDULER.
//!
//! - **IRQ context must use lock-free output.** Interrupt handlers (keyboard,
//!   timer, UART RX) must use `raw_serial_char()` / `raw_serial_str()` for any
//!   diagnostic output. They must never call `serial_println!` or
//!   `crate::serial::write_byte()`.
//!
//! ## Rationale
//!
//! With a serial lock shared by all CPUs, if CPU 0 holds SERIAL1 (via
//! `serial_println!`) and CPU 1 holds SCHEDULER, then:
//! - CPU 0's timer interrupt tries to acquire SCHEDULER → spins on CPU 1
//! - CPU 1 tries to log via `serial_println!` → spins on SERIAL1 held by CPU 0
//! - Classic ABBA deadlock.
//!
//! On x86_64, kernel logging goes to COM2 (separate from COM1 user I/O), so
//! the SERIAL1 contention is less severe. The `#[cfg(target_arch = "x86_64")]`
//! guards on `log_serial_println!` calls in this file reflect that difference.

#[cfg(feature = "boot_tests")]
use super::thread::ThreadPrivilege;
use super::thread::{CpuContext, VirtAddr};
use super::nice_quantum::Rivals;
use super::thread::{SchedPolicy, Thread, ThreadState, TimerPop, TimerPopRecord};
#[cfg(target_arch = "x86_64")]
use crate::log_serial_println;
use alloc::{boxed::Box, collections::VecDeque};
use core::cmp::Reverse;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;

/// x86_64: the earliest interval- or POSIX-timer check, published under the
/// whole scheduler; the sleep deadlines are published per CPU (`rq`).
static SIGNAL_TIMERS_NEXT: AtomicU64 = AtomicU64::new(u64::MAX);

/// x86_64: a tick claimed the interval and POSIX timers' check
/// (`timer_deadline_due`), and the next pass on that CPU runs it
/// (`timer_groups::expire`, which clears this).
static SIGNAL_PASS_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Whether a sleep or signal timer needs a scheduling pass on this CPU,
/// without locking or walking any queue in interrupt context.
///
/// One CPU claims a due deadline: it moves the published check a tick later,
/// and its pass (`wake_expired_timers`) publishes the real next one, or the
/// next tick lets another CPU claim it. Every busy CPU used to reschedule on
/// the same due timer, so each expiring entry preempted the computing thread
/// on every busy CPU at once.
#[inline]
pub fn timer_deadline_due() -> bool {
    let now = crate::signal::monotonic_nanos();
    let retry = now.saturating_add(crate::time::timer::MS_PER_TICK * 1_000_000);
    let cpu = current_cpu_id_raw();
    if cpu < MAX_CPUS && rq::claim_due(cpu, now, retry) {
        return true;
    }
    if rq::claim_other_due(cpu, now, retry) {
        return true;
    }
    let signal = SIGNAL_TIMERS_NEXT.load(Ordering::Acquire);
    let claimed = signal != u64::MAX
        && now >= signal
        && SIGNAL_TIMERS_NEXT
            .compare_exchange(signal, retry, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
    if claimed {
        SIGNAL_PASS_REQUESTED.store(true, Ordering::Release);
    }
    claimed
}

/// Exit-batch identity carried by teardown-attributed expedite evidence.
/// P2 uses one pid-derived batch per single-victim request; P9 later assigns
/// one shared id to a group request rather than introducing a parallel type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupBatchId(u64);

impl GroupBatchId {
    pub const fn for_single_victim(pid: u64) -> Self {
        Self(pid)
    }

    const fn as_u64(self) -> u64 {
        self.0
    }
}

#[inline(always)]
fn observe_exit_kick(thread_pid: u64) -> bool {
    if online_cpus() <= 1 {
        return true;
    }
    use crate::tracing::providers::teardown::{EXIT_KICK_BUCKETS, EXIT_KICK_SLOTS};

    let slot = &EXIT_KICK_SLOTS[thread_pid as usize % EXIT_KICK_BUCKETS];
    if let Some((observation, window)) = slot.observe_from_peer(thread_pid) {
        let interval = crate::tracing::trace_timestamp().wrapping_sub(observation.at);
        crate::tracing::providers::teardown::record_exit_kick_observed(
            thread_pid,
            observation.at,
            interval,
            window,
        );
        true
    } else {
        slot.is_observed_for(thread_pid)
    }
}

// Architecture-generic HAL wrappers for interrupt control.
#[cfg(not(target_arch = "aarch64"))]
use crate::arch_interrupts_enabled as are_enabled;
use crate::arch_without_interrupts as without_interrupts;

#[cfg(target_arch = "aarch64")]
mod wake_index;

use super::wake_inbox::WakeInbox;

static WAKE_INBOXES: [WakeInbox; MAX_CPUS] = [const { WakeInbox::new() }; MAX_CPUS];
/// Exactly which inboxes may require a pass, for stalled-owner recovery.
static WAKE_INBOX_CPUS: AtomicU64 = AtomicU64::new(0);
const WAKE_IO: u64 = 1;
const WAKE_GENERIC: u64 = 2;
const WAKE_SIGNAL: u64 = 4;
const WAKE_CHILD_EXIT: u64 = 8;
const WAKE_PLACE: u64 = 16;
const WAKE_HOME_SHIFT: u32 = 8;
const WAKE_HOME_MASK: u64 = 0xff << 8;

const WAKE_ATTRIB_MAX_TIDS: usize = 4096;
const READY_SITE_NONE: u64 = 0;
const READY_SITE_SCHEDULE: u64 = 1;
const READY_SITE_UNBLOCK: u64 = 2;
const READY_SITE_SIGNAL: u64 = 3;
const READY_SITE_CHILD_EXIT: u64 = 4;
const READY_SITE_WAKE_IO_LOCKED: u64 = 5;
const READY_SITE_WAKE_IO_ISR_DRAIN: u64 = 6;
const READY_SITE_TIMER: u64 = 7;

static WAKE_LAST_READY_SITE: [AtomicU64; WAKE_ATTRIB_MAX_TIDS] =
    [const { AtomicU64::new(READY_SITE_NONE) }; WAKE_ATTRIB_MAX_TIDS];

pub static WAKE_SITE_SCHEDULE: AtomicU64 = AtomicU64::new(0);
pub static WAKE_SITE_UNBLOCK: AtomicU64 = AtomicU64::new(0);
pub static WAKE_SITE_ISR_UNBLOCK: AtomicU64 = AtomicU64::new(0);
pub static WAKE_SITE_WAKE_IO_LOCKED: AtomicU64 = AtomicU64::new(0);
pub static WAKE_SITE_SIGNAL: AtomicU64 = AtomicU64::new(0);
pub static WAKE_SITE_CHILD_EXIT: AtomicU64 = AtomicU64::new(0);
pub static WAKE_SITE_TIMER: AtomicU64 = AtomicU64::new(0);

pub static ENQUEUE_SAME_LOCK_OK: AtomicU64 = AtomicU64::new(0);
/// Timer wakes that `wake_expired_timers` put on a ready queue itself (#766).
///
/// Position-neutral by design: it counts the enqueue, not where in the queue
/// the enqueue landed. Its only job is to let a reader tell "the timer-wake
/// enqueue site ran in this window" from "no timer wake reached it at all",
/// which is what the #766 latency oracle needs to know before it reports a
/// number. `WAKE_SITE_TIMER` above cannot answer that: it also counts the
/// still-current arm, which does not enqueue.
pub static ENQUEUE_TIMER_WAKE: AtomicU64 = AtomicU64::new(0);
pub static ENQUEUE_DEFERRED: AtomicU64 = AtomicU64::new(0);
pub static ENQUEUE_ISR_BUFFER: AtomicU64 = AtomicU64::new(0);
pub static ENQUEUE_ISR_BUFFER_DEDUP: AtomicU64 = AtomicU64::new(0);
pub static ENQUEUE_DEFERRED_DRAINED_OK: AtomicU64 = AtomicU64::new(0);
pub static ENQUEUE_ISR_BUFFER_DRAINED_OK: AtomicU64 = AtomicU64::new(0);
pub static ENQUEUE_ALREADY_QUEUED_OK: AtomicU64 = AtomicU64::new(0);
pub static ENQUEUE_OFFLINE_RECLAIMED: AtomicU64 = AtomicU64::new(0);
pub static ENQUEUE_STALLED_RECLAIMED: AtomicU64 = AtomicU64::new(0);

#[inline]
fn wake_tid_index(tid: u64) -> Option<usize> {
    let idx = tid as usize;
    if idx < WAKE_ATTRIB_MAX_TIDS {
        Some(idx)
    } else {
        None
    }
}

#[inline]
fn record_ready_site(tid: u64, site: u64) {
    if let Some(idx) = wake_tid_index(tid) {
        WAKE_LAST_READY_SITE[idx].store(site, Ordering::Relaxed);
    }
}

#[cfg(target_arch = "aarch64")]
const TRACE_SCHED_DIAG_ENTER: u16 = 1;
#[cfg(target_arch = "aarch64")]
const TRACE_SCHED_DIAG_CURRENT_READY: u16 = 2;
#[cfg(target_arch = "aarch64")]
const TRACE_SCHED_DIAG_PICK: u16 = 3;
#[cfg(target_arch = "aarch64")]
const TRACE_SCHED_DIAG_RETURN: u16 = 4;
#[cfg(target_arch = "aarch64")]
const TRACE_SCHED_DIAG_RETURN_NONE: u16 = 5;
const TRACE_SCHED_DIAG_WAKE_TIMER_CURRENT: u16 = 6;
const TRACE_SCHED_DIAG_WAKE_TIMER_ENQUEUE: u16 = 7;
const TRACE_SCHED_DIAG_WAKE_TIMER_DEFERRED: u16 = 8;
const TRACE_SCHED_DIAG_WAKE_TIMER_ALREADY_QUEUED: u16 = 9;

/// SCHED_DIAG_* call sampling (#855), separate from context diagnostics.
/// With TRACE_DIAG_SAMPLE=1024, GDB found 960-1022 of 1024 slots on
/// CPUs 1-3 occupied by this family; strict boots retained 0, 22, and 0 ms.
/// Sampling at 8192 retained 921, 895, and 901 ms in three strict boots;
/// at 16384: 896, 938, and 936 ms. GDB then found only 6-9 SCHED_DIAG
/// events per 1024-slot peer ring: ordinary switch/queue/IPI events limit
/// retention. Keep 8192: 16384 gave no material gain; enlarge the ring instead.
/// Evidence: planning/green-program/tracing/serials/855/ (sched16384).
#[cfg(target_arch = "aarch64")]
const TRACE_SCHED_DIAG_SAMPLE: u64 = 8192;

#[cfg(target_arch = "aarch64")]
const _: () = assert!(
    TRACE_SCHED_DIAG_SAMPLE.is_power_of_two(),
    "TRACE_SCHED_DIAG_SAMPLE must be a power of two so the sampling guard can test it \
     with a single bitwise AND instead of a runtime division"
);

/// claim-lint:ok: tests/ctx_diag_ring_sample_structure.rs pins the 3/3
/// padded counter declarations; size/alignment assertions below pin 64 bytes.
/// Cache-line pads a single per-CPU counter so 8 CPUs writing 8 different
/// indices do not invalidate each other's line (T-3, #855 fix pass). A bare
/// `[AtomicU64; MAX_CPUS]` packs all 8 elements into one 64-byte line at
/// MAX_CPUS=8; this type gives each element its own line instead. Same
/// idea as `context_switch.rs`'s `CacheLineAligned`, kept local here rather
/// than importing that module's private type across files.
#[cfg(target_arch = "aarch64")]
#[repr(align(64))]
struct CacheLinePadded<T>(T);

#[cfg(target_arch = "aarch64")]
impl<T> core::ops::Deref for CacheLinePadded<T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(target_arch = "aarch64")]
static SCHED_DIAG_CALL_COUNT: [CacheLinePadded<AtomicU64>;
    crate::arch_impl::aarch64::constants::MAX_CPUS] =
    [const { CacheLinePadded(AtomicU64::new(0)) }; crate::arch_impl::aarch64::constants::MAX_CPUS];

#[cfg(target_arch = "aarch64")]
const _: () = assert!(
    core::mem::size_of::<CacheLinePadded<AtomicU64>>() == 64,
    "each SCHED_DIAG per-CPU call counter must occupy its own 64-byte cache line"
);
#[cfg(target_arch = "aarch64")]
const _: () = assert!(
    core::mem::align_of::<CacheLinePadded<AtomicU64>>() == 64,
    "each SCHED_DIAG per-CPU call counter must be 64-byte aligned"
);

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn trace_sched_diag(stage: u16, tid: u64, old_id: u64, new_id: u64, flags: u32) {
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    let sampled = if cpu_id < SCHED_DIAG_CALL_COUNT.len() {
        let count = SCHED_DIAG_CALL_COUNT[cpu_id].fetch_add(1, Ordering::Relaxed);
        count & (TRACE_SCHED_DIAG_SAMPLE - 1) == 0
    } else {
        true
    };
    if !sampled {
        crate::tracing::providers::counters::SCHED_DIAG_SAMPLE_DROPPED.increment();
        return;
    }

    crate::tracing::record_event(
        crate::tracing::TraceEventType::SCHED_DIAG_STAGE,
        0,
        ((stage as u32) << 16) | ((tid as u32) & 0xFFFF),
    );
    crate::tracing::record_event(
        crate::tracing::TraceEventType::SCHED_DIAG_TID_PAIR,
        0,
        (((old_id as u32) & 0xFFFF) << 16) | ((new_id as u32) & 0xFFFF),
    );
    crate::tracing::record_event(crate::tracing::TraceEventType::SCHED_DIAG_FLAGS, 0, flags);
}

#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn trace_sched_diag(_stage: u16, _tid: u64, _old_id: u64, _new_id: u64, _flags: u32) {}

pub fn emit_wake_attribution_counters() {
    crate::serial_println!(
        "[wake-attrib] schedule={} unblock={} isr_unblock={} wake_io={} signal={} child={} timer={}",
        WAKE_SITE_SCHEDULE.load(Ordering::Relaxed),
        WAKE_SITE_UNBLOCK.load(Ordering::Relaxed),
        WAKE_SITE_ISR_UNBLOCK.load(Ordering::Relaxed),
        WAKE_SITE_WAKE_IO_LOCKED.load(Ordering::Relaxed),
        WAKE_SITE_SIGNAL.load(Ordering::Relaxed),
        WAKE_SITE_CHILD_EXIT.load(Ordering::Relaxed),
        WAKE_SITE_TIMER.load(Ordering::Relaxed)
    );
    crate::serial_println!(
        "[enqueue-attrib] same_lock={} deferred={} isr_buf={} isr_buf_dedup={} deferred_drained={} isr_buf_drained={} already_queued={} isr_buf_full={}",
        ENQUEUE_SAME_LOCK_OK.load(Ordering::Relaxed),
        ENQUEUE_DEFERRED.load(Ordering::Relaxed),
        ENQUEUE_ISR_BUFFER.load(Ordering::Relaxed),
        ENQUEUE_ISR_BUFFER_DEDUP.load(Ordering::Relaxed),
        ENQUEUE_DEFERRED_DRAINED_OK.load(Ordering::Relaxed),
        ENQUEUE_ISR_BUFFER_DRAINED_OK.load(Ordering::Relaxed),
        ENQUEUE_ALREADY_QUEUED_OK.load(Ordering::Relaxed),
        isr_wakeup_buffer_full()
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnblockOutcome {
    /// The thread changed from a blocked state to Ready.
    Transitioned,
    /// The thread exists and is already Ready or Running.
    AlreadyRunnable,
    /// No state handled by `unblock()` matched.
    ///
    /// This includes missing or terminated threads and threads whose state has
    /// a dedicated wake path, such as `BlockedOnChildExit`.
    NotFound,
}

/// Global scheduler instance
static SCHEDULER: Mutex<Option<Scheduler>> = Mutex::new(None);

mod deadline_heap;
use deadline_heap::DeadlineHeap;
mod placement;
mod rq;
#[cfg(target_arch = "aarch64")]
pub(crate) mod tickless;
#[cfg(target_arch = "aarch64")]
pub(crate) use rq::{Dispatch, PivotToken};
mod timer_groups;

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn arch_can_dispatch_here() -> bool {
    crate::arch_impl::aarch64::context_switch::can_dispatch_here()
}

#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn arch_can_dispatch_here() -> bool {
    true
}

/// x86_64: the tick at which `cpu` last returned from an interrupt
/// (`note_x86_interrupt_return`), which a running CPU does at least once a
/// tick whether or not it enters the scheduler.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn last_interrupt_return_tick(cpu: usize) -> u64 {
    crate::arch_impl::x86_64::smp::credited_to_tick(cpu)
}

/// aarch64: the latest tick at which `cpu`, idle, was waiting as it said it
/// would or woke. Otherwise it is live by its scheduler entries alone.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn last_interrupt_return_tick(cpu: usize) -> u64 {
    tickless::live_tick(cpu)
}

/// x86_64: the tick at which each CPU last returned from an interrupt with
/// preemption on, a return through which it could switch to a queued thread.
/// Returns taken with preemption held off show the CPU running but not that
/// it can dispatch: CPU 0's boot thread, its idle thread, returns that way
/// through its scheduling brake and the completion waits inside it, as the
/// idle loop's housekeeping does.
#[cfg(target_arch = "x86_64")]
static DISPATCHABLE_RETURN_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// x86_64: the tick at which `cpu` last returned from an interrupt with
/// preemption on (`DISPATCHABLE_RETURN_TICK`).
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn last_dispatchable_return_tick(cpu: usize) -> u64 {
    DISPATCHABLE_RETURN_TICK[cpu].load(Ordering::Relaxed)
}

#[cfg(target_arch = "aarch64")]
fn last_dispatchable_return_tick(cpu: usize) -> u64 {
    tickless::live_tick(cpu)
}

#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
static BOOT_TEST_CPU_AFFINITY: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Bit `n` is set while CPU `n`'s run queue holds a thread, as the queues
/// stood when the scheduler lock was last released. Read without the lock by
/// `sys_yield` (`thread_queued_anywhere`).
static QUEUED_CPUS: AtomicU64 = AtomicU64::new(0);

/// x86_64: the scheduler lock, which publishes `QUEUED_CPUS` and sends the
/// reschedule IPIs asked for under it once it is released. Every x86_64
/// acquisition goes through `lock_scheduler` or `try_lock_scheduler`, and
/// none forgets its guard. Every holder has interrupts masked, so the CPU
/// that took it releases it.
#[cfg(target_arch = "x86_64")]
struct SchedulerGuard {
    guard: core::mem::ManuallyDrop<spin::MutexGuard<'static, Option<Scheduler>>>,
    cpu: usize,
}

/// x86_64: how many scheduler locks CPU `n` holds: the whole scheduler counts
/// one, and each run-queue lock taken on its own (`rq::Local`, `rq::Remote`)
/// one.
static SCHEDULER_HELD: [core::sync::atomic::AtomicU32; MAX_CPUS] =
    [const { core::sync::atomic::AtomicU32::new(0) }; MAX_CPUS];

/// x86_64: per CPU, the CPUs it asked to reschedule while it held the
/// scheduler lock, PROCESS_MANAGER taken with interrupts masked
/// (`process::defers_resched_ipis`) or a lock a `with_resched_ipis_deferred`
/// section holds, which it interrupts once it has released all of them
/// (`send_deferred_resched_ipis`).
///
/// An APIC write is a VM exit, and on the x86 gate one took up to 38 ms. Made
/// under the scheduler lock, every other CPU's scheduling entry, the idle pass
/// on every tick included, waited for it; under PROCESS_MANAGER, every
/// dispatch and signal delivery did.
#[cfg(target_arch = "x86_64")]
static DEFERRED_RESCHED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

#[cfg(target_arch = "x86_64")]
impl SchedulerGuard {
    /// The whole scheduler: `guard` is the scheduler-wide lock, and every
    /// run-queue lock is taken with it (`rq::lock_all`).
    fn new(guard: spin::MutexGuard<'static, Option<Scheduler>>) -> Self {
        rq::lock_all();
        Self::holding_all(guard)
    }

    /// `new` for a caller that took every run-queue lock itself. Threads
    /// published without the scheduler-wide lock join the thread list here
    /// (`rq::splice_spawned`).
    fn holding_all(mut guard: spin::MutexGuard<'static, Option<Scheduler>>) -> Self {
        if let Some(scheduler) = guard.as_mut().filter(|scheduler| rq::is_live(scheduler)) {
            rq::splice_spawned(scheduler);
        }
        let cpu = current_cpu_id_raw();
        if cpu < MAX_CPUS {
            SCHEDULER_HELD[cpu].fetch_add(1, Ordering::Relaxed);
        }
        Self {
            guard: core::mem::ManuallyDrop::new(guard),
            cpu,
        }
    }
}

#[cfg(target_arch = "x86_64")]
impl core::ops::Deref for SchedulerGuard {
    type Target = Option<Scheduler>;
    fn deref(&self) -> &Option<Scheduler> {
        &self.guard
    }
}

#[cfg(target_arch = "x86_64")]
impl core::ops::DerefMut for SchedulerGuard {
    fn deref_mut(&mut self) -> &mut Option<Scheduler> {
        &mut self.guard
    }
}

#[cfg(target_arch = "x86_64")]
impl Drop for SchedulerGuard {
    fn drop(&mut self) {
        if let Some(scheduler) = self.guard.as_ref() {
            let queued = scheduler
                .per_cpu_queues
                .iter()
                .enumerate()
                .filter(|(_, queue)| !queue.is_empty())
                .fold(0u64, |mask, (cpu, _)| mask | 1 << cpu);
            QUEUED_CPUS.store(queued, Ordering::Release);
            rq::refresh(scheduler);
        }
        rq::unlock_all();
        if self.cpu < MAX_CPUS {
            SCHEDULER_HELD[self.cpu].fetch_sub(1, Ordering::Relaxed);
        }
        // SAFETY: dropped once, here; nothing reads the guard after this.
        unsafe { core::mem::ManuallyDrop::drop(&mut self.guard) };
        send_deferred_resched_ipis();
    }
}

/// x86_64: per CPU, how many `with_resched_ipis_deferred` sections are open.
#[cfg(target_arch = "x86_64")]
static DEFER_SECTIONS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Run `f`, which holds a global lock that other CPUs take with interrupts
/// masked and wakes threads under it, with the reschedule IPIs those wakes
/// ask for sent after `f` returns, as under the scheduler lock. Interrupts
/// must be masked, so that nothing else runs on this CPU meanwhile.
pub fn with_resched_ipis_deferred<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    {
        let me = current_cpu_id_raw();
        if me >= MAX_CPUS {
            return f();
        }
        DEFER_SECTIONS[me].fetch_add(1, Ordering::Relaxed);
        let result = f();
        DEFER_SECTIONS[me].fetch_sub(1, Ordering::Relaxed);
        send_deferred_resched_ipis();
        result
    }
    #[cfg(not(target_arch = "x86_64"))]
    f()
}

/// x86_64: whether a reschedule IPI asked for on this CPU, `me`, waits for a
/// lock to be released (`DEFERRED_RESCHED`).
#[cfg(target_arch = "x86_64")]
fn resched_ipi_deferred(me: usize) -> bool {
    SCHEDULER_HELD[me].load(Ordering::Relaxed) != 0
        || DEFER_SECTIONS[me].load(Ordering::Relaxed) != 0
        || crate::process::defers_resched_ipis(me)
}

/// x86_64: send the reschedule IPIs this CPU deferred, unless it still holds
/// a lock they wait for. Called after each release of the scheduler lock, of
/// PROCESS_MANAGER and of a `with_resched_ipis_deferred` section.
#[cfg(target_arch = "x86_64")]
pub fn send_deferred_resched_ipis() {
    let me = current_cpu_id_raw();
    if me >= MAX_CPUS || resched_ipi_deferred(me) {
        return;
    }
    let targets = DEFERRED_RESCHED[me].swap(0, Ordering::Relaxed);
    for target in (0..MAX_CPUS).filter(|&target| targets & (1 << target) != 0) {
        send_vector_x86(target, crate::interrupts::RESCHEDULE_VECTOR);
    }
}

/// aarch64: per CPU, the SGIs it asked for while it held the scheduler lock,
/// sent once it has released the lock (`send_deferred_sgis`): bit `cpu` for a
/// reschedule SGI to `cpu`, bit `MAX_CPUS + cpu` for a wake SGI.
///
/// An SGI is a write to ICC_SGI1R_EL1, which the hypervisor traps. On
/// Parallels one took 2.5 us on average under the scheduler lock and up to
/// 9.1 ms when the host did not resume the vCPU, and the CPUs waiting for
/// the lock waited that long too (#2038).
#[cfg(target_arch = "aarch64")]
static DEFERRED_SGIS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// aarch64: the scheduler lock, which publishes `QUEUED_CPUS` and sends the
/// SGIs asked for under it once it is released (`DEFERRED_SGIS`). Holders run
/// with interrupts masked, as the IRQ-shape census in
/// tests/teardown_structure.rs requires of each acquisition, so the CPU that
/// took the lock releases it.
#[cfg(target_arch = "aarch64")]
pub struct SchedulerGuard {
    guard: core::mem::ManuallyDrop<spin::MutexGuard<'static, Option<Scheduler>>>,
    cpu: usize,
}

#[cfg(target_arch = "aarch64")]
impl SchedulerGuard {
    #[inline(always)]
    fn new(guard: spin::MutexGuard<'static, Option<Scheduler>>, caller_pc: u64) -> Self {
        let cpu = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
        if cpu < MAX_CPUS {
            SCHEDULER_HELD[cpu].fetch_add(1, Ordering::Relaxed);
        }
        super::lockup::acquired(cpu, caller_pc, crate::time::timer::get_ticks());
        Self {
            guard: core::mem::ManuallyDrop::new(guard),
            cpu,
        }
    }


}

#[cfg(target_arch = "aarch64")]
impl core::ops::Deref for SchedulerGuard {
    type Target = Option<Scheduler>;
    fn deref(&self) -> &Option<Scheduler> {
        &self.guard
    }
}

#[cfg(target_arch = "aarch64")]
impl core::ops::DerefMut for SchedulerGuard {
    fn deref_mut(&mut self) -> &mut Option<Scheduler> {
        &mut self.guard
    }
}

#[cfg(target_arch = "aarch64")]
impl Drop for SchedulerGuard {
    fn drop(&mut self) {
        if let Some(scheduler) = self.guard.as_ref() {
            publish_queued_cpus(scheduler);
            rq::refresh(scheduler);
        }
        rq::unlock_all();
        super::lockup::releasing();
        // SAFETY: dropped once, here; the guard is not read after this.
        unsafe { core::mem::ManuallyDrop::drop(&mut self.guard) };
        scheduler_released(self.cpu);
    }
}

/// Record which CPUs' run queues hold a thread (`QUEUED_CPUS`), just before
/// the scheduler lock is released.
#[cfg(target_arch = "aarch64")]
fn publish_queued_cpus(scheduler: &Scheduler) {
    let queued = scheduler
        .per_cpu_queues
        .iter()
        .enumerate()
        .filter(|(_, queue)| !queue.is_empty())
        .fold(0u64, |mask, (cpu, _)| mask | 1 << cpu);
    if QUEUED_CPUS.load(Ordering::Relaxed) != queued {
        QUEUED_CPUS.store(queued, Ordering::Release);
    }
}

/// aarch64: CPU `cpu` has released the scheduler lock; send the SGIs it asked
/// for while it held it.
#[cfg(target_arch = "aarch64")]
fn scheduler_released(cpu: usize) {
    if cpu < MAX_CPUS {
        SCHEDULER_HELD[cpu].fetch_sub(1, Ordering::Relaxed);
        send_deferred_sgis(cpu);
    }
}

/// aarch64: send SGI `sgi` (`SGI_RESCHEDULE` or `SGI_WAKE`) to `target`, or,
/// while this CPU holds the scheduler lock, once it has released it.
#[cfg(target_arch = "aarch64")]
fn send_sgi_outside_scheduler_lock(sgi: u32, target: usize) {
    use crate::arch_impl::aarch64::constants::{SGI_RESCHEDULE, SGI_WAKE};
    let me = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    let kind = match sgi {
        SGI_RESCHEDULE => Some(0),
        SGI_WAKE => Some(1),
        _ => None,
    };
    if let Some(kind) = kind {
        if me < MAX_CPUS && target < MAX_CPUS && SCHEDULER_HELD[me].load(Ordering::Relaxed) != 0 {
            DEFERRED_SGIS[me].fetch_or(1 << (kind * MAX_CPUS + target), Ordering::Relaxed);
            return;
        }
    }
    if sgi == SGI_RESCHEDULE && target < MAX_CPUS {
        deliver_resched_sgi(target, false);
        return;
    }
    crate::arch_impl::aarch64::gic::send_sgi(sgi as u8, target as u8);
}

/// aarch64: `send_sgi_outside_scheduler_lock` for an elidable reschedule
/// request: about a thread just queued on `target` under its lock, or an entry
/// just published to its wake inbox (`deliver_resched_sgi`). Deferred under
/// the scheduler lock as the third kind of `DEFERRED_SGIS`.
#[cfg(target_arch = "aarch64")]
fn send_elidable_resched_outside_scheduler_lock(target: usize) {
    let me = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    if target >= MAX_CPUS {
        return;
    }
    if me < MAX_CPUS && SCHEDULER_HELD[me].load(Ordering::Relaxed) != 0 {
        DEFERRED_SGIS[me].fetch_or(1 << (2 * MAX_CPUS + target), Ordering::Relaxed);
        return;
    }
    deliver_resched_sgi(target, true);
}

/// Per CPU, set while its idle loop (`idle_loop_arm64`; x86_64
/// `interrupts::context_switch::idle_loop`) is awake: from its start, or the
/// end of a wait, until it masks interrupts to check the gate and wait in WFI
/// or HLT (`idle_mark_asleep`). An idle CPU (`is_cpu_idle`; x86_64
/// `rq::idle_published`) with this set checks the gate again before it next
/// waits, so an elidable reschedule request to it is posted and not sent
/// (`deliver_resched_sgi`; x86_64 `deliver_resched_ipi_x86`). Only that loop
/// sets it (`idle_mark_awake`), so an idle context outside the loop, such as
/// CPU 0's boot context before its first switch, is sent the interrupt.
static IDLE_AWAKE: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// Reschedule interrupts (aarch64 SGIs, x86_64 the reschedule vector) that
/// `deliver_resched_sgi` or `deliver_resched_ipi_x86` sent, and those of them,
/// elidable, sent to an idle CPU that was not awake.
static RESCHED_SGI_SENT: AtomicU64 = AtomicU64::new(0);
static RESCHED_SGI_TO_SLEEPING_IDLE: AtomicU64 = AtomicU64::new(0);

/// Elidable reschedule requests posted to an awake idle CPU and not sent.
static RESCHED_SGI_ELIDED: AtomicU64 = AtomicU64::new(0);

/// Reschedule interrupts a CPU sent itself on leaving idle with its wake
/// inbox holding entries (`note_cpu_left_idle`).
static RESCHED_SGI_SELF: AtomicU64 = AtomicU64::new(0);

/// Idle polls started, those that ended on work rather than on the window,
/// and those that found work on their first check.
static IDLE_POLLS: AtomicU64 = AtomicU64::new(0);
static IDLE_POLL_HITS: AtomicU64 = AtomicU64::new(0);
static IDLE_POLL_FIRST_HITS: AtomicU64 = AtomicU64::new(0);

/// How long an idle CPU polls after it comes back from running a thread.
/// Under HVF a reschedule SGI costs the sender about 2.3 us (the
/// ICC_SGI1R_EL1 write traps to the VMM), plus the target's exit from WFI,
/// for a wake that a polling CPU sees in well under a microsecond. On x86_64
/// the sender's ICR write and the target's exit from HLT and its interrupt
/// entry and return are spared the same way. The window covers the wake that
/// follows a thread's block within a request-reply exchange; an idle CPU
/// whose last wake found no thread to run does not poll.
const IDLE_POLL_NS: u64 = 50_000;

/// aarch64: ask `target` to run a scheduling pass. The request is posted in
/// `RESCHED_REQUESTED`, which the idle loop's gate and the interrupt return
/// path read. An `elidable` request is about a thread just queued on `target`
/// under `target`'s run-queue lock (`rq::kick_queued`), or an entry just
/// published to `target`'s wake inbox (`kick_wake_inbox`); its SGI is sent
/// unless `target` is idle and awake. Other requests are sent.
///
/// While `target` stays idle, the elision is a store-buffer pair with
/// `idle_mark_asleep`. Here: post, fence, read `IDLE_AWAKE`. There: clear
/// `IDLE_AWAKE`, fence, read the gate. Sequentially consistent fences forbid
/// both reads missing the other side's store, so a sender that reads the CPU
/// awake has its request seen by that CPU's gate check before it waits.
///
/// If `target` leaves idle instead, a queued thread is seen by the selection
/// that clears `is_cpu_idle`, which holds `target`'s run-queue lock: either it
/// took the lock after the thread was queued, or the sender, queuing after
/// it, reads the CPU busy and sends. An inbox entry is seen by the same pair
/// as above, against `is_cpu_idle`: the CPU leaving idle fences and checks its
/// inbox (`note_cpu_left_idle`).
#[cfg(target_arch = "aarch64")]
fn deliver_resched_sgi(target: usize, elidable: bool) {
    post_resched_arm64(target);
    if elidable {
        core::sync::atomic::fence(Ordering::SeqCst);
        let awake = IDLE_AWAKE[target].load(Ordering::Relaxed);
        let idle = is_cpu_idle(target);
        if awake && idle {
            RESCHED_SGI_ELIDED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if idle {
            RESCHED_SGI_TO_SLEEPING_IDLE.fetch_add(1, Ordering::Relaxed);
        }
    }
    RESCHED_SGI_SENT.fetch_add(1, Ordering::Relaxed);
    tickless::note_kick(target);
    crate::arch_impl::aarch64::gic::send_sgi(
        crate::arch_impl::aarch64::constants::SGI_RESCHEDULE as u8,
        target as u8,
    );
}

/// aarch64: make `target` take an interrupt, whose return enters the scheduler
/// and advances `target`'s scheduling epoch (`note_scheduling_epoch`). For
/// exit-time retirement, which waits for the retirement fence on the CPUs that
/// bound a root (`process_task::retire_now_or_queue`); an idle CPU in WFI
/// would otherwise pass no entry until its next interrupt.
#[cfg(target_arch = "aarch64")]
pub(crate) fn kick_scheduling_epoch(target: usize) {
    send_sgi_outside_scheduler_lock(crate::arch_impl::aarch64::constants::SGI_RESCHEDULE, target);
}

/// aarch64: `set_cpu_idle` saw `cpu` leave idle for another thread. A wake
/// inbox entry published to it while it was idle and awake may have had its
/// SGI elided after this CPU's scheduling pass drained the inbox. The fence
/// pairs with the sender's; an entry still pending is answered with an SGI to
/// this CPU, taken once the new thread runs with interrupts enabled, as the
/// sender's SGI would have been.
#[cfg(target_arch = "aarch64")]
fn note_cpu_left_idle(cpu: usize) {
    core::sync::atomic::fence(Ordering::SeqCst);
    if wake_inbox_pending(cpu) {
        RESCHED_SGI_SELF.fetch_add(1, Ordering::Relaxed);
        crate::arch_impl::aarch64::gic::send_sgi(
            crate::arch_impl::aarch64::constants::SGI_RESCHEDULE as u8,
            cpu as u8,
        );
    }
}

/// The idle loop on `cpu`, with interrupts masked, is about to check the gate
/// and then wait in WFI or HLT. From here a reschedule request is sent as an
/// interrupt; the fence orders the clear before the gate check
/// (`deliver_resched_sgi`, `deliver_resched_ipi_x86`).
#[inline(always)]
pub(crate) fn idle_mark_asleep(cpu: usize) {
    if cpu < MAX_CPUS {
        IDLE_AWAKE[cpu].store(false, Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::SeqCst);
    }
}

/// The idle loop on `cpu` started, did not wait, or its wait ended. It
/// checks the gate again, after `idle_mark_asleep`, before it next waits.
#[inline(always)]
pub(crate) fn idle_mark_awake(cpu: usize) {
    if cpu < MAX_CPUS {
        IDLE_AWAKE[cpu].store(true, Ordering::Relaxed);
    }
}

/// Poll for up to `IDLE_POLL_NS` until `has_work` reports work or the window
/// passes, and return whether work was seen. Runs on the idle thread, awake,
/// with interrupts enabled, so an elidable reschedule request to this CPU is
/// posted and not sent while it polls.
pub(crate) fn idle_poll_for_work(cpu: usize, has_work: impl Fn() -> bool) -> bool {
    if cpu >= MAX_CPUS {
        return false;
    }
    IDLE_POLLS.fetch_add(1, Ordering::Relaxed);
    let start = crate::arch_read_timestamp();
    let mut first = true;
    loop {
        if has_work() {
            IDLE_POLL_HITS.fetch_add(1, Ordering::Relaxed);
            if first {
                IDLE_POLL_FIRST_HITS.fetch_add(1, Ordering::Relaxed);
            }
            return true;
        }
        first = false;
        if crate::arch_ticks_to_nanos(crate::arch_read_timestamp().wrapping_sub(start)) >= IDLE_POLL_NS {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// Reschedule-interrupt and idle-poll counters, by /proc/breenix/stat name. The
/// names keep ARM64's `sgi` on x86_64, where they count the reschedule vector,
/// so one reader serves both.
pub fn resched_sgi_counts() -> [(&'static str, u64); 7] {
    [
        ("resched_sgi_sent", RESCHED_SGI_SENT.load(Ordering::Relaxed)),
        ("resched_sgi_to_sleeping_idle", RESCHED_SGI_TO_SLEEPING_IDLE.load(Ordering::Relaxed)),
        ("resched_sgi_elided", RESCHED_SGI_ELIDED.load(Ordering::Relaxed)),
        ("resched_sgi_self", RESCHED_SGI_SELF.load(Ordering::Relaxed)),
        ("idle_polls", IDLE_POLLS.load(Ordering::Relaxed)),
        ("idle_poll_hits", IDLE_POLL_HITS.load(Ordering::Relaxed)),
        ("idle_poll_first_hits", IDLE_POLL_FIRST_HITS.load(Ordering::Relaxed)),
    ]
}

/// aarch64: send the SGIs CPU `cpu` deferred while it held the scheduler lock.
#[cfg(target_arch = "aarch64")]
fn send_deferred_sgis(cpu: usize) {
    use crate::arch_impl::aarch64::constants::SGI_WAKE;
    if cpu >= MAX_CPUS || SCHEDULER_HELD[cpu].load(Ordering::Relaxed) != 0 {
        return;
    }
    let mut deferred = DEFERRED_SGIS[cpu].swap(0, Ordering::Relaxed);
    while deferred != 0 {
        let bit = deferred.trailing_zeros() as usize;
        deferred &= deferred - 1;
        match bit / MAX_CPUS {
            0 => deliver_resched_sgi(bit, false),
            1 => crate::arch_impl::aarch64::gic::send_sgi(SGI_WAKE as u8, (bit % MAX_CPUS) as u8),
            _ => deliver_resched_sgi(bit % MAX_CPUS, true),
        }
    }
}

#[inline(always)]
fn lock_scheduler() -> SchedulerGuard {
    let guard = SCHEDULER.lock();
    crate::tracing::providers::teardown::note_scheduler_acquire();
    #[cfg(target_arch = "x86_64")]
    let guard = SchedulerGuard::new(guard);
    #[cfg(target_arch = "aarch64")]
    let guard = {
        rq::lock_all();
        SchedulerGuard::new(guard, super::lockup::site_pc())
    };
    guard
}

/// x86_64: a spin for a lock another CPU holds, during which this CPU
/// dispatches nothing. Past `LOCK_SPIN_QUIET_US` it says so
/// (`rq::spinning_begin`): placement passes it over, and its peers take
/// what is queued on it, so a holder whose vCPU has stopped holds up this
/// CPU's caller alone, not the threads waiting to run here (#1650). Dropped,
/// it withdraws that.
#[cfg(target_arch = "x86_64")]
pub struct LockSpin {
    start: u64,
    noted: bool,
}

/// x86_64: how long a lock spin stays quiet (`LockSpin`).
#[cfg(target_arch = "x86_64")]
const LOCK_SPIN_QUIET_US: u64 = 20;

#[cfg(target_arch = "x86_64")]
impl LockSpin {
    pub fn new() -> Self {
        Self { start: crate::time::tsc::read_tsc(), noted: false }
    }

    /// One more turn of the spin.
    pub fn tick(&mut self) {
        if self.noted {
            return;
        }
        let quiet = crate::time::tsc::frequency_hz() / 1_000_000 * LOCK_SPIN_QUIET_US;
        if crate::time::tsc::read_tsc().wrapping_sub(self.start) >= quiet {
            self.noted = true;
            rq::spinning_begin();
        }
    }
}

#[cfg(target_arch = "x86_64")]
impl Drop for LockSpin {
    fn drop(&mut self) {
        if self.noted {
            rq::spinning_end();
        }
    }
}

/// x86_64: the scheduler-wide lock alone, tried, without the run-queue locks:
/// what covers the thread list and the reclamation state (`rq::reclaim`).
/// Instrumented as `try_lock_scheduler` is.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn try_lock_scheduler_list() -> Option<spin::MutexGuard<'static, Option<Scheduler>>> {
    let guard = SCHEDULER.try_lock()?;
    crate::tracing::providers::teardown::note_scheduler_acquire();
    Some(guard)
}

/// Run `f` holding the scheduler lock, with interrupts masked while it is held.
///
/// On aarch64 a caller that runs with interrupts enabled waits for a busy lock with them
/// enabled, and masks them only to take the lock and for its own hold. This CPU then does
/// not wait out another CPU's hold (an aarch64 context switch keeps the lock from its
/// decision until it leaves the outgoing stack) with its interrupts masked, which is what
/// `gpu_irq_masked_max_us` counts for the GPU paths (docs/gui/gpu.md section 1.16, #2003).
/// A caller that already masked interrupts may hold an interrupt-safe lock, so it keeps
/// waiting masked.
#[inline(always)]
fn with_scheduler_lock<R>(f: impl FnOnce(&mut SchedulerGuard) -> R) -> R {
    #[cfg(target_arch = "aarch64")]
    if crate::arch_interrupts_enabled() {
        let mut f = Some(f);
        loop {
            let done = without_interrupts(|| {
                try_lock_scheduler().map(|mut guard| (f.take().expect("scheduler section runs once"))(&mut guard))
            });
            if let Some(result) = done {
                return result;
            }
            while SCHEDULER.is_locked() {
                core::hint::spin_loop();
            }
        }
    }
    without_interrupts(|| {
        let mut scheduler_lock = lock_scheduler();
        f(&mut scheduler_lock)
    })
}

#[inline(always)]
fn try_lock_scheduler() -> Option<SchedulerGuard> {
    let guard = SCHEDULER.try_lock()?;
    // Whole-scheduler operations also need every run-queue lock.
    if !rq::try_lock_all() {
        return None;
    }
    crate::tracing::providers::teardown::note_scheduler_acquire();
    #[cfg(target_arch = "x86_64")]
    let guard = SchedulerGuard::holding_all(guard);
    #[cfg(target_arch = "aarch64")]
    let guard = SchedulerGuard::new(guard, super::lockup::site_pc());
    Some(guard)
}

/// Wakes that could not be placed on a per-CPU worker's home CPU and were held
/// for it instead.
///
/// Gate-failing on both aarch64 boot gates. A per-CPU worker's local work is
/// raised by the home CPU itself, so on a healthy boot that CPU is dispatching
/// when the wake arrives and this stays zero. A non-zero value says a per-CPU
/// worker's backlog is waiting on a CPU that stopped dispatching -- which is
/// the thing to look at, not a reason to migrate the worker onto a peer's
/// per-CPU state.
/// claim-lint:ok: 3 of 3 strict boots and 3 of 3 production boots at this head
/// read this field at 0 --
/// planning/green-program/aarch64-testing/serials/slice3d/01-strict-x3.txt
/// and 02-prod-boot1.txt with its 2 siblings
///
/// A hold does not consume the wake. `hold_pinned_wake_for_home` takes `&self`
/// and so writes no thread state and no queue: the `Ready` its caller published
/// stands, the thread keeps whichever blocked kind it woke from having, and
/// `deliver_pinned_wakes_for_this_cpu` re-drives the placement at the home
/// CPU's next scheduler entry. This counter is cumulative and does not fall
/// when a hold ends, which is what makes it a gate signal; `delivered` below is
/// the field that says the hold ended.
///
/// It reads zero on every boot this round measured for a second reason too, and
/// the honest one: no thread carries a `per_cpu_worker` pin yet, so the hold
/// arm is unreachable in the shipped profiles. Slice 3f is where a
/// `ksoftirqd/N` first holds one.
/// claim-lint:ok: 1 of 1 call site of `spawn_on_cpu` is `kthread_run_on_cpu`,
/// which has 0 callers of its own -- both counted by grep over kernel/src this
/// round
pub static PINNED_HOME_CPU_UNAVAILABLE: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Holds taken for each home CPU that its next scheduler entry has not yet
/// resolved. Written only under the scheduler lock: incremented by
/// `hold_pinned_wake_for_home`, cleared by `deliver_pinned_wakes_for_this_cpu`
/// once it has scanned for that CPU's held wakes.
static PINNED_HOLDS_OUTSTANDING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Last published queue length and schedule tick, plus current held placements.
#[cfg(target_arch = "x86_64")]
pub(super) fn cpu_progress_queue(cpu: usize) -> (u64, u32, u64) {
    (
        rq::CPU_LAST_SCHEDULE[cpu].load(Ordering::Relaxed),
        rq::CPU_QUEUE_LEN[cpu].load(Ordering::Relaxed),
        PINNED_HOLDS_OUTSTANDING[cpu].load(Ordering::Relaxed),
    )
}

/// Pins rejected at publication because the CPU they named is outside the
/// online range -- counted here, where slice 3c discarded them in silence.
///
/// Also gate-failing. `spawn_on_cpu` asserts its target is online and neither
/// child-creation path inherits a pin, so nothing in this kernel can hand
/// `add_thread_inner` an out-of-range pin; a non-zero reading means a third
/// writer of `Thread::cpu_affinity` appeared.
/// claim-lint:ok: 1 of 1 mutating writers of the field is `spawn_on_cpu`, and
/// 14 of 15 `Thread` build sites carry `None` -- both counted by grep over
/// kernel/src in this round
pub static PINNED_PUBLISH_DISCARDED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Hold-pen pins overridden at wake time because the CPU they named could not
/// take the wake.
///
/// The two pin kinds get opposite dispositions here, and this counter is the
/// second one. A `per_cpu_worker` pin is a claim about one CPU's per-CPU state,
/// so its wake is held for that CPU. A hold pen is placement only, released by
/// whoever set it, and holding one would strand whatever the pen is holding --
/// so its wake falls through to the least-loaded arm and the thread is placed
/// where it can run. That fall-through is legal; doing it in silence is the
/// state this round was asked to rule on, so it is counted and gate-failing.
///
/// Also unreachable today, for the same reason as the two counters above: no
/// thread carries a pin of either kind.
/// claim-lint:ok: 1 of 1 mutating writer of `Thread::cpu_affinity` is
/// `spawn_on_cpu`, whose 1 call site has 0 callers -- counted by grep over
/// kernel/src this round
pub static PINNED_HOLD_PEN_MIGRATED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Held wakes that were later placed on the home CPU's ready queue.
///
/// This is the field that separates a hold that recovered from a hold that is
/// still outstanding: `count` is only ever incremented, so `count` above
/// `delivered` says a wake is still waiting for a CPU that has not come back.
/// Gate-failing too -- a delivery can only follow a hold, which already failed
/// the gate, so this reports the shape of that failure rather than adding a new
/// one.
/// claim-lint:ok: 1 of 1 writer of `PINNED_HOME_CPU_UNAVAILABLE` is the
/// `fetch_add` in `hold_pinned_wake_for_home`, counted by grep over kernel/src
/// this round
pub static PINNED_WAKES_DELIVERED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Migrations a site refused because the thread carries a `per_cpu_worker` pin
/// naming another CPU.
///
/// Slice 3d left 11 of 11 migration sites pin-blind and enumerated them; this
/// is what those sites now report. A refusal is not a discard: the thread is
/// placed on the CPU its pin names, or -- when that CPU is not accepting
/// wakeups and the thread is in the shape the delivery predicate recognises --
/// its wake is held for that CPU by `hold_pinned_wake_for_home`, which counts
/// separately into `PINNED_HOME_CPU_UNAVAILABLE`.
///
/// A placement that carries out the pin's own move is not a refusal and is not
/// counted: `set_user_affinity` marks a pin `relocating` when it sets it on a
/// thread that stands on another CPU, and the guard's placement of that thread
/// on its new home CPU moves it toward home, not off it (#1873).
///
/// Gate-failing on both aarch64 boot gates.
///
/// This counter moves in 1 direction. The pin-guard oracle used to subtract
/// the refusals its own probe manufactured, which made this the 1 census field
/// with a decrementing writer; the oracle now counts its probe's refusals into
/// `PIN_GUARD_ORACLE_REFUSED` instead, so a refusal that reaches this counter
/// stays in the census line the gates read.
/// claim-lint:ok: 0 decrementing writers of any census counter is pinned by
/// `tests/loopback_pump_structure.rs::census_counters_have_no_decrementing_writer`
pub static PINNED_MIGRATION_REFUSED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Threads whose saved kernel SP stands in a per-CPU stack slot that is not the
/// CPU their pin names.
///
/// The stack slot is a hardware fact and the pin is a software claim, so the
/// slot wins: resuming a thread anywhere but the CPU that owns the stack under
/// its saved SP puts two CPUs on one stack, which is the corruption family
/// PR #645 repaired. The two can only disagree if the pin has already been
/// violated somewhere, so the disagreement is counted and both gates fail on it
/// rather than being assumed away.
///
/// Structurally unreachable once every migration site consults the pin: a
/// thread that is only ever queued on its home CPU can only ever save an SP in
/// that CPU's slot.
/// claim-lint:ok: 11 of 11 sites of the slice 3d census consult the pin at this
/// head, counted by
/// `tests/loopback_pump_structure.rs::pin_blind_migration_census_matches_the_slice_3e_table`
///
/// It has 2 writers, and they are the 2 places the two facts can disagree: arm
/// 7 of `retain_cpu_affine_thread`, and `percpu_stack_home_cpu` -- the
/// selection-side reroute in `schedule` and `schedule_deferred_requeue`, whose
/// own `push_back` returns before the guard is reached. Both overrule the pin
/// the same way and both report it here.
/// claim-lint:ok: 2 of 2 `fetch_add` writers of this counter are named in this
/// paragraph and pinned by
/// `tests/loopback_pump_structure.rs::percpu_stack_reroute_counts_a_pin_conflict`
pub static PINNED_STACK_HOME_CONFLICT: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Whether the one-shot `[PINNED_HOME_CPU_UNAVAILABLE:first:...]` serial marker
/// has been emitted this boot.
static PINNED_HOME_CPU_UNAVAILABLE_MARKED: AtomicBool = AtomicBool::new(false);

/// Emit the pinned-placement census the two aarch64 boot gates read.
///
/// Every field must read zero. The gates assert three things rather than one:
/// the line is present, no line reports a field above zero, and the one-shot
/// marker is absent -- because a census emitted once before userspace cannot
/// see a hold that happens after it, and the one-shot marker can. The gates
/// score the line against the all-zero literal rather than against a
/// field-by-field pattern, so a field added later is gated on the day it
/// appears rather than on the day someone remembers to widen a regex.
/// claim-lint:ok: 6 of 6 gate legs -- green, refused, missing, late-hold,
/// hold-pen and migration-refused -- are in tests/loopback_pump_structure.rs
///
/// Normal context only: this is a `serial_println!`, called from the boot
/// sequence and from the boot-test sampling kthread, never from a wake path.
/// claim-lint:ok: 2 of 2 call sites are `main_aarch64::kernel_main` and
/// `strand_oracle::report_strand`, counted by grep over kernel/src this round;
/// the 4 gate legs that score it are in tests/loopback_pump_structure.rs
pub fn emit_pinned_placement_census() {
    crate::serial_println!(
        "[PINNED_HOME_CPU_UNAVAILABLE:count={}:publish_discarded={}:hold_pen_migrated={}:delivered={}:migration_refused={}:stack_home_conflict={}]",
        PINNED_HOME_CPU_UNAVAILABLE.load(Ordering::Relaxed),
        PINNED_PUBLISH_DISCARDED.load(Ordering::Relaxed),
        PINNED_HOLD_PEN_MIGRATED.load(Ordering::Relaxed),
        PINNED_WAKES_DELIVERED.load(Ordering::Relaxed),
        PINNED_MIGRATION_REFUSED.load(Ordering::Relaxed),
        PINNED_STACK_HOME_CONFLICT.load(Ordering::Relaxed),
    );
}

/// Where a probe thread ended up: a `per_cpu_queues` index, or this sentinel
/// when it is on 0 of the queues -- the shape slice 3d's hold leaves.
///
/// aarch64 only, like the probe that reads it: the x86_64 arm of
/// `emit_pin_guard_oracle` prints a SKIP and drives 0 sites, so a
/// `boot_tests`-wide gate here would leave the constant unused on that
/// architecture and the build carries 0 warnings.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
const PIN_GUARD_ORACLE_HELD: usize = 255;

/// The tid of the pin-guard oracle's probe thread while the probe is live, and
/// 0 outside that window.
///
/// Published and cleared inside `run_pin_guard_oracle`, which runs under the
/// scheduler lock with interrupts masked, so no other CPU observes a partial
/// state. It exists so that the refusal site can tell the probe's own
/// manufactured refusals from a real one, rather than the oracle subtracting a
/// delta after the fact -- leg 1 of the probe drives the *general* reclaim, so
/// a real refusal can land inside the oracle's own critical section and a
/// delta cannot tell the two apart.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
static PIN_GUARD_ORACLE_PROBE_TID: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Migrations the guard refused for the pin-guard oracle's own probe thread.
///
/// Read by `emit_pin_guard_oracle` for its `refused=` field, and never by the
/// census: this is the oracle's own bookkeeping, so it is a cumulative total
/// rather than a delta. That is correct only while `emit_pin_guard_oracle` has
/// exactly 1 caller per architecture -- `main_aarch64::kernel_main` on aarch64
/// and `kernel_main` in `kernel/src/main.rs` on x86_64 -- because a second
/// caller would run the probe a second time and print the sum of both runs.
/// claim-lint:ok: 1 of 1 call site per architecture is pinned by
/// `tests/loopback_pump_structure.rs::pin_guard_oracle_has_one_call_site_per_architecture`
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
static PIN_GUARD_ORACLE_REFUSED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Count a refusal of a `per_cpu_worker` migration.
///
/// The pin-guard oracle's probe manufactures 3 refusals the boot did not ask
/// for. Attributing them here, at the refusal itself, keeps the census counter
/// the 2 aarch64 gates read untouched by the probe -- and, unlike a
/// before/after delta taken around the probe, it does not swallow a real
/// refusal that lands in the same window.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
fn count_pinned_migration_refusal(thread_id: u64) {
    let probe = PIN_GUARD_ORACLE_PROBE_TID.load(Ordering::Relaxed);
    if probe != 0 && probe == thread_id {
        PIN_GUARD_ORACLE_REFUSED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    PINNED_MIGRATION_REFUSED.fetch_add(1, Ordering::Relaxed);
}

/// The same count where no pin-guard oracle probe exists: a refusal reaching
/// this arm is a real one, and the parameter is carried only so the 1 call site
/// reads the same in both profiles.
#[cfg(not(all(target_arch = "aarch64", feature = "boot_tests")))]
#[inline]
fn count_pinned_migration_refusal(_thread_id: u64) {
    PINNED_MIGRATION_REFUSED.fetch_add(1, Ordering::Relaxed);
}

/// What the pin-guard oracle observed, one field per migration site it drove.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
struct PinGuardOracleReport {
    home: usize,
    here: usize,
    reclaim: usize,
    requeue: usize,
    previous: usize,
    on_home: usize,
    census_clean: bool,
}

/// Emit slice 3e's pin-guard oracle line.
///
/// aarch64 drives the probe. x86_64 brings only the boot CPU online, so no
/// site in this file can move a thread between CPUs and no pin can name a CPU
/// other than the one asking: the arm prints a SKIP that says so rather than a
/// verdict it did not measure.
#[cfg(all(target_arch = "x86_64", feature = "boot_tests"))]
pub fn emit_pin_guard_oracle() {
    crate::serial_println!(
        "[PIN_GUARD_ORACLE:x86_64:SKIP:reason=online_cpus_{}_one_scheduling_cpu]",
        crate::arch_impl::x86_64::smp::cpus_online()
    );
}

#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub fn emit_pin_guard_oracle() {
    let Some(thread) = crate::task::kthread::build_pin_guard_probe_thread() else {
        crate::serial_println!("[PIN_GUARD_ORACLE:aarch64:SKIP:reason=probe_thread_unavailable]");
        return;
    };
    // The probe manufactures 3 migrations the boot did not ask for. Each
    // refusal is attributed at the refusal site --
    // `count_pinned_migration_refusal` routes a refusal of the published probe
    // tid into `PIN_GUARD_ORACLE_REFUSED` and a refusal of any other tid into
    // the census counter -- so the census the 2 aarch64 gates read is not
    // perturbed here and needs no correction afterwards.
    //
    // Attribution rather than a before/after delta, because leg 1 of the probe
    // calls the whole of `reclaim_unschedulable_cpu_queues`, which sweeps the
    // 0..MAX_CPUS range: a real pinned thread on a stalled peer queue is refused
    // *inside* the probe's own critical section, and a delta would subtract it
    // as though the probe had caused it.
    //
    // `refused` is read after the probe returns and is the cumulative total,
    // which reads the same as the probe's own count while
    // `emit_pin_guard_oracle` has 1 caller per architecture.
    // claim-lint:ok: 1 of 1 call site per architecture is pinned by
    // `tests/loopback_pump_structure.rs::pin_guard_oracle_has_one_call_site_per_architecture`
    let outcome = without_interrupts(|| {
        let mut scheduler_lock = lock_scheduler();
        match scheduler_lock.as_mut() {
            Some(scheduler) => scheduler.run_pin_guard_oracle(thread),
            None => Err(("scheduler_not_initialised", thread)),
        }
    });
    let refused = PIN_GUARD_ORACLE_REFUSED.load(Ordering::Relaxed);
    match outcome {
        Err((reason, probe)) => {
            drop(probe);
            crate::serial_println!("[PIN_GUARD_ORACLE:aarch64:SKIP:reason={}]", reason);
        }
        Ok((report, probe)) => {
            drop(probe);
            let verdict = if report.on_home == 3 && report.census_clean {
                "PASS"
            } else {
                "FAIL"
            };
            crate::serial_println!(
                "[PIN_GUARD_ORACLE:aarch64:home={}:here={}:reclaim={}:requeue={}:previous={}:on_home={}:refused={}:census_clean={}:verdict={}]",
                report.home,
                report.here,
                report.reclaim,
                report.requeue,
                report.previous,
                report.on_home,
                refused,
                report.census_clean as u8,
                verdict
            );
        }
    }
}

/// Threads work-stealing declined to take because their saved kernel SP stands
/// in another CPU's per-CPU stack slot. Never reset; reported in the fatal
/// postmortem next to the custody refusals.
#[cfg(target_arch = "aarch64")]
pub static PERCPU_STACK_SELECTION_ROUTED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Total steals declined for per-CPU stack custody.
#[cfg(target_arch = "aarch64")]
pub fn percpu_stack_selection_routed() -> u64 {
    PERCPU_STACK_SELECTION_ROUTED.load(Ordering::Acquire)
}

#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub(crate) fn clear_cpu_affinity_for_test(thread_id: u64) {
    crate::tracing::providers::teardown::record_kthread_exit_stage_for_test(thread_id);
    for slot in BOOT_TEST_CPU_AFFINITY.iter() {
        let _ = slot.compare_exchange(thread_id, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
    crate::tracing::providers::teardown::record_kthread_exit_stage_for_test(thread_id);
}

/// Global context switch counter - incremented on every successful context switch.
/// Used by the soft lockup detector to detect CPU stalls.
static CONTEXT_SWITCH_COUNT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Per-CPU "is idle" flags. Set to true when a CPU is running its idle thread,
/// false when running a real thread. Updated lock-free during scheduling
/// decisions. Used by the timer interrupt handler to always request reschedule
/// on idle CPUs, ensuring threads added to the ready queue are picked up
/// within one timer tick (~5ms) instead of waiting for quantum expiry (~50ms).
///
/// IMPORTANT: Initialized to false (not idle). CPU 0 is the boot CPU and
/// starts running init — it must NOT be marked idle. Secondary CPUs will be
/// marked idle when they enter their idle loops and the first scheduling
/// decision runs. This prevents the timer handler from falsely setting
/// need_resched on every tick for CPUs that are actually running real work.
#[cfg(target_arch = "aarch64")]
static CPU_IS_IDLE: [AtomicBool; MAX_CPUS] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];

/// Counter for unblock() calls - used for testing pipe wake mechanism
/// This is a global atomic because:
/// 1. unblock() is called via with_scheduler() which already holds the scheduler lock
/// 2. Tests need to read this outside the scheduler lock
/// 3. AtomicU64 ensures visibility across threads without additional locking
static UNBLOCK_CALL_COUNT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Copy, Default)]
struct IoWakeResult {
    enqueued_target: Option<usize>,
    current_cpu: Option<usize>,
}

impl IoWakeResult {
    #[cfg(target_arch = "aarch64")]
    fn resched_target(self) -> Option<usize> {
        self.enqueued_target.or(self.current_cpu)
    }
}

/// Get the current unblock() call count (for testing)
///
/// This function is used by the test framework to verify that pipe wake
/// mechanisms actually call scheduler.unblock(). It's only called when
/// the boot_tests feature is enabled.
#[allow(dead_code)] // Used by test_framework when boot_tests feature is enabled
pub fn unblock_call_count() -> u64 {
    UNBLOCK_CALL_COUNT.load(Ordering::SeqCst)
}

/// Get the global context switch count (for soft lockup detection).
/// This is lock-free and safe to call from interrupt context.
pub fn context_switch_count() -> u64 {
    CONTEXT_SWITCH_COUNT.load(core::sync::atomic::Ordering::Relaxed)
}

/// Increment the global context switch count.
/// Called from the ARM64 context switch path (context_switch.rs) where the
/// actual switch happens outside of schedule_deferred_requeue().
/// On x86_64, the count is incremented inside schedule() directly.
#[cfg(target_arch = "aarch64")]
pub fn increment_context_switch_count() {
    CONTEXT_SWITCH_COUNT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

/// Check if a specific CPU is running its idle thread (lock-free).
/// Safe to call from interrupt context (timer handler).
#[cfg(target_arch = "aarch64")]
pub fn is_cpu_idle(cpu_id: usize) -> bool {
    cpu_id < MAX_CPUS && CPU_IS_IDLE[cpu_id].load(Ordering::Relaxed)
}

/// Mark a CPU as idle or non-idle (lock-free).
/// Called from the scheduling decision path. A CPU leaving idle answers a
/// wake inbox entry whose SGI was elided (`note_cpu_left_idle`).
#[cfg(target_arch = "aarch64")]
fn set_cpu_idle(cpu_id: usize, idle: bool) {
    if cpu_id < MAX_CPUS && CPU_IS_IDLE[cpu_id].swap(idle, Ordering::Relaxed) != idle {
        crate::arch_impl::aarch64::timer_interrupt::note_cpu_idle_change(cpu_id, idle);
        if !idle {
            note_cpu_left_idle(cpu_id);
        }
    }
}

/// Per-thread diagnostic entry for soft lockup dump.
pub struct ThreadDumpEntry {
    pub id: u64,
    pub state: u8, // 0=Ready,1=Running,2=Blocked,3=BlockedOnSignal,4=BlockedOnChildExit,5=BlockedOnTimer,6=Terminated
    pub blocked_in_syscall: bool,
    pub saved_by_inline_schedule: bool,
    pub inline_schedule_caller_lr: u64,
    pub inline_schedule_saved_sp: u64,
    pub has_wake_time: bool,
    pub privilege: u8, // 0=Kernel, 1=User
    pub owner_pid: u64,
    pub elr_el1: u64,
    pub x30: u64,
    pub sp: u64,
}

/// Diagnostic snapshot of scheduler state for the soft lockup detector.
pub struct SchedulerDumpInfo {
    pub current_thread_id: u64,
    pub ready_queue_len: u64,
    pub total_threads: u64,
    pub blocked_count: u64,
    pub per_cpu_current: [u64; 8],  // current_thread per CPU (0 = none)
    pub per_cpu_previous: [u64; 8], // previous_thread per CPU (0 = none)
    pub threads: alloc::vec::Vec<ThreadDumpEntry>,
    pub ready_queue_ids: alloc::vec::Vec<u64>,
}

/// Maximum number of unreachable runnable threads retained by one strand-oracle
/// census. The detector keeps the corresponding dwell state in a fixed-size
/// array as well, so sampling never allocates while holding SCHEDULER.
#[cfg(feature = "boot_tests")]
pub const STRAND_CENSUS_CAPACITY: usize = 16;

#[cfg(feature = "boot_tests")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StrandShape {
    Running,
    Ready,
}

#[cfg(feature = "boot_tests")]
#[derive(Clone, Copy)]
pub struct StrandCandidate {
    pub tid: u64,
    pub shape: StrandShape,
    pub privilege: ThreadPrivilege,
    pub state: ThreadState,
}

#[cfg(feature = "boot_tests")]
#[derive(Clone, Copy)]
pub struct StrandCensus {
    pub checked: u64,
    pub candidates: usize,
    pub overflow: u64,
    pub worst_nonprogress_ms: u64,
    pub nonprogress: usize,
    pub queued_on_nondispatching_cpu: u64,
    /// Longest queued nonprogress interval, derived from the owning CPU's
    /// scheduler silence rather than a per-thread enqueue stamp. A true
    /// `ready_since_ticks` would require a write at all 23 per-CPU queue push
    /// sites, several on the context-switch hot path; the derived form measures
    /// the same nonprogress without adding a hot-path write.
    pub worst_queued_nondispatch_ms: u64,
    pub worst_cpu_scheduler_silence_ms: u64,
    pub worst_silence_cpu: u64,
}

/// Independent nonprogress/nondispatch/silence fields declared by `StrandCensus`.
/// Structural tests keep this runtime value equal to the declaration-derived count.
#[cfg(feature = "boot_tests")]
pub const STRAND_CENSUS_PROGRESS_AXES: usize = 6;

/// Return the CPU whose registered idle thread has `tid`.
///
/// No live thread carries id 0, so a zero `idle_thread` is unambiguously
/// `EMPTY_STATE`'s empty-slot sentinel and can no longer collide with a real
/// idle thread. CPU 0 therefore needs no special case: its idle thread has an
/// ordinary allocated id like every other CPU's.
///
/// The `!= 0` test stays because it is the sentinel rule, not the CPU-0
/// workaround: slots for CPUs that never came online still hold 0, and an
/// unregistered slot must not answer a lookup.
#[cfg(feature = "boot_tests")]
fn registered_idle_cpu(scheduler: &Scheduler, tid: u64) -> Option<usize> {
    scheduler
        .cpu_state
        .iter()
        .position(|cpu| cpu.idle_thread != 0 && cpu.idle_thread == tid)
}

/// Read-only probe for the per-CPU stack custody oracle's leg D: the thread id
/// registered as CPU 0's idle thread, and whether thread id 0 resolves to a
/// registered idle thread.
///
/// The second answer deliberately goes through `registered_idle_cpu` rather
/// than re-implementing it, so that a change to that helper is visible here
/// instead of being masked by a copy — including the removal of its CPU-0
/// special case.
#[cfg(feature = "percpu_stack_custody_oracle")]
pub fn zero_tid_idle_probe() -> Option<(u64, bool)> {
    with_scheduler(|scheduler| {
        let swapper_tid = scheduler.cpu_state[0].idle_thread;
        let zero_resolves = registered_idle_cpu(scheduler, 0).is_some();
        (swapper_tid, zero_resolves)
    })
}

/// Measurement-only snapshot of the scheduler's current online CPU count.
///
/// This takes the scheduler lock through `with_scheduler`, so it is for
/// boot-test accounting only and must not be called from interrupt, syscall,
/// context-switch or allocator hot paths.
#[cfg(feature = "boot_tests")]
pub fn online_cpu_count_snapshot() -> usize {
    with_scheduler(|scheduler| scheduler.online_cpu_count()).unwrap_or(1)
}

#[cfg(feature = "coreproof")]
pub struct DepartureProbe {
    pub queued_after_block: bool,
    pub state_is_blocked: bool,
    pub unblock_outcome: UnblockOutcome,
    pub membership_changed: bool,
    pub cardinality_before: usize,
    pub cardinality_after: usize,
}

/// Exercise and restore the generic ready-queue departure protocol under one
/// scheduler-lock acquisition with interrupts masked.
///
/// The name is load-bearing, not decorative. #647's caller-side rule
/// (`tests/teardown_structure.rs::validate_block_family_callers_own_no_departure`)
/// forbids any CALLER of the blocking family from open-coding a ready-queue
/// departure, and exempts the family's own members because they are the owners.
/// This probe plants and removes a queue entry ON PURPOSE — it manufactures the
/// one state that makes the departure observable — so it belongs on the same
/// side of that rule as `block_current_departure_gate`, and carries a
/// family name to say so. Renaming it out of the family would make it a caller
/// that open-codes a departure, which is exactly what the rule is for.
#[cfg(feature = "coreproof")]
pub fn block_current_coreproof_probe() -> Option<Result<DepartureProbe, &'static str>> {
    with_scheduler(|scheduler| {
        let cpu = Scheduler::current_cpu_id();
        let Some(tid) = scheduler.cpu_state[cpu].current_thread else {
            return Err("departure probe ran with no current thread");
        };
        let Some(thread) = scheduler.get_thread(tid) else {
            return Err("departure probe found no current thread row");
        };
        let restore_state = thread.state;
        let restore_in_syscall = thread.blocked_in_syscall;
        if !matches!(restore_state, ThreadState::Running | ThreadState::Ready) {
            return Err("departure probe current thread was not runnable");
        }
        if scheduler
            .per_cpu_queues
            .iter()
            .any(|queue| queue.contains(&tid))
        {
            return Err("departure probe current thread already named a ready queue");
        }

        let cardinality_before = scheduler.per_cpu_queues.iter().map(VecDeque::len).sum();
        scheduler.per_cpu_queues[cpu].push_back(tid);
        scheduler.block_current();

        let queued_after_block = scheduler
            .per_cpu_queues
            .iter()
            .any(|queue| queue.contains(&tid));
        let state_is_blocked = scheduler
            .get_thread(tid)
            .is_some_and(|thread| thread.state == ThreadState::Blocked);

        // Restore the planted membership and thread fields before exercising
        // runnable-unblock idempotence. No fallible exit exists after planting.
        for queue in scheduler.per_cpu_queues.iter_mut() {
            queue.retain(|queued_tid| *queued_tid != tid);
        }
        if let Some(thread) = scheduler.get_thread_mut(tid) {
            #[cfg(target_arch = "aarch64")]
            thread.wait_site.clear();
            thread.state = restore_state;
            thread.blocked_in_syscall = restore_in_syscall;
        }

        let membership_before_unblock = core::array::from_fn::<_, MAX_CPUS, _>(|queue| {
            scheduler.per_cpu_queues[queue].contains(&tid)
        });
        let unblock_outcome = scheduler.unblock(tid);
        let membership_changed = scheduler
            .per_cpu_queues
            .iter()
            .zip(membership_before_unblock)
            .any(|(queue, was_member)| queue.contains(&tid) != was_member);
        let cardinality_after = scheduler.per_cpu_queues.iter().map(VecDeque::len).sum();

        Ok(DepartureProbe {
            queued_after_block,
            state_is_blocked,
            unblock_outcome,
            membership_changed,
            cardinality_before,
            cardinality_after,
        })
    })
}

/// Collect one fixed-size strand census under the scheduler lock.
///
/// The caller owns the array and processes it after this function returns, so
/// dwell bookkeeping and serial output are both outside the lock hold. The
/// only AArch64-specific reachability source is the lock-free deferred-requeue
/// slot; the rest of the census is shared with x86_64.
#[cfg(feature = "boot_tests")]
pub fn collect_strand_census(
    out: &mut [StrandCandidate; STRAND_CENSUS_CAPACITY],
    nonprogress_out: &mut [u64; STRAND_CENSUS_CAPACITY],
) -> Option<StrandCensus> {
    with_scheduler(|scheduler| {
        let mut checked = 0u64;
        let mut candidates = 0usize;
        let mut overflow = 0u64;
        let mut worst_nonprogress_ms = 0u64;
        let mut nonprogress = 0usize;
        let mut queued_on_nondispatching_cpu = 0u64;
        let mut worst_queued_nondispatch_ms = 0u64;
        let mut worst_cpu_scheduler_silence_ms = 0u64;
        let mut worst_silence_cpu = 0u64;
        let now_ticks = crate::time::get_ticks();
        let online_cpu_count = scheduler.online_cpu_count();

        // Silence is measured over every CPU that either dispatches or is
        // holding work, not just the online ones. A CPU past `online_cpu_count`
        // with an empty queue is silent because nothing asked it for anything --
        // that is not a finding. A CPU past `online_cpu_count` with threads
        // still queued on it is the exact shape `queued_on_nondispatching_cpu`
        // reports, and bounding this loop at `online_cpu_count` meant the field
        // named for CPU scheduler silence could never see it: the widening
        // oracle arms CPU 4 of 4 online, and read `cpu_silence_ms` from the four
        // busy CPUs instead, which is 0 whenever all four happen to enter the
        // scheduler inside one tick.
        for cpu in 0..MAX_CPUS {
            let holds_work = !scheduler.per_cpu_queues[cpu].is_empty();
            if cpu >= online_cpu_count && !holds_work {
                continue;
            }
            let silence_ms = now_ticks.wrapping_sub(scheduler.cpu_state[cpu].last_schedule_ticks);
            if silence_ms > worst_cpu_scheduler_silence_ms {
                worst_cpu_scheduler_silence_ms = silence_ms;
                worst_silence_cpu = cpu as u64;
            }
        }

        for thread in scheduler.threads.iter() {
            let shape = match thread.state {
                ThreadState::Running => StrandShape::Running,
                ThreadState::Ready => StrandShape::Ready,
                _ => continue,
            };
            let tid = thread.id();
            let actual_idle_cpu = registered_idle_cpu(scheduler, tid);
            let dormant_idle = actual_idle_cpu.is_some_and(|cpu_id| {
                let cpu = &scheduler.cpu_state[cpu_id];
                #[cfg(target_arch = "aarch64")]
                let parked = is_cpu_idle(cpu_id);
                #[cfg(not(target_arch = "aarch64"))]
                let parked = false;
                let dormancy_dimensions = [
                    parked,
                    cpu.current_thread
                        .is_some_and(|current_tid| current_tid != tid),
                ];
                dormancy_dimensions.into_iter().any(|dormant| dormant)
            });
            if dormant_idle {
                continue;
            }

            checked += 1;
            let current = scheduler
                .cpu_state
                .iter()
                .any(|cpu| cpu.current_thread == Some(tid));
            let mut queued = false;
            let mut queued_nondispatch_cpu = None;
            for cpu in 0..MAX_CPUS {
                if !scheduler.per_cpu_queues[cpu].contains(&tid) {
                    continue;
                }
                queued = true;
                if thread.state == ThreadState::Ready
                    && queued_nondispatch_cpu.is_none()
                    && (cpu >= online_cpu_count || scheduler.cpu_dispatch_stale(cpu))
                {
                    queued_nondispatch_cpu = Some(cpu);
                }
            }

            if let Some(cpu) = queued_nondispatch_cpu {
                queued_on_nondispatching_cpu += 1;
                let queued_nondispatch_ms =
                    now_ticks.wrapping_sub(scheduler.cpu_state[cpu].last_schedule_ticks);
                worst_queued_nondispatch_ms =
                    worst_queued_nondispatch_ms.max(queued_nondispatch_ms);
                if nonprogress < STRAND_CENSUS_CAPACITY {
                    nonprogress_out[nonprogress] = tid;
                    nonprogress += 1;
                }
            }

            let previous = scheduler
                .cpu_state
                .iter()
                .any(|cpu| cpu.previous_thread == Some(tid));

            let pending_next = scheduler
                .cpu_state
                .iter()
                .any(|cpu| cpu.pending_next == Some(tid));

            #[cfg(target_arch = "aarch64")]
            let deferred =
                crate::arch_impl::aarch64::context_switch::deferred_requeue_contains(tid);
            #[cfg(not(target_arch = "aarch64"))]
            let deferred = false;

            if thread.state == ThreadState::Running && actual_idle_cpu.is_none() && !current {
                let nonprogress_ms = crate::time::get_cpu_ticks()
                    .saturating_sub(thread.run_start_ticks)
                    .saturating_mul(crate::time::timer::MS_PER_TICK);
                worst_nonprogress_ms = worst_nonprogress_ms.max(nonprogress_ms);
                if nonprogress < STRAND_CENSUS_CAPACITY {
                    nonprogress_out[nonprogress] = tid;
                    nonprogress += 1;
                }
            }

            // A queued thread that another CPU is still switching away from
            // cannot run until that CPU clears its mark (#1785), so a mark
            // that stays set leaves it stranded on its queue.
            #[cfg(target_arch = "aarch64")]
            let saving = crate::arch_impl::aarch64::switch_save::is_saving(tid);
            #[cfg(not(target_arch = "aarch64"))]
            let saving = false;

            let reachability_dimensions = [current, queued, previous, pending_next, deferred];
            if !saving
                && reachability_dimensions
                    .into_iter()
                    .any(|reachable| reachable)
            {
                continue;
            }

            if candidates < STRAND_CENSUS_CAPACITY {
                out[candidates] = StrandCandidate {
                    tid,
                    shape,
                    privilege: thread.privilege,
                    state: thread.state,
                };
                candidates += 1;
            } else {
                overflow += 1;
            }
        }

        StrandCensus {
            checked,
            candidates,
            overflow,
            worst_nonprogress_ms,
            nonprogress,
            queued_on_nondispatching_cpu,
            worst_queued_nondispatch_ms,
            worst_cpu_scheduler_silence_ms,
            worst_silence_cpu,
        }
    })
}

/// Select a non-current CPU whose scheduler-entry timestamp is stale.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub fn stale_peer_cpu_for_test() -> Option<usize> {
    with_scheduler(|scheduler| {
        let current_cpu = Scheduler::current_cpu_id();
        (0..MAX_CPUS).find(|&cpu| cpu != current_cpu && scheduler.cpu_dispatch_stale(cpu))
    })
    .flatten()
}

/// Select a non-current CPU that is still entering the scheduler.
///
/// The complement of `stale_peer_cpu_for_test`, and needed for the opposite
/// reason: a test that wants a second CPU to actually RUN something has to
/// avoid the CPU a boot has stopped dispatching on, or its probe is migrated
/// off the CPU it asked for by `reclaim_unschedulable_cpu_queues` and then
/// bounced by the affinity retain check.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub fn live_peer_cpu_for_test() -> Option<usize> {
    with_scheduler(|scheduler| {
        let current_cpu = Scheduler::current_cpu_id();
        let online = scheduler.online_cpu_count();
        (0..online).find(|&cpu| cpu != current_cpu && !scheduler.cpu_dispatch_stale(cpu))
    })
    .flatten()
}

/// The same selection, with CPU 0 excluded.
///
/// The global tick counter has 1 writer on this architecture, the cpu_id == 0
/// arm of timer_interrupt_handler, so a test that intends to mask interrupts on
/// the CPU it picks prefers a different live peer, and falls back to CPU 0 when
/// this selection is empty.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub fn live_peer_cpu_for_test_excluding_cpu0() -> Option<usize> {
    with_scheduler(|scheduler| {
        let current_cpu = Scheduler::current_cpu_id();
        let online = scheduler.online_cpu_count();
        (1..online).find(|&cpu| cpu != current_cpu && !scheduler.cpu_dispatch_stale(cpu))
    })
    .flatten()
}

/// Lock-free-consumer liveness snapshot for watchdog diagnostics.
///
/// Collected with `SCHEDULER.try_lock()` so callers never block on the
/// scheduler lock while trying to report a wedge.
#[derive(Clone, Copy, Default)]
pub struct SchedulerLivenessSnapshot {
    pub current_thread_id: u64,
    pub ready_queue_len: u64,
    pub total_threads: u64,
    pub blocked_count: u64,
    pub per_cpu_ready_len: [u64; 8],
    pub per_cpu_current: [u64; 8],
}

/// Try to snapshot scheduler state without blocking.
///
/// Returns `None` when the scheduler lock is busy or uninitialized; both are
/// diagnostic for watchdog output.
///
/// Local interrupts are masked for the whole guard lifetime, and that is not
/// decoration. `try_lock` does NOT make a scheduler acquisition safe against a
/// same-CPU interrupt: it only removes the wait. If a timer IRQ lands while this
/// CPU holds the guard and the handler reaches the scheduler, the handler's
/// `try_lock` fails and it takes its failure path -- and any path that must have
/// the lock instead deadlocks against a holder that cannot run again until the
/// handler returns. Masking removes the interrupt, so it is the guard's WINDOW
/// that has to be masked, not just its acquisition (#790, ruling R153).
///
/// `try_lock` is still right for the acquisition itself: a busy lock here means
/// a peer CPU holds it, and a watchdog snapshot must not wait on that.
///
/// Callers: 1 in this tree today -- `capture::sections::sample_threads`, which
/// is the BXCAP `THR` scheduler read for non-LOCKUP captures. The mask is
/// here so that caller does not have to rediscover R153.
/// `tests/teardown_structure.rs::scheduler_lock_acquisitions_are_irq_safe_by_shape`
/// reddens if it is removed.
///
/// Review round 2, finding m5. Retained for the same reason as
/// `is_current_idle_thread` above: a named future caller (the watchdog), not
/// `try_schedule`'s no-caller, no-plan case, which was deleted rather than
/// annotated.
pub fn try_liveness_snapshot(cpu_id: usize) -> Option<SchedulerLivenessSnapshot> {
    without_interrupts(|| {
        let guard = try_lock_scheduler()?;
        let sched = guard.as_ref()?;
        let cpu = cpu_id.min(MAX_CPUS.saturating_sub(1));

        let mut per_cpu_ready_len = [0u64; 8];
        let mut per_cpu_current = [0u64; 8];
        for idx in 0..MAX_CPUS.min(8) {
            per_cpu_ready_len[idx] = sched.per_cpu_queues[idx].len() as u64;
            per_cpu_current[idx] = sched.cpu_state[idx].current_thread.unwrap_or(0);
        }

        let ready_queue_len = sched.per_cpu_queues.iter().map(|q| q.len()).sum::<usize>() as u64;
        let blocked_count = sched
            .threads
            .iter()
            .filter(|t| {
                t.state.is_blocked() // #673 review, m4
            })
            .count() as u64;

        Some(SchedulerLivenessSnapshot {
            current_thread_id: sched.cpu_state[cpu].current_thread.unwrap_or(0),
            ready_queue_len,
            total_threads: sched.threads.len() as u64,
            blocked_count,
            per_cpu_ready_len,
            per_cpu_current,
        })
    })
}

/// Hold the REAL scheduler guard, with local IRQ/FIQ masked, for as long as
/// `body` runs -- the `capture_lockup_oracle` coordinator's one primitive.
///
/// This is not a second acquisition helper for production use. It exists so
/// that the oracle's stall is a genuine peer-held scheduler mutex rather than a
/// forced refusal return value: the watchdog on CPU0 must fail a real
/// `try_lock` against a real holder, or the capture it produces proves nothing
/// about the arm it claims to repair.
/// claim-lint:ok: the hold is measured -- rcpt_acquired=1, rcpt_cpu=1 and
/// rcpt_held_ticks=5128 on 2 of 2 episodes in
/// testdata/serials/capture/pr7/receipts.txt
///
/// Shape, deliberately: the guard is taken with `try_lock_scheduler` inside
/// `without_interrupts`, `guard.as_ref()` must yield an initialized scheduler,
/// and the guard stays alive inside that masked closure until `body` returns.
/// Refusal is returned explicitly as `false`; there is no blocking acquisition,
/// no guard leak and no force-unlock. `body` runs with the guard held on this
/// CPU with interrupts masked, so it may do nothing but read/write atomics and
/// spin -- no output, no allocation, no scheduler call.
/// claim-lint:ok: the acquisition shape is machine-checked by
/// tests/teardown_structure.rs::scheduler_lock_acquisitions_are_irq_safe_by_shape,
/// which admits this site by its local mask with no exemption
#[cfg(all(target_arch = "aarch64", feature = "capture_lockup_oracle"))]
pub fn with_lockup_oracle_hold<F: FnOnce()>(body: F) -> bool {
    without_interrupts(|| {
        let Some(guard) = try_lock_scheduler() else {
            return false;
        };
        if guard.as_ref().is_none() {
            return false;
        }
        body();
        drop(guard);
        true
    })
}

/// Try to get a snapshot of scheduler state without blocking.
/// Returns None if the scheduler lock is held (which is itself diagnostic).
///
/// DELIBERATELY UNMASKED, unlike its sibling `try_liveness_snapshot` (review
/// round 1, m1). This is a fatal-path diagnostic dump: it allocates two `Vec`s
/// and walks the thread table while holding the guard, so wrapping it in
/// `arch_without_interrupts` would put an unbounded allocating walk inside a
/// no-interrupt window -- the same trade `release_reclaimed_threads` declines on
/// x86_64. What makes it safe instead is its caller set: the 1 caller today is
/// exception context (`arch_impl/aarch64/exception.rs`), where the hardware has
/// already masked on entry. The soft-lockup dump in
/// `arch_impl/aarch64/timer_interrupt.rs` was the second caller until PR-7 of
/// the failure-capture plan removed it; it now reaches the scheduler through
/// `try_liveness_snapshot` instead, so no allocation happens on that IRQ path.
/// This function itself still allocates, which is why the exception caller is
/// disclosed rather than described as allocation-free.
///
/// That condition is machine-checked, not asserted: this is one of the 6 sites
/// `tests/teardown_structure.rs::scheduler_lock_acquisitions_are_irq_safe_by_shape`
/// admits by reverse-call-graph derivation rather than by a local mask, so
/// adding a thread-context caller reddens that ratchet. If a thread-context
/// caller is genuinely wanted, the answer is a masked wrapper at the call site,
/// not a mask here.
pub fn try_dump_state() -> Option<SchedulerDumpInfo> {
    let guard = try_lock_scheduler()?;
    let sched = guard.as_ref()?;

    let current_thread_id = sched.cpu_state[0].current_thread.unwrap_or(0);
    let ready_queue_len = sched.per_cpu_queues.iter().map(|q| q.len()).sum::<usize>() as u64;
    let total_threads = sched.threads.len() as u64;
    let blocked_count = sched
        .threads
        .iter()
        .filter(|t| {
            t.state.is_blocked() // #673 review, m4
        })
        .count() as u64;

    let mut per_cpu_current = [0u64; 8];
    let mut per_cpu_previous = [0u64; 8];
    for cpu in 0..MAX_CPUS.min(8) {
        per_cpu_current[cpu] = sched.cpu_state[cpu].current_thread.unwrap_or(0);
        per_cpu_previous[cpu] = sched.cpu_state[cpu].previous_thread.unwrap_or(0);
    }

    // A dump that cannot allocate its lists is not taken (E1-13).
    let threads: alloc::vec::Vec<ThreadDumpEntry> = super::fallible::try_collect(sched
        .threads
        .iter()
        .map(|t| {
            #[cfg(target_arch = "aarch64")]
            let (elr_el1, x30, sp) = (t.context.elr_el1, t.context.x30, t.context.sp);

            #[cfg(not(target_arch = "aarch64"))]
            let (elr_el1, x30, sp) = (0, 0, t.context.rsp);

            ThreadDumpEntry {
                id: t.id(),
                state: match t.state {
                    ThreadState::Ready => 0,
                    ThreadState::Running => 1,
                    ThreadState::Blocked => 2,
                    ThreadState::BlockedOnSignal => 3,
                    ThreadState::BlockedOnChildExit => 4,
                    ThreadState::BlockedOnTimer => 5,
                    ThreadState::BlockedOnIO => 7,
                    ThreadState::Terminated => 6,
                },
                blocked_in_syscall: t.blocked_in_syscall,
                saved_by_inline_schedule: t.saved_by_inline_schedule,
                inline_schedule_caller_lr: t.inline_schedule_caller_lr,
                inline_schedule_saved_sp: t.inline_schedule_saved_sp,
                has_wake_time: t.wake_time_ns.is_some(),
                privilege: if t.privilege == super::thread::ThreadPrivilege::Kernel {
                    0
                } else {
                    1
                },
                owner_pid: t.owner_pid.unwrap_or(0),
                elr_el1,
                x30,
                sp,
            }
        }), sched.threads.len())
    .ok()?;

    let ready_queue_ids: alloc::vec::Vec<u64> = super::fallible::try_collect(
        sched.per_cpu_queues.iter().flat_map(|q| q.iter().copied()),
        ready_queue_len as usize,
    )
    .ok()?;

    Some(SchedulerDumpInfo {
        current_thread_id,
        ready_queue_len,
        total_threads,
        blocked_count,
        per_cpu_current,
        per_cpu_previous,
        threads,
        ready_queue_ids,
    })
}

/// Maximum CPUs for scheduler state arrays.
#[cfg(target_arch = "aarch64")]
pub(crate) const MAX_CPUS: usize = 8;
/// x86_64: a fixed bound above every profile in `docs/x86-profiles.json`, the
/// largest of which configures four CPUs. Slots past the online count are
/// never placement targets: `online_cpu_count()` and `smp::is_cpu_online()`
/// answer from the CPUs that actually came up.
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const MAX_CPUS: usize = 8;

/// A CPU that has not entered the scheduler in 20 ms will not dispatch a wake
/// within any latency budget the kernel cares about (aarch64 ticks are 1 ms).
#[cfg(not(target_arch = "x86_64"))]
const CPU_STALL_TICKS: u64 = 20;

/// x86_64 ticks are 5 ms, and a running CPU returns from an interrupt at least
/// once a tick, which a busy one does without entering the scheduler for a
/// whole 50 ms quantum. One that has done neither for more than two ticks
/// (10 to 15 ms) is not running -- a vCPU the host has stopped, or one held
/// with interrupts masked -- and a wake queued there waits until it runs
/// again; 20 ticks let that wait reach 100 ms.
#[cfg(target_arch = "x86_64")]
const CPU_STALL_TICKS: u64 = 2;

/// Scheduler-entry epochs per online CPU.
///
/// A retiring resource records a target two greater than every online CPU's
/// current value. The first bump may be recorded by a handoff that is already
/// in flight on the retiring stack. Requiring a second bump proves that CPU
/// entered the scheduler through a later exception, which can only happen
/// after the in-flight exception return and its old-stack restore completed.
///
/// Each CPU's epoch has a cache line of its own and is written only by that
/// CPU, with interrupts masked (`note_scheduling_epoch`), so the bump on
/// each exception return is a load and a Release store to a line no other
/// CPU writes (gap plan M3). Boot tests that advance other CPUs' epochs add
/// to `FORCED_EPOCHS` instead, which `capture` sums in.
#[repr(C, align(64))]
struct EpochSlot(AtomicU64);

static SCHEDULING_EPOCHS: [EpochSlot; MAX_CPUS] = [const { EpochSlot(AtomicU64::new(0)) }; MAX_CPUS];

#[cfg(feature = "boot_tests")]
static FORCED_EPOCHS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// CPU `cpu_id`'s epoch: its own bumps, plus any a boot test forced.
#[inline(always)]
fn scheduling_epoch(cpu_id: usize) -> u64 {
    let own = SCHEDULING_EPOCHS[cpu_id].0.load(Ordering::Acquire);
    #[cfg(feature = "boot_tests")]
    let own = own.wrapping_add(FORCED_EPOCHS[cpu_id].load(Ordering::Acquire));
    own
}

#[derive(Clone, Copy)]
struct RetirementGrace {
    thread_id: u64,
    after_epoch: RetirementFence,
}

#[derive(Clone, Copy)]
pub(crate) struct RetirementFence {
    pub(crate) epochs: [u64; MAX_CPUS],
    pub(crate) online_mask: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct RetirementSnapshot {
    pub(crate) epochs: [u64; MAX_CPUS],
    pub(crate) online_mask: u64,
}

impl RetirementSnapshot {
    pub(crate) fn capture() -> Self {
        let mut epochs = [0; MAX_CPUS];
        let mut online_mask = 0;
        for cpu_id in 0..MAX_CPUS {
            epochs[cpu_id] = scheduling_epoch(cpu_id);
            #[cfg(target_arch = "aarch64")]
            if crate::arch_impl::aarch64::smp::is_cpu_online(cpu_id) {
                online_mask |= 1 << cpu_id;
            }
            #[cfg(target_arch = "x86_64")]
            if crate::arch_impl::x86_64::smp::is_cpu_online(cpu_id) {
                online_mask |= 1 << cpu_id;
            }
        }
        core::sync::atomic::fence(Ordering::Acquire);
        Self {
            epochs,
            online_mask,
        }
    }

    pub(crate) fn as_fence(self) -> RetirementFence {
        RetirementFence {
            epochs: self.epochs,
            online_mask: self.online_mask,
        }
    }

    fn target_after(self, advances: u64) -> RetirementFence {
        let mut epochs = self.epochs;
        for (cpu_id, epoch) in epochs.iter_mut().enumerate() {
            if self.online_mask & (1 << cpu_id) != 0 {
                *epoch = epoch.wrapping_add(advances);
            }
        }
        RetirementFence {
            epochs,
            online_mask: self.online_mask,
        }
    }

    pub(crate) fn fence_elapsed(&self, fence: &RetirementFence) -> bool {
        if fence.online_mask == 0 {
            crate::trace_count!(crate::tracing::providers::teardown::RETIRE_EMPTY_ONLINE_MASK);
            return false;
        }
        (0..MAX_CPUS).all(|cpu_id| {
            fence.online_mask & (1 << cpu_id) == 0
                || epoch_reached(self.epochs[cpu_id], fence.epochs[cpu_id])
        })
    }

    /// The first CPU `fence_elapsed` finds short of `fence`, for a receipt's
    /// row in `/proc/breenix/frames`; `None` for a fence with an empty online
    /// mask, which `fence_elapsed` also refuses.
    /// claim-lint:ok: `None` is the Option variant returned (kernel/src/task/receipt_census.rs Wait::Epoch).
    pub(crate) fn first_cpu_short_of(&self, fence: &RetirementFence) -> Option<usize> {
        (0..MAX_CPUS).find(|&cpu_id| {
            fence.online_mask & (1 << cpu_id) != 0
                && !epoch_reached(self.epochs[cpu_id], fence.epochs[cpu_id])
        })
    }

    pub(crate) fn all_advanced_since(&self, fence: &RetirementFence) -> bool {
        fence.online_mask != 0
            && (0..MAX_CPUS).all(|cpu_id| {
                fence.online_mask & (1 << cpu_id) == 0
                    || epoch_advanced(self.epochs[cpu_id], fence.epochs[cpu_id])
            })
    }

    /// The CPUs of `cpus` (one bit per CPU) that `fence` has not been reached
    /// on. A CPU of `cpus` that has no target in the fence (outside its online
    /// mask, or beyond `MAX_CPUS`) is reported short, so no caller passes it.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn short_of_on(&self, fence: &RetirementFence, cpus: u64) -> u64 {
        super::retire_fence::short_of(&self.epochs, &fence.epochs, fence.online_mask, cpus)
    }

    pub(crate) fn epoch_sum(&self, online_mask: u64) -> u64 {
        (0..MAX_CPUS)
            .filter(|cpu_id| online_mask & (1 << cpu_id) != 0)
            .fold(0u64, |sum, cpu_id| sum.wrapping_add(self.epochs[cpu_id]))
    }
}

#[inline(always)]
fn epoch_reached(now: u64, target: u64) -> bool {
    now.wrapping_sub(target) < (1u64 << 63)
}

#[inline(always)]
fn epoch_advanced(now: u64, before: u64) -> bool {
    let delta = now.wrapping_sub(before);
    delta != 0 && delta < (1u64 << 63)
}

pub(crate) fn retirement_grace_target() -> RetirementFence {
    RetirementSnapshot::capture().target_after(2)
}

pub(crate) fn retirement_grace_elapsed(target: &RetirementFence) -> bool {
    RetirementSnapshot::capture().fence_elapsed(target)
}

/// Record a scheduler entry for the current CPU.
///
/// A single entry does not prove the handoff active at that entry has finished;
/// reclamation targets require a second, subsequent entry on every online CPU.
///
/// `cpu_id` is the calling CPU, which runs this with interrupts masked: the
/// slot's only writer, so a load and a Release store bump it, and the store
/// orders the entry's earlier work before the new epoch as the read-modify-
/// write did.
pub fn note_scheduling_epoch(cpu_id: usize) {
    if let Some(slot) = SCHEDULING_EPOCHS.get(cpu_id) {
        let epoch = slot.0.load(Ordering::Relaxed);
        slot.0.store(epoch.wrapping_add(1), Ordering::Release);
    }
}

/// Boot tests: advance CPU `cpu_id`'s epoch from another CPU, as if it had
/// entered the scheduler.
#[cfg(feature = "boot_tests")]
pub fn force_scheduling_epoch(cpu_id: usize) {
    if let Some(forced) = FORCED_EPOCHS.get(cpu_id) {
        forced.fetch_add(1, Ordering::Release);
    }
}

/// x86_64: the thread each CPU most recently switched away from, while that
/// CPU may still be on the thread's kernel stack; 0 for none.
///
/// An x86 dispatch rewrites the interrupt frame it returns through, and that
/// frame sits on the outgoing thread's kernel stack (TSS.RSP0 for a Ring 3
/// interrupt, the interrupted stack otherwise). The CPU keeps using that stack
/// until its `iretq`. A second CPU that dispatched the thread in that window
/// would run it on the same stack. `Scheduler::schedule` records the outgoing
/// thread here when it switches; the CPU clears it at its next entry to
/// `check_need_resched_and_switch` (`note_x86_interrupt_return`), which can
/// only be a later interrupt, and until then other CPUs leave the thread on
/// its queue. Linux's `task_struct::on_cpu` is the same guard.
#[cfg(target_arch = "x86_64")]
static LEAVING_STACK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// x86_64: set while a CPU's idle loop runs its housekeeping, the process and
/// thread reclamation, with preemption held off. A thread queued on that CPU
/// meanwhile waits for the housekeeping to end, which under the x86 gate took
/// up to 35 ms: root releases waiting on every other CPU's shootdown
/// acknowledgement and the process-manager lock. Placement and stealing treat
/// the CPU as busy until then.
#[cfg(target_arch = "x86_64")]
static IDLE_HOUSEKEEPING: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// x86_64: mark this CPU's idle housekeeping as running or done.
#[cfg(target_arch = "x86_64")]
pub fn set_idle_housekeeping(active: bool) {
    let cpu = current_cpu_id_raw();
    if cpu < MAX_CPUS {
        IDLE_HOUSEKEEPING[cpu].store(active, Ordering::Release);
    }
}

/// x86_64: whether a thread is queued on this CPU, or a pinned wake held for
/// it. Takes the scheduler lock.
#[cfg(target_arch = "x86_64")]
pub fn has_queued_work_here() -> bool {
    // x86_64: this CPU's queue is under its own run-queue lock (#1649).
    #[cfg(target_arch = "x86_64")]
    if let Some(queued) = without_interrupts(|| {
        rq::local().map(|mut local| {
            !local.queue().is_empty()
                || PINNED_HOLDS_OUTSTANDING[current_cpu_id_raw()].load(Ordering::Relaxed) != 0
        })
    }) {
        return queued;
    }
    with_scheduler(|scheduler| scheduler.has_queued_work_here()).unwrap_or(false)
}

/// x86_64: whether any CPU's run queue holds a thread, as each queue stood
/// when its lock was last released. Takes no lock.
#[cfg(target_arch = "x86_64")]
pub fn any_thread_queued() -> bool {
    QUEUED_CPUS.load(Ordering::Acquire) != 0
}

/// Whether a scheduler thread that has not terminated still caches a
/// page-table root `matches` accepts. x86_64: read from the roots the thread
/// index publishes, with no lock, not the whole scheduler (#1649).
pub(crate) fn any_cached_root_matches(matches: impl FnMut(u64) -> bool) -> bool {
    #[cfg(target_arch = "x86_64")]
    let matches = {
        let mut matches = matches;
        if let Some(found) = rq::any_cached_root(&mut matches) {
            return found;
        }
        matches
    };
    with_scheduler(|scheduler| scheduler.any_cached_ttbr0_matches(matches)).unwrap_or(false)
}

/// aarch64: for a thread retiring its own address space on its way out
/// (`process_task::retire_now_or_queue`), forget the root `thread_id` caches
/// when `matches` accepts it, then say whether any thread that has not
/// terminated still caches a root `matches` accepts. One scheduler hold.
///
/// The caller is `thread_id` itself, running on this CPU with preemption
/// disabled and TTBR0 already off the root; an exiting thread is never
/// dispatched again and an exec'ing one caches its new root, so the cleared
/// word is never installed. True, so the caller defers, when the scheduler
/// is not available.
/// claim-lint:ok: kernel/src/arch_impl/aarch64/syscall_entry.rs `sys_exit_aarch64` and `sys_exec_aarch64` are its 2 callers' paths.
///
/// x86_64 (`sys_exit` and `sys_execv_with_frame`): the forgotten root is
/// replaced by the master kernel PML4, not 0. An x86 dispatch of a thread
/// with no cached root looks the root up on its row, which an exit has
/// already given up, and would end the thread; one that blocks in the rest
/// of its exit (closing its descriptors) is resumed in the kernel on the
/// master kernel PML4 instead, and does not return to user mode: its system
/// call ends in the exit's switch away.
pub(crate) fn forget_retiring_root(thread_id: u64, mut matches: impl FnMut(u64) -> bool) -> bool {
    #[cfg(target_arch = "aarch64")]
    let replacement = 0;
    #[cfg(target_arch = "x86_64")]
    let replacement = match crate::memory::kernel_page_table::master_kernel_pml4() {
        Some(kernel) => kernel.start_address().as_u64(),
        None => return true,
    };
    with_scheduler(|scheduler| {
        if let Some(thread) = scheduler.get_thread_mut(thread_id) {
            if thread.cached_ttbr0 != 0 && matches(thread.cached_ttbr0) {
                thread.set_dispatch_root(replacement);
            }
        }
        scheduler.any_cached_ttbr0_matches(matches)
    })
    .unwrap_or(true)
}

/// The first thread that has not terminated and caches a page-table root
/// `matches` accepts, with its state: what holds a reclaim receipt on its
/// cached-root leg, for that receipt's row in `/proc/breenix/frames`. Takes
/// the scheduler lock on both architectures; the drain's own check
/// (`any_cached_root_matches`) is the one kept off it on x86_64.
pub(crate) fn cached_root_holder(mut matches: impl FnMut(u64) -> bool) -> Option<(u64, ThreadState)> {
    with_scheduler(|scheduler| {
        scheduler
            .threads
            .iter()
            .find(|thread| {
                thread.state != ThreadState::Terminated
                    && thread.cached_ttbr0 != 0
                    && matches(thread.cached_ttbr0)
            })
            .map(|thread| (thread.id(), thread.state))
    })
    .flatten()
}

/// x86_64: publish the page-table root `thread` caches for the lock-free
/// `any_cached_root_matches`; 0 once it has terminated.
#[cfg(target_arch = "x86_64")]
pub(crate) fn publish_cached_root(thread: &Thread, root: u64) {
    rq::publish_root(thread, root);
}

/// x86_64: CPUs to send a reschedule IPI when this CPU clears its
/// `LEAVING_STACK` entry: they passed over the thread it names. Bit `n` is CPU `n`.
#[cfg(target_arch = "x86_64")]
static LEAVING_STACK_WAITERS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// x86_64: a reschedule requested of this CPU by another, consumed when the
/// reschedule IPI (or any later interrupt) returns through
/// `check_need_resched_and_switch`. `need_resched` itself is written by its
/// own CPU only.
#[cfg(target_arch = "x86_64")]
static RESCHED_REQUESTED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// x86_64: called first on every entry to `check_need_resched_and_switch`,
/// after the scheduling epoch. Credits this CPU's elapsed and idle ticks;
/// stamps the return when preemption is on (`DISPATCHABLE_RETURN_TICK`); this
/// CPU is no longer on the stack of the thread it last switched away from; and
/// it takes any reschedule requested of it.
#[cfg(target_arch = "x86_64")]
pub fn note_x86_interrupt_return(cpu: usize) {
    if cpu >= MAX_CPUS {
        return;
    }
    crate::arch_impl::x86_64::smp::credit_ticks(cpu, crate::per_cpu::running_idle_thread());
    // Bits 0-28 of the preempt count: the preempt, softirq, hardirq and NMI
    // counts and PREEMPT_ACTIVE.
    if crate::per_cpu::preempt_count() & 0x1FFF_FFFF == 0 {
        DISPATCHABLE_RETURN_TICK[cpu].store(crate::time::get_ticks(), Ordering::Relaxed);
    }
    let leaving = LEAVING_STACK[cpu].load(Ordering::Relaxed);
    if leaving != 0 {
        release_leaving_stack(cpu, leaving);
    }
    if RESCHED_REQUESTED[cpu].swap(false, Ordering::AcqRel) {
        crate::per_cpu::set_need_resched(true);
    }
}

/// x86_64: clear this CPU's `LEAVING_STACK` entry if it still names
/// `thread_id`, and ask the CPUs that passed over that thread to pick again.
#[cfg(target_arch = "x86_64")]
fn release_leaving_stack(cpu: usize, thread_id: u64) {
    if LEAVING_STACK[cpu]
        .compare_exchange(thread_id, 0, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let waiters = LEAVING_STACK_WAITERS[cpu].swap(0, Ordering::AcqRel);
    for waiter in (0..MAX_CPUS).filter(|&waiter| waiters & (1 << waiter) != 0) {
        request_resched_x86(waiter);
    }
}

/// x86_64: the idle loop's release of the thread this CPU last switched away
/// from. The idle loop runs on the idle thread's own kernel stack
/// (`setup_idle_return`, from `kernel_stack_top`), so the CPU is off the
/// outgoing thread's: checked here against the stack pointer, since a missing
/// idle stack falls back to another. `stack_top`/`stack_bottom` do not bound
/// that stack: swapper/0 is built with a zero `stack_top`. Until now the entry was released only at the CPU's next
/// interrupt, and an idle CPU whose housekeeping masked interrupts, waiting on
/// shootdown acknowledgements, kept the thread from every other CPU for that
/// long: up to 35 ms under the x86 gate.
#[cfg(target_arch = "x86_64")]
pub fn release_outgoing_stack_from_idle() {
    let cpu = current_cpu_id_raw();
    if cpu >= MAX_CPUS || LEAVING_STACK[cpu].load(Ordering::Acquire) == 0 {
        return;
    }
    let rsp: u64;
    // SAFETY: reads the stack pointer.
    unsafe {
        core::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack, preserves_flags));
    }
    with_current(|scheduler| {
        let idle = scheduler.idle_thread();
        let leaving = LEAVING_STACK[cpu].load(Ordering::Acquire);
        let idle_top = if scheduler.current_thread_id_inner() == Some(idle) {
            scheduler.current_thread_mut().and_then(|thread| thread.kernel_stack_top)
        } else {
            None
        };
        let on_idle_stack = idle_top
            .is_some_and(|top| crate::memory::kernel_stack::kernel_stack_contains(top.as_u64(), rsp));
        if leaving != 0 && leaving != idle && on_idle_stack {
            release_leaving_stack(cpu, leaving);
        }
    });
}

/// x86_64: the scheduling entry of an idle CPU, made without the process
/// manager: records that this CPU is scheduling, applies buffered interrupt
/// wakes, wakes expired timers, and returns whether a full scheduling pass has
/// anything to place, that is, whether any thread is queued on any CPU or a
/// pinned wake is held for this one.
///
/// A device interrupt taken on an idle CPU buffers its waiter's wake here and
/// sets this CPU's need_resched, and this pass is where that reschedule lands.
/// It used to leave the buffer alone: with every CPU idle and the waiter
/// already switched off its own CPU, nothing ran a full pass, and a completed
/// disk request was seen only when the waiter's one-second wait slice expired.
///
/// An idle CPU whose pass found the process manager held on another CPU used
/// to return with nothing done, when the switch still needed that lock. Its
/// scheduler entry then went stale, placement took it for a CPU that had
/// stopped dispatching, and new and woken threads were queued on the busy CPUs
/// instead. This pass needs no process manager, and the switch no longer does.
#[cfg(target_arch = "x86_64")]
pub fn x86_idle_pass() -> bool {
    let cpu = current_cpu_id_raw();
    if cpu < MAX_CPUS {
        if let Some(mut local) = rq::local() {
            let work = rq::idle_pass(&mut local);
            drop(local);
            whole_scheduler_housekeeping(cpu);
            return work;
        }
    }
    let mut scheduler_lock = lock_scheduler();
    let Some(scheduler) = scheduler_lock.as_mut() else {
        return false;
    };
    if cpu >= MAX_CPUS {
        return true;
    }
    scheduler.cpu_state[cpu].last_schedule_ticks = crate::time::get_ticks();
    scheduler.apply_wake_inbox(cpu);
    scheduler.wake_expired_timers();
    // An idle peer the kill's kick reaches goes no further than this pass
    // when no queue has work, so it observes the kick here.
    scheduler.observe_watched_exit_kicks();
    PINNED_HOLDS_OUTSTANDING[cpu].load(Ordering::Relaxed) != 0
        || scheduler
            .per_cpu_queues
            .iter()
            .any(|queue| !queue.is_empty())
}

/// x86_64: the interval and POSIX timers' expiry (`timer_groups`) and the
/// watched exit kicks (`rq::observe_exit_kicks`), when there are some. Neither
/// takes a scheduler lock (#1649): a vCPU stopped in this work used to hold
/// every run-queue lock, and stop scheduling on every CPU. Wakes held for a
/// per-CPU worker are placed by this CPU's scheduling pass (`rq::hold`).
#[cfg(target_arch = "x86_64")]
fn whole_scheduler_housekeeping(_cpu: usize) {
    // Asked for by a tick that claimed the check (`timer_deadline_due`), or
    // due now.
    let signal_due = SIGNAL_PASS_REQUESTED.load(Ordering::Acquire)
        || SIGNAL_TIMERS_NEXT.load(Ordering::Acquire) <= crate::signal::monotonic_nanos();
    let kicks = rq::exit_kicks_watched();
    if !signal_due && !kicks {
        return;
    }
    without_interrupts(|| {
        if signal_due {
            timer_groups::expire();
            // Groups the table had no room for are the scheduler's
            // (`timer_groups::OVERFLOWED`): only tried, never waited for.
            if timer_groups::OVERFLOWED.load(Ordering::Acquire) {
                if let Some(mut guard) = try_lock_scheduler() {
                    if let Some(scheduler) = guard.as_mut() {
                        scheduler.wake_signal_timers();
                    }
                }
            }
        }
        if kicks {
            rq::observe_exit_kicks();
        }
    });
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn expire_signal_timers_arm64() {
    if SIGNAL_PASS_REQUESTED.load(Ordering::Acquire)
        || SIGNAL_TIMERS_NEXT.load(Ordering::Acquire) <= crate::signal::monotonic_nanos()
    {
        timer_groups::expire();
        if timer_groups::OVERFLOWED.load(Ordering::Acquire) {
            if let Some(mut guard) = try_lock_scheduler() {
                if let Some(scheduler) = guard.as_mut() {
                    scheduler.wake_signal_timers();
                }
            }
        }
    }
}

/// x86_64: the interrupt return's decision for this CPU's current thread
/// (`task::park::apply_exit_switch`, the decision the ARM64 exit makes too),
/// under the lock that owns it. `SwitchOut` means the return must switch
/// away from it; a `Requeue` has already returned it to running, so the
/// switch requeues it.
#[cfg(target_arch = "x86_64")]
pub fn current_thread_exit_switch(need_resched: bool) -> super::park::ExitSwitch {
    let runnable = super::park::exit_switch(super::park::ExitThread::Runnable, need_resched);
    let local = without_interrupts(|| {
        let mut local = rq::local()?;
        let current = local.state().current_thread?;
        local.thread(current).map(|thread| super::park::apply_exit_switch(thread, need_resched))
    });
    local.unwrap_or_else(|| {
        with_scheduler(|sched| {
            sched
                .current_thread_mut()
                .map_or(runnable, |current| super::park::apply_exit_switch(current, need_resched))
        })
        .unwrap_or(runnable)
    })
}

/// x86_64: hand this CPU over to `incoming` from `outgoing`, the threads a
/// switch has just chosen: the x87/SSE registers, the per-CPU current thread
/// and TSS.RSP0. `f` reads how `incoming` resumes, with whether it is this
/// CPU's idle thread. Under this CPU's lock, or the whole scheduler when the
/// thread is not this CPU's.
#[cfg(target_arch = "x86_64")]
pub fn switch_in<R>(
    outgoing: Option<u64>,
    incoming: u64,
    f: impl FnOnce(Option<&Thread>, bool) -> R,
) -> Option<R> {
    let mut f = Some(f);
    let local = without_interrupts(|| {
        let mut local = rq::local()?;
        rq::switch_in(&mut local, outgoing, incoming, |thread, is_idle| {
            f.take().map(|f| f(Some(thread), is_idle))
        })
    });
    if let Some(Some(result)) = local {
        return Some(result);
    }
    let f = f?;
    with_scheduler(|sched| {
        crate::arch_impl::x86_64::fpu::hand_over(sched, outgoing, incoming);
        let is_idle = incoming == sched.idle_thread();
        let thread = sched.get_thread_mut(incoming);
        if let Some(thread) = thread.as_deref() {
            let thread_ptr = thread as *const _ as *mut Thread;
            crate::per_cpu::set_current_thread(thread_ptr);
            if let Some(kernel_stack_top) = thread.kernel_stack_top {
                crate::per_cpu::update_tss_rsp0(kernel_stack_top.as_u64());
            }
        }
        f(thread.as_deref(), is_idle)
    })
}

/// The current thread's scheduler state, for a wait that blocks it, checks
/// it, or expires the deadlines that end it. x86_64: under this CPU's
/// run-queue lock (`rq`), or the whole scheduler before that exists; the
/// methods are the `Scheduler` ones a wait uses, with the same meaning.
pub struct CurrentSched<'a>(CurrentInner<'a>);

enum CurrentInner<'a> {
    Local(&'a mut rq::Held),
    Whole(&'a mut Scheduler),
}

impl CurrentSched<'_> {
    pub fn current_thread_mut(&mut self) -> Option<&mut Thread> {
        match &mut self.0 {
            CurrentInner::Local(held) => {
                let tid = held.state().current_thread?;
                held.thread(tid)
            }
            CurrentInner::Whole(sched) => sched.current_thread_mut(),
        }
    }

    pub fn current_thread_id_inner(&mut self) -> Option<u64> {
        match &mut self.0 {
            CurrentInner::Local(held) => held.state().current_thread,
            CurrentInner::Whole(sched) => sched.current_thread_id_inner(),
        }
    }

    pub fn idle_thread(&mut self) -> u64 {
        match &mut self.0 {
            CurrentInner::Local(held) => held.state().idle_thread,
            CurrentInner::Whole(sched) => sched.idle_thread(),
        }
    }

    pub fn has_queued_work_here(&mut self) -> bool {
        match &mut self.0 {
            CurrentInner::Local(held) => !held.queue().is_empty(),
            CurrentInner::Whole(sched) => sched.has_queued_work_here(),
        }
    }

    fn block(&mut self, block: rq::Block) -> bool {
        match &mut self.0 {
            CurrentInner::Local(held) => rq::block_current(held, block),
            CurrentInner::Whole(sched) => match block {
                rq::Block::Plain { in_syscall: false } => {
                    sched.block_current();
                    true
                }
                rq::Block::Plain { in_syscall: true } => {
                    sched.block_current_in_syscall();
                    true
                }
                rq::Block::Timer { wake_time_ns } => {
                    sched.block_current_for_timer(wake_time_ns);
                    true
                }
                rq::Block::Io { wake_time_ns } => sched.block_current_for_io_with_timeout(wake_time_ns),
                rq::Block::Signal { context } => {
                    sched.block_current_for_signal_with_context(context);
                    true
                }
                rq::Block::ChildExit => {
                    sched.block_current_for_child_exit();
                    true
                }
            },
        }
    }

    pub fn block_current(&mut self) {
        self.block(rq::Block::Plain { in_syscall: false });
    }

    pub fn block_current_in_syscall(&mut self) {
        self.block(rq::Block::Plain { in_syscall: true });
    }

    pub fn block_current_for_timer(&mut self, wake_time_ns: u64) {
        self.block(rq::Block::Timer { wake_time_ns });
    }

    pub fn block_current_for_io(&mut self) {
        self.block(rq::Block::Io { wake_time_ns: None });
    }

    /// `Scheduler::block_current_for_io_with_timeout` under this CPU's
    /// run-queue lock (`rq::block_current`).
    pub fn block_current_for_io_with_timeout(&mut self, wake_time_ns: Option<u64>) -> bool {
        self.block(rq::Block::Io { wake_time_ns })
    }

    pub fn block_current_for_signal(&mut self) {
        self.block(rq::Block::Signal { context: None });
    }

    pub fn block_current_for_signal_with_context(&mut self, context: Option<super::thread::CpuContext>) {
        self.block(rq::Block::Signal { context });
    }

    pub fn block_current_for_child_exit(&mut self) {
        self.block(rq::Block::ChildExit);
    }

    /// Expire due deadlines: this CPU's, and a stopped CPU's (`rq`). The
    /// interval and POSIX timers are the whole scheduler's, expired at the
    /// next scheduling pass.
    pub fn wake_expired_timers(&mut self) {
        match &mut self.0 {
            CurrentInner::Local(held) => rq::expire_timers(held),
            CurrentInner::Whole(sched) => sched.wake_expired_timers(),
        }
    }
}

/// Run `f` on the current thread's scheduler state (`CurrentSched`). x86_64:
/// under this CPU's run-queue lock, so a wait does not stop when a peer's
/// vCPU stops while holding its lock (#1649).
#[track_caller]
pub fn with_current<R>(f: impl FnOnce(&mut CurrentSched) -> R) -> Option<R> {
    let mut f = Some(f);
    let local = without_interrupts(|| {
        let mut held = rq::local()?;
        f.take().map(|f| f(&mut CurrentSched(CurrentInner::Local(&mut held))))
    });
    if local.is_some() {
        return local;
    }
    let f = f?;
    with_scheduler(|sched| f(&mut CurrentSched(CurrentInner::Whole(sched))))
}

/// x86_64: the kernel stack top of this CPU's idle thread.
#[cfg(target_arch = "x86_64")]
pub fn idle_kernel_stack_top() -> Option<u64> {
    let local = without_interrupts(|| {
        let mut local = rq::local()?;
        let idle = local.state().idle_thread;
        local.thread(idle).map(|thread| thread.kernel_stack_top.map(|top| top.as_u64()))
    });
    match local {
        Some(top) => top,
        None => with_scheduler(|sched| {
            let idle_id = sched.idle_thread();
            sched
                .get_thread(idle_id)
                .and_then(|t| t.kernel_stack_top.map(|v| v.as_u64()))
        })
        .flatten(),
    }
}

/// x86_64: the other CPU that may still be on `thread_id`'s kernel stack.
#[cfg(target_arch = "x86_64")]
fn x86_stack_owner_elsewhere(thread_id: u64, cpu: usize) -> Option<usize> {
    (0..MAX_CPUS)
        .find(|&other| other != cpu && LEAVING_STACK[other].load(Ordering::Acquire) == thread_id)
}

/// x86_64: bring this CPU back through `check_need_resched_and_switch` as
/// soon as it next has interrupts enabled, by a self-IPI.
///
/// For a return to Ring 3 that found the process manager held on another CPU:
/// waiting for it with interrupts masked can deadlock, since the holder may be
/// waiting for an interrupt routed to this CPU. Retrying after the `iretq`
/// lets pending interrupts in first.
///
/// The self-IPI is `RETRY_VECTOR`, below every device vector: interrupts the
/// holder may be waiting for are taken ahead of a retry that keeps failing,
/// and the retry is taken the moment the last of them returns, before the
/// interrupted code runs another instruction. A return to Ring 3 cannot let
/// user code run first, as it did when a device interrupt that was pending
/// here returned straight to user mode and a signal the syscall had just sent
/// to its own process waited for the next tick.
#[cfg(target_arch = "x86_64")]
pub fn retry_after_interrupts_x86() {
    let cpu = current_cpu_id_raw();
    if cpu < MAX_CPUS {
        RESCHED_REQUESTED[cpu].store(true, Ordering::Release);
        send_vector_x86(cpu, crate::interrupts::RETRY_VECTOR);
    }
}

/// x86_64: take an interrupt on this CPU as soon as it next has interrupts
/// enabled, by the same self-IPI, without asking it to reschedule: for a
/// return to Ring 3 that owes work the return-to-user continuation does
/// (E2.9, `signal::user_work`). The interrupt's return then finds no switch
/// to make, and hands the work to the continuation. A request to reschedule
/// as well could switch to another thread that owes work, whose return asks
/// the same, so two such threads could pass the CPU between them with
/// neither reaching its continuation.
#[cfg(target_arch = "x86_64")]
pub fn arm_user_work_x86() {
    let cpu = current_cpu_id_raw();
    if cpu < MAX_CPUS {
        send_vector_x86(cpu, crate::interrupts::RETRY_VECTOR);
    }
}

/// x86_64: arrange for this CPU to pick again once every CPU in `owners`
/// has left the stack of a thread this CPU passed over. The owner sends the
/// reschedule IPI when it clears its `LEAVING_STACK` entry; an owner that
/// cleared it before the registration is seen here, and this CPU asks itself.
#[cfg(target_arch = "x86_64")]
fn wait_for_stacks_x86(owners: u64, cpu: usize) {
    for owner in (0..MAX_CPUS).filter(|&owner| owners & (1 << owner) != 0) {
        LEAVING_STACK_WAITERS[owner].fetch_or(1 << cpu, Ordering::AcqRel);
        if LEAVING_STACK[owner].load(Ordering::Acquire) == 0 {
            RESCHED_REQUESTED[cpu].store(true, Ordering::Release);
            send_reschedule_vector_x86(cpu);
        } else {
            send_reschedule_vector_x86(owner);
        }
    }
}

/// x86_64: ask `cpu` to reschedule. Takes no lock.
#[cfg(target_arch = "x86_64")]
fn request_resched_x86(cpu: usize) {
    if cpu >= MAX_CPUS || cpu == current_cpu_id_raw() {
        return;
    }
    deliver_resched_ipi_x86(cpu, false);
}

/// x86_64: `request_resched_x86` for a thread just queued on `cpu` under its
/// run-queue lock (`rq::kick_queued`, `rq::spawn`): an awake idle `cpu` is
/// not sent the interrupt.
#[cfg(target_arch = "x86_64")]
pub(super) fn request_resched_queued_x86(cpu: usize) {
    if cpu >= MAX_CPUS || cpu == current_cpu_id_raw() {
        return;
    }
    deliver_resched_ipi_x86(cpu, true);
}

/// x86_64: ask `target` to run a scheduling pass. The request is posted in
/// `RESCHED_REQUESTED`, which the interrupt return path and the idle loop's
/// gate read. An `elidable` request is about a thread just queued on `target`
/// under `target`'s run-queue lock; its interrupt is sent unless `target` is
/// idle and awake (`resched_elided_x86`). Other requests are sent.
#[cfg(target_arch = "x86_64")]
fn deliver_resched_ipi_x86(target: usize, elidable: bool) {
    RESCHED_REQUESTED[target].store(true, Ordering::Release);
    if elidable && resched_elided_x86(target) {
        return;
    }
    RESCHED_SGI_SENT.fetch_add(1, Ordering::Relaxed);
    send_reschedule_vector_x86(target);
}

/// x86_64: whether the interrupt for a request just posted to `target` may be
/// left unsent, because `target` is idle (`rq::idle_published`) and its idle
/// loop awake (`IDLE_AWAKE`).
///
/// While `target` stays idle, this is a store-buffer pair with
/// `idle_mark_asleep`. Here: post, fence, read `IDLE_AWAKE`. There: clear
/// `IDLE_AWAKE`, fence, read the gate. Sequentially consistent fences forbid
/// both reads missing the other side's store, so a sender that reads the CPU
/// awake has its work seen by that CPU's gate check before it halts.
///
/// If `target` leaves idle instead, a queued thread is seen by the selection
/// that publishes it busy, which holds `target`'s run-queue lock: either it
/// took the lock after the thread was queued, or the sender, queuing after
/// it, reads the CPU busy and sends. A wake inbox entry is seen by the same
/// pair against that publication: the CPU leaving idle fences and checks its
/// inbox (`note_cpu_left_idle`).
#[cfg(target_arch = "x86_64")]
fn resched_elided_x86(target: usize) -> bool {
    core::sync::atomic::fence(Ordering::SeqCst);
    let awake = IDLE_AWAKE[target].load(Ordering::Relaxed);
    let idle = rq::idle_published(target);
    if awake && idle {
        RESCHED_SGI_ELIDED.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    if idle {
        RESCHED_SGI_TO_SLEEPING_IDLE.fetch_add(1, Ordering::Relaxed);
    }
    false
}

/// x86_64: `rq` published `cpu` leaving idle for another thread. A wake inbox
/// entry published to it while it was idle and awake may have had its
/// interrupt elided after this CPU's scheduling pass drained the inbox. The
/// fence pairs with the sender's; an entry still pending is answered with a
/// reschedule interrupt to `cpu`, sent once the run-queue lock is released
/// and taken once the new thread runs with interrupts enabled, as the
/// sender's would have been.
#[cfg(target_arch = "x86_64")]
pub(super) fn note_cpu_left_idle(cpu: usize) {
    core::sync::atomic::fence(Ordering::SeqCst);
    if wake_inbox_pending(cpu) {
        RESCHED_SGI_SELF.fetch_add(1, Ordering::Relaxed);
        send_reschedule_vector_x86(cpu);
    }
}

/// x86_64: whether this CPU's run queue held a thread as of its last release
/// (`QUEUED_CPUS`). Takes no lock: the idle poll reads it.
#[cfg(target_arch = "x86_64")]
pub fn queued_here_published() -> bool {
    let cpu = current_cpu_id_raw();
    cpu < MAX_CPUS && QUEUED_CPUS.load(Ordering::Acquire) & (1 << cpu) != 0
}

/// x86_64: whether a reschedule has been requested of this CPU and not yet
/// taken by an interrupt return: the idle loop's gate reads it, so a request
/// whose interrupt was elided is taken before the CPU halts.
#[cfg(target_arch = "x86_64")]
pub fn resched_requested_here() -> bool {
    RESCHED_REQUESTED
        .get(current_cpu_id_raw())
        .is_some_and(|flag| flag.load(Ordering::Acquire))
}

/// Ring an IRQ wake inbox without polling the APIC. Retain the request
/// even when the ICR is busy; the target consumes it on interrupt return. An
/// awake idle CPU sees the entry at its gate check, or, leaving idle, in its
/// own inbox (`note_cpu_left_idle`), so it is not sent the interrupt.
#[cfg(target_arch = "x86_64")]
fn kick_irq_wake_x86(cpu: usize) {
    use crate::arch_impl::x86_64::{apic, smp};
    if !smp::is_cpu_online(cpu) {
        return;
    }
    RESCHED_REQUESTED[cpu].store(true, Ordering::Release);
    if resched_elided_x86(cpu) {
        return;
    }
    RESCHED_SGI_SENT.fetch_add(1, Ordering::Relaxed);
    let here = current_cpu_id_raw();
    if here < MAX_CPUS && resched_ipi_deferred(here) {
        DEFERRED_RESCHED[here].fetch_or(1 << cpu, Ordering::Relaxed);
    } else if let Some(apic_id) = smp::cpu_apic_id(cpu) {
        apic::try_send_reschedule(apic_id, crate::interrupts::RESCHEDULE_VECTOR);
    }
}

/// x86_64: bring another CPU out of a halt with an interrupt, without asking
/// it to reschedule. Takes no lock, so an interrupt handler may call it.
#[cfg(target_arch = "x86_64")]
pub fn kick_cpu_x86(cpu: usize) {
    if cpu != current_cpu_id_raw() {
        send_reschedule_vector_x86(cpu);
    }
}

/// x86_64: interrupt `cpu` through the reschedule vector, which wakes it from a
/// halt and returns through the scheduling point. Takes no lock. Asked for
/// while this CPU holds the scheduler lock, PROCESS_MANAGER or a lock in a
/// `with_resched_ipis_deferred` section, the interrupt is sent once the lock
/// is released (`DEFERRED_RESCHED`).
#[cfg(target_arch = "x86_64")]
fn send_reschedule_vector_x86(cpu: usize) {
    let me = current_cpu_id_raw();
    if me < MAX_CPUS && cpu < MAX_CPUS && resched_ipi_deferred(me) {
        DEFERRED_RESCHED[me].fetch_or(1 << cpu, Ordering::Relaxed);
        return;
    }
    send_vector_x86(cpu, crate::interrupts::RESCHEDULE_VECTOR);
}

/// x86_64: send a retry or reschedule IPI vector to `cpu`.
/// Both return through `check_need_resched_and_switch`.
#[cfg(target_arch = "x86_64")]
fn send_vector_x86(cpu: usize, vector: u8) {
    use crate::arch_impl::x86_64::{apic, smp};
    if !smp::is_cpu_online(cpu) {
        return;
    }
    let Some(apic_id) = smp::cpu_apic_id(cpu) else {
        return;
    };
    crate::tracing::record_event(
        crate::tracing::TraceEventType::SCHED_RESCHED_IPI_SEND,
        0,
        (((cpu as u32) & 0xFFFF) << 16) | ((current_cpu_id_raw() as u32) & 0xFFFF),
    );
    if vector == crate::interrupts::InterruptIndex::Timer.as_u8() {
        crate::tracing::providers::counters::TIMER_GATE_IPI_SENT.increment_cpu(cpu);
    }
    let _ = apic::send_ipi(apic_id, apic::Ipi::Fixed(vector));
}

/// DIAGNOSTIC: Circular buffer tracking last N cpu_state changes per CPU.
/// Each entry: (setter_id, old_thread, new_thread)
/// Setter IDs:
///   1 = commit_cpu_state_after_save
///   2 = switch_to_idle
///   3 = switch_to_idle_best_effort
///   4 = register_idle_thread
///   5 = init_with_current
///   6 = Scheduler::set_current_thread
///   7 = fix_stale_current_thread_when_idle_executing (schedule_from_kernel
///       idle path -- corrects a stale non-idle current_thread while idle is
///       the thread actually executing, before it can be used as a save
///       target; see ROOT_CAUSE.md's cpu_state/old_id skew candidate)
///   8 = fix_stale_idle_cpu_state
///   9 = fix_exception_cleanup_cpu_state
/// 10-15 = retired path-specific dispatch_thread_locked idle-redirect setters
///  16 = Scheduler::add_thread_as_current
///  17 = Scheduler::terminate_current (new_thread = 0xDEAD means None)
///  18 = Scheduler::new (initial CPU 0 idle thread)
///  19 = setup_idle_return_locked (every exception-frame redirect to idle)
///  20 = drain_asm_resume_pc_refusals (the refusal drain republishing idle over
///       a refused dispatch's own victim, before it terminates that victim)
#[cfg(target_arch = "aarch64")]
const HISTORY_SIZE: usize = 256;
#[cfg(target_arch = "aarch64")]
static CPU_STATE_HISTORY: [[core::sync::atomic::AtomicU64; HISTORY_SIZE * 3]; MAX_CPUS] = {
    const INIT_ENTRY: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    const INIT_CPU: [core::sync::atomic::AtomicU64; HISTORY_SIZE * 3] =
        [INIT_ENTRY; HISTORY_SIZE * 3];
    [INIT_CPU; MAX_CPUS]
};
#[cfg(target_arch = "aarch64")]
static CPU_STATE_HISTORY_IDX: [core::sync::atomic::AtomicU64; MAX_CPUS] = {
    const INIT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    [INIT; MAX_CPUS]
};

#[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
static EC0_FAULT_INJECT_TID: AtomicU64 = AtomicU64::new(0);
#[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
static EC0_FAULT_INJECT_DEADLINE: AtomicU64 = AtomicU64::new(0);

#[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
#[inline(never)]
fn retain_ec0_fault_inject_on_cpu0(
    queue: &mut VecDeque<u64>,
    thread_id: u64,
    current_cpu: usize,
) -> bool {
    if current_cpu == 0 || EC0_FAULT_INJECT_TID.load(Ordering::Acquire) != thread_id {
        return false;
    }
    queue.push_front(thread_id);
    true
}

#[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
#[cold]
#[inline(never)]
extern "C" fn ec0_fault_inject_thread(_arg: u64) -> ! {
    let deadline = EC0_FAULT_INJECT_DEADLINE.load(Ordering::Acquire);
    loop {
        let now: u64;
        unsafe {
            core::arch::asm!(
                "mrs {}, cntvct_el0",
                out(reg) now,
                options(nomem, nostack, preserves_flags),
            );
        }
        if now >= deadline {
            break;
        }
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }

    if current_cpu_id_raw() != 0 {
        loop {
            unsafe {
                core::arch::asm!("wfi", options(nomem, nostack));
            }
        }
    }

    unsafe {
        core::arch::asm!("udf #0x1234", options(noreturn));
    }
}

#[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
#[cold]
#[inline(never)]
fn install_ec0_fault_inject_thread(scheduler: &mut Scheduler) {
    let start: u64;
    let frequency: u64;
    unsafe {
        core::arch::asm!(
            "mrs {start}, cntvct_el0",
            "mrs {frequency}, cntfrq_el0",
            start = out(reg) start,
            frequency = out(reg) frequency,
            options(nomem, nostack, preserves_flags),
        );
    }
    let deadline = start.saturating_add(frequency.saturating_mul(10));
    EC0_FAULT_INJECT_DEADLINE.store(deadline, Ordering::Release);

    let thread = Thread::new_kernel(
        alloc::string::String::from("ec0_fault_inject/0"),
        ec0_fault_inject_thread,
        0,
    )
    .unwrap_or_else(|error| panic!("failed to create EC0 fault injector: {}", error));
    let thread_id = thread.id();
    EC0_FAULT_INJECT_TID.store(thread_id, Ordering::Release);
    scheduler.admit_thread(Box::new(thread), AdmissionRoom::unreserved());
    scheduler.per_cpu_queues[0].push_back(thread_id);
}

/// Record a cpu_state change for diagnostics (circular buffer).
#[cfg(target_arch = "aarch64")]
#[inline(never)]
pub(crate) fn record_cpu_state_change(cpu: usize, setter_id: u64, old_val: u64, new_val: u64) {
    if cpu < MAX_CPUS {
        super::lockup::current(cpu, if setter_id == 17 { 0 } else { new_val });
        let idx =
            CPU_STATE_HISTORY_IDX[cpu].fetch_add(1, core::sync::atomic::Ordering::Relaxed) as usize;
        let slot = idx % HISTORY_SIZE;
        let base = slot * 3;
        CPU_STATE_HISTORY[cpu][base].store(setter_id, core::sync::atomic::Ordering::Relaxed);
        CPU_STATE_HISTORY[cpu][base + 1].store(old_val, core::sync::atomic::Ordering::Relaxed);
        CPU_STATE_HISTORY[cpu][base + 2].store(new_val, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Dump the cpu_state change history for a CPU (debug utility).
#[cfg(target_arch = "aarch64")]
pub fn dump_cpu_state_history(cpu: usize) {
    let mut line = crate::serial_line::Line::new();

    if cpu >= MAX_CPUS {
        return;
    }
    let total = CPU_STATE_HISTORY_IDX[cpu].load(core::sync::atomic::Ordering::Relaxed) as usize;
    let count = if total < HISTORY_SIZE {
        total
    } else {
        HISTORY_SIZE
    };
    let start = if total < HISTORY_SIZE {
        0
    } else {
        total - HISTORY_SIZE
    };
    line.text("  cpu_state_history[");
    line.dec(cpu as u64);
    line.text("] (last ");
    line.dec(count as u64);
    line.text(" of ");
    line.dec(total as u64);
    line.text("):\n");
    for i in 0..count {
        let slot = (start + i) % HISTORY_SIZE;
        let base = slot * 3;
        let setter = CPU_STATE_HISTORY[cpu][base].load(core::sync::atomic::Ordering::Relaxed);
        let old = CPU_STATE_HISTORY[cpu][base + 1].load(core::sync::atomic::Ordering::Relaxed);
        let new = CPU_STATE_HISTORY[cpu][base + 2].load(core::sync::atomic::Ordering::Relaxed);
        line.text("    [");
        line.dec((start + i) as u64);
        line.text("] setter=");
        line.dec(setter);
        line.text(" ");
        line.dec(old);
        line.text("->");
        line.dec(new);
        line.text("\n");
    }
}

/// Dump the cpu_state change history for the aarch64 UNHANDLED_EC fatal
/// postmortem (exception.rs): the faulting CPU, plus every OTHER CPU whose
/// SAVE_SKEW slot fired (queried via `save_skew_snapshot`, the same read-side
/// accessor `dump_all_save_skew_snapshots` uses) since a bad save recorded on
/// a peer CPU is exactly the case this history is needed to explain. Kept as
/// its own function (rather than inlined at the call site) so the call site
/// in exception.rs stays a single line. Lock-free (atomics only, no locks)
/// and record-only -- no behavior change.
#[cfg(target_arch = "aarch64")]
pub fn dump_cpu_state_history_postmortem(faulting_cpu: usize) {
    dump_cpu_state_history(faulting_cpu);
    for other_cpu in 0..MAX_CPUS {
        if other_cpu != faulting_cpu
            && crate::arch_impl::aarch64::context_switch::save_skew_snapshot(other_cpu).is_some()
        {
            dump_cpu_state_history(other_cpu);
        }
    }
}

/// Per-CPU scheduler state.
pub(crate) struct CpuSchedulerState {
    /// Currently running thread ID on this CPU
    pub(crate) current_thread: Option<u64>,
    /// Idle thread ID for this CPU
    pub(crate) idle_thread: u64,
    /// Thread that was just switched out on this CPU.
    ///
    /// After a context switch, the old thread's kernel stack is still in use
    /// by this CPU until ERET completes (post-switch code runs on the old
    /// thread's stack). This field prevents wakeup paths (unblock, wake_expired_timers)
    /// from adding the thread to the ready_queue too early — which would allow
    /// another CPU to dispatch it while this CPU still has stack frames on
    /// the same kernel stack, causing register/stack corruption.
    ///
    /// Set when committing a context switch, cleared when processing the
    /// deferred requeue on the NEXT context switch (by which time ERET has
    /// completed and the stack is free).
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) previous_thread: Option<u64>,
    /// Incoming thread published by schedule_deferred_requeue but not yet
    /// committed after its context save.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) pending_next: Option<u64>,
    /// Most recent tick at which this CPU entered a scheduling path.
    pub(crate) last_schedule_ticks: u64,
    /// Thread `wake_expired_timers` placed at the head of this CPU's queue and
    /// that has not been dispatched since. At most one is outstanding.
    pub(crate) promoted_wake: Option<u64>,
    /// Whether the last thread dispatched on this CPU was `promoted_wake`.
    /// While set, timer wakes go to the tail, so a queue-order thread runs
    /// between any two promoted ones.
    pub(crate) last_dispatch_promoted: bool,
}

/// x86_64: hold `thread_id`'s wake for `home`, the CPU its pin names, from a
/// path under run-queue locks, as `Scheduler::hold_pinned_wake_for_home`
/// holds it under the whole scheduler: counted, the first one marked, and
/// placed by `home`'s next pass (`rq::place_held`).
fn note_pinned_hold(thread_id: u64, home: usize) {
    // Held on the thread's index slot, where its home's next pass finds it
    // without the whole scheduler (`rq::hold`), which counts it for that
    // home until a pass applies it or the slot is retired. A thread the index
    // no longer holds has nothing left to place and is not counted: counted
    // here instead, nothing on this path would ever uncount it, and its home
    // would never halt again.
    rq::hold(thread_id, WAKE_PLACE, home);
    let holds = PINNED_HOME_CPU_UNAVAILABLE.fetch_add(1, Ordering::Relaxed) + 1;
    if !PINNED_HOME_CPU_UNAVAILABLE_MARKED.swap(true, Ordering::Relaxed) {
        let mut line = crate::tracing::output::Record::new();
        line.text("[PINNED_HOME_CPU_UNAVAILABLE:first:tid=");
        line.dec(thread_id);
        line.text(":home=");
        line.dec(home as u64);
        line.text(":cpu=");
        line.dec(Scheduler::current_cpu_id() as u64);
        line.text(":count=");
        line.dec(holds);
        line.text("]\r\n");
    }
}

/// The timed waits' deadlines, as (wake_time_ns, thread_id) entries.
///
/// x86_64 keeps one heap per CPU, holding the deadlines of the threads that
/// blocked there, so a CPU can expire its own under its run-queue lock
/// (`rq`). `peek` and `pop` take the earliest entry of all of them, which is
/// the order the single heap elsewhere gives.
///
/// A deadline push does not allocate: admission reserves one entry per
/// admitted thread in each CPU's heap (`Scheduler::reserve_admission_capacity`,
/// #3369), and `Scheduler::push_deadline` hands the heap the liveness check
/// that clears entries of ended waits from a full heap.
struct TimerHeaps {
    heaps: [DeadlineHeap; MAX_CPUS],
}

impl TimerHeaps {
    fn new() -> Self {
        Self {
            heaps: core::array::from_fn(|_| DeadlineHeap::new()),
        }
    }

    fn earliest(&self) -> Option<usize> {
        (0..MAX_CPUS)
            .filter_map(|cpu| self.heaps[cpu].peek().map(|entry| (entry.0, cpu)))
            .min()
            .map(|(_, cpu)| cpu)
    }

    fn peek(&self) -> Option<&Reverse<(u64, u64)>> {
        self.earliest().and_then(|cpu| self.heaps[cpu].peek())
    }

    fn pop(&mut self) -> Option<Reverse<(u64, u64)>> {
        self.earliest().and_then(|cpu| self.heaps[cpu].pop())
    }
}

/// The kernel scheduler
pub struct Scheduler {
    /// All threads in the system
    threads: alloc::vec::Vec<Box<Thread>>,

    /// Per-CPU ready queues — each CPU pops from its own queue; work-stealing
    /// falls back to other CPUs' queues when the local queue is empty.
    per_cpu_queues: [VecDeque<u64>; MAX_CPUS],

    /// Per-CPU scheduler state (current_thread + idle_thread per CPU)
    pub(crate) cpu_state: [CpuSchedulerState; MAX_CPUS],

    /// Min-heaps of (wake_time_ns, thread_id) for timer-blocked threads.
    /// Replaces O(N) scan in wake_expired_timers with O(log N) insert + O(1) peek.
    /// Stale entries (threads already woken by ISR or terminated) are harmless —
    /// wake_expired_timers validates each entry before acting on it.
    timer_heap: TimerHeaps,

    /// Only groups with armed interval timers; registered outside scheduling.
    signal_timer_groups: alloc::vec::Vec<(alloc::sync::Weak<crate::signal::IntervalTimers>, alloc::sync::Weak<super::thread::CpuAccount>)>,

    /// Per-thread all-CPU grace targets for kernel-stack reclamation.
    retirement_grace: alloc::vec::Vec<RetirementGrace>,

    /// Victims a kill has quarantined whose exit kick no peer has observed
    /// yet, one per kick bucket: the victim's pid and the bucket's generation
    /// when it was quarantined. Bit `b` of `exit_kick_watched` marks bucket
    /// `b` in use. See `observe_watched_exit_kicks`.
    exit_kick_watch: [(u64, u64); crate::tracing::providers::teardown::EXIT_KICK_BUCKETS],
    exit_kick_watched: u64,

    /// Whether `schedule_deferred_requeue` drains the global per-CPU wake
    /// inboxes (held pinned wakes and the ISR wakeup buffers). Only the live
    /// scheduler may: a scheduler built by a boot test would take wakeups that
    /// belong to the live one.
    #[cfg(target_arch = "aarch64")]
    drains_wake_inboxes: bool,

    /// Unlinked threads retained while a publisher can still see them or
    /// their inbox link still needs to be consumed.
    unpinned_free: alloc::vec::Vec<Box<Thread>>,
}

#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
fn retain_cpu_affine_test_thread(
    queue: &mut VecDeque<u64>,
    thread_id: u64,
    current_cpu: usize,
) -> bool {
    if thread_id == 0 {
        return false;
    }
    let target_cpu = BOOT_TEST_CPU_AFFINITY
        .iter()
        .position(|slot| slot.load(Ordering::Acquire) == thread_id);
    if target_cpu.is_none() || target_cpu == Some(current_cpu) {
        return false;
    }
    queue.push_back(thread_id);
    true
}

impl Scheduler {
    /// Restore a rescue candidate already placed on its online worker home.
    /// Offline homes and stack disagreements fall through to the migration
    /// guard's counted dispositions. Restoring membership does not kick the CPU.
    fn retain_pinned_worker_on_source_queue(&mut self, source_cpu: usize, thread_id: u64) -> bool {
        if super::thread::CPU_PINS_STAMPED.load(Ordering::Relaxed) == 0 {
            return false;
        }
        if source_cpu >= self.online_cpu_count() {
            return false;
        }
        let Some(thread) = self.get_thread(thread_id) else {
            return false;
        };
        if thread.state == ThreadState::Terminated {
            return false;
        }
        let Some(pin) = thread.cpu_affinity else {
            return false;
        };
        if !pin.per_cpu_worker || pin.cpu != source_cpu {
            return false;
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(slot) =
            crate::arch_impl::aarch64::constants::percpu_stack_slot_of(thread.context.sp)
        {
            if slot != pin.cpu {
                return false;
            }
        }
        self.per_cpu_queues[source_cpu].push_back(thread_id);
        true
    }

    /// Create a new scheduler with an idle thread for CPU 0.
    pub fn new(idle_thread: Box<Thread>) -> Self {
        idle_thread.signals.usage.idle.store(true, Ordering::Relaxed);
        let idle_id = idle_thread.id();

        // Initialize all CPU states: CPU 0 gets the idle thread, rest are empty
        const EMPTY_STATE: CpuSchedulerState = CpuSchedulerState {
            current_thread: None,
            idle_thread: 0,
            previous_thread: None,
            pending_next: None,
            last_schedule_ticks: 0,
            promoted_wake: None,
            last_dispatch_promoted: false,
        };
        let mut cpu_state = [EMPTY_STATE; MAX_CPUS];
        #[cfg(target_arch = "aarch64")]
        {
            let old_val = cpu_state[0].current_thread.unwrap_or(0xDEAD);
            record_cpu_state_change(0, 18, old_val, idle_id);
        }
        // CPU 0 has not entered the scheduler yet, so it starts out stale and
        // accepts no placement until its first entry stamps a real time. On
        // aarch64 kernel_main takes CPU 0's boot preempt pin before creating
        // the scheduler, and a pinned CPU never enters it; a creation-time
        // stamp made the pinned boot CPU look able to dispatch for its first
        // CPU_STALL_TICKS, so placement could pick it while peers were idle.
        cpu_state[0] = CpuSchedulerState {
            current_thread: Some(idle_id),
            idle_thread: idle_id,
            previous_thread: None,
            pending_next: None,
            last_schedule_ticks: crate::time::get_ticks().wrapping_sub(CPU_STALL_TICKS + 1),
            promoted_wake: None,
            last_dispatch_promoted: false,
        };

        // VecDeque::new() is not const, so we initialise via a helper array.
        // Each element is an independent empty deque; no const generic is needed.
        let per_cpu_queues = {
            // Build an array of MAX_CPUS VecDeques without requiring Copy or const.
            let mut arr: [core::mem::MaybeUninit<VecDeque<u64>>; MAX_CPUS] =
                unsafe { core::mem::MaybeUninit::uninit().assume_init() };
            for slot in arr.iter_mut() {
                slot.write(VecDeque::new());
            }
            unsafe { core::mem::transmute::<_, [VecDeque<u64>; MAX_CPUS]>(arr) }
        };

        let mut scheduler = Self {
            threads: alloc::vec::Vec::new(),
            per_cpu_queues,
            cpu_state,
            timer_heap: TimerHeaps::new(),
            signal_timer_groups: alloc::vec::Vec::new(),
            retirement_grace: alloc::vec::Vec::new(),
            exit_kick_watch: [(0, 0); crate::tracing::providers::teardown::EXIT_KICK_BUCKETS],
            exit_kick_watched: 0,
            #[cfg(target_arch = "aarch64")]
            drains_wake_inboxes: false,
            unpinned_free: alloc::vec::Vec::new(),
        };
        scheduler.admit_thread(idle_thread, AdmissionRoom::unreserved());

        scheduler
    }

    // -------------------------------------------------------------------------
    // Per-CPU state accessors (backward-compatible with single-CPU code)
    // -------------------------------------------------------------------------

    /// Get the current CPU ID for scheduler operations.
    #[inline]
    fn current_cpu_id() -> usize {
        #[cfg(target_arch = "aarch64")]
        {
            crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize
        }
        #[cfg(target_arch = "x86_64")]
        {
            use crate::arch_impl::PerCpuOps;
            crate::arch_impl::x86_64::percpu::X86PerCpu::cpu_id() as usize
        }
    }

    /// Number of CPUs that can actually schedule. Placement must never target
    /// a queue above this: nothing runs there and the reschedule IPI helpers
    /// (correctly) refuse offline targets, so a thread parked there starves.
    #[inline(always)]
    fn online_cpu_count(&self) -> usize {
        #[cfg(target_arch = "aarch64")]
        {
            (crate::arch_impl::aarch64::smp::cpus_online() as usize).clamp(1, MAX_CPUS)
        }
        // #629: x86 answers from the same atomic shape aarch64 reads, not
        // from MAX_CPUS. Only the boot CPU is online until secondary bring-up
        // (#1179) marks APs online, so slots past it are never placement
        // targets. The load is one acquire read of a static: no lock, no
        // allocation, so it is admissible on this dispatch path.
        #[cfg(target_arch = "x86_64")]
        {
            (crate::arch_impl::x86_64::smp::cpus_online() as usize).clamp(1, MAX_CPUS)
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            MAX_CPUS
        }
    }

    /// Whether a CPU is online and able to dispatch newly runnable work.
    ///
    /// The current CPU is accepted immediately only when its architecture can
    /// enter the scheduler; otherwise it is judged by the same external
    /// scheduler-entry staleness test as every peer.
    #[inline(always)]
    fn cpu_accepts_wakeups(&self, cpu: usize) -> bool {
        if cpu >= self.online_cpu_count() {
            return false;
        }
        if cpu == Self::current_cpu_id() && arch_can_dispatch_here() {
            return true;
        }

        !self.cpu_dispatch_stale(cpu)
    }

    /// The staleness test, judged from outside the CPU: has it entered the
    /// scheduler, or on x86_64 returned from an interrupt, recently enough to
    /// dispatch newly runnable work?
    #[inline(always)]
    fn cpu_dispatch_stale(&self, cpu: usize) -> bool {
        let last_schedule_ticks =
            self.cpu_state[cpu].last_schedule_ticks.max(last_interrupt_return_tick(cpu));
        crate::time::get_ticks().wrapping_sub(last_schedule_ticks) > CPU_STALL_TICKS
    }

    /// Migrate runnable work from offline or stalled CPUs onto this CPU.
    fn reclaim_unschedulable_cpu_queues(&mut self) {
        let online_cpus = self.online_cpu_count();
        let current_cpu = Self::current_cpu_id();

        for cpu in 0..MAX_CPUS {
            if cpu == current_cpu {
                continue;
            }
            let offline = cpu >= online_cpus;
            let stalled = !offline && !self.cpu_accepts_wakeups(cpu);
            if !offline && !stalled {
                continue;
            }

            let candidates = self.per_cpu_queues[cpu].len();
            let mut reclaimed = 0u64;
            for _ in 0..candidates {
                let Some(thread_id) = self.per_cpu_queues[cpu].pop_front() else {
                    break;
                };
                #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
                if retain_cpu_affine_test_thread(
                    &mut self.per_cpu_queues[cpu],
                    thread_id,
                    current_cpu,
                ) {
                    continue;
                }
                // Preserve an online worker's existing home membership before
                // asking the guard to dispose of a migration. Offline homes
                // and stack conflicts still reach the guard's counted arms.
                if self.retain_pinned_worker_on_source_queue(cpu, thread_id) {
                    continue;
                }
                if self.retain_cpu_affine_thread(thread_id, current_cpu) {
                    continue;
                }
                self.per_cpu_queues[current_cpu].push_back(thread_id);
                reclaimed += 1;
            }

            if reclaimed != 0 {
                if offline {
                    ENQUEUE_OFFLINE_RECLAIMED.fetch_add(reclaimed, Ordering::Relaxed);
                } else {
                    ENQUEUE_STALLED_RECLAIMED.fetch_add(reclaimed, Ordering::Relaxed);
                }
            }
        }
    }

    /// Register an idle thread for a specific CPU.
    /// Called during secondary CPU bringup to set up per-CPU idle tasks.
    pub fn register_idle_thread(&mut self, cpu_id: usize, mut idle_thread: Box<Thread>) {
        if cpu_id >= MAX_CPUS {
            return;
        }
        idle_thread.signals.usage.idle.store(true, Ordering::Relaxed);
        let idle_id = idle_thread.id();
        give_boot_wake(&mut idle_thread);
        self.admit_thread(idle_thread, AdmissionRoom::unreserved());
        #[cfg(target_arch = "x86_64")]
        if rq::is_live(self) {
            if let Some(thread) = self.threads.last_mut() {
                rq::insert(thread, cpu_id);
            }
        }
        self.cpu_state[cpu_id].idle_thread = idle_id;
        #[cfg(target_arch = "aarch64")]
        {
            let old_val = self.cpu_state[cpu_id].current_thread.unwrap_or(0xDEAD);
            record_cpu_state_change(cpu_id, 4, old_val, idle_id);
        }
        self.cpu_state[cpu_id].current_thread = Some(idle_id);
        self.cpu_state[cpu_id].last_schedule_ticks = crate::time::get_ticks();
    }

    /// Add a new thread to the scheduler
    /// Whether a timer wake on `cpu` may jump to the head of its queue.
    ///
    /// #766 puts a late timer wake at the head so it waits for the current
    /// quantum rather than a full round. Unbounded, that starves the queue: a
    /// thread that sleeps a millisecond in a loop is late again by the next
    /// `schedule()` pass, goes to the head again, runs briefly, and sleeps
    /// again, and a few such threads take the dispatches while the threads
    /// behind them stay Ready and do not run. So a promotion is open only when
    /// no promoted thread is still waiting at this CPU's head and the last
    /// dispatch here was not a promoted one: between two promoted dispatches
    /// at least one thread runs in queue order.
    fn timer_wake_promotion_open(&self, cpu: usize) -> bool {
        let state = &self.cpu_state[cpu];
        !state.last_dispatch_promoted
            && state
                .promoted_wake
                .map_or(true, |tid| !self.per_cpu_queues[cpu].contains(&tid))
    }

    /// Record a dispatch on `cpu` for `timer_wake_promotion_open`.
    fn note_dispatch_for_wake_promotion(&mut self, cpu: usize, thread_id: u64) {
        let state = &mut self.cpu_state[cpu];
        let promoted = state.promoted_wake == Some(thread_id);
        if promoted {
            state.promoted_wake = None;
        }
        state.last_dispatch_promoted = promoted;
    }

    /// Add `thread` to the thread list in room admission reserved
    /// (`reserve_admission_capacity`): the list, each of the MAX_CPUS per-CPU
    /// ready queues and each CPU's timer heap hold one entry per listed or
    /// reserved thread (#1785, ruling S12; DEV-68(2), #3369). A queue holds
    /// distinct listed threads, and reaping takes a thread off the queues with
    /// its row, so a queue does not outgrow this reservation and the
    /// switch-time requeue (`requeue_thread_after_save_onto`, which asserts it
    /// on ARM64) does not allocate. A thread has at most one live deadline,
    /// so a deadline push does not either (`DeadlineHeap::push`). Nothing is
    /// shrunk. `room` unreserved (a boot or test admission) reserves here and
    /// stops the boot if that is refused (plan 7.4).
    /// claim-lint:ok: 11 of 11 adds to `threads` call this function; the one
    /// remaining `threads.push` in kernel/src is its own, counted by grep
    /// x86_64's spawns reach a queue before this list (`rq::splice_spawned`):
    /// their room stays counted in `ADMISSION_RESERVED` until they are spliced.
    fn admit_thread(&mut self, thread: Box<Thread>, room: AdmissionRoom) {
        self.admit_thread_unindexed(thread, room);
        #[cfg(target_arch = "aarch64")]
        if self.drains_wake_inboxes {
            wake_index::insert(self.threads.last_mut().expect("just admitted"));
        }
    }

    /// x86_64: admit a thread published into `SPAWNED` (`rq::splice_spawned`).
    /// `rq::reclaim` splices holding the scheduler-wide lock alone, and each
    /// CPU's ready queue and timer heap change only under that CPU's lock, so
    /// the thread must bring room reserved under the whole scheduler before it
    /// was published (`reserve_room`); admitting it then grows no list.
    #[cfg(target_arch = "x86_64")]
    fn admit_reserved(&mut self, thread: Box<Thread>, room: AdmissionRoom) {
        assert!(room.is_counted(), "x86_64: a thread was published without reserved room");
        self.admit_thread(thread, room);
    }

    fn admit_thread_unindexed(&mut self, thread: Box<Thread>, room: AdmissionRoom) {
        if !room.spend() {
            self.reserve_admission_capacity()
                .expect("boot: scheduler admission room");
        }
        assert!(
            self.threads.len() < self.threads.capacity(),
            "thread admitted past its reserved room"
        );
        super::usage::admit(&thread);
        self.threads.push(thread);
    }

    /// Grow the thread list, the MAX_CPUS per-CPU ready queues and timer
    /// heaps to hold one more thread than are listed or reserved now
    /// (DEV-68(2), #3369). The caller counts the room it reserved in
    /// `ADMISSION_RESERVED`, or admits its thread under the same lock.
    fn reserve_admission_capacity(&mut self) -> Result<(), super::fallible::NoMemory> {
        use super::fallible::NoMemory;
        let total = self.threads.len() + ADMISSION_RESERVED.load(Ordering::Acquire) + 1;
        self.threads
            .try_reserve(total - self.threads.len())
            .map_err(|_| NoMemory)?;
        for queue in self.per_cpu_queues.iter_mut() {
            queue
                .try_reserve(total.saturating_sub(queue.len()))
                .map_err(|_| NoMemory)?;
        }
        for heap in self.timer_heap.heaps.iter_mut() {
            heap.reserve_total(total).map_err(|_| NoMemory)?;
        }
        // At most one interval-timer group per admitted thread.
        self.signal_timer_groups
            .try_reserve(total.saturating_sub(self.signal_timer_groups.len()))
            .map_err(|_| NoMemory)?;
        Ok(())
    }

    #[cfg(target_arch = "aarch64")]
    fn publish_wake_index(&mut self) {
        for thread in &mut self.threads {
            give_boot_wake(thread);
            wake_index::insert(thread);
        }
        self.drains_wake_inboxes = true;
    }

    fn collect_unlinked_threads(&mut self, freed: &mut alloc::vec::Vec<Box<Thread>>) {
        let released = self.unpinned_free.extract_if(.., |thread| {
            if thread.wake.as_ref().is_some_and(|wake| wake.node.is_pending()) {
                return false;
            }
            // Test pins after PENDING. Otherwise a new producer could
            // still sample this node at the head of an inbox we just read.
            #[cfg(target_arch = "x86_64")]
            return rq::unpinned();
            #[cfg(target_arch = "aarch64")]
            return wake_index::unpinned();
        });
        freed.extend(released);
    }

    /// Queue a new thread and return the CPU whose queue it went to: the
    /// test form, which reserves the thread's room as it admits it.
    pub fn add_thread(&mut self, mut thread: Box<Thread>) -> usize {
        give_boot_wake(&mut thread);
        self.add_thread_inner(thread, AdmissionRoom::unreserved(), false).cpu
    }

    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
    fn add_thread_on_cpu_for_test(&mut self, mut thread: Box<Thread>, cpu: usize) {
        debug_assert!(cpu < MAX_CPUS);
        let thread_id = thread.id();
        give_boot_wake(&mut thread);
        self.admit_thread(thread, AdmissionRoom::unreserved());
        self.per_cpu_queues[cpu].push_back(thread_id);
    }

    /// Admit `thread` into `room` and queue it, at the front of its queue for
    /// a fork child (`front`). Returns the CPU whose queue it went to, and
    /// whether a CPU is to be interrupted for it (`placement::Spot`).
    fn add_thread_inner(&mut self, thread: Box<Thread>, room: AdmissionRoom, front: bool) -> placement::Spot {
        let thread_id = thread.id();
        let is_user = thread.privilege == super::thread::ThreadPrivilege::User;
        let cpu_affinity = thread.cpu_affinity;
        self.admit_thread(thread, room);
        // Indexed before it is queued; the queue's CPU owns it, which the
        // release of this lock records.
        #[cfg(target_arch = "x86_64")]
        if rq::is_live(self) {
            if let Some(thread) = self.threads.last_mut() {
                rq::insert(thread, Self::current_cpu_id());
            }
        }
        // A thread that carries a CPU pin is queued to the CPU that pin names.
        // A thread without one routes to the least-loaded CPU (an idle one if
        // there is one, the current CPU if tied), except that a fork child
        // stays on a CPU running only its parent (`placement::fork_child`;
        // x86_64 decides the same in `rq::spawn` once its run-queue locks
        // exist). That is the path taken today: `spawn_on_cpu`
        // is the 1 function that stamps a pin and it has 0 callers, so
        // `cpu_affinity` reads `None` here and the fall-through is the whole
        // behaviour.
        // claim-lint:ok: 1 of 1 call sites of `spawn_on_cpu` is
        // `kthread::kthread_run_on_cpu`, which has 0 callers of its own -- both
        // counted by grep over kernel/src in this round. `None` is the Rust
        // value the field holds, not an absolute.
        let target = cpu_affinity
            .map(|pin| pin.cpu)
            .filter(|cpu| *cpu < self.online_cpu_count())
            .map(|cpu| placement::Spot { cpu, announce: true })
            .unwrap_or_else(|| {
                if front {
                    placement::fork_child(
                        Self::current_cpu_id(),
                        self.cpu_load(Self::current_cpu_id()),
                        self.cpu_accepts_wakeups(Self::current_cpu_id()),
                        POLICIES_IN_USE.load(Ordering::Acquire)
                            && self.cpu_state[Self::current_cpu_id()]
                                .current_thread
                                .is_some_and(|parent| self.sched_rank(parent) > SchedPolicy::DEFAULT.rank()),
                        || self.least_loaded_cpu(),
                    )
                } else {
                    placement::Spot { cpu: self.least_loaded_cpu(), announce: true }
                }
            });
        // Slice 3c left an out-of-range pin discarded in silence: the thread
        // was queued where `least_loaded_cpu()` put it while its row went on
        // naming a CPU it is not on, with no counter and no marker. It is
        // counted now, and the row is corrected to agree with the placement.
        // Nothing in this kernel can reach the arm -- `spawn_on_cpu` asserts an
        // online target and neither child-creation path inherits a pin -- so a
        // non-zero reading means a third writer appeared.
        // claim-lint:ok: 1 of 1 mutating writer of the field is `spawn_on_cpu`
        // and both child-creation literals carry `None`, counted by grep over
        // kernel/src this round
        if cpu_affinity.is_some_and(|pin| pin.cpu != target.cpu) {
            PINNED_PUBLISH_DISCARDED.fetch_add(1, Ordering::Relaxed);
            if let Some(thread) = self.get_thread_mut(thread_id) {
                thread.cpu_affinity = None;
            }
        }
        if front {
            self.per_cpu_queues[target.cpu].push_front(thread_id);
        } else {
            self.per_cpu_queues[target.cpu].push_back(thread_id);
        }
        // CRITICAL: Only log on x86_64. On ARM64, log_serial_println! uses the same
        // SERIAL1 lock as serial_println!, causing deadlock if timer fires while
        // boot code is printing. Kernel threads only: a user thread is added on
        // every fork, and a serial line printed here holds the scheduler lock,
        // with interrupts masked, for as long as the port takes to write it
        // while every other CPU waits for the lock.
        #[cfg(target_arch = "x86_64")]
        if !is_user {
            let name = self.get_thread(thread_id).map_or("?", |thread| thread.name.as_str());
            log_serial_println!(
                "Added thread {} '{}' to scheduler (user: {}, target_cpu: {})",
                thread_id,
                name,
                is_user,
                target.cpu
            );
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = is_user;
        target
    }

    /// Drop terminated threads only after their stack is architecturally dead.
    ///
    /// Userspace kernel stacks are owned by scheduler threads because the
    /// scheduler clone can outlive the process-table copy until it has fully
    /// disappeared from CPU current/previous slots.
    pub fn reclaim_terminated_threads(&mut self) -> alloc::vec::Vec<alloc::boxed::Box<Thread>> {
        // Most calls have no thread to reclaim, among them the idle loop's call
        // on each pass: return before allocating or rebuilding the thread list,
        // so those calls make no heap call under the scheduler lock (#2038).
        // Threads leave the list only below, which also clears their queue
        // entries, so with no thread terminated no queue entry is stale.
        //
        // A pass that cannot allocate its bookkeeping returns before it frees
        // a thread and is retried by the next one (plan 7.4, kernel workers). Its lists are
        // reserved before the thread list changes, and the list is filtered
        // in place, so the room admission reserved in it stays (DEV-68(2)).
        //
        // What a pass leaves waits for scheduler entries on every CPU, for a
        // reader's pin, or for memory, so idle CPUs keep their tick until a
        // later pass finds nothing left.
        let keep_ticks = || {
            #[cfg(target_arch = "aarch64")]
            tickless::hold();
        };
        let mut freed = alloc::vec::Vec::new();
        if freed.try_reserve(self.unpinned_free.len()).is_err() {
            keep_ticks();
            return freed;
        }
        self.collect_unlinked_threads(&mut freed);
        let terminated = self
            .threads
            .iter()
            .filter(|thread| thread.state == ThreadState::Terminated)
            .count();
        if self.retirement_grace.is_empty() && terminated == 0 {
            if !self.unpinned_free.is_empty() {
                keep_ticks();
            }
            return freed;
        }
        for queue in self.per_cpu_queues.iter_mut() {
            queue.retain(|&thread_id| self.threads.iter().any(|thread| thread.id() == thread_id));
        }

        let mut terminated_ids: alloc::vec::Vec<u64> = alloc::vec::Vec::new();
        let mut reclaimed_ids: alloc::vec::Vec<u64> = alloc::vec::Vec::new();
        let mut reclaimed_threads: alloc::vec::Vec<Box<Thread>> = alloc::vec::Vec::new();
        if terminated_ids.try_reserve_exact(terminated).is_err()
            || reclaimed_ids.try_reserve_exact(terminated).is_err()
            || reclaimed_threads.try_reserve_exact(terminated).is_err()
            || self.retirement_grace.try_reserve(terminated).is_err()
            || self.unpinned_free.try_reserve(terminated).is_err()
            || freed.try_reserve(terminated + self.unpinned_free.len()).is_err()
        {
            keep_ticks();
            return freed;
        }
        for thread in self.threads.iter().filter(|thread| thread.state == ThreadState::Terminated) {
            super::fallible::push_reserved(&mut terminated_ids, thread.id());
        }
        self.retirement_grace
            .retain(|grace| terminated_ids.contains(&grace.thread_id));
        for thread_id in terminated_ids.iter().copied() {
            if !self
                .retirement_grace
                .iter()
                .any(|grace| grace.thread_id == thread_id)
            {
                super::fallible::push_reserved(&mut self.retirement_grace, RetirementGrace {
                    thread_id,
                    after_epoch: retirement_grace_target(),
                });
            }
        }

        let idle_ids: [u64; MAX_CPUS] = core::array::from_fn(|cpu| self.cpu_state[cpu].idle_thread);
        let graces = &self.retirement_grace;
        let mut taken = 0usize;
        let released = self.threads.extract_if(.., |thread| {
            // All x86 scheduling passes release at most one retired stack.
            // Idle dispatch restarts instead of resuming its destructor, so
            // its non-preemptible release work must stay bounded; the scheduler
            // retains ownership and the same grace proof for every other row.
            #[cfg(target_arch = "x86_64")]
            if taken != 0 {
                return false;
            }
            if thread.state != ThreadState::Terminated || idle_ids.contains(&thread.id()) {
                return false;
            }

            let grace_elapsed = graces
                .iter()
                .find(|grace| grace.thread_id == thread.id())
                .map(|grace| retirement_grace_elapsed(&grace.after_epoch))
                .unwrap_or(false);
            if !grace_elapsed {
                return false;
            }
            if thread
                .kernel_stack_top
                .map(|top| crate::memory::kernel_stack::is_kernel_stack_slot_live(top.as_u64()))
                .unwrap_or(false)
            {
                return false;
            }
            taken += 1;
            true
        });
        for thread in released {
            super::fallible::push_reserved(&mut reclaimed_ids, thread.id());
            super::fallible::push_reserved(&mut reclaimed_threads, thread);
        }
        #[cfg(target_arch = "aarch64")]
        let indexed = self.drains_wake_inboxes;
        #[cfg(target_arch = "x86_64")]
        let indexed = rq::is_live(self);
        if indexed {
            #[cfg(target_arch = "aarch64")]
            for thread in &reclaimed_threads {
                wake_index::remove(thread);
            }
            #[cfg(target_arch = "x86_64")]
            for &tid in reclaimed_ids.iter() {
                rq::remove(tid);
            }
            self.unpinned_free.append(&mut reclaimed_threads);
            self.collect_unlinked_threads(&mut freed);
            #[cfg(target_arch = "x86_64")]
            TERMINATED_UNRECLAIMED.store(
                (terminated_ids.len() - reclaimed_ids.len() + self.unpinned_free.len()) as u64,
                Ordering::Release,
            );
        }
        self.retirement_grace
            .retain(|grace| !reclaimed_ids.contains(&grace.thread_id));
        for queue in self.per_cpu_queues.iter_mut() {
            queue.retain(|thread_id| !reclaimed_ids.contains(thread_id));
        }
        if !self.retirement_grace.is_empty() || !self.unpinned_free.is_empty() {
            keep_ticks();
        }
        freed.append(&mut reclaimed_threads);
        freed
    }

    /// Add a thread as the current running thread without scheduling.
    ///
    /// Used when manually starting the first userspace thread (init process).
    /// The thread is added to the scheduler's thread list and marked as current,
    /// but NOT added to the ready queue. This avoids the scheduler trying to
    /// reschedule when timer interrupts fire.
    #[allow(dead_code)]
    pub fn add_thread_as_current(&mut self, mut thread: Box<Thread>) {
        let thread_id = thread.id();
        let thread_name = thread.name.clone();
        // Mark thread as running
        thread.state = ThreadState::Running;
        thread.has_started = true;
        give_boot_wake(&mut thread);
        self.admit_thread(thread, AdmissionRoom::unreserved());
        let cpu = Self::current_cpu_id();
        #[cfg(target_arch = "x86_64")]
        if rq::is_live(self) {
            if let Some(thread) = self.threads.last_mut() {
                rq::insert(thread, cpu);
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            let old_val = self.cpu_state[cpu].current_thread.unwrap_or(0xDEAD);
            record_cpu_state_change(cpu, 16, old_val, thread_id);
        }
        self.cpu_state[cpu].current_thread = Some(thread_id);
        // CRITICAL: Only log on x86_64 to avoid deadlock on ARM64
        #[cfg(target_arch = "x86_64")]
        log_serial_println!(
            "Added thread {} '{}' as current (not in ready_queue)",
            thread_id,
            thread_name,
        );
        #[cfg(not(target_arch = "x86_64"))]
        let _ = (thread_id, thread_name);
    }

    /// Indexed lookup for wake application on ARM64. Isolated scheduler
    /// oracles still use their private list.
    fn wake_thread_mut(&mut self, tid: u64) -> Option<&mut Thread> {
        #[cfg(target_arch = "aarch64")]
        if self.drains_wake_inboxes {
            // SAFETY: the live scheduler lock protects the index and thread.
            // The pin oracle has an unpublished, private test thread.
            #[cfg(feature = "boot_tests")]
            if PIN_GUARD_ORACLE_PROBE_TID.load(Ordering::Relaxed) == tid {
                return self.get_thread_mut(tid);
            }
            return unsafe { wake_index::thread_mut(tid) };
        }
        self.get_thread_mut(tid)
    }

    fn wake_thread_ref(&self, tid: u64) -> Option<&Thread> {
        #[cfg(target_arch = "aarch64")]
        if self.drains_wake_inboxes {
            // SAFETY: the live scheduler lock protects the index and thread.
            #[cfg(feature = "boot_tests")]
            if PIN_GUARD_ORACLE_PROBE_TID.load(Ordering::Relaxed) == tid {
                return self.get_thread(tid);
            }
            return unsafe { wake_index::thread_ref(tid) };
        }
        self.get_thread(tid)
    }

    /// Get a mutable thread by ID
    pub fn get_thread_mut(&mut self, id: u64) -> Option<&mut Thread> {
        self.threads
            .iter_mut()
            .find(|t| t.id() == id)
            .map(|t| t.as_mut())
    }

    /// Get the current running thread
    #[allow(dead_code)]
    pub fn current_thread(&self) -> Option<&Thread> {
        self.cpu_state[Self::current_cpu_id()]
            .current_thread
            .and_then(|id| self.get_thread(id))
    }

    /// Get the current running thread mutably
    pub fn current_thread_mut(&mut self) -> Option<&mut Thread> {
        self.cpu_state[Self::current_cpu_id()]
            .current_thread
            .and_then(move |id| self.get_thread_mut(id))
    }

    /// Get the current thread ID
    #[allow(dead_code)]
    pub fn current_thread_id_inner(&self) -> Option<u64> {
        self.cpu_state[Self::current_cpu_id()].current_thread
    }

    /// Get the idle thread ID
    #[allow(dead_code)]
    pub fn idle_thread_id(&self) -> u64 {
        self.cpu_state[Self::current_cpu_id()].idle_thread
    }

    /// The CPU other than `cpu` that still owns `thread_id`, and how.
    ///
    /// Another CPU names a thread in `pending_next` from its selection to the
    /// commit of the switch to it, and in `current_thread` from that commit
    /// until the commit of its switch away. On ARM64 an exception-return switch
    /// that cannot stage its frame then names the thread in `previous_thread`
    /// until its next exception entry drains the deferred requeue: until then
    /// it is still on the thread's kernel stack, in the exception frame it
    /// returns through. The wake paths decline to queue a thread in that
    /// interval. A switch that stages its frame queues the thread at once and
    /// marks it in `switch_save` instead, until the return path has left the
    /// stack; selection skips a marked thread. A second CPU that ran the thread
    /// in any of the four would run it on the same kernel stack, from a context
    /// its first CPU has not finished with. Idle threads are named only by
    /// their own CPU.
    fn foreign_owner(&self, thread_id: u64, cpu: usize) -> Option<(usize, &'static str)> {
        #[cfg(target_arch = "aarch64")]
        let saving_on = crate::arch_impl::aarch64::switch_save::saving_cpu(thread_id);
        #[cfg(not(target_arch = "aarch64"))]
        let saving_on: Option<usize> = None;
        let owner = (0..MAX_CPUS).filter(|&other| other != cpu).find_map(|other| {
            let state = &self.cpu_state[other];
            if state.current_thread == Some(thread_id) {
                Some((other, "runs"))
            } else if state.pending_next == Some(thread_id) {
                Some((other, "is being switched in"))
            } else if state.previous_thread == Some(thread_id) {
                Some((other, "is being switched out"))
            } else if saving_on == Some(other) {
                Some((other, "is still being saved"))
            } else {
                None
            }
        })?;
        if self.cpu_state.iter().any(|state| state.idle_thread == thread_id) {
            return None;
        }
        Some(owner)
    }

    /// Stop the kernel before a thread is dispatched while another CPU still
    /// owns it (`foreign_owner`).
    ///
    /// Both scheduling paths call this for the thread they have selected,
    /// before marking it Running.
    fn assert_no_foreign_owner(&self, thread_id: u64, cpu: usize) {
        if let Some((other, how)) = self.foreign_owner(thread_id, cpu) {
            panic!(
                "scheduler: thread {} selected on CPU {} while it {} on CPU {}",
                thread_id, cpu, how, other
            );
        }
    }

    /// Mark the selected thread Running, stopping the kernel if it is
    /// Terminated.
    ///
    /// A Terminated thread is a teardown token or a dead thread. `set_running`
    /// would overwrite the Terminated state that the dispatch path checks, so a
    /// selected Terminated thread would be dispatched anyway (#1173).
    fn set_selected_running(thread: &mut Thread, cpu: usize) {
        if thread.state == ThreadState::Terminated {
            panic!(
                "scheduler: terminated thread {} selected on CPU {}",
                thread.id(),
                cpu
            );
        }
        // Until exec, the fork child keeps the helper's name with a _main
        // suffix. Only the regression build delays its first dispatch.
        #[cfg(feature = "force_cpu_accounting_delay")]
        if thread.run_start_ticks == 0
            && thread.name.rsplit('/').next() == Some("processes-exec_test_main")
        {
            let start = crate::time::tsc::read_tsc();
            let delay = crate::time::tsc::frequency_hz() * 80 / 1000;
            while crate::time::tsc::read_tsc().saturating_sub(start) < delay {
                core::hint::spin_loop();
            }
        }
        // Local dispatch can bypass the placement guard after a blocked wake.
        if let Some(pin) = thread.cpu_affinity.as_mut() {
            if pin.cpu == cpu {
                pin.relocating = false;
                #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
                super::window_pin::dispatched(thread.id(), cpu);
            }
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(wake) = &thread.wake {
            wake.cpu.store(cpu, Ordering::Release);
        }
        thread.set_running();
        thread.run_start_ticks = crate::time::get_cpu_ticks();
    }

    /// The scheduling rank of thread `tid` (`SchedPolicy::rank`).
    fn sched_rank(&self, tid: u64) -> u8 {
        self.get_thread(tid).map_or(0, |thread| thread.sched.rank())
    }

    /// Move the highest-ranked of the first `count` threads queued on `cpu`
    /// to the head of its queue, the first of them to arrive when several
    /// share that rank (#1320). A selection pass takes the head and puts a
    /// thread it declines behind the rest, so calling this before each try
    /// makes it try the queue's threads in rank order, each rank in arrival
    /// order. Does nothing until some thread has a policy that ranks it.
    fn promote_best_of(&mut self, cpu: usize, count: usize) {
        if !POLICIES_IN_USE.load(Ordering::Acquire) {
            return;
        }
        let mut best = 0;
        let mut best_rank = None;
        for (index, &tid) in self.per_cpu_queues[cpu].iter().take(count).enumerate() {
            let rank = self.sched_rank(tid);
            if best_rank.map_or(true, |best_rank| rank > best_rank) {
                best = index;
                best_rank = Some(rank);
            }
        }
        // In place: the threads ahead of it each move back one, in order.
        if best > 0 {
            self.per_cpu_queues[cpu].make_contiguous()[..=best].rotate_right(1);
        }
    }

    /// The highest rank of a thread queued on `cpu` that can run, other than
    /// `except`; 0 when there is none.
    fn best_queued_rank(&self, cpu: usize, except: Option<u64>) -> u8 {
        self.per_cpu_queues[cpu]
            .iter()
            .filter(|&&queued| Some(queued) != except)
            .filter_map(|&queued| self.get_thread(queued))
            .filter(|thread| thread.state != ThreadState::Terminated)
            .map(|thread| thread.sched.rank())
            .max()
            .unwrap_or(0)
    }

    /// Whether `tid`, chosen again on `cpu`, keeps the processor rather than
    /// handing it to another queued thread: a real-time thread ranked above
    /// the other threads queued there, or one that holds the head of its
    /// priority (`Thread::settle_outgoing`) and that no queued thread outranks. A
    /// SCHED_OTHER or SCHED_BATCH thread holds the head while its turn lasts.
    fn policy_keeps_cpu(&self, tid: u64, cpu: usize, holds_head: bool) -> bool {
        if !POLICIES_IN_USE.load(Ordering::Acquire) {
            return false;
        }
        let mine = self.sched_rank(tid);
        let default = SchedPolicy::DEFAULT.rank();
        if mine < default || (mine == default && !holds_head) {
            return false;
        }
        let other = self.best_queued_rank(cpu, Some(tid));
        mine > other || (holds_head && mine >= other)
    }

    /// The rivals of SCHED_OTHER or SCHED_BATCH thread `tid` queued on `cpu`
    /// (`nice_quantum::rivals`); no rivals for a thread of another policy.
    fn turn_rivals(&self, tid: u64, cpu: usize) -> Rivals {
        let Some(mine) = self.get_thread(tid).and_then(|thread| thread.turn_key()) else {
            return Rivals::None;
        };
        let queued = self.per_cpu_queues[cpu]
            .iter()
            .filter(|&&queued| queued != tid)
            .map(|&queued| self.get_thread(queued).and_then(|thread| thread.turn_key()));
        super::nice_quantum::rivals(mine, queued)
    }

    /// Outgoing thread `tid` is being switched out, still able to run when
    /// `runnable`: whether it goes back to the head of its priority
    /// (`Thread::settle_outgoing`). A yield is used up either way.
    /// Until some thread has a policy that ranks it, every thread goes
    /// behind the rest and nothing is looked up.
    fn settle_outgoing(&mut self, tid: u64, runnable: bool) -> bool {
        if !POLICIES_IN_USE.load(Ordering::Acquire) {
            return false;
        }
        let rivals = if runnable { self.turn_rivals(tid, Self::current_cpu_id()) } else { Rivals::None };
        let Some(thread) = self.get_thread_mut(tid) else {
            return false;
        };
        if runnable {
            let head = thread.settle_outgoing(crate::time::get_cpu_ticks(), rivals);
            if let Some(left) = thread.turn_left() {
                rearm_quantum(left);
            }
            head
        } else {
            thread.settle_blocked(crate::time::get_cpu_ticks());
            false
        }
    }

    /// A thread queued on another, busy CPU that ranks above `floor` and above
    /// every thread SCHED_OTHER runs at, taken to run on `current_cpu`
    /// (#1320): priority order holds across CPUs, not only within one queue.
    /// The highest such thread is tried; one that may not run here is put
    /// back where the steal path would put it, and None is returned.
    fn steal_higher_ranked(
        &mut self,
        current_cpu: usize,
        floor: u8,
        #[cfg(target_arch = "x86_64")] stack_waits: &mut u64,
    ) -> Option<u64> {
        let floor = floor.max(SchedPolicy::DEFAULT.rank());
        let mut best: Option<(u8, usize, usize)> = None;
        for cpu in 0..MAX_CPUS {
            // An idle CPU was sent a reschedule IPI for what is queued on it.
            if cpu == current_cpu || self.cpu_is_idle(cpu) {
                continue;
            }
            for (index, &queued) in self.per_cpu_queues[cpu].iter().enumerate() {
                let Some(thread) = self.get_thread(queued) else {
                    continue;
                };
                let rank = thread.sched.rank();
                let may_run_here = thread.state != ThreadState::Terminated
                    && thread.cpu_affinity.map_or(true, |pin| pin.cpu == current_cpu);
                if may_run_here
                    && rank > floor
                    && best.map_or(true, |(best_rank, _, _)| rank > best_rank)
                {
                    best = Some((rank, cpu, index));
                }
            }
        }
        let (_, steal_cpu, index) = best?;
        // To the head, so it is popped as every steal is; putting it back at
        // `index` restores the queue's order.
        self.per_cpu_queues[steal_cpu].make_contiguous()[..=index].rotate_right(1);
        let n = self.per_cpu_queues[steal_cpu].pop_front()?;
        #[cfg(target_arch = "x86_64")]
        if let Some(owner) = x86_stack_owner_elsewhere(n, current_cpu) {
            self.per_cpu_queues[steal_cpu].insert(index, n);
            *stack_waits |= 1 << owner;
            return None;
        }
        #[cfg(target_arch = "aarch64")]
        if crate::arch_impl::aarch64::switch_save::skip_selection(n) {
            self.per_cpu_queues[steal_cpu].insert(index, n);
            return None;
        }
        #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
        if retain_cpu_affine_test_thread(&mut self.per_cpu_queues[steal_cpu], n, current_cpu) {
            return None;
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(home) = self.percpu_stack_home_cpu(n, current_cpu) {
            PERCPU_STACK_SELECTION_ROUTED.fetch_add(1, Ordering::Relaxed);
            self.per_cpu_queues[home].push_back(n);
            return None;
        }
        if self.retain_pinned_worker_on_source_queue(steal_cpu, n) {
            return None;
        }
        if self.retain_cpu_affine_thread(n, current_cpu) {
            return None;
        }
        if self.get_thread(n).map_or(true, |thread| thread.state == ThreadState::Terminated) {
            self.per_cpu_queues[steal_cpu].insert(index, n);
            return None;
        }
        Some(n)
    }

    /// Schedule the next thread to run
    /// Returns (old_thread, new_thread) for context switching
    pub fn schedule(&mut self) -> Option<(&mut Thread, &Thread)> {
        let current_cpu = Self::current_cpu_id();
        self.cpu_state[current_cpu].last_schedule_ticks = crate::time::get_ticks();
        self.reclaim_unschedulable_cpu_queues();
        self.deliver_pinned_wakes_for_this_cpu();

        // No serial output here on either architecture: this runs under the
        // scheduler lock with interrupts masked, and a line takes the port
        // milliseconds to write while every other CPU waits for the lock.

        #[cfg(target_arch = "x86_64")]
        if rq::is_live(self) {
            self.apply_wake_inbox(current_cpu);
        }
        #[cfg(target_arch = "aarch64")]
        if self.drains_wake_inboxes {
            self.apply_arm_wake_inboxes(current_cpu);
        }
        self.observe_watched_exit_kicks();

        if crate::net::loopback_queue_has_work() {
            let pump_tid = crate::net::loopback_pump_tid();
            if pump_tid != 0 && self.unblock(pump_tid) == UnblockOutcome::Transitioned {
                crate::net::record_loopback_pump_rearm_from_sched();
            }
        }

        // Wake expired timers BEFORE reading the outgoing thread's disposition.
        //
        // #568 (second defect): this call used to sit AFTER the block below, and
        // the two together lost the wake outright. The block reads the outgoing
        // thread's state to decide whether to requeue it; a thread still marked
        // BlockedOnTimer is deliberately left off the ready queue. Only then did
        // wake_expired_timers() run -- and because this CPU has not yet selected
        // a successor, `cpu_state[cpu].current_thread` is still the outgoing
        // thread, so the pop took the "is_current_on_any_cpu" arm: it published
        // Ready, consumed the thread's only timer-heap entry, and deliberately
        // did NOT enqueue, on the documented assumption that either the running
        // thread would notice after its halt or DEFERRED_REQUEUE would catch it.
        // Neither holds here: the thread is being switched out in this very
        // call so it never runs to notice, and DEFERRED_REQUEUE together with
        // every requeue_thread_after_save() caller is aarch64-only. The thread
        // was left Ready, in no queue, with no heap entry -- stranded for good.
        //
        // sys_poll is the caller that made this deterministic: it re-arms a 1ms
        // slice, so its deadline has essentially always expired by the time
        // schedule() runs. nanosleep arms its full duration, so nothing pops in
        // this window and the enqueue happens cleanly later.
        //
        // Waking first removes the read-before-write inversion: the outgoing
        // thread is already Ready when the block below reads it, and the
        // existing enqueue there takes ownership. The wake path's SMP guard is
        // deliberately left exactly as it is -- this gives the wake an owner
        // rather than relaxing the rule that protects it.
        self.wake_expired_timers();

        // Whether the outgoing thread is a SCHED_FIFO thread that keeps the
        // processor against threads of its own priority.
        let mut outgoing_holds_head = false;
        // If current thread is still runnable, put it back in ready queue
        if let Some(current_id) = self.cpu_state[Self::current_cpu_id()].current_thread {
            if current_id != self.cpu_state[Self::current_cpu_id()].idle_thread {
                // Check the state and determine what to do
                let (is_terminated, is_blocked, published_ready) =
                    if let Some(current) = self.get_thread_mut(current_id) {
                        let was_terminated = current.state == ThreadState::Terminated;
                        // Check for any blocked state
                        // ThreadState::is_blocked() (#673 review, m4).
                        let was_blocked = current.state.is_blocked();

                        // Charge elapsed CPU ticks to the outgoing thread, but ONLY
                        // if it was actually running. Blocked threads already had
                        // their ticks charged at block time — charging again here
                        // would count blocked/sleeping time as CPU usage.
                        let published_ready = if !was_blocked && !was_terminated {
                            current.charge_cpu(crate::time::get_cpu_ticks());
                            current.set_ready();
                            WAKE_SITE_SCHEDULE.fetch_add(1, Ordering::Relaxed);
                            record_ready_site(current_id, READY_SITE_SCHEDULE);
                            true
                        } else {
                            // Reset run_start_ticks so the next dispatch doesn't
                            // charge stale time from the blocked period.
                            current.run_start_ticks = crate::time::get_cpu_ticks();
                            false
                        };

                        (was_terminated, was_blocked, published_ready)
                    } else {
                        (true, false, false)
                    };

                // Put non-terminated, non-blocked threads back in ready queue
                // CRITICAL: Check for duplicates! If unblock() already added this thread
                // (e.g., packet arrived during blocking recvfrom), don't add it again.
                // Duplicates cause schedule() to spin when same thread keeps getting selected.
                let in_queue = self.per_cpu_queues.iter().any(|q| q.contains(&current_id));
                let will_add = !is_terminated && !is_blocked && !in_queue;

                // A real-time thread switched out before it blocked, yielded
                // or (SCHED_RR) used up its quantum keeps its place at the
                // head of its priority; any other goes behind the threads of
                // its priority (#1320).
                outgoing_holds_head = self.settle_outgoing(current_id, published_ready);
                if will_add {
                    let cpu = Self::current_cpu_id();
                    // A thread pinned to another CPU (sched_setaffinity) is
                    // queued there instead, by the migration guard.
                    if !self.retain_cpu_affine_thread(current_id, cpu) {
                        if outgoing_holds_head {
                            self.per_cpu_queues[cpu].push_front(current_id);
                        } else {
                            self.per_cpu_queues[cpu].push_back(current_id);
                        }
                    }
                    if published_ready {
                        ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);
                    }
                } else if published_ready && in_queue {
                    ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        // Get next thread from ready queue (local first, then steal), skipping terminated.
        let current_cpu = Self::current_cpu_id();
        // x86_64: CPUs still on the stack of a thread this pass passed over.
        #[cfg(target_arch = "x86_64")]
        let mut stack_waits = 0u64;
        // A real-time thread queued on another CPU that ranks above every
        // thread queued here, the outgoing one included, runs here first
        // (#1320).
        let stolen = if POLICIES_IN_USE.load(Ordering::Acquire) {
            let floor = self.best_queued_rank(current_cpu, None);
            #[cfg(target_arch = "x86_64")]
            let stolen = self.steal_higher_ranked(current_cpu, floor, &mut stack_waits);
            #[cfg(not(target_arch = "x86_64"))]
            let stolen = self.steal_higher_ranked(current_cpu, floor);
            stolen
        } else {
            None
        };
        let mut next_thread_id = 'outer: loop {
            if let Some(n) = stolen {
                break 'outer n;
            }
            // Try local queue first
            let local_candidates = self.per_cpu_queues[current_cpu].len();
            for tried in 0..local_candidates {
                self.promote_best_of(current_cpu, local_candidates - tried);
                let Some(n) = self.per_cpu_queues[current_cpu].pop_front() else {
                    break;
                };
                #[cfg(target_arch = "x86_64")]
                if let Some(owner) = x86_stack_owner_elsewhere(n, current_cpu) {
                    self.per_cpu_queues[current_cpu].push_back(n);
                    stack_waits |= 1 << owner;
                    continue;
                }
                let (terminated, owner_pid) = self
                    .get_thread(n)
                    .map(|thread| (thread.state == ThreadState::Terminated, thread.owner_pid))
                    .unwrap_or((false, None));
                if terminated {
                    if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                        self.per_cpu_queues[current_cpu].push_back(n);
                    }
                    continue;
                }
                break 'outer n;
            }
            // Local queue empty — work-steal from other CPUs
            for steal_cpu in 0..MAX_CPUS {
                if steal_cpu == current_cpu {
                    continue;
                }
                let steal_candidates = self.per_cpu_queues[steal_cpu].len();
                for tried in 0..steal_candidates {
                    self.promote_best_of(steal_cpu, steal_candidates - tried);
                    let Some(n) = self.per_cpu_queues[steal_cpu].pop_front() else {
                        break;
                    };
                    #[cfg(target_arch = "x86_64")]
                    if let Some(owner) = x86_stack_owner_elsewhere(n, current_cpu) {
                        self.per_cpu_queues[steal_cpu].push_back(n);
                        stack_waits |= 1 << owner;
                        continue;
                    }
                    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
                    if retain_cpu_affine_test_thread(
                        &mut self.per_cpu_queues[steal_cpu],
                        n,
                        current_cpu,
                    ) {
                        continue;
                    }
                    #[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
                    if retain_ec0_fault_inject_on_cpu0(
                        &mut self.per_cpu_queues[steal_cpu],
                        n,
                        current_cpu,
                    ) {
                        break;
                    }
                    #[cfg(target_arch = "aarch64")]
                    if let Some(home) = self.percpu_stack_home_cpu(n, current_cpu) {
                        PERCPU_STACK_SELECTION_ROUTED.fetch_add(1, Ordering::Relaxed);
                        self.per_cpu_queues[home].push_back(n);
                        continue;
                    }
                    // Slice 3e: the steal is what moves a thread between CPUs
                    // here -- the pop above has already taken it off the peer's
                    // queue and this loop is about to run it on this one. The
                    // guard returns a per-CPU worker to the CPU its pin names
                    // before that can happen. It runs after the per-CPU stack
                    // re-route above because that route is a hardware fact
                    // about which CPU owns the stack under the thread's saved
                    // SP, and a software pin cannot overrule it.
                    if self.retain_pinned_worker_on_source_queue(steal_cpu, n) {
                        continue;
                    }
                    if self.retain_cpu_affine_thread(n, current_cpu) {
                        continue;
                    }
                    let (terminated, owner_pid) = self
                        .get_thread(n)
                        .map(|thread| (thread.state == ThreadState::Terminated, thread.owner_pid))
                        .unwrap_or((false, None));
                    if terminated {
                        if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                            self.per_cpu_queues[steal_cpu].push_back(n);
                        }
                        continue;
                    }
                    break 'outer n;
                }
            }
            break self.cpu_state[current_cpu].idle_thread;
        };
        #[cfg(target_arch = "x86_64")]
        wait_for_stacks_x86(core::mem::take(&mut stack_waits), current_cpu);

        // Important: Don't skip if it's the same thread when there are other threads waiting
        // This was causing the issue where yielding wouldn't switch to other ready threads.
        // An idle CPU whose search fell through to idle has already declined every
        // queued entry and takes no second pick (#1173).
        let any_queued = self.per_cpu_queues.iter().any(|q| !q.is_empty());
        if Some(next_thread_id) == self.cpu_state[current_cpu].current_thread
            && next_thread_id != self.cpu_state[current_cpu].idle_thread
            && any_queued
            && !self.policy_keeps_cpu(next_thread_id, current_cpu, outgoing_holds_head)
        {
            // Put current thread back in its CPU queue and get the next one:
            // at the head of its priority when it holds it (#1320).
            if outgoing_holds_head {
                self.per_cpu_queues[current_cpu].push_front(next_thread_id);
            } else {
                self.per_cpu_queues[current_cpu].push_back(next_thread_id);
            }
            // Pop from local queue first; fall back to any CPU. A Terminated
            // entry is declined here exactly as in the search above.
            next_thread_id = {
                let mut found = None;
                #[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
                let mut retained_injector = false;
                let local_candidates = self.per_cpu_queues[current_cpu].len();
                for tried in 0..local_candidates {
                    self.promote_best_of(current_cpu, local_candidates - tried);
                    let Some(n) = self.per_cpu_queues[current_cpu].pop_front() else {
                        break;
                    };
                    #[cfg(target_arch = "x86_64")]
                    if let Some(owner) = x86_stack_owner_elsewhere(n, current_cpu) {
                        self.per_cpu_queues[current_cpu].push_back(n);
                        stack_waits |= 1 << owner;
                        continue;
                    }
                    let (terminated, owner_pid) = self
                        .get_thread(n)
                        .map(|thread| (thread.state == ThreadState::Terminated, thread.owner_pid))
                        .unwrap_or((false, None));
                    if terminated {
                        if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                            self.per_cpu_queues[current_cpu].push_back(n);
                        }
                        continue;
                    }
                    found = Some(n);
                    break;
                }
                if found.is_none() {
                    for steal_cpu in 0..MAX_CPUS {
                        if steal_cpu == current_cpu {
                            continue;
                        }
                        // x86_64: the current thread can still run, so a thread
                        // queued on an idle CPU is left for that CPU, which was
                        // sent a reschedule IPI for it. Taking it here would
                        // preempt the running thread while that CPU stays idle
                        // (#1172).
                        #[cfg(target_arch = "x86_64")]
                        if self.cpu_is_idle(steal_cpu) {
                            continue;
                        }
                        let queued = self.per_cpu_queues[steal_cpu].len();
                        self.promote_best_of(steal_cpu, queued);
                        if let Some(n) = self.per_cpu_queues[steal_cpu].pop_front() {
                            #[cfg(target_arch = "x86_64")]
                            if let Some(owner) = x86_stack_owner_elsewhere(n, current_cpu) {
                                self.per_cpu_queues[steal_cpu].push_back(n);
                                stack_waits |= 1 << owner;
                                continue;
                            }
                            #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
                            if retain_cpu_affine_test_thread(
                                &mut self.per_cpu_queues[steal_cpu],
                                n,
                                current_cpu,
                            ) {
                                continue;
                            }
                            #[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
                            if retain_ec0_fault_inject_on_cpu0(
                                &mut self.per_cpu_queues[steal_cpu],
                                n,
                                current_cpu,
                            ) {
                                retained_injector = true;
                                continue;
                            }
                            #[cfg(target_arch = "aarch64")]
                            if let Some(home) = self.percpu_stack_home_cpu(n, current_cpu) {
                                PERCPU_STACK_SELECTION_ROUTED.fetch_add(1, Ordering::Relaxed);
                                self.per_cpu_queues[home].push_back(n);
                                continue;
                            }
                            // Slice 3e: the same-thread branch of the same
                            // steal, with the same disposition.
                            if self.retain_pinned_worker_on_source_queue(steal_cpu, n) {
                                continue;
                            }
                            if self.retain_cpu_affine_thread(n, current_cpu) {
                                continue;
                            }
                            let (terminated, owner_pid) = self
                                .get_thread(n)
                                .map(|thread| {
                                    (thread.state == ThreadState::Terminated, thread.owner_pid)
                                })
                                .unwrap_or((false, None));
                            if terminated {
                                if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                                    self.per_cpu_queues[steal_cpu].push_back(n);
                                }
                                continue;
                            }
                            found = Some(n);
                            break;
                        }
                    }
                }
                #[cfg(target_arch = "x86_64")]
                wait_for_stacks_x86(core::mem::take(&mut stack_waits), current_cpu);
                // x86_64: everything queued was declined, so the current thread
                // keeps this CPU. It was queued again above and published Ready
                // at the top; left queued while it runs, another CPU could
                // dispatch it a second time.
                #[cfg(target_arch = "x86_64")]
                if found.is_none() {
                    let current_id = next_thread_id;
                    if let Some(position) = self.per_cpu_queues[current_cpu]
                        .iter()
                        .position(|&id| id == current_id)
                    {
                        self.per_cpu_queues[current_cpu].remove(position);
                    }
                    if let Some(thread) = self.get_thread_mut(current_id) {
                        thread.set_running();
                    }
                    return None;
                }
                #[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
                if found.is_none() && retained_injector {
                    // The injector remains on its CPU 0 queue. If no later peer is
                    // stealable, remove the queued duplicate of the already-running
                    // current thread and keep running that thread on this CPU.
                    if let Some(position) = self.per_cpu_queues[current_cpu]
                        .iter()
                        .position(|&id| id == next_thread_id)
                    {
                        if let Some(current_id) = self.per_cpu_queues[current_cpu].remove(position)
                        {
                            found = Some(current_id);
                        }
                    }
                }
                found?
            };
        } else if Some(next_thread_id) == self.cpu_state[current_cpu].current_thread {
            // Current thread is the only runnable thread.
            // If it's NOT the idle thread, switch to idle to give it a chance.
            // This is important for kthreads that yield while waiting for the idle
            // thread (which runs tests/main logic) to set a flag.
            if next_thread_id != self.cpu_state[current_cpu].idle_thread {
                // x86_64 with another CPU online: a user thread with nothing
                // else to run keeps its CPU (#1172). Idle's housekeeping runs
                // on the other CPUs' idle threads. With one CPU online the
                // switch to idle below is kept: it is the only place that
                // housekeeping runs.
                #[cfg(target_arch = "x86_64")]
                if self.online_cpu_count() > 1
                    && self
                        .get_thread(next_thread_id)
                        .is_some_and(|t| t.privilege == super::thread::ThreadPrivilege::User)
                {
                    if let Some(t) = self.get_thread_mut(next_thread_id) {
                        t.set_running();
                    }
                    return None;
                }
                // On ARM64, don't switch userspace threads to idle. Idle runs in kernel
                // mode (EL1), and ARM64 only preempts when returning to userspace (from_el0=true).
                // If we switched a userspace thread to idle, idle would never be preempted
                // back to the userspace thread because timer fires with from_el0=false.
                #[cfg(target_arch = "aarch64")]
                {
                    let is_userspace = self
                        .get_thread(next_thread_id)
                        .map(|t| t.privilege == super::thread::ThreadPrivilege::User)
                        .unwrap_or(false);
                    if is_userspace {
                        // Userspace thread is alone - keep running it, don't switch to idle.
                        // Restore Running state (was set to Ready above).
                        if let Some(t) = self.get_thread_mut(next_thread_id) {
                            t.set_running();
                        }
                        // Remove from per-CPU queue (was pushed above).
                        for q in self.per_cpu_queues.iter_mut() {
                            if let Some(pos) = q.iter().position(|&id| id == next_thread_id) {
                                q.remove(pos);
                                break;
                            }
                        }
                        return None;
                    }
                }
                self.per_cpu_queues[current_cpu].push_back(next_thread_id);
                next_thread_id = self.cpu_state[current_cpu].idle_thread;
                // CRITICAL: Set NEED_RESCHED so the next timer interrupt will
                // switch back to the deferred thread. Without this, idle would
                // spin in HLT for an entire quantum (50ms) before rescheduling.
                #[cfg(target_arch = "x86_64")]
                crate::per_cpu::set_need_resched(true);
                #[cfg(target_arch = "aarch64")]
                crate::per_cpu_aarch64::set_need_resched(true);
            } else {
                // Idle is the only runnable thread - keep running it.
                // No context switch needed.
                // NOTE: Do NOT push idle to per_cpu_queues here! Idle came from
                // the fallback path, not from pop_front. The queues should remain
                // empty. Pushing idle here would accumulate idle entries.
                return None;
            }
        }

        self.assert_no_foreign_owner(next_thread_id, current_cpu);

        // If current is idle and we have a real next thread, allow switch even if idle
        let old_thread_id = self.cpu_state[current_cpu]
            .current_thread
            .unwrap_or(self.cpu_state[current_cpu].idle_thread);
        self.cpu_state[current_cpu].current_thread = Some(next_thread_id);
        #[cfg(target_arch = "aarch64")]
        super::lockup::current(current_cpu, next_thread_id);
        // x86_64: this CPU stays on the outgoing thread's kernel stack until its
        // `iretq`; no other CPU dispatches the thread before then.
        #[cfg(target_arch = "x86_64")]
        LEAVING_STACK[current_cpu].store(old_thread_id, Ordering::Release);

        super::usage::switched_out();
        // Track context switches for soft lockup detection
        CONTEXT_SWITCH_COUNT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);

        // Mark new thread as running
        if let Some(next) = self.get_thread_mut(next_thread_id) {
            Self::set_selected_running(next, current_cpu);
        }
        self.note_dispatch_for_wake_promotion(current_cpu, next_thread_id);

        // Get mutable reference to old thread and immutable to new
        // This is safe because we know they're different threads
        unsafe {
            let threads_ptr = self.threads.as_mut_ptr();
            let old_idx = self.threads.iter().position(|t| t.id() == old_thread_id)?;
            let new_idx = self.threads.iter().position(|t| t.id() == next_thread_id)?;

            let old_thread = &mut *(*threads_ptr.add(old_idx)).as_mut();
            let new_thread = &*(*threads_ptr.add(new_idx)).as_ref();

            Some((old_thread, new_thread))
        }
    }

    #[cfg(target_arch = "aarch64")]
    pub(crate) fn resolve_pending_next_locked(&mut self, cpu: usize) {
        let Some(tid) = self.cpu_state[cpu].pending_next else {
            return;
        };
        #[cfg(feature = "coreproof_component_h")]
        crate::proof_point!(PendingNextResolveEntry);
        crate::proof_cover!(PendingNext);

        // CORE-PROOF MUTATION LEG `coreproof_mut_pending_next` (#589, fixed by
        // PR #614): the incoming handoff is CONSUMED without being resolved.
        // The slot is cleared, nothing re-queues the thread, and no other
        // reachability source names it — the loseable handoff exactly. The
        // resolution below is compiled out wholesale rather than jumped over, so
        // the mutated build carries no unreachable tail and the unmutated build
        // carries no branch. Test profiles only.
        // Expected predicate: REDISPATCH_LIVENESS.
        #[cfg(feature = "coreproof_mut_pending_next")]
        {
            let _ = self.cpu_state[cpu].pending_next.take();
            let _ = tid;
        }

        #[cfg(not(feature = "coreproof_mut_pending_next"))]
        {
            if self.cpu_state.iter().any(|state| state.idle_thread == tid)
                || self
                    .cpu_state
                    .iter()
                    .any(|state| state.current_thread == Some(tid))
                || self.per_cpu_queues.iter().any(|queue| queue.contains(&tid))
                || self
                    .cpu_state
                    .iter()
                    .any(|state| state.previous_thread == Some(tid))
                || crate::arch_impl::aarch64::context_switch::deferred_requeue_contains(tid)
            {
                return;
            }

            let Some(state) = self.get_thread(tid).map(|thread| thread.state) else {
                return;
            };
            if !matches!(state, ThreadState::Running | ThreadState::Ready) {
                return;
            }

            let Some(thread) = self.get_thread_mut(tid) else {
                return;
            };
            thread.set_ready();
            let _ = self.cpu_state[cpu].pending_next.take();
            // Slice 3e: the handoff is completed onto the CPU the thread's pin
            // names when it carries one, and onto the handoff's own CPU
            // otherwise. The slot is already cleared above, so the guard sees
            // the thread in the shape its delivery predicate recognises.
            if !self.retain_cpu_affine_thread(tid, cpu) {
                self.per_cpu_queues[cpu].push_back(tid);
            }
            crate::per_cpu_aarch64::set_need_resched(true);
            self.send_resched_ipi_toward(cpu);
            #[cfg(feature = "boot_tests")]
            crate::task::strand_oracle::note_pending_next_resolved(tid);
        }
    }

    /// Stage the recoverable handoff state consumed by
    /// `resolve_pending_next_locked` and drive the real resolver.
    ///
    /// Normal scheduling commits `pending_next` before another scheduler entry,
    /// so merely calling `schedule_from_kernel` cannot exercise the recovery
    /// guard. The core-proof churn peer supplies a newly queued, CPU-affine
    /// kthread. Under this existing scheduler lock, the probe removes that
    /// thread from its queue, marks it selected, and makes `pending_next` its
    /// sole reachability source — the state the null-scheduler fallback leaves.
    /// The production resolver restores it to Ready and requeues it. The M4
    /// mutation consumes the slot and does neither, reproducing the loseable
    /// handoff rather than merely incrementing a counter near it.
    #[cfg(all(target_arch = "aarch64", feature = "coreproof"))]
    pub(crate) fn exercise_pending_next_coreproof_probe(&mut self, tid: u64) -> bool {
        let cpu = Self::current_cpu_id();
        if self.cpu_state[cpu].pending_next.is_some()
            || self
                .cpu_state
                .iter()
                .any(|state| state.current_thread == Some(tid))
            || self
                .cpu_state
                .iter()
                .any(|state| state.previous_thread == Some(tid))
            || crate::arch_impl::aarch64::context_switch::deferred_requeue_contains(tid)
            || !self
                .get_thread(tid)
                .is_some_and(|thread| thread.state == ThreadState::Ready)
        {
            return false;
        }

        let Some((queue_cpu, position)) =
            self.per_cpu_queues
                .iter()
                .enumerate()
                .find_map(|(queue_cpu, queue)| {
                    queue
                        .iter()
                        .position(|queued_tid| *queued_tid == tid)
                        .map(|position| (queue_cpu, position))
                })
        else {
            return false;
        };
        if self.per_cpu_queues[queue_cpu].remove(position) != Some(tid) {
            return false;
        }

        let Some(thread) = self.get_thread_mut(tid) else {
            return false;
        };
        thread.set_running();
        self.cpu_state[cpu].pending_next = Some(tid);
        self.resolve_pending_next_locked(cpu);
        true
    }

    /// Schedule the next thread, but do NOT add the old thread to the ready queue.
    ///
    /// This is used on ARM64 SMP to prevent a race condition where another CPU
    /// picks up the old thread from the ready queue before the current CPU has
    /// finished saving its context. The caller must call `requeue_thread_after_save()`
    /// after saving the old thread's context.
    ///
    /// Returns (old_thread_id, new_thread_id, should_requeue_old) where
    /// should_requeue_old indicates whether the old thread should be added to
    /// the ready queue after its context is saved.
    #[cfg(target_arch = "aarch64")]
    pub fn schedule_deferred_requeue(&mut self) -> Option<(u64, u64, bool)> {
        // Update per-CPU idle flag based on CURRENT state (before scheduling decision).
        // This ensures the flag is always accurate, even when this function returns None.
        // If we return Some(...), the flag is overwritten with the post-switch state later.
        let cpu = Self::current_cpu_id();
        // IRQs are masked and the installed thread stays live until handoff.
        if let Some(thread) = unsafe { super::thread::arm_current_thread_ptr().as_ref() } {
            thread.lockup_progress.record_schedule_entry();
        }
        // Consume the default profile's idle-inline selection marker. The live
        // profile instead reserves the victim for its dedicated driver.
        #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
        let idle_inline = IDLE_INLINE_SELECT[cpu].swap(false, Ordering::Relaxed);
        #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
        if idle_inline {
            super::strand_oracle::note_idle_inline_select();
        }
        #[cfg(all(feature = "boot_tests", not(feature = "strand_inject_live_outgoing")))]
        let injection_handoff = idle_inline;
        #[cfg(feature = "strand_inject_live_outgoing")]
        let injection_handoff = self.cpu_state[cpu]
            .current_thread
            .is_some_and(super::ret_zero_pc_oracle::is_strand_live_driver);
        #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
        let mut victim_withheld = false;
        self.cpu_state[cpu].last_schedule_ticks = crate::time::get_ticks();
        self.reclaim_unschedulable_cpu_queues();
        if self.drains_wake_inboxes {
            self.deliver_pinned_wakes_for_this_cpu();
        }
        self.resolve_pending_next_locked(cpu);

        let current_is_idle =
            self.cpu_state[cpu].current_thread == Some(self.cpu_state[cpu].idle_thread);
        set_cpu_idle(cpu, current_is_idle);
        let current_thread = self.cpu_state[cpu].current_thread.unwrap_or(0);
        let previous_thread = self.cpu_state[cpu].previous_thread.unwrap_or(0);
        trace_sched_diag(
            TRACE_SCHED_DIAG_ENTER,
            current_thread,
            current_thread,
            0,
            ((previous_thread as u32) << 16)
                | ((current_is_idle as u32) << 1)
                | self.ready_queue_length() as u32,
        );

        // The IRQ producer published to this CPU without taking SCHEDULER.
        if self.drains_wake_inboxes {
            self.apply_arm_wake_inboxes(cpu);
        }
        self.observe_watched_exit_kicks();

        // If current thread is still runnable, mark it as Ready but DON'T add to queue.
        //
        // Linux invariant: a task published as runnable must either already be
        // queued, still be current, or have an unloseable handoff marker.  The
        // AArch64 context-switch tail cannot enqueue the old thread until its
        // context is saved, so publish previous_thread before Ready for the
        // deferred case.  That keeps other CPUs from observing Ready without a
        // queue/deferred owner.
        let mut should_requeue_old = false;
        if let Some(current_id) = self.cpu_state[Self::current_cpu_id()].current_thread {
            if current_id != self.cpu_state[Self::current_cpu_id()].idle_thread {
                let (is_terminated, is_blocked, terminated_owner_pid) =
                    if let Some(current) = self.get_thread(current_id) {
                        let was_terminated = current.state == ThreadState::Terminated;
                        // ThreadState::is_blocked() (#673 review, m4).
                        let was_blocked = current.state.is_blocked();

                        (
                            was_terminated,
                            was_blocked,
                            was_terminated.then_some(current.owner_pid).flatten(),
                        )
                    } else {
                        (true, false, None)
                    };

                // This peer scheduling pass is declining to dispatch a thread
                // already quarantined by terminate_process_threads. Consume the
                // matching teardown kick without taking any additional lock.
                if let Some(owner_pid) = terminated_owner_pid {
                    observe_exit_kick(owner_pid);
                }

                let published_ready = !is_terminated && !is_blocked;
                let in_queue = self.per_cpu_queues.iter().any(|q| q.contains(&current_id));
                // Instead of adding to a queue, just record whether we SHOULD
                should_requeue_old = published_ready && !in_queue;
                if published_ready {
                    if should_requeue_old {
                        self.cpu_state[Self::current_cpu_id()].previous_thread = Some(current_id);
                    }
                    if let Some(current) = self.get_thread_mut(current_id) {
                        current.charge_cpu(crate::time::get_cpu_ticks());
                        current.set_ready();
                    }
                    WAKE_SITE_SCHEDULE.fetch_add(1, Ordering::Relaxed);
                    record_ready_site(current_id, READY_SITE_SCHEDULE);
                    if should_requeue_old {
                        ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
                    } else if in_queue {
                        ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
                    }
                }
                trace_sched_diag(
                    TRACE_SCHED_DIAG_CURRENT_READY,
                    current_id,
                    current_id,
                    0,
                    ((should_requeue_old as u32) << 31)
                        | ((in_queue as u32) << 30)
                        | self.ready_queue_length() as u32,
                );
                // NOTE: We intentionally do NOT push to any queue here.
                // The caller will do so after saving context via requeue_thread_after_save().
            }
        }

        // Check for expired timer-blocked threads and wake them
        self.wake_expired_timers();

        // Get next thread: local queue first, then work-steal, then idle.
        let current_cpu = Self::current_cpu_id();
        // The outgoing thread, which is requeued after its context is saved
        // when it can still run, goes back to the head of its priority or
        // behind the others (`settle_outgoing`). A real-time thread queued on
        // another CPU that ranks above it and above every thread queued here
        // runs here first; failing that, a real-time outgoing thread ranked
        // above every queued thread, or holding the head of its priority with
        // none ranked above, keeps this CPU (#1320): the selection is skipped
        // and the outgoing thread is kept below, as one with nothing else
        // runnable is.
        let outgoing = self.cpu_state[current_cpu]
            .current_thread
            .filter(|&id| id != self.cpu_state[current_cpu].idle_thread);
        let holds_head = outgoing.is_some_and(|id| self.settle_outgoing(id, should_requeue_old));
        let mut stolen = None;
        let mut keep_outgoing = false;
        if POLICIES_IN_USE.load(Ordering::Acquire) {
            let outgoing_rank = outgoing
                .filter(|_| should_requeue_old)
                .map_or(0, |id| self.sched_rank(id));
            let floor = self.best_queued_rank(current_cpu, None).max(outgoing_rank);
            stolen = self.steal_higher_ranked(current_cpu, floor);
            if let (None, Some(current_id), true) = (stolen, outgoing, should_requeue_old) {
                keep_outgoing = self.policy_keeps_cpu(current_id, current_cpu, holds_head);
            }
        }
        let mut next_thread_id = if let Some(n) = stolen {
            n
        } else if keep_outgoing {
            self.cpu_state[current_cpu].idle_thread
        } else {
            'sched_outer: loop {
            // Try local queue
            let local_candidates = self.per_cpu_queues[current_cpu].len();
            for tried in 0..local_candidates {
                self.promote_best_of(current_cpu, local_candidates - tried);
                let Some(n) = self.per_cpu_queues[current_cpu].pop_front() else {
                    break;
                };
                // Another CPU is still leaving this thread's kernel stack
                // (#1785): leave it queued for a later selection (ruling S8).
                if crate::arch_impl::aarch64::switch_save::skip_selection(n) {
                    self.per_cpu_queues[current_cpu].push_back(n);
                    continue;
                }
                let (terminated, owner_pid) = self
                    .get_thread(n)
                    .map(|thread| (thread.state == ThreadState::Terminated, thread.owner_pid))
                    .unwrap_or((false, None));
                if terminated {
                    if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                        self.per_cpu_queues[current_cpu].push_back(n);
                    }
                    continue;
                }
                #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
                if super::strand_oracle::withhold_victim(n, injection_handoff) {
                    self.per_cpu_queues[current_cpu].push_back(n);
                    victim_withheld = true;
                    continue;
                }
                break 'sched_outer n;
            }
            // Work-steal from other CPUs
            for steal_cpu in 0..MAX_CPUS {
                if steal_cpu == current_cpu {
                    continue;
                }
                // While this CPU's own thread can still run, a thread queued
                // on an idle CPU is left for that CPU, which has been sent a
                // reschedule IPI for it. Taking it here would preempt the
                // running thread while the CPU it was placed on stays idle.
                if should_requeue_old && self.cpu_is_idle(steal_cpu) {
                    continue;
                }
                let steal_candidates = self.per_cpu_queues[steal_cpu].len();
                for tried in 0..steal_candidates {
                    self.promote_best_of(steal_cpu, steal_candidates - tried);
                    let Some(n) = self.per_cpu_queues[steal_cpu].pop_front() else {
                        break;
                    };
                    if crate::arch_impl::aarch64::switch_save::skip_selection(n) {
                        self.per_cpu_queues[steal_cpu].push_back(n);
                        continue;
                    }
                    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
                    if retain_cpu_affine_test_thread(
                        &mut self.per_cpu_queues[steal_cpu],
                        n,
                        current_cpu,
                    ) {
                        continue;
                    }
                    #[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
                    if retain_ec0_fault_inject_on_cpu0(
                        &mut self.per_cpu_queues[steal_cpu],
                        n,
                        current_cpu,
                    ) {
                        break;
                    }
                    #[cfg(target_arch = "aarch64")]
                    if let Some(home) = self.percpu_stack_home_cpu(n, current_cpu) {
                        PERCPU_STACK_SELECTION_ROUTED.fetch_add(1, Ordering::Relaxed);
                        self.per_cpu_queues[home].push_back(n);
                        continue;
                    }
                    // Slice 3e: the steal is what moves a thread between CPUs
                    // here -- the pop above has already taken it off the peer's
                    // queue and this loop is about to run it on this one. The
                    // guard returns a per-CPU worker to the CPU its pin names
                    // before that can happen. It runs after the per-CPU stack
                    // re-route above because that route is a hardware fact
                    // about which CPU owns the stack under the thread's saved
                    // SP, and a software pin cannot overrule it.
                    if self.retain_pinned_worker_on_source_queue(steal_cpu, n) {
                        continue;
                    }
                    if self.retain_cpu_affine_thread(n, current_cpu) {
                        continue;
                    }
                    let (terminated, owner_pid) = self
                        .get_thread(n)
                        .map(|thread| (thread.state == ThreadState::Terminated, thread.owner_pid))
                        .unwrap_or((false, None));
                    if terminated {
                        if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                            self.per_cpu_queues[steal_cpu].push_back(n);
                        }
                        continue;
                    }
                    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
                    if super::strand_oracle::withhold_victim(n, injection_handoff) {
                        self.per_cpu_queues[steal_cpu].push_back(n);
                        victim_withheld = true;
                        continue;
                    }
                    break 'sched_outer n;
                }
            }
            break self.cpu_state[current_cpu].idle_thread;
            }
        };

        // An idle CPU that passed over the withheld victim here (its interrupt
        // return) leaves need_resched set, so its idle loop schedules inline
        // next and takes the victim there.
        #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
        if victim_withheld
            && current_is_idle
            && next_thread_id == self.cpu_state[current_cpu].idle_thread
        {
            set_need_resched();
        }

        // Nothing else is runnable. The outgoing thread is not on any queue --
        // it is requeued only after its context is saved -- so the search
        // above could not find it and fell through to idle. A user thread that
        // can still run keeps this CPU, exactly as the same-thread branch below
        // keeps a user thread that is alone. Switching it to idle instead would
        // leave it off the CPU until this CPU's next tick, with nothing else
        // running in its place (#1172). A thread pinned to another CPU
        // (sched_setaffinity) does not keep this one: it is switched out, and
        // the requeue after its context is saved queues it on its own CPU.
        if should_requeue_old
            && next_thread_id == self.cpu_state[current_cpu].idle_thread
            && self.cpu_state[current_cpu].current_thread.is_some_and(|tid| {
                self.get_thread(tid).is_some_and(|t| {
                    t.privilege == super::thread::ThreadPrivilege::User
                        && t.cpu_affinity.map_or(true, |pin| pin.cpu == current_cpu)
                })
            })
        {
            let current_id = self.cpu_state[current_cpu].current_thread.unwrap_or(0);
            if self.cpu_state[current_cpu].previous_thread == Some(current_id) {
                self.cpu_state[current_cpu].previous_thread = None;
            }
            if let Some(t) = self.get_thread_mut(current_id) {
                t.set_running();
                t.sched.head_on_requeue = false;
            }
            trace_sched_diag(
                TRACE_SCHED_DIAG_RETURN_NONE,
                current_id,
                current_id,
                current_id,
                self.ready_queue_length() as u32,
            );
            return None;
        }

        trace_sched_diag(
            TRACE_SCHED_DIAG_PICK,
            next_thread_id,
            self.cpu_state[current_cpu].current_thread.unwrap_or(0),
            next_thread_id,
            self.ready_queue_length() as u32,
        );

        // Handle same-thread cases.
        //
        // The second pick below is for a current thread that the search above
        // popped off a queue while other threads wait. Idle is never queued, so
        // an idle CPU whose search fell through to idle has already been offered
        // every queued entry and declined them all -- teardown tokens of threads
        // that are still running elsewhere among them -- and must not pick again
        // (#1173).
        let any_other_queued = self.per_cpu_queues.iter().any(|q| !q.is_empty());
        if Some(next_thread_id) == self.cpu_state[current_cpu].current_thread
            && next_thread_id != self.cpu_state[current_cpu].idle_thread
            && any_other_queued
            && !self.policy_keeps_cpu(
                next_thread_id,
                current_cpu,
                // A queued real-time thread popped here holds its head; a
                // SCHED_OTHER one's turn was not settled, so it does not.
                self.sched_rank(next_thread_id) > SchedPolicy::DEFAULT.rank(),
            )
        {
            // Current thread was popped but other threads are waiting.
            // DON'T push current back to queue yet — defer until after context save.
            // Just pop the next different thread.
            self.settle_outgoing(next_thread_id, true);
            should_requeue_old = true;
            // Try local queue first, then steal. A Terminated entry is declined
            // here exactly as in the search above.
            next_thread_id = {
                let mut found = None;
                let local_candidates = self.per_cpu_queues[current_cpu].len();
                for tried in 0..local_candidates {
                    self.promote_best_of(current_cpu, local_candidates - tried);
                    let Some(n) = self.per_cpu_queues[current_cpu].pop_front() else {
                        break;
                    };
                    if crate::arch_impl::aarch64::switch_save::skip_selection(n) {
                        self.per_cpu_queues[current_cpu].push_back(n);
                        continue;
                    }
                    let (terminated, owner_pid) = self
                        .get_thread(n)
                        .map(|thread| (thread.state == ThreadState::Terminated, thread.owner_pid))
                        .unwrap_or((false, None));
                    if terminated {
                        if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                            self.per_cpu_queues[current_cpu].push_back(n);
                        }
                        continue;
                    }
                    found = Some(n);
                    break;
                }
                if found.is_none() {
                    for steal_cpu in 0..MAX_CPUS {
                        if steal_cpu == current_cpu {
                            continue;
                        }
                        let queued = self.per_cpu_queues[steal_cpu].len();
                        self.promote_best_of(steal_cpu, queued);
                        if let Some(n) = self.per_cpu_queues[steal_cpu].pop_front() {
                            if crate::arch_impl::aarch64::switch_save::skip_selection(n) {
                                self.per_cpu_queues[steal_cpu].push_back(n);
                                continue;
                            }
                            #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
                            if retain_cpu_affine_test_thread(
                                &mut self.per_cpu_queues[steal_cpu],
                                n,
                                current_cpu,
                            ) {
                                continue;
                            }
                            #[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
                            if retain_ec0_fault_inject_on_cpu0(
                                &mut self.per_cpu_queues[steal_cpu],
                                n,
                                current_cpu,
                            ) {
                                continue;
                            }
                            #[cfg(target_arch = "aarch64")]
                            if let Some(home) = self.percpu_stack_home_cpu(n, current_cpu) {
                                PERCPU_STACK_SELECTION_ROUTED.fetch_add(1, Ordering::Relaxed);
                                self.per_cpu_queues[home].push_back(n);
                                continue;
                            }
                            // Slice 3e: the same-thread branch of the same
                            // steal, with the same disposition.
                            if self.retain_pinned_worker_on_source_queue(steal_cpu, n) {
                                continue;
                            }
                            if self.retain_cpu_affine_thread(n, current_cpu) {
                                continue;
                            }
                            let (terminated, owner_pid) = self
                                .get_thread(n)
                                .map(|thread| {
                                    (thread.state == ThreadState::Terminated, thread.owner_pid)
                                })
                                .unwrap_or((false, None));
                            if terminated {
                                if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                                    self.per_cpu_queues[steal_cpu].push_back(n);
                                }
                                continue;
                            }
                            found = Some(n);
                            break;
                        }
                    }
                }
                match found {
                    Some(id) => id,
                    None => {
                        // Everything queued was declined -- teardown tokens
                        // among them -- so the current thread keeps this CPU.
                        // It was published Ready above; it is still running.
                        let current_id = self.cpu_state[current_cpu]
                            .current_thread
                            .unwrap_or(self.cpu_state[current_cpu].idle_thread);
                        if self.cpu_state[current_cpu].previous_thread == Some(current_id) {
                            self.cpu_state[current_cpu].previous_thread = None;
                        }
                        if let Some(t) = self.get_thread_mut(current_id) {
                            t.set_running();
                        }
                        return None;
                    }
                }
            };
        } else if Some(next_thread_id) == self.cpu_state[current_cpu].current_thread {
            if next_thread_id != self.cpu_state[current_cpu].idle_thread {
                let is_userspace = self
                    .get_thread(next_thread_id)
                    .map(|t| t.privilege == super::thread::ThreadPrivilege::User)
                    .unwrap_or(false);
                if is_userspace {
                    // No switch needed. The current thread continues running on
                    // this CPU. Don't requeue — it's still "current" and will be
                    // handled next time schedule_deferred_requeue is called.
                    // Restore Running state and clear the deferred marker (both
                    // were set above before we knew this thread would continue).
                    if self.cpu_state[current_cpu].previous_thread == Some(next_thread_id) {
                        self.cpu_state[current_cpu].previous_thread = None;
                    }
                    if let Some(t) = self.get_thread_mut(next_thread_id) {
                        t.set_running();
                    }
                    trace_sched_diag(
                        TRACE_SCHED_DIAG_RETURN_NONE,
                        next_thread_id,
                        next_thread_id,
                        next_thread_id,
                        self.ready_queue_length() as u32,
                    );
                    return None;
                }
                // For non-userspace same-thread-alone: switch to idle.
                // The old thread (which was popped) must be requeued AFTER
                // context save — same deferred-requeue logic applies. Whether
                // the thread was in the queue from unblock() or from the
                // deferred push, either way we must save context first.
                should_requeue_old = true;
                next_thread_id = self.cpu_state[current_cpu].idle_thread;
                crate::per_cpu_aarch64::set_need_resched(true);
            } else {
                trace_sched_diag(
                    TRACE_SCHED_DIAG_RETURN_NONE,
                    next_thread_id,
                    next_thread_id,
                    next_thread_id,
                    self.ready_queue_length() as u32,
                );
                return None;
            }
        }

        let old_thread_id = self.cpu_state[current_cpu]
            .current_thread
            .unwrap_or(self.cpu_state[current_cpu].idle_thread);

        // CRITICAL SMP FIX: Do NOT update cpu_state[cpu].current_thread here!
        //
        // Previously we did:  self.cpu_state[cpu].current_thread = Some(next_thread_id);
        //
        // The problem: updating cpu_state removes the old thread from is_current_on_any_cpu().
        // If the old thread is Blocked (e.g., parked render thread or userspace thread blocked
        // in sys_read), unblock() on another CPU sees it's not "current" anywhere and adds it
        // to the ready queue. A third CPU then dispatches it with STALE context (we haven't
        // saved the context yet!). This causes ERET to address 0x0.
        //
        // The fix: defer the cpu_state update until AFTER context is saved. The caller must
        // call commit_cpu_state_after_save() to finalize the switch. While cpu_state still
        // shows the old thread as "current", unblock() will see is_current_on_any_cpu()=true
        // and skip the ready_queue addition (the CPU running the thread will handle it).

        self.assert_no_foreign_owner(next_thread_id, current_cpu);
        super::usage::switched_out();
        if let Some(next) = self.get_thread_mut(next_thread_id) {
            Self::set_selected_running(next, current_cpu);
        }
        self.note_dispatch_for_wake_promotion(current_cpu, next_thread_id);
        self.cpu_state[current_cpu].pending_next = Some(next_thread_id);
        #[cfg(feature = "coreproof_component_h")]
        crate::proof_point!(IncomingHandoffCommit);

        // Update per-CPU idle flag (lock-free, used by timer handler)
        let is_switching_to_idle = next_thread_id == self.cpu_state[current_cpu].idle_thread;
        set_cpu_idle(current_cpu, is_switching_to_idle);

        trace_sched_diag(
            TRACE_SCHED_DIAG_RETURN,
            next_thread_id,
            old_thread_id,
            next_thread_id,
            ((should_requeue_old as u32) << 31)
                | ((is_switching_to_idle as u32) << 30)
                | self.ready_queue_length() as u32,
        );
        #[cfg(feature = "coreproof_component_a")]
        crate::proof_point!(DeferredRequeueClaim);
        Some((old_thread_id, next_thread_id, should_requeue_old))
    }

    /// Finalize cpu_state after context save.
    ///
    /// This must be called after save_kernel_context_arm64 / save_userspace_context_arm64
    /// and BEFORE requeue_thread_after_save. It updates cpu_state[cpu].current_thread
    /// to the new thread, which allows unblock() on other CPUs to see the old thread
    /// as no longer "current" and add it to the ready queue.
    #[cfg(target_arch = "aarch64")]
    pub fn commit_cpu_state_after_save(&mut self, new_thread_id: u64) {
        let cpu = Self::current_cpu_id();
        let old = self.cpu_state[cpu].current_thread;
        if old != Some(new_thread_id) {
            // The switch has saved the outgoing context but has not yet
            // installed the next pointer. An idle-state fixup can also call
            // here, so check that this was the outgoing thread.
            if let Some(thread) = unsafe { super::thread::arm_current_thread_ptr().as_ref() } {
                if old == Some(thread.id()) && thread.state == ThreadState::BlockedOnIO {
                    thread.io_park_epoch.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        record_cpu_state_change(cpu, 1, old.unwrap_or(0xDEAD), new_thread_id);
        self.cpu_state[cpu].current_thread = Some(new_thread_id);
        if self.cpu_state[cpu].pending_next == Some(new_thread_id) {
            self.cpu_state[cpu].pending_next = None;
        }
    }

    /// Add a thread to the ready queue after its context has been saved.
    ///
    /// This completes the deferred requeue from `schedule_deferred_requeue()`.
    /// Must be called only after the thread's context has been fully saved
    /// to prevent other CPUs from dispatching it with stale state.
    #[cfg(target_arch = "aarch64")]
    pub fn requeue_thread_after_save(&mut self, thread_id: u64) {
        self.requeue_thread_after_save_onto(thread_id, true, Self::current_cpu_id());
    }

    /// The CPU that owns the per-CPU stack slot a ready thread's saved kernel
    /// SP stands in, when that is not this CPU.
    ///
    /// SELECTION-SIDE CUSTODY. The dispatch refuses a foreign resume stack and
    /// routes the thread to the owning CPU, but routing does not pin: the ready
    /// queues work-steal, so the declining CPU can take the same thread straight
    /// back off the owner's queue and refuse it again — a tight loop rather than
    /// a redirect, which is what the round-4 review recorded. Declining at
    /// SELECTION is what makes the thread genuinely stack-pinned.
    ///
    /// The rule is deliberately narrower than the dispatch's: this only declines
    /// to STEAL: a thread that reaches a CPU's own queue by any other route
    /// still meets the dispatch adjudication, is recorded there and is routed
    /// home from there. Selection does not manufacture the foreign resume; it
    /// also does not hide one that arrives another way.
    ///
    /// `None` for every ordinary thread: a heap-backed kernel stack names no
    /// slot, and that is decided in two comparisons before anything else is
    /// read. Idle threads are exempt by identity — each legitimately stands on
    /// its own CPU's slot — and the check runs only in the rare case where an
    /// address did name a slot.
    ///
    /// The reroute this answers happens at the caller's own `push_back`, which
    /// returns before `retain_cpu_affine_thread` is reached -- so a pinned
    /// thread whose saved SP names a slot its pin does not is a disagreement
    /// this function is the last reader of. It overrules the pin, because the
    /// stack slot is the hardware fact, and it counts the disagreement into the
    /// same gate-failing `PINNED_STACK_HOME_CONFLICT` the guard's own arm 7
    /// counts into, so the reroute is not the one arm where the two can
    /// disagree in silence.
    /// claim-lint:ok: 4 of 4 call sites of this function are the reroute in
    /// `schedule` and `schedule_deferred_requeue`, counted by grep over
    /// kernel/src in this round
    #[cfg(target_arch = "aarch64")]
    fn percpu_stack_home_cpu(&self, thread_id: u64, current_cpu: usize) -> Option<usize> {
        let thread = self.get_thread(thread_id)?;
        let saved_sp = thread.context.sp;
        let affinity = thread.cpu_affinity;
        let slot = crate::arch_impl::aarch64::constants::percpu_stack_slot_of(saved_sp)?;
        if slot == current_cpu {
            return None;
        }
        if (0..MAX_CPUS).any(|cpu| self.cpu_state[cpu].idle_thread == thread_id) {
            return None;
        }
        if affinity.is_some_and(|pin| pin.per_cpu_worker && pin.cpu != slot) {
            PINNED_STACK_HOME_CONFLICT.fetch_add(1, Ordering::Relaxed);
        }
        Some(slot)
    }

    /// Requeue a thread onto the CPU that owns the resources it must resume on,
    /// rather than onto the CPU that is declining it.
    ///
    /// The aarch64 dispatch path uses this when a thread's saved kernel SP
    /// stands in another CPU's per-CPU stack slot: that stack belongs to one
    /// CPU, so the thread is runnable on exactly one CPU, and putting it back on
    /// the declining CPU's own queue would hand it straight back (work-stealing
    /// would hand it to a third). Every admission check in
    /// `requeue_thread_after_save` still applies — only the destination queue
    /// differs.
    #[cfg(target_arch = "aarch64")]
    pub fn requeue_thread_on_cpu(&mut self, thread_id: u64, cpu: usize) {
        if cpu >= MAX_CPUS {
            return;
        }
        self.requeue_thread_after_save_onto(thread_id, true, cpu);
    }

    /// Whether `requeue_switched_out` can queue `thread_id` here without a
    /// reschedule IPI. Not for a per-CPU worker pinned to another CPU: the pin
    /// guard places it on its home CPU's queue and sends that CPU an IPI, so
    /// its switch keeps the deferred requeue instead.
    #[cfg(target_arch = "aarch64")]
    pub fn requeues_without_ipi(&self, thread_id: u64) -> bool {
        let cpu = Self::current_cpu_id();
        !self
            .get_thread(thread_id)
            .and_then(|thread| thread.cpu_affinity)
            .is_some_and(|pin| pin.per_cpu_worker && pin.cpu != cpu)
    }

    /// Queue the thread an exception-return switch on this CPU is leaving, on
    /// this CPU's queue, with no reschedule IPI (#1785, ruling S7): the
    /// exception-return path touches no device. Another CPU finds the thread
    /// at its next tick or scheduling point, once the thread's save mark is
    /// clear. The caller has checked `requeues_without_ipi`.
    #[cfg(target_arch = "aarch64")]
    pub fn requeue_switched_out(&mut self, thread_id: u64) {
        self.requeue_thread_after_save_onto(thread_id, false, Self::current_cpu_id());
    }

    /// The requeue after context save. With `wake_idle`, a thread it puts on
    /// a queue is announced to the idle CPUs by a reschedule IPI.
    #[cfg(target_arch = "aarch64")]
    fn requeue_thread_after_save_onto(
        &mut self,
        thread_id: u64,
        wake_idle: bool,
        target_cpu: usize,
    ) {
        // Don't requeue idle threads (they are never in the ready queue)
        if (0..MAX_CPUS).any(|cpu| self.cpu_state[cpu].idle_thread == thread_id) {
            return;
        }
        let cpu = Self::current_cpu_id();
        let same_cpu_marker_present =
            cpu < MAX_CPUS && self.cpu_state[cpu].previous_thread == Some(thread_id);
        if same_cpu_marker_present {
            self.cpu_state[cpu].previous_thread = None;
        }
        // CRITICAL: Don't requeue threads that are currently running on any CPU.
        // Race condition: wake_expired_timers (or unblock) can wake a thread and
        // dispatch it on another CPU while this CPU's DEFERRED_REQUEUE still holds
        // the thread's ID. Without this check, the deferred requeue would add the
        // thread to the ready queue AGAIN, causing it to be dispatched on a second
        // CPU simultaneously — sharing the same kernel stack and Thread context,
        // leading to register/stack corruption (DATA_ABORT, INSTRUCTION_ABORT, etc.).
        if (0..MAX_CPUS).any(|cpu| self.cpu_state[cpu].current_thread == Some(thread_id)) {
            return;
        }
        // Don't requeue threads still pending deferred requeue on another CPU.
        // This is a defense-in-depth check — the primary protection is in
        // the wakeup paths (unblock, wake_expired_timers, etc.).
        if self.is_in_deferred_requeue(thread_id) {
            return;
        }
        // Safety checks: only requeue if the thread is runnable and not already queued.
        // Also handle the deferred-window race: if unblock_for_io() fired while the thread
        // was in the deferred slot (set Ready but couldn't enqueue), enqueue it now.
        let publish_running = if let Some(thread) = self.get_thread(thread_id) {
            match thread.state {
                ThreadState::Ready => false,
                ThreadState::Running => {
                    // A pending_next entry is a live ownership record: its CPU
                    // will commit this thread or roll it back at its next scheduler entry.
                    if self
                        .cpu_state
                        .iter()
                        .any(|state| state.pending_next == Some(thread_id))
                    {
                        return;
                    }
                    true
                }
                _ => return, // Thread state changed (terminated/blocked) - don't requeue
            }
        } else {
            return;
        };
        let in_any_queue = self.per_cpu_queues.iter().any(|q| q.contains(&thread_id));
        if !in_any_queue {
            if publish_running {
                if let Some(thread) = self.get_thread_mut(thread_id) {
                    thread.set_ready();
                }
            }
            // Slice 3e: the destination is an explicit parameter here, and
            // `requeue_thread_on_cpu` passes the CPU that owns the stack under
            // the thread's saved SP. The guard consults the pin and yields to
            // that stack home when the two disagree, so this call cannot
            // reintroduce the two-CPUs-on-one-stack shape.
            // As decided when it was switched out (`settle_outgoing`): back
            // to the head of its priority, or behind the others (#1320).
            let holds_head = POLICIES_IN_USE.load(Ordering::Acquire)
                && self
                    .get_thread_mut(thread_id)
                    .is_some_and(|thread| core::mem::take(&mut thread.sched.head_on_requeue));
            if !self.retain_cpu_affine_thread(thread_id, target_cpu) {
                // The context switch may not allocate (ruling S12): the
                // queue's storage was reserved when the thread was admitted
                // (`admit_thread`), and this fails if the push would grow it.
                let queue = &self.per_cpu_queues[target_cpu];
                assert!(
                    queue.len() < queue.capacity(),
                    "requeue would grow a ready queue past its admission reservation"
                );
                if holds_head {
                    self.per_cpu_queues[target_cpu].push_front(thread_id);
                } else {
                    self.per_cpu_queues[target_cpu].push_back(thread_id);
                }
            }
            ENQUEUE_DEFERRED_DRAINED_OK.fetch_add(1, Ordering::Relaxed);
            if wake_idle {
                // Send IPI to wake an idle CPU to pick up the requeued thread
                self.send_resched_ipi_toward(target_cpu);
            }
        } else {
            ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Block the current thread.
    ///
    /// This is the generic member of the `block_current*` family: it is the only
    /// place in the kernel that publishes the plain `Blocked` state, so P9's
    /// no-new-block interlock has one site to install here rather than one per
    /// caller.
    ///
    /// The primitive owns the ready-queue departure: the publication and the
    /// departure happen in one scheduler-lock acquisition, so no window exists
    /// in which a `Blocked` thread is still dispatchable. That window mattered
    /// because the dispatch loop admits every candidate it pops except a
    /// `Terminated` one — a queued `Blocked` thread would be dispatched exactly
    /// like a `Ready` one, with no refusal anywhere on the path. Callers must
    /// not open-code the departure; the caller rule in
    /// `tests/teardown_structure.rs` fires when one does.
    ///
    /// `blocked_in_syscall` is deliberately not written here: it records which
    /// kind of context is saved in `thread.context`, not blocked-ness. A caller
    /// blocking inside a syscall uses `block_current_in_syscall()`, which
    /// publishes that fact in the same critical section instead of leaving it to
    /// a follow-up write at the call site.
    pub fn block_current(&mut self) {
        self.block_current_inner(false);
    }

    /// Block the current thread from inside a syscall.
    ///
    /// The syscall-context variant of `block_current()`: same publication and
    /// same departure, plus `blocked_in_syscall`, so the context-switch path
    /// saves and restores the kernel-side syscall context rather than stale
    /// userspace context. Every syscall-path caller of the generic primitive
    /// uses this variant, which is why none of them writes the flag itself.
    pub fn block_current_in_syscall(&mut self) {
        self.block_current_inner(true);
    }

    /// The generic block: charge, publish, depart — in that order, under the
    /// one scheduler-lock acquisition the caller already holds.
    fn block_current_inner(&mut self, in_syscall: bool) {
        #[cfg(feature = "coreproof_component_a")]
        crate::proof_point!(BlockEntry);
        let Some(current_id) = self.cpu_state[Self::current_cpu_id()].current_thread else {
            return;
        };
        if let Some(current) = self.get_thread_mut(current_id) {
            #[cfg(target_arch = "aarch64")]
            if let Some(wake) = &current.wake {
                wake.cpu.store(Self::current_cpu_id(), Ordering::Release);
            }
            // A terminated thread, or one a SIGKILL is pending for, does not
            // sleep here: `Thread::refuses_block`. Its wait goes on to its
            // signal check.
            if current.refuses_block() {
                return;
            }
            // Charge elapsed CPU ticks before blocking
            current.charge_cpu(crate::time::get_cpu_ticks());

            current.block_timer_cpu();
            current.state = ThreadState::Blocked;
            #[cfg(target_arch = "aarch64")]
            current.publish_wait(super::lockup::site_pc(), 0);
            #[cfg(feature = "coreproof_component_a")]
            crate::proof_point!(BlockAfterStateStore);
            if in_syscall {
                current.blocked_in_syscall = true;
            }
        }

        // The departure the family's other members already perform. The current
        // thread is not expected to name a ready queue at all, so this is the
        // same defence in depth they document — but it is now unconditional for
        // the generic block too, rather than a post-condition each caller had to
        // remember.
        #[cfg(feature = "coreproof_component_a")]
        crate::proof_point!(BlockBeforeDeparture);
        crate::proof_cover!(BlockDeparture);
        // CORE-PROOF MUTATION LEG `coreproof_mut_block_departure` (#647, scoped
        // closed by PR #648): the departure is skipped, so a thread that has
        // published `Blocked` still names a ready queue and is dispatchable —
        // blocked-yet-dispatchable, which is the defect verbatim. Test profiles
        // only. Expected predicate: BLOCKED_NOT_IN_READYQ.
        #[cfg(not(feature = "coreproof_mut_block_departure"))]
        for q in self.per_cpu_queues.iter_mut() {
            q.retain(|&id| id != current_id);
        }
        #[cfg(feature = "coreproof_component_a")]
        crate::proof_point!(BlockAfterDeparture);
    }

    /// Boot-test probe for the departure post-condition of the generic block.
    ///
    /// The departure is not observable on a healthy boot: under ordinary
    /// scheduling the current thread names no ready queue, so deleting the
    /// departure from the primitive changes nothing a running kernel would
    /// notice. This probe manufactures the one state that makes it observable —
    /// the current thread present in its own CPU's ready queue while it
    /// publishes `Blocked`, i.e. blocked-yet-dispatchable — and proves the
    /// primitive removed it, for both the plain and the syscall variant.
    ///
    /// Everything runs inside the single scheduler-lock acquisition the caller
    /// holds with interrupts masked, and the thread's pre-probe state and queue
    /// membership are restored before that lock is released, so no other CPU can
    /// observe the planted entry. The only residue is the CPU-tick charge the
    /// primitive performs, which is idempotent across back-to-back calls.
    #[cfg(feature = "boot_tests")]
    pub fn block_current_departure_gate(&mut self) -> Result<(), &'static str> {
        let cpu = Self::current_cpu_id();
        let Some(tid) = self.cpu_state[cpu].current_thread else {
            return Err("departure gate ran with no current thread");
        };
        let Some(thread) = self.get_thread(tid) else {
            return Err("departure gate found no row for the current thread");
        };
        let restore_state = thread.state;
        let restore_in_syscall = thread.blocked_in_syscall;
        if self.per_cpu_queues.iter().any(|q| q.contains(&tid)) {
            return Err("departure gate started with the current thread already queued");
        }

        // Leg 1: the plain primitive departs the planted entry, publishes
        // Blocked, and leaves the syscall-context fact alone.
        self.per_cpu_queues[cpu].push_back(tid);
        self.block_current();
        let mut outcome = if self.per_cpu_queues.iter().any(|q| q.contains(&tid)) {
            Err("block_current left the blocked thread dispatchable")
        } else if self.get_thread(tid).map(|thread| thread.state) != Some(ThreadState::Blocked) {
            Err("block_current did not publish Blocked")
        } else if self.get_thread(tid).map(|thread| thread.blocked_in_syscall)
            != Some(restore_in_syscall)
        {
            Err("block_current wrote blocked_in_syscall")
        } else {
            Ok(())
        };

        // Leg 2: the syscall variant departs the planted entry too, and adds the
        // syscall-context fact its callers no longer write themselves.
        if outcome.is_ok() {
            self.per_cpu_queues[cpu].push_back(tid);
            self.block_current_in_syscall();
            outcome = if self.per_cpu_queues.iter().any(|q| q.contains(&tid)) {
                Err("block_current_in_syscall left the blocked thread dispatchable")
            } else if self.get_thread(tid).map(|thread| thread.blocked_in_syscall) != Some(true) {
                Err("block_current_in_syscall did not publish the syscall context")
            } else {
                Ok(())
            };
        }

        // Restore exactly, before the lock is released.
        self.per_cpu_queues[cpu].retain(|&id| id != tid);
        if let Some(thread) = self.get_thread_mut(tid) {
            #[cfg(target_arch = "aarch64")]
            thread.wait_site.clear();
            thread.state = restore_state;
            thread.blocked_in_syscall = restore_in_syscall;
        }
        outcome
    }

    /// Unblock a thread by ID.
    ///
    /// This generic wake path only transitions `Blocked`, `BlockedOnSignal`,
    /// `BlockedOnTimer`, and `BlockedOnIO`. Other blocked states have dedicated
    /// wake paths and are reported as `UnblockOutcome::NotFound` here.
    ///
    /// A wake whose placement is refused -- a per-CPU worker whose home CPU is
    /// not dispatching -- is still `Transitioned`, and the wake-site counters
    /// that fired above it are still accurate. The thread was transitioned: it
    /// is `Ready`, its wake is held for its home CPU, and that CPU's next
    /// scheduler entry queues it. Reporting `NotFound` there would tell the
    /// caller no wake happened while the thread sat woken.
    pub fn unblock(&mut self, thread_id: u64) -> UnblockOutcome {
        #[cfg(feature = "coreproof_component_a")]
        crate::proof_point!(UnblockEntry);
        // Increment the call counter for testing (tracks that unblock was called)
        UNBLOCK_CALL_COUNT.fetch_add(1, Ordering::SeqCst);

        let mut outcome = UnblockOutcome::NotFound;
        if let Some(thread) = self.wake_thread_mut(thread_id) {
            if thread.state == ThreadState::Blocked
                || thread.state == ThreadState::BlockedOnSignal
                || thread.state == ThreadState::BlockedOnTimer
                || thread.state == ThreadState::BlockedOnIO
            {
                thread.set_ready();
                #[cfg(feature = "coreproof_component_a")]
                crate::proof_point!(UnblockAfterSetReady);
                outcome = UnblockOutcome::Transitioned;
                WAKE_SITE_UNBLOCK.fetch_add(1, Ordering::Relaxed);
                record_ready_site(thread_id, READY_SITE_UNBLOCK);
                // blocked_in_syscall does not record blocked-ness (ThreadState does); it
                // records which kind of context is saved in thread.context. Only code
                // running on the thread itself may clear it. This keeps unblock()
                // consistent with unblock_for_signal() and the BlockedOnIO arm of
                // wake_io_thread_locked(), which already refuse to clear it.

                // SMP safety: Don't add to ready_queue if thread is currently
                // running on any CPU. If a thread is blocked in a syscall's WFI
                // loop (e.g., sys_read waiting for keyboard input), it's still
                // the "current thread" on that CPU. Adding it to the ready_queue
                // would allow another CPU to schedule it simultaneously, causing
                // double-scheduling: two CPUs executing the same thread with the
                // same stack, leading to context corruption and crashes (ELR=0x0).
                // The CPU running the thread will detect the state change (Blocked
                // → Ready) when its WFI loop checks the thread state after waking.
                let current_cpu = (0..MAX_CPUS)
                    .find(|&cpu| self.cpu_state[cpu].current_thread == Some(thread_id));
                let is_current_on_any_cpu = current_cpu.is_some();

                // SMP safety: Don't add to ready_queue if thread was just
                // context-switched out and the old CPU's ERET hasn't completed.
                // State was already set to Ready above; the deferred requeue
                // will add it to ready_queue when the kernel stack is free.
                #[cfg(target_arch = "aarch64")]
                let is_in_deferred = self.is_in_deferred_requeue(thread_id);
                #[cfg(not(target_arch = "aarch64"))]
                let is_in_deferred = false;

                let already_queued = self.per_cpu_queues.iter().any(|q| q.contains(&thread_id));
                if !is_current_on_any_cpu
                    && !is_in_deferred
                    && thread_id != self.cpu_state[Self::current_cpu_id()].idle_thread
                    && !already_queued
                {
                    if let Some(target) = self.find_target_cpu_for_wakeup(thread_id) {
                        #[cfg(feature = "coreproof_component_a")]
                        crate::proof_point!(UnblockBeforeEnqueue);
                        self.per_cpu_queues[target].push_back(thread_id);
                        #[cfg(feature = "coreproof_component_a")]
                        crate::proof_point!(UnblockAfterEnqueue);
                        ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);

                        // Send IPI to wake an idle CPU so it can pick up the unblocked thread
                        self.announce_queued(target);
                    } else {
                        self.hold_pinned_wake_for_home(thread_id);
                    }
                } else if is_current_on_any_cpu || is_in_deferred {
                    ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
                    #[cfg(target_arch = "aarch64")]
                    if let Some(target) = current_cpu {
                        self.trace_wake_current(thread_id, target);
                        self.send_resched_ipi_to_cpu(target);
                    }
                    #[cfg(target_arch = "x86_64")]
                    if let Some(target) = current_cpu {
                        self.wake_cpu_for_current_thread(target);
                    }
                } else if already_queued {
                    ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
                }
            } else if thread.state == ThreadState::Ready || thread.state == ThreadState::Running {
                outcome = UnblockOutcome::AlreadyRunnable;
            }
        }

        outcome
    }

    #[cfg(target_arch = "aarch64")]
    fn trace_wake_current(&self, thread_id: u64, target_cpu: usize) {
        crate::tracing::record_event(
            crate::tracing::TraceEventType::SCHED_WAKE_CURRENT,
            0,
            (((target_cpu as u32) & 0xFFFF) << 16) | ((thread_id as u32) & 0xFFFF),
        );
    }

    /// Announce a thread just queued on `target` (under this lock) with one
    /// reschedule SGI: to `target` when it is idle, and otherwise to one other
    /// idle CPU, whose empty queue makes its pass take the thread from a busy
    /// `target`. A busy CPU is not interrupted here, as the all-idle broadcast
    /// this replaces did not interrupt one.
    ///
    /// The broadcast woke each idle CPU for each queued thread, so that a
    /// burst of spawns would not pile onto one CPU while `cpu_state` lagged.
    /// Placement now counts each CPU's queue as well as its running thread
    /// (`cpu_load`), so the next thread of a burst goes to the next idle CPU,
    /// and that CPU gets its own SGI. `cpu_is_idle` also counts a CPU that is
    /// switching to idle, since it is about to wait for an interrupt.
    #[cfg(target_arch = "aarch64")]
    fn send_resched_ipi_toward(&self, target: usize) {
        let current_cpu = Self::current_cpu_id();
        let online = self.online_cpu_count().min(MAX_CPUS);
        let cpu = if target < online && self.cpu_is_idle(target) {
            Some(target)
        } else {
            (0..online).find(|&cpu| cpu != target && cpu != current_cpu && self.cpu_is_idle(cpu))
        };
        if let Some(cpu) = cpu.filter(|&cpu| cpu != current_cpu) {
            send_sgi_outside_scheduler_lock(crate::arch_impl::aarch64::constants::SGI_RESCHEDULE, cpu);
        }
    }

    /// Send a reschedule IPI to the CPU that received a newly runnable task.
    #[cfg(target_arch = "aarch64")]
    fn send_resched_ipi_to_cpu(&self, target_cpu: usize) {
        use crate::arch_impl::aarch64::smp;

        if target_cpu == Self::current_cpu_id() {
            return;
        }
        if target_cpu >= MAX_CPUS || target_cpu >= smp::cpus_online() as usize {
            return;
        }

        crate::tracing::record_event(
            crate::tracing::TraceEventType::SCHED_RESCHED_IPI_SEND,
            0,
            (((target_cpu as u32) & 0xFFFF) << 16) | ((Self::current_cpu_id() as u32) & 0xFFFF),
        );

        send_sgi_outside_scheduler_lock(
            crate::arch_impl::aarch64::constants::SGI_RESCHEDULE,
            target_cpu,
        );
    }

    /// A thread was just queued on `target` under this lock: wake a CPU to
    /// run it (aarch64: `send_resched_ipi_toward`).
    #[cfg(target_arch = "aarch64")]
    fn announce_queued(&self, target: usize) {
        self.send_resched_ipi_toward(target);
    }

    /// x86_64 keeps the broadcast to idle CPUs (`send_resched_ipi`); the
    /// queue's CPU does not choose who is interrupted there.
    #[cfg(target_arch = "x86_64")]
    fn announce_queued(&self, _target: usize) {
        self.send_resched_ipi();
    }

    /// x86_64: a reschedule IPI to each other online CPU that is idle or
    /// committed to idle.
    #[cfg(target_arch = "x86_64")]
    fn send_resched_ipi(&self) {
        let current_cpu = Self::current_cpu_id();
        for cpu in 0..self.online_cpu_count() {
            if cpu != current_cpu && self.cpu_is_idle(cpu) {
                request_resched_x86(cpu);
            }
        }
    }

    /// x86_64: send a reschedule IPI to the CPU that received a newly runnable
    /// task.
    #[cfg(target_arch = "x86_64")]
    fn send_resched_ipi_to_cpu(&self, target_cpu: usize) {
        if target_cpu == Self::current_cpu_id() || target_cpu >= self.online_cpu_count() {
            return;
        }
        request_resched_x86(target_cpu);
    }

    /// Interrupt a remote current thread so it leaves HLT/WFI or reaches
    /// the return-to-user signal check even while computing. This wake does
    /// not ask the running thread to give way; a local caller already returns
    /// through its own signal check.
    fn wake_cpu_for_current_thread(&self, cpu: usize) {
        if cpu != Self::current_cpu_id() && cpu < self.online_cpu_count() {
            #[cfg(target_arch = "x86_64")]
            send_reschedule_vector_x86(cpu);
            #[cfg(target_arch = "aarch64")]
            send_sgi_outside_scheduler_lock(crate::arch_impl::aarch64::constants::SGI_WAKE, cpu);
        }
    }

    /// Publish teardown-attributed evidence, then broadcast a reschedule SGI
    /// to every other online CPU. This is intentionally separate from the two
    /// generic wakeup helpers and must be called with no lock held.
    pub fn send_exit_expedite_sgi(victim_pid: u64, batch: GroupBatchId) {
        if online_cpus() <= 1 {
            return;
        }
        use crate::tracing::providers::teardown::{
            KickPublishResult, EXIT_KICK_BUCKETS, EXIT_KICK_PUBLISHED, EXIT_KICK_SLOTS,
        };

        // Keep publication and notification on one dispatch of the sender.
        // A timer must not deschedule it after the timestamp is visible but
        // before its peers have been kicked (issue #1703). The production path
        // has bounded atomic bookkeeping and at most MAX_CPUS interrupt sends.
        crate::arch_without_interrupts(|| {
            let bucket = victim_pid as usize % EXIT_KICK_BUCKETS;
            let slot = &EXIT_KICK_SLOTS[bucket];
            let at = crate::tracing::trace_timestamp();
            match slot.publish(victim_pid, at) {
                KickPublishResult::Published { displaced, .. } => {
                    if displaced {
                        crate::tracing::providers::teardown::record_exit_kick_collision(bucket);
                    }
                    crate::trace_count!(EXIT_KICK_PUBLISHED);
                    crate::tracing::providers::teardown::record_exit_kick_published(bucket);
                }
                KickPublishResult::ReservationLost => {
                    crate::tracing::providers::teardown::record_exit_kick_collision(bucket);
                }
            }
            let current_cpu = Self::current_cpu_id();
            #[cfg(target_arch = "aarch64")]
            {
                use crate::arch_impl::aarch64::{constants::SGI_RESCHEDULE, gic, smp};
                let online = smp::cpus_online() as usize;
                for cpu in 0..online.min(MAX_CPUS) {
                    if cpu != current_cpu {
                        gic::send_sgi(SGI_RESCHEDULE as u8, cpu as u8);
                    }
                }
            }
            #[cfg(target_arch = "x86_64")]
            for cpu in 0..MAX_CPUS {
                if cpu != current_cpu && crate::arch_impl::x86_64::smp::is_cpu_online(cpu) {
                    request_resched_x86(cpu);
                }
            }
        });
        // One request may send to several peers; account only after the sends.
        crate::trace_count!(crate::tracing::providers::teardown::EXIT_SGI_SENT);
        crate::tracing::providers::teardown::record_exit_sgi_sent(victim_pid, batch.as_u64());
    }

    /// Block current thread until a signal is delivered
    /// Used by the pause() syscall
    ///
    /// NOTE: This does NOT set current_thread to None because the thread
    /// is still physically running the syscall. The schedule() function
    /// will check the thread state and not put it back in ready queue.
    pub fn block_current_for_signal(&mut self) {
        self.block_current_for_signal_with_context(None)
    }

    /// Block current thread until a signal is delivered, saving userspace context
    /// Used by the pause() syscall
    ///
    /// CRITICAL: This version atomically saves the userspace context AND sets
    /// blocked_in_syscall=true under the same scheduler lock. This prevents
    /// a race condition where a signal could arrive after the context is saved
    /// to process.main_thread but before blocked_in_syscall is set.
    ///
    /// The saved_userspace_context on the SCHEDULER's Thread is the single source
    /// of truth for signal delivery - context_switch.rs reads from here, not from
    /// process.main_thread.
    ///
    /// NOTE: This does NOT set current_thread to None because the thread
    /// is still physically running the syscall. The schedule() function
    /// will check the thread state and not put it back in ready queue.
    pub fn block_current_for_signal_with_context(
        &mut self,
        userspace_context: Option<super::thread::CpuContext>,
    ) {
        if let Some(current_id) = self.cpu_state[Self::current_cpu_id()].current_thread {
            if let Some(thread) = self.get_thread_mut(current_id) {
                // A terminated thread, or one a SIGKILL is pending for, does
                // not sleep here: `Thread::refuses_block`.
                if thread.refuses_block() {
                    return;
                }
                // Charge elapsed CPU ticks before blocking
                thread.charge_cpu(crate::time::get_cpu_ticks());

                // CRITICAL: Save userspace context FIRST, THEN set state.
                // This ensures that when unblock_for_signal() is called,
                // the context is already saved and ready for signal delivery.
                if let Some(ctx) = userspace_context {
                    thread.saved_userspace_context = Some(ctx);
                }
                thread.block_timer_cpu();
                thread.state = ThreadState::BlockedOnSignal;
                #[cfg(target_arch = "aarch64")]
                thread.publish_wait(super::lockup::site_pc(), 0);
                // CRITICAL: Mark that this thread is blocked inside a syscall.
                // When the thread is resumed, we must NOT restore userspace context
                // because that would return to the pre-syscall location instead of
                // letting the syscall complete and return properly.
                thread.blocked_in_syscall = true;
            }
            // Remove from ready queue (shouldn't be there but make sure)
            for q in self.per_cpu_queues.iter_mut() {
                q.retain(|&id| id != current_id);
            }
            // NOTE: Do NOT clear current_thread here!
            // The thread is still running (inside the syscall handler).
            // schedule() will detect the Blocked state and not put it back in ready queue.
        }
    }

    /// Wake a parent told of a child's stop or continue: from waitpid or
    /// waitid, and from an interruptible wait when `signal_eligible` (its
    /// SIGCHLD is deliverable).
    pub fn unblock_for_job_change(&mut self, thread_id: u64, signal_eligible: bool) {
        self.unblock_for_child_exit(thread_id);
        if signal_eligible {
            self.unblock_for_signal(thread_id);
        }
    }

    /// Unblock a thread that was waiting for a signal
    /// Called when a signal is delivered to a blocked thread
    ///
    /// NOTE: This function sets the need_resched flag when a thread is successfully
    /// unblocked to ensure it gets scheduled promptly. This is critical for pause()
    /// to wake up in a timely manner when a signal arrives.
    pub fn unblock_for_signal(&mut self, thread_id: u64) {
        if let Some(thread) = self.get_thread_mut(thread_id) {
            // Also wake threads blocked on I/O — they check signals in their
            // wait loop and will return EINTR when they resume.
            if thread.state == ThreadState::BlockedOnIO {
                self.unblock_for_io(thread_id);
                self.expedite_signal_recipient(thread_id);
                return;
            }
            // A syscall wait published as plain Blocked (pipe, FIFO, socket,
            // PTY reads and accepts) is interruptible: its loop checks signals
            // before it halts again. Once it has been switched out, only a wake
            // brings it back to that check, as Linux's signal_wake_up wakes
            // TASK_INTERRUPTIBLE sleepers.
            if thread.state == ThreadState::Blocked && thread.blocked_in_syscall {
                self.unblock(thread_id);
                self.expedite_signal_recipient(thread_id);
                return;
            }
            if thread.state == ThreadState::BlockedOnTimer {
                self.unblock(thread_id);
                self.expedite_signal_recipient(thread_id);
                return;
            }
            if thread.state == ThreadState::BlockedOnSignal {
                thread.set_ready();
                WAKE_SITE_SIGNAL.fetch_add(1, Ordering::Relaxed);
                record_ready_site(thread_id, READY_SITE_SIGNAL);
                // NOTE: Do NOT clear blocked_in_syscall here!
                // The thread needs to resume inside the syscall and complete it.
                // blocked_in_syscall will be cleared when the syscall actually returns.

                // SMP safety: Don't add to ready_queue if thread is current on any CPU
                // (same rationale as unblock() - prevents double-scheduling)
                let is_current_on_any_cpu =
                    (0..MAX_CPUS).any(|cpu| self.cpu_state[cpu].current_thread == Some(thread_id));

                #[cfg(target_arch = "aarch64")]
                let is_in_deferred = self.is_in_deferred_requeue(thread_id);
                #[cfg(not(target_arch = "aarch64"))]
                let is_in_deferred = false;

                let already_queued = self.per_cpu_queues.iter().any(|q| q.contains(&thread_id));
                if !is_current_on_any_cpu
                    && !is_in_deferred
                    && thread_id != self.cpu_state[Self::current_cpu_id()].idle_thread
                    && !already_queued
                {
                    if let Some(target) = self.find_target_cpu_for_wakeup(thread_id) {
                        self.per_cpu_queues[target].push_back(thread_id);
                        ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);

                        // Send IPI to wake an idle CPU
                        self.announce_queued(target);
                    } else {
                        self.hold_pinned_wake_for_home(thread_id);
                    }
                } else if is_current_on_any_cpu || is_in_deferred {
                    ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
                } else if already_queued {
                    ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
                }
                // CRITICAL: Request reschedule so the unblocked thread can run promptly.
                // Without this, the thread is added to ready queue but the scheduler
                // doesn't know to switch to it, causing pause() to timeout waiting for
                // the next timer tick instead of waking up immediately.
                set_need_resched();
            }
        }
        self.expedite_signal_recipient(thread_id);
        // A missing thread has nothing to wake. No serial output: a child's
        // stop reaches here from an interrupt return path.
    }

    /// A generated, deliverable signal must reach its recipient at the next
    /// return to user mode, including a busy remote CPU. Interruptible sleepers
    /// receive the same bounded promotion as an already-expired sleep deadline.
    pub(crate) fn expedite_signal_recipient(&mut self, thread_id: u64) {
        if let Some(cpu) = self.cpu_state.iter().position(|s| s.current_thread == Some(thread_id)) {
            // Both architectures deliver pending signals on interrupt or
            // syscall return without a scheduling pass. Use a wake-only
            // interrupt: rescheduling puts a current recipient behind other
            // work, including after an interrupted sleep resumed (#1264).
            self.wake_cpu_for_current_thread(cpu);
            return;
        }
        if let Some(cpu) = self.per_cpu_queues.iter().position(|q| q.contains(&thread_id)) {
            if !self.retain_cpu_affine_thread(thread_id, cpu) && self.timer_wake_promotion_open(cpu) {
                self.per_cpu_queues[cpu].retain(|&id| id != thread_id);
                self.per_cpu_queues[cpu].push_front(thread_id);
                self.cpu_state[cpu].promoted_wake = Some(thread_id);
            }
            if cpu == Self::current_cpu_id() {
                set_need_resched();
            } else {
                self.send_resched_ipi_to_cpu(cpu);
            }
        }
    }

    /// Block current thread until a child exits
    /// Used by the waitpid() syscall
    ///
    /// NOTE: This does NOT set current_thread to None because the thread
    /// is still physically running the syscall. The schedule() function
    /// will check the thread state and not put it back in ready queue.
    pub fn block_current_for_child_exit(&mut self) {
        if let Some(current_id) = self.cpu_state[Self::current_cpu_id()].current_thread {
            if let Some(thread) = self.get_thread_mut(current_id) {
                // A terminated thread, or one a SIGKILL is pending for, does
                // not sleep here: `Thread::refuses_block`.
                if thread.refuses_block() {
                    return;
                }
                // Charge elapsed CPU ticks before blocking
                thread.charge_cpu(crate::time::get_cpu_ticks());

                thread.block_timer_cpu();
                thread.state = ThreadState::BlockedOnChildExit;
                #[cfg(target_arch = "aarch64")]
                thread.publish_wait(super::lockup::site_pc(), 0);
                // CRITICAL: Mark that this thread is blocked inside a syscall.
                // When the thread is resumed, we must NOT restore userspace context
                // because that would return to the pre-syscall location instead of
                // letting the syscall complete and return properly.
                thread.blocked_in_syscall = true;
            }
            // Remove from ready queue (shouldn't be there but make sure)
            for q in self.per_cpu_queues.iter_mut() {
                q.retain(|&id| id != current_id);
            }
            // NOTE: Do NOT clear current_thread here!
            // The thread is still running (inside the syscall handler).
            // schedule() will detect the Blocked state and not put it back in ready queue.
        }
    }

    /// Unblock a thread that was waiting for a child to exit
    /// Called when a child process terminates
    ///
    /// NOTE: This function sets the need_resched flag when a thread is successfully
    /// unblocked to ensure it gets scheduled promptly. This is critical for waitpid()
    /// to wake up in a timely manner when a child exits.
    pub fn unblock_for_child_exit(&mut self, thread_id: u64) {
        if let Some(thread) = self.get_thread_mut(thread_id) {
            if thread.state == ThreadState::BlockedOnChildExit {
                thread.set_ready();
                WAKE_SITE_CHILD_EXIT.fetch_add(1, Ordering::Relaxed);
                record_ready_site(thread_id, READY_SITE_CHILD_EXIT);

                // SMP safety: Don't add to ready_queue if thread is current on any CPU
                // (same rationale as unblock() - prevents double-scheduling)
                let is_current_on_any_cpu =
                    (0..MAX_CPUS).any(|cpu| self.cpu_state[cpu].current_thread == Some(thread_id));

                #[cfg(target_arch = "aarch64")]
                let is_in_deferred = self.is_in_deferred_requeue(thread_id);
                #[cfg(not(target_arch = "aarch64"))]
                let is_in_deferred = false;

                let already_queued = self.per_cpu_queues.iter().any(|q| q.contains(&thread_id));
                if !is_current_on_any_cpu
                    && !is_in_deferred
                    && thread_id != self.cpu_state[Self::current_cpu_id()].idle_thread
                    && !already_queued
                {
                    if let Some(target) = self.find_target_cpu_for_wakeup(thread_id) {
                        self.per_cpu_queues[target].push_back(thread_id);
                        ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);
                        // No serial output: a child's stop wakes its parent
                        // through here from an interrupt return path.

                        // Send IPI to wake an idle CPU
                        self.announce_queued(target);
                    } else {
                        self.hold_pinned_wake_for_home(thread_id);
                    }
                } else if is_current_on_any_cpu || is_in_deferred {
                    ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
                } else if already_queued {
                    ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
                }
                // CRITICAL: Request reschedule so the unblocked thread can run promptly.
                // Without this, the thread is added to ready queue but the scheduler
                // doesn't know to switch to it, causing waitpid() to hang.
                set_need_resched();
            }
        }
    }

    /// Hold `thread_id`, a thread of a stopped process, off user mode while it
    /// waits to resume there: a `Ready` thread on no CPU whose saved context
    /// is user mode is blocked and leaves the ready queues. Returns whether it
    /// was. A thread on a CPU, or one saved inside the kernel (in a syscall),
    /// is left alone: it is held on its own way back to user mode.
    pub fn block_ready_user_thread(&mut self, thread_id: u64) -> bool {
        let on_cpu = self.cpu_state.iter().any(|state| {
            state.current_thread == Some(thread_id) || state.pending_next == Some(thread_id)
        });
        if on_cpu {
            return false;
        }
        let Some(thread) = self.get_thread_mut(thread_id) else {
            return false;
        };
        #[cfg(target_arch = "x86_64")]
        let user_context = thread.context.cs & 3 == 3;
        #[cfg(target_arch = "aarch64")]
        let user_context = !thread.saved_by_inline_schedule && thread.context.spsr_el1 & 0xF == 0;
        if thread.state != ThreadState::Ready
            || thread.privilege != super::thread::ThreadPrivilege::User
            || thread.blocked_in_syscall
            || !(user_context || !thread.has_started)
        {
            return false;
        }
        thread.block_timer_cpu();
        thread.state = ThreadState::Blocked;
        #[cfg(target_arch = "aarch64")]
        thread.publish_wait(super::lockup::site_pc(), 0);
        for q in self.per_cpu_queues.iter_mut() {
            q.retain(|&id| id != thread_id);
        }
        true
    }

    /// Whether `thread_id` is running, or ready to run, rather than blocked
    /// or terminated.
    pub fn thread_may_run(&self, thread_id: u64) -> bool {
        self.get_thread(thread_id)
            .is_some_and(|thread| matches!(thread.state, ThreadState::Running | ThreadState::Ready))
    }

    /// Make the CPU running `thread_id` reach a scheduling point soon: this
    /// CPU through need_resched, another through a reschedule IPI.
    pub fn kick_thread(&self, thread_id: u64) {
        for (cpu, state) in self.cpu_state.iter().enumerate() {
            if state.current_thread != Some(thread_id) {
                continue;
            }
            if cpu == Self::current_cpu_id() {
                set_need_resched();
            } else {
                self.send_resched_ipi_to_cpu(cpu);
            }
        }
    }

    /// Block current thread until a timer expires (nanosleep syscall)
    pub fn block_current_for_timer(&mut self, wake_time_ns: u64) {
        if let Some(current_id) = self.cpu_state[Self::current_cpu_id()].current_thread {
            // The entry an earlier block pushed counts only while this CPU's
            // heap still holds it, as in `rq::block_current`: a full heap's
            // compaction drops the entry of a wait a wake ended and leaves
            // the record armed (#3369).
            let heap = &self.timer_heap.heaps[Self::current_cpu_id().min(MAX_CPUS - 1)];
            let already_armed = self.get_thread(current_id).and_then(|t| t.timer_pop)
                .is_some_and(|record| record.deadline_ns == wake_time_ns && record.own_entry == TimerPop::NotPopped)
                && heap.holds(Reverse((wake_time_ns, current_id)));
            if let Some(thread) = self.get_thread_mut(current_id) {
                // A terminated thread, or one a SIGKILL is pending for, does
                // not sleep here: `Thread::refuses_block`.
                if thread.refuses_block() {
                    return;
                }
                // Charge elapsed CPU ticks before blocking
                thread.charge_cpu(crate::time::get_cpu_ticks());

                thread.block_timer_cpu();
                thread.state = ThreadState::BlockedOnTimer;
                #[cfg(target_arch = "aarch64")]
                thread.publish_wait(super::lockup::site_pc(), 0);
                thread.wake_time_ns = Some(wake_time_ns);
                if !already_armed {
                    thread.timer_pop = Some(TimerPopRecord::armed(wake_time_ns));
                }
                // #775 round 4: `blocked_in_syscall` means "parked inside a
                // syscall of an owning process", and the x86 context-switch
                // path acts on exactly that reading: with the flag set and
                // `from_userspace` false it saves through
                // `save_kernel_context_with_guard`, which writes into
                // `process.main_thread` and saves no register at all when
                // the thread has no process. A pure kernel thread that slept
                // here therefore departed with no saved context and was not
                // dispatched again. `kstrandd` measured it: 1 dispatch, then
                // 0 further snapshots across a 2-minute boot carrying 3158
                // context switches.
                // claim-lint:ok: 6 of 6 pre-fix production boots under
                // planning/green-program/sockets/serials/775/round4/
                // kstrandd-lost-wake/ carry 1 or 2 census markers, never a
                // cadence; 3 of the 6 carry only the pre-init pump snapshot.
                //
                // The rest of the family already draws this distinction:
                // `block_current()` leaves the flag clear and
                // `block_current_in_syscall()` sets it. This was 1 of the 2
                // producers asserting it unconditionally.
                //
                // The conjunct is a NORM on aarch64, not a rule anywhere.
                // Census, run at write time --
                // `grep -rn blocked_in_syscall kernel/src --include='*.rs'`
                // returns 202 lines, of which 30 are expressions that BRANCH
                // on the flag. 14 of the 30 also require an owning process in
                // the same expression and 16 do not; the 14 are on aarch64,
                // 14 of 14.
                // The x86 consumer this producer's bug ran through
                // (kernel/src/interrupts/context_switch.rs:460) is one of the
                // 16. Guarding this producer closes the class where it was
                // reachable; it does not make the flag's meaning universal at
                // the consumers.
                // claim-lint:ok: the bucketing rules, the 202-line
                // breakdown and the 30 branch sites by file:line are in
                // planning/green-program/sockets/
                // 775-CENSUS-EQUIVALENCE-2026-09-04.md.
                thread.blocked_in_syscall = thread.owner_pid.is_some();
            }
            #[cfg(target_arch = "aarch64")]
            set_cpu_idle(Self::current_cpu_id(), true);
            // Insert into timer heap for O(1) expiry detection
            if !already_armed {
                self.push_deadline(Self::current_cpu_id(), Reverse((wake_time_ns, current_id)));
                self.publish_timer_deadline();
            }
            for q in self.per_cpu_queues.iter_mut() {
                q.retain(|&id| id != current_id);
            }
        }
    }

    /// Publish the current thread blocked on I/O (E2.1, written from brief B1):
    /// charge its CPU time, set `BlockedOnIO` with the optional absolute
    /// deadline `wake_time_ns`, put that deadline in the timer heap, mark the
    /// thread blocked in a syscall when it has an owning process (#775 round 4),
    /// and take it off the ready queues. ARM64 also points the thread's wake
    /// node at this CPU and records `queue` in its wait-site record.
    ///
    /// Returns the thread's ID. It publishes no state and returns no ID when
    /// there is no current thread or it must not sleep
    /// (`Thread::must_not_sleep`). The ARM64 boot continuation is CPU 0's
    /// idle thread (`main_aarch64.rs`, `init_with_current`), and its disk
    /// waits publish here like any other thread's.
    pub(crate) fn block_current_for_io_publish(
        &mut self,
        wake_time_ns: Option<u64>,
        #[cfg(target_arch = "aarch64")] queue: u64,
    ) -> Option<u64> {
        let cpu = Self::current_cpu_id();
        let current_id = self.cpu_state[cpu].current_thread?;
        let thread = self.get_thread_mut(current_id)?;
        #[cfg(target_arch = "aarch64")]
        if let Some(wake) = &thread.wake {
            wake.cpu.store(cpu, Ordering::Release);
        }
        // A terminated thread, or one a SIGKILL is pending for, is not
        // published blocked: `Thread::refuses_block`.
        if thread.refuses_block() {
            return None;
        }
        thread.charge_cpu(crate::time::get_cpu_ticks());
        thread.block_timer_cpu();
        thread.state = ThreadState::BlockedOnIO;
        #[cfg(target_arch = "aarch64")]
        thread.publish_wait(super::lockup::site_pc(), queue);
        thread.wake_time_ns = wake_time_ns;
        thread.timer_pop = wake_time_ns.map(TimerPopRecord::armed);
        thread.blocked_in_syscall = thread.owner_pid.is_some();
        if let Some(deadline) = wake_time_ns {
            self.push_deadline(cpu, Reverse((deadline, current_id)));
            self.publish_timer_deadline();
        }
        for q in self.per_cpu_queues.iter_mut() {
            q.retain(|&id| id != current_id);
        }
        // The blocked state is visible before the caller's condition check.
        core::sync::atomic::fence(Ordering::SeqCst);
        Some(current_id)
    }

    /// Block the current thread for device I/O.
    ///
    /// Sets state to BlockedOnIO. It sets `blocked_in_syscall` only when the
    /// thread has an owning process: since #775 round 4
    /// `block_current_for_io_publish` writes
    /// `thread.blocked_in_syscall = thread.owner_pid.is_some()`, so a
    /// process-less kernel thread that sleeps here leaves the flag CLEAR. That
    /// is deliberate -- the flag means "parked inside a syscall of an owning
    /// process", and asserting it on a thread with no process made the x86
    /// save path write into a process that does not exist. The thread will be
    /// woken by unblock_for_io() when the device ISR signals completion.
    ///
    /// CRITICAL: Must be called under the scheduler lock (via with_scheduler).
    /// The done-check and this call must happen in the same with_scheduler()
    /// invocation to prevent the ISR from racing between the check and the block.
    pub fn block_current_for_io(&mut self) {
        let _ = self.block_current_for_io_with_timeout(None);
    }

    /// Block the current thread for device I/O until a wake or the optional
    /// absolute deadline `wake_time_ns`. True when the blocked state was
    /// published (`block_current_for_io_publish`). Call it under the scheduler
    /// lock, in the same hold as the caller's condition check.
    pub fn block_current_for_io_with_timeout(&mut self, wake_time_ns: Option<u64>) -> bool {
        #[cfg(target_arch = "aarch64")]
        let published = self.block_current_for_io_publish(wake_time_ns, 0);
        #[cfg(not(target_arch = "aarch64"))]
        let published = self.block_current_for_io_publish(wake_time_ns);
        published.is_some()
    }

    /// Unblock a thread that was blocked for device I/O.
    ///
    /// Sets state to Ready and adds to ready queue. Does NOT clear
    /// blocked_in_syscall — the wait_timeout caller clears it after resuming
    /// to prevent context save corruption (clearing it early would allow the
    /// context switch path to restore stale userspace context).
    ///
    /// Safe to call from ISR context via with_scheduler() because
    /// with_scheduler() disables interrupts before acquiring the lock, and
    /// the ISR runs with interrupts already masked by hardware.
    pub fn unblock_for_io(&mut self, tid: u64) {
        self.unblock_for_io_attributed(tid, false);
    }

    #[cfg(target_arch = "aarch64")]
    fn apply_arm_wake_inboxes(&mut self, cpu: usize) {
        self.apply_wake_inbox(cpu);
        // Idle ticks and busy CPUs' quantum expiry revisit stalled owners,
        // even when the first SGI reached an owner that could not schedule.
        let mut pending = WAKE_INBOX_CPUS.load(Ordering::Acquire) & !(1 << cpu);
        while pending != 0 {
            let peer = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            if peer >= self.online_cpu_count() || self.cpu_dispatch_stale(peer) {
                self.apply_wake_inbox(peer);
                break;
            }
        }
    }

    /// Consume pending wake nodes under the full scheduler lock. On x86
    /// that guard also holds every run-queue lock, serializing with rq drains.
    fn apply_wake_inbox(&mut self, cpu: usize) {
        drain_wake_inbox(cpu, |tid, bits| {
            if bits & WAKE_IO != 0 {
                self.unblock_for_io_attributed(tid, true);
            }
            if bits & WAKE_GENERIC != 0 {
                self.unblock(tid);
            }
            #[cfg(target_arch = "x86_64")]
            {
                if bits & WAKE_SIGNAL != 0 {
                    self.unblock_for_signal(tid);
                }
                if bits & WAKE_CHILD_EXIT != 0 {
                    self.unblock_for_child_exit(tid);
                }
                if bits & WAKE_PLACE != 0 {
                    let home = rq::release_held_place(bits);
                    if self.pinned_wake_is_waiting_here(tid, home) {
                        self.per_cpu_queues[home].push_back(tid);
                        PINNED_WAKES_DELIVERED.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        });
    }

    fn unblock_for_io_attributed(&mut self, tid: u64, from_isr_buffer: bool) {
        let wake = self.wake_io_thread_locked(tid, from_isr_buffer);
        #[cfg(target_arch = "aarch64")]
        if let Some(target) = wake.current_cpu {
            self.trace_wake_current(tid, target);
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(target) = wake.resched_target() {
            self.send_resched_ipi_to_cpu(target);
        }
        #[cfg(target_arch = "x86_64")]
        self.kick_for_io_wake(wake);
    }

    /// Task-context wake of an event-queue waiter (E2.1): make `tid` runnable
    /// if it is published blocked, through the I/O wake path, which leaves
    /// `blocked_in_syscall` for the waiter to clear when it finishes its wait.
    /// A thread that is already running or ready is left as it is. Takes no
    /// waitqueue lock (brief B1, requirement 5).
    pub fn wake_waitqueue_thread(&mut self, tid: u64) {
        self.unblock_for_io(tid);
    }

    /// x86_64: reach the CPU an I/O wake left work for. A thread queued on
    /// another CPU asks that CPU to reschedule; a thread still current on one
    /// only needs that CPU out of its halt.
    #[cfg(target_arch = "x86_64")]
    fn kick_for_io_wake(&self, wake: IoWakeResult) {
        if let Some(target) = wake.enqueued_target {
            self.send_resched_ipi_to_cpu(target);
        } else if let Some(target) = wake.current_cpu {
            self.wake_cpu_for_current_thread(target);
        }
    }

    fn wake_io_thread_locked(&mut self, tid: u64, from_isr_buffer: bool) -> IoWakeResult {
        let mut wake = IoWakeResult::default();
        if let Some(thread) = self.wake_thread_mut(tid) {
            let mut published_ready = false;
            let should_queue = match thread.state {
                ThreadState::BlockedOnIO => {
                    thread.set_ready();
                    WAKE_SITE_WAKE_IO_LOCKED.fetch_add(1, Ordering::Relaxed);
                    record_ready_site(
                        tid,
                        if from_isr_buffer {
                            READY_SITE_WAKE_IO_ISR_DRAIN
                        } else {
                            READY_SITE_WAKE_IO_LOCKED
                        },
                    );
                    published_ready = true;
                    thread.wake_time_ns = None;
                    // Do NOT clear blocked_in_syscall here — the wait_timeout
                    // caller manages it after detecting the wakeup.
                    true
                }
                ThreadState::Blocked => {
                    thread.set_ready();
                    WAKE_SITE_WAKE_IO_LOCKED.fetch_add(1, Ordering::Relaxed);
                    record_ready_site(
                        tid,
                        if from_isr_buffer {
                            READY_SITE_WAKE_IO_ISR_DRAIN
                        } else {
                            READY_SITE_WAKE_IO_LOCKED
                        },
                    );
                    published_ready = true;
                    thread.wake_time_ns = None;
                    // Legacy TCP socket waits still use plain Blocked and
                    // expect the generic unblock semantics.
                    thread.blocked_in_syscall = false;
                    true
                }
                _ => {
                    // If the completion wakeup was deferred through the lock-free
                    // ISR buffer, the thread may already have been marked Ready by
                    // another path before the buffer is drained. As long as it is
                    // still blocked in the syscall, it still needs a ready-queue
                    // insertion to resume and observe `done=token`.
                    thread.state == ThreadState::Ready && thread.blocked_in_syscall
                }
            };

            if should_queue {
                // Do not enqueue a thread that is still current on some CPU.
                // For BlockedOnIO waiters this means the wakeup won the race
                // against the old CPU's context save; that CPU will publish
                // the saved context and requeue the Ready thread after the
                // save point completes.
                wake.current_cpu =
                    (0..MAX_CPUS).find(|&cpu| self.cpu_state[cpu].current_thread == Some(tid));

                #[cfg(target_arch = "aarch64")]
                let is_in_deferred = self.is_in_deferred_requeue(tid);
                #[cfg(not(target_arch = "aarch64"))]
                let is_in_deferred = false;

                let already_queued = self.per_cpu_queues.iter().any(|q| q.contains(&tid));
                if wake.current_cpu.is_none()
                    && !is_in_deferred
                    && tid != self.cpu_state[Self::current_cpu_id()].idle_thread
                    && !already_queued
                {
                    if let Some(target) = self.find_target_cpu_for_wakeup(tid) {
                        self.per_cpu_queues[target].push_back(tid);
                        wake.enqueued_target = Some(target);
                        if from_isr_buffer {
                            ENQUEUE_ISR_BUFFER_DRAINED_OK.fetch_add(1, Ordering::Relaxed);
                        } else {
                            ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);
                        }
                    } else {
                        self.hold_pinned_wake_for_home(tid);
                    }
                } else if published_ready && (wake.current_cpu.is_some() || is_in_deferred) {
                    ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
                } else if already_queued {
                    ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
                }
                // Request a reschedule for buffered ISR wakes too, on both
                // arches. The completion interrupt's own request is consumed
                // by the schedule() pass that drains the buffer, and that pass
                // may dispatch a thread queued ahead of the waiter. On x86 a
                // kernel thread that parks on a raw halt while Running (the
                // console executor) can then only be switched out on
                // need_resched or quantum expiry, so without this request a
                // completion whose waiter is queued behind it can wait up to
                // a full quantum.
                set_need_resched();
            }
        }
        wake
    }

    /// Block current thread for compositor frame pacing (mark_window_dirty syscall).
    ///
    /// Uses BlockedOnTimer with a timeout so the thread wakes either when
    /// the compositor calls unblock() or when the timeout expires (fallback).
    /// This provides Wayland-style back-pressure: the client renders at
    /// exactly the compositor's display rate.
    pub fn block_current_for_compositor(&mut self, timeout_ns: u64) {
        if let Some(current_id) = self.cpu_state[Self::current_cpu_id()].current_thread {
            if let Some(thread) = self.get_thread_mut(current_id) {
                // A terminated thread, or one a SIGKILL is pending for, does
                // not sleep here: `Thread::refuses_block`.
                if thread.refuses_block() {
                    return;
                }
                // Charge elapsed CPU ticks NOW, before blocking. Otherwise the
                // next schedule() call charges all time since last dispatch —
                // including blocked/sleeping time — as CPU usage.
                thread.charge_cpu(crate::time::get_cpu_ticks());

                thread.block_timer_cpu();
                thread.state = ThreadState::BlockedOnTimer;
                #[cfg(target_arch = "aarch64")]
                thread.publish_wait(super::lockup::site_pc(), 0);
                thread.wake_time_ns = Some(timeout_ns);
                thread.timer_pop = Some(TimerPopRecord::armed(timeout_ns));
                thread.blocked_in_syscall = true;
            }
            // Insert into timer heap for O(1) expiry detection
            self.push_deadline(Self::current_cpu_id(), Reverse((timeout_ns, current_id)));
            self.publish_timer_deadline();
            for q in self.per_cpu_queues.iter_mut() {
                q.retain(|&id| id != current_id);
            }
        }
    }

    /// Charge the open run interval of every thread charged to `account`.
    fn charge_account_threads(&self, account: &alloc::sync::Arc<super::thread::CpuAccount>) {
        for thread in self.threads.iter() {
            if thread.cpu_account.as_ref().is_some_and(|a| alloc::sync::Arc::ptr_eq(a, account)) {
                thread.charge_timer_cpu();
            }
        }
    }

    /// Recompute the next check where timer state is already serialized.
    /// Expiry discovery must not wait for a busy CPU's 50 ms quantum.
    ///
    /// Entries at the top of the heap whose waits have ended are dropped
    /// first, so the published deadline is a live one. Waits a wake ends early
    /// leave their entries behind, and on Parallels a processes suite left
    /// over 6,000 in the heap: 4,758 of them expired in one 300 ms window
    /// against 1 live entry, and each expiry made a busy CPU take a
    /// scheduling pass that sent its computing thread behind the CPU's other
    /// queued threads.
    fn publish_timer_deadline(&mut self) {
        while let Some(&Reverse((wake_time, tid))) = self.timer_heap.peek() {
            if self.timer_entry_live(wake_time, tid) {
                break;
            }
            self.timer_heap.pop();
            self.note_timer_pop(wake_time, tid);
        }
        let now = crate::signal::timers::Now::read(0);
        let mut deadline = u64::MAX;
        for (group, _) in &self.signal_timer_groups {
            let Some(group) = group.upgrade() else { continue; };
            if let Some(real) = group.real.deadline_micros() {
                deadline = deadline.min(real.saturating_mul(1000));
            }
            if group.virtual_timer.is_active() || group.prof.is_active() {
                deadline = deadline.min(now.monotonic.saturating_add(crate::time::timer::MS_PER_TICK * 1_000_000));
            }
            deadline = deadline.min(group.posix.next_check_ns(&now));
        }
        // x86_64: the timer table publishes its own next check
        // (`timer_groups::expire`); this list holds only the groups the
        // table had no room for, and may only bring that check earlier.
        SIGNAL_TIMERS_NEXT.fetch_min(deadline, Ordering::AcqRel);
    }

    /// Register an armed group from a timer syscall or exec publication.
    pub fn register_signal_timers(&mut self, timers: &alloc::sync::Arc<crate::signal::IntervalTimers>, cpu: &alloc::sync::Arc<super::thread::CpuAccount>) {
        if timers.is_active() && !self.signal_timer_groups.iter().any(|(old, _)| old.ptr_eq(&alloc::sync::Arc::downgrade(timers))) {
            // Admission keeps room for one group per admitted thread
            // (`reserve_admission_capacity`); a full list first drops the
            // groups that have ended. Past that, a group whose room cannot be
            // found is counted and left unlisted (E1-13).
            if self.signal_timer_groups.len() == self.signal_timer_groups.capacity() {
                self.signal_timer_groups.retain(|(group, _)| group.strong_count() != 0);
            }
            if self.signal_timer_groups.try_reserve(1).is_ok() {
                super::fallible::push_reserved(
                    &mut self.signal_timer_groups,
                    (alloc::sync::Arc::downgrade(timers), alloc::sync::Arc::downgrade(cpu)),
                );
            } else {
                SIGNAL_TIMER_GROUPS_REFUSED.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.publish_timer_deadline();
    }

    pub fn wake_realtime_sleepers(&mut self) {
        for index in 0..self.threads.len() {
            if self.threads[index].realtime_sleep {
                let tid = self.threads[index].id;
                self.unblock(tid);
            }
        }
    }

    /// Visit armed groups only; select an accepting thread only on expiry.
    fn wake_signal_timers(&mut self) {
        if self.signal_timer_groups.is_empty() { return; }
        let wall = crate::signal::monotonic_micros();
        if let Some(thread) = self.current_thread_mut() {
            thread.charge_timer_cpu();
        }
        crate::signal::timers::retry_job_control();
        // A process whose every thread has exited keeps its row until it is
        // reaped, but its timers stop: none of them may expire or keep the
        // CPU-time pass below running for a process that no longer runs.
        for index in 0..self.signal_timer_groups.len() {
            let Some(group) = self.signal_timer_groups[index].0.upgrade() else { continue; };
            let alive = self.threads.iter().any(|t| {
                t.state != ThreadState::Terminated
                    && t.signal_timers.as_ref().is_some_and(|timers| alloc::sync::Arc::ptr_eq(timers, &group))
            });
            if !alive {
                group.disarm_all();
            }
        }
        self.signal_timer_groups.retain(|(timers, cpu)| cpu.strong_count() != 0 && timers.upgrade().is_some_and(|t| t.is_active()));
        // A timer counting CPU time reads the account its threads are charged
        // to, so the threads running on the other CPUs are charged too.
        let counts_cpu = self.signal_timer_groups.iter().any(|(timers, _)| {
            timers.upgrade().is_some_and(|t| t.virtual_timer.is_active() || t.prof.is_active() || t.posix.counts_cpu())
        });
        if counts_cpu {
            for cpu in 0..MAX_CPUS {
                if let Some(tid) = self.cpu_state[cpu].current_thread {
                    if let Some(thread) = self.get_thread(tid) {
                        thread.charge_timer_cpu();
                    }
                }
            }
        }
        for index in 0..self.signal_timer_groups.len() {
            let (Some(group), Some(cpu)) = (self.signal_timer_groups[index].0.upgrade(), self.signal_timer_groups[index].1.upgrade()) else { continue; };
            let (user_ns, system_ns) = cpu.split_ns();
            if self.expire_posix_timers(&group, user_ns.saturating_add(system_ns)) {
                self.wake_posix_timer_recipients(&group);
            }
            let user = user_ns / 1000;
            let system = system_ns / 1000;
            let pending = [
                (group.real.expire(wall), crate::signal::constants::SIGALRM),
                (group.virtual_timer.expire_cpu(user), crate::signal::constants::SIGVTALRM),
                (group.prof.expire_cpu(user.saturating_add(system)), crate::signal::constants::SIGPROF),
            ];
            for (expired, sig) in pending {
                if !expired { continue; }
                let bit = crate::signal::constants::sig_mask(sig);
                let member = |t: &&Box<Thread>| t.state != ThreadState::Terminated
                    && t.signal_timers.as_ref().is_some_and(|timers| alloc::sync::Arc::ptr_eq(timers, &group));
                let recipient = self.threads.iter().filter(member).find(|t| {
                    (!t.signals.blocked.load(Ordering::Relaxed) | t.signals.wait_set.load(Ordering::Acquire)) & bit != 0
                }).or_else(|| self.threads.iter().find(member)).map(|t| t.id);
                if let Some(recipient) = recipient {
                    let target = self.get_thread_mut(recipient).unwrap();
                    target.signals.timer_pending.fetch_or(bit, Ordering::Release);
                    let eligible = ((!target.signals.blocked.load(Ordering::Relaxed)
                        | target.signals.wait_set.load(Ordering::Acquire)) & bit) != 0;
                    if eligible {
                        self.unblock_for_signal(recipient);
                        self.unblock_for_child_exit(recipient);
                    }
                }
            }
        }
    }

    /// Expire `group`'s POSIX timers, given its process's CPU time. Each
    /// newly generated signal goes to the thread SIGEV_THREAD_ID names, or to
    /// a thread of the process that has it unblocked or waits for it, else to
    /// any. Returns true when a signal became due.
    fn expire_posix_timers(&self, group: &alloc::sync::Arc<crate::signal::IntervalTimers>, process_cpu: u64) -> bool {
        if !group.posix.is_active() {
            return false;
        }
        let now = crate::signal::timers::Now::read(process_cpu);
        let member = |t: &&Box<Thread>| t.state != ThreadState::Terminated
            && t.signal_timers.as_ref().is_some_and(|timers| alloc::sync::Arc::ptr_eq(timers, group));
        group.posix.expire(&now, |thread, sig| {
            let bit = crate::signal::constants::sig_mask(sig);
            let accepts = |t: &&Box<Thread>| {
                (!t.signals.blocked.load(Ordering::Relaxed) | t.signals.wait_set.load(Ordering::Acquire)) & bit != 0
            };
            let chosen = match thread {
                Some(tid) => self.threads.iter().filter(member).find(|t| t.id == tid),
                None => self.threads.iter().filter(member).find(accepts).or_else(|| self.threads.iter().find(member)),
            };
            chosen.map(|t| &*t.signals)
        })
    }

    /// Wake the threads of `group`'s process that a POSIX timer signal just
    /// became due for and that have it unblocked or wait for it.
    fn wake_posix_timer_recipients(&mut self, group: &alloc::sync::Arc<crate::signal::IntervalTimers>) {
        let mut index = 0;
        while index < self.threads.len() {
            let thread = &self.threads[index];
            index += 1;
            let due = thread.signals.posix_pending.load(Ordering::Acquire);
            let accepted = (!thread.signals.blocked.load(Ordering::Relaxed) | thread.signals.wait_set.load(Ordering::Acquire)) & due;
            if accepted == 0
                || thread.state == ThreadState::Terminated
                || !thread.signal_timers.as_ref().is_some_and(|timers| alloc::sync::Arc::ptr_eq(timers, group))
            {
                continue;
            }
            let id = thread.id;
            self.unblock_for_signal(id);
            self.unblock_for_child_exit(id);
        }
    }

    /// Wake expired sleep and I/O deadlines from the min-heap. Stale entries
    /// are validated against the thread's current wait before they can wake it.
    /// Record what popping the heap entry (`wake_time`, `tid`) saw, before
    /// anything is decided with it, against the wait whose deadline the entry
    /// carries. A popped entry for the current wait whose wake_time_ns has
    /// already been cleared makes the pop a no-op, and a timed wait that was
    /// relying on it stays blocked with its deadline in the past. That is the
    /// fact the futex timed-wait record needs (#608 F4). An entry with any
    /// other deadline was left by an earlier wait and is only counted.
    fn note_timer_pop(&mut self, wake_time: u64, tid: u64) {
        if let Some(thread) = self.get_thread_mut(tid) {
            let wake_time_set = thread.wake_time_ns == Some(wake_time);
            if let Some(record) = thread.timer_pop.as_mut() {
                if record.deadline_ns == wake_time {
                    record.own_entry = if wake_time_set {
                        TimerPop::WakeTimeSet
                    } else {
                        TimerPop::WakeTimeCleared
                    };
                } else {
                    record.stale_entries = record.stale_entries.saturating_add(1);
                }
            }
        }
    }

    /// Whether the heap entry (`wake_time`, `tid`) still times out a wait:
    /// its thread is in a timed wait with that deadline. A completed wait
    /// leaves its old heap entry behind, and it cannot expire a subsequent
    /// wait on the same thread.
    fn timer_entry_live(&self, wake_time: u64, tid: u64) -> bool {
        self.get_thread(tid).is_some_and(|thread| {
            (matches!(thread.state, ThreadState::BlockedOnTimer)
                || (thread.state == ThreadState::BlockedOnIO && thread.wake_time_ns.is_some()))
                && thread.wake_time_ns == Some(wake_time)
        })
    }

    /// Whether a CPU's timer heap still holds the entry (`wake_time`, `tid`),
    /// for the stale-entry boot oracle's precondition.
    #[cfg(feature = "boot_tests")]
    pub(crate) fn timer_heap_holds_for_gate(&self, wake_time: u64, tid: u64) -> bool {
        self.timer_heap.heaps.iter().any(|heap| heap.holds(Reverse((wake_time, tid))))
    }

    /// Room for `extra` more entries in the current CPU's timer heap, so the
    /// stale-entry boot oracle's own pushes do not compact it (a compaction
    /// drops dead entries with no pop record). False when the room could not
    /// be allocated.
    #[cfg(feature = "boot_tests")]
    pub(crate) fn reserve_timer_room_for_gate(&mut self, extra: usize) -> bool {
        let cpu = Self::current_cpu_id().min(MAX_CPUS - 1);
        self.timer_heap.heaps[cpu].reserve_more(extra).is_ok()
    }

    /// Add a deadline of a thread blocking on `cpu` to that CPU's heap, in
    /// the room admission reserved for it (#3369): a full heap first drops
    /// the entries `timer_entry_live` rejects.
    fn push_deadline(&mut self, cpu: usize, entry: Reverse<(u64, u64)>) {
        let cpu = cpu.min(MAX_CPUS - 1);
        let mut heap = core::mem::replace(&mut self.timer_heap.heaps[cpu], DeadlineHeap::new());
        heap.push(entry, |wake_time, tid| self.timer_entry_live(wake_time, tid));
        self.timer_heap.heaps[cpu] = heap;
    }

    pub fn wake_expired_timers(&mut self) {
        let (secs, nanos) = crate::time::get_monotonic_time_ns();
        let now_ns = secs as u64 * 1_000_000_000 + nanos as u64;

        self.wake_signal_timers();

        // Pop all expired entries from the min-heap
        while let Some(&Reverse((wake_time, tid))) = self.timer_heap.peek() {
            if wake_time > now_ns {
                break; // All remaining entries are in the future
            }
            self.timer_heap.pop();
            self.note_timer_pop(wake_time, tid);

            // Validate: thread might have been woken already (by ISR, signal, etc.)
            // or terminated. Only process if still in a timed-wait state with a
            // wake_time set.
            if !self.timer_entry_live(wake_time, tid) {
                continue; // Stale entry — thread already woken or terminated
            }

            // SMP safety: Don't add to ready_queue if thread is currently
            // running on any CPU. Same protection as unblock() — a thread
            // in BlockedOnTimer state might still be executing its WFI poll
            // loop (e.g., sys_poll, sys_nanosleep). Adding it to the
            // ready_queue would allow another CPU to dispatch it, causing
            // double-scheduling: two CPUs executing the same thread with
            // the same kernel stack, leading to context corruption and
            // crashes (ELR=0x0, SPSR corruption).
            //
            // The CPU running the thread will detect the state change
            // (BlockedOnTimer → Ready) when its poll loop checks the thread
            // state after waking from WFI. If the thread is context-switched
            // out before detecting it, DEFERRED_REQUEUE will properly add it
            // to the ready_queue when the kernel stack is free.
            let is_current_on_any_cpu =
                (0..MAX_CPUS).any(|cpu| self.cpu_state[cpu].current_thread == Some(tid));
            if is_current_on_any_cpu {
                // Still update state so the running thread detects the change,
                // but don't clear blocked_in_syscall — the running thread
                // manages this flag itself when it detects the state change.
                if let Some(thread) = self.get_thread_mut(tid) {
                    let was_blocked_on_io = thread.state == ThreadState::BlockedOnIO;
                    if was_blocked_on_io {
                        crate::task::park::arrive_timeout(thread);
                    }
                    #[cfg(target_arch = "aarch64")]
                    thread.wait_site.clear();
                    thread.state = ThreadState::Ready;
                    WAKE_SITE_TIMER.fetch_add(1, Ordering::Relaxed);
                    record_ready_site(tid, READY_SITE_TIMER);
                    ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
                    thread.wake_time_ns = None;
                    if !was_blocked_on_io {
                        thread.blocked_in_syscall = false;
                    }
                    trace_sched_diag(
                        TRACE_SCHED_DIAG_WAKE_TIMER_CURRENT,
                        tid,
                        tid,
                        0,
                        ((was_blocked_on_io as u32) << 31) | self.ready_queue_length() as u32,
                    );
                }
                // The state change alone cannot release a foreign CPU's
                // syscall halt loop. Wake its hardware wait, as unblock does,
                // while leaving the thread exclusively current on that CPU.
                if let Some(cpu) = (0..MAX_CPUS).find(|&cpu| self.cpu_state[cpu].current_thread == Some(tid)) {
                    #[cfg(target_arch = "aarch64")]
                    self.send_resched_ipi_to_cpu(cpu);
                    #[cfg(target_arch = "x86_64")]
                    self.wake_cpu_for_current_thread(cpu);
                }
                continue;
            }

            // SMP safety: Don't add to ready_queue if thread was just
            // context-switched out and the old CPU's ERET hasn't completed.
            // The deferred requeue will add it when the kernel stack is free.
            #[cfg(target_arch = "aarch64")]
            let in_deferred_requeue = self.is_in_deferred_requeue(tid);
            #[cfg(not(target_arch = "aarch64"))]
            let in_deferred_requeue = false;

            let is_idle = tid == self.cpu_state[Self::current_cpu_id()].idle_thread;
            let already_queued = self.per_cpu_queues.iter().any(|q| q.contains(&tid));

            if let Some(thread) = self.get_thread_mut(tid) {
                let was_blocked_on_io = thread.state == ThreadState::BlockedOnIO;
                if was_blocked_on_io {
                    crate::task::park::arrive_timeout(thread);
                }
                #[cfg(target_arch = "aarch64")]
                thread.wait_site.clear();
                thread.state = ThreadState::Ready;
                WAKE_SITE_TIMER.fetch_add(1, Ordering::Relaxed);
                record_ready_site(tid, READY_SITE_TIMER);
                thread.wake_time_ns = None;

                // Timer-driven I/O wakeups resume back into wait_timeout() so
                // blocked_in_syscall must stay set until the waiter consumes
                // the wake reason. Ordinary BlockedOnTimer sleeps clear it here.
                if !was_blocked_on_io {
                    thread.blocked_in_syscall = false;
                }

                if !in_deferred_requeue && !is_idle && !already_queued {
                    if let Some(target) = self.find_target_cpu_for_wakeup(tid) {
                        trace_sched_diag(
                            TRACE_SCHED_DIAG_WAKE_TIMER_ENQUEUE,
                            tid,
                            tid,
                            target as u64,
                            ((was_blocked_on_io as u32) << 31)
                                | ((target as u32 & 0xF) << 16)
                                | self.ready_queue_length() as u32,
                        );
                        // #766: HEAD, not tail. An entry reaches this line
                        // only after the loop above read its `wake_time` as no
                        // later than `now`, so a thread enqueued here is one
                        // whose deadline has ALREADY passed -- the question
                        // left is how long it waits on top of that. A tail
                        // enqueue answers "one full round robin" on the selected
                        // CPU: the woken thread shares that CPU's ready queue and
                        // waits for the threads ahead of it to exhaust their
                        // own quanta before it is selected. #766 measured that
                        // as a wake-to-dispatch overrun of p90 2592 ms and max
                        // 10318 ms over 324 trials.
                        //
                        // Placing a late wake at the head bounds the wait by
                        // the CURRENT thread's remaining quantum instead of by
                        // the whole queue's: the pass that runs this function
                        // is `schedule()`'s own, and its selection loop pops
                        // the front of this queue a few lines later.
                        //
                        // This does not change the quantum policy for ordinary
                        // preemption: the outgoing thread is still re-enqueued
                        // at the TAIL by `schedule()`. A promoted thread that
                        // runs out its quantum goes to the tail too, but one
                        // that sleeps again at once is late again by the next
                        // pass, so unbounded promotion let a few such threads
                        // take the dispatches and starve the rest of the queue.
                        // `timer_wake_promotion_open` bounds it: one promoted
                        // thread at a time per CPU, and no two promoted
                        // dispatches in a row. A wake that finds promotion
                        // closed goes to the tail.
                        //
                        // Not claimed: deadline order among threads promoted in
                        // the SAME pass. The heap pops earliest-deadline-first
                        // and each pop goes to the front, so a pass that
                        // promotes several reverses their order relative to
                        // one another. They are already late, and a promoted
                        // thread does not wait on the others' quanta, so the
                        // property this change is for is unaffected;
                        // earliest-deadline dispatch is a different change with
                        // its own evidence.
                        //
                        // Cost on the path: one `VecDeque::push_front` or
                        // `push_back` (both O(1) on a ring buffer) plus one
                        // relaxed increment and a scan of the target queue for
                        // the outstanding promoted thread. No lock, no
                        // allocation, no formatting, no I/O.
                        // A real-time thread is never promoted: it goes
                        // behind the threads of its priority already
                        // runnable, which a selection pass takes in rank
                        // order anyway (#1320).
                        let ranked_above_default = POLICIES_IN_USE.load(Ordering::Acquire)
                            && self.sched_rank(tid) > SchedPolicy::DEFAULT.rank();
                        if !ranked_above_default && self.timer_wake_promotion_open(target) {
                            self.per_cpu_queues[target].push_front(tid);
                            self.cpu_state[target].promoted_wake = Some(tid);
                        } else {
                            self.per_cpu_queues[target].push_back(tid);
                        }
                        // Discovery must preempt even a busy destination;
                        // otherwise its remaining quantum delays this deadline.
                        self.send_resched_ipi_to_cpu(target);
                        ENQUEUE_TIMER_WAKE.fetch_add(1, Ordering::Relaxed);
                        ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);
                    } else {
                        self.hold_pinned_wake_for_home(tid);
                    }
                } else if in_deferred_requeue {
                    trace_sched_diag(
                        TRACE_SCHED_DIAG_WAKE_TIMER_DEFERRED,
                        tid,
                        tid,
                        0,
                        ((was_blocked_on_io as u32) << 31) | self.ready_queue_length() as u32,
                    );
                    ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
                } else if already_queued {
                    trace_sched_diag(
                        TRACE_SCHED_DIAG_WAKE_TIMER_ALREADY_QUEUED,
                        tid,
                        tid,
                        0,
                        ((was_blocked_on_io as u32) << 31) | self.ready_queue_length() as u32,
                    );
                    ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.publish_timer_deadline();
    }

    /// Terminate the current thread
    #[allow(dead_code)]
    pub fn terminate_current(&mut self) {
        if let Some(current) = self.current_thread_mut() {
            current.charge_cpu_if_running(crate::time::get_cpu_ticks());
            current.set_terminated();
            // Don't put back in ready queue
        }
        let cpu = Self::current_cpu_id();
        #[cfg(target_arch = "aarch64")]
        {
            let old_val = self.cpu_state[cpu].current_thread.unwrap_or(0xDEAD);
            record_cpu_state_change(cpu, 17, old_val, 0xDEAD);
        }
        self.cpu_state[cpu].current_thread = None;
    }

    /// Check if scheduler has any runnable threads
    pub fn has_runnable_threads(&self) -> bool {
        self.per_cpu_queues.iter().any(|q| !q.is_empty())
            || self.cpu_state[Self::current_cpu_id()]
                .current_thread
                .map_or(false, |id| {
                    self.get_thread(id).map_or(false, |t| t.is_runnable())
                })
    }

    /// Whether the scheduler has work, now or once a wake arrives: a queued
    /// thread, a thread other than a CPU's idle thread running on any CPU, or
    /// a live user thread blocked until a wake. With several CPUs online the
    /// threads queued before this is asked have usually run on the other CPUs
    /// already and are waiting, so neither the queues nor the CPUs need show
    /// the work that exists.
    pub fn has_schedulable_work(&self) -> bool {
        self.has_runnable_threads()
            || self.has_userspace_threads()
            || self.cpu_state.iter().any(|state| {
                state.current_thread.is_some_and(|id| {
                    id != state.idle_thread
                        && self.get_thread(id).is_some_and(|thread| {
                            matches!(thread.state, ThreadState::Ready | ThreadState::Running)
                        })
                })
            })
    }

    /// Check if scheduler has any userspace threads (ready, running, or blocked)
    pub fn has_userspace_threads(&self) -> bool {
        self.threads.iter().any(|t| {
            // Exclude all idle threads (one per CPU)
            !self.cpu_state.iter().any(|cs| cs.idle_thread == t.id())
                && t.privilege == super::thread::ThreadPrivilege::User
                && t.state != super::thread::ThreadState::Terminated
        })
    }

    /// Check for a live userspace thread other than the one completing exit.
    #[cfg(target_arch = "aarch64")]
    pub fn has_userspace_threads_other_than(&self, exiting_thread_id: u64) -> bool {
        self.threads.iter().any(|thread| {
            thread.id() != exiting_thread_id
                && !self
                    .cpu_state
                    .iter()
                    .any(|state| state.idle_thread == thread.id())
                && thread.privilege == super::thread::ThreadPrivilege::User
                && thread.state != ThreadState::Terminated
        })
    }

    /// Claim every thread of `owner_pid` for an immediate kill, or none of
    /// them: when one is inside a kill-custody section (`KillCustody`) the
    /// kill must wait for that section to close, and nothing is claimed.
    pub fn claim_process_threads_for_kill(&mut self, owner_pid: u64) -> bool {
        let owned = |thread: &&Box<Thread>| thread.owner_pid == Some(owner_pid);
        if self.threads.iter().filter(owned).any(|thread| thread.in_kill_custody()) {
            return false;
        }
        // A thread running on another CPU can still open a section between
        // the check and its claim; that claim fails and the others are undone.
        let mut claimed = 0;
        for thread in self.threads.iter().filter(owned) {
            if !thread.claim_for_kill() {
                for thread in self.threads.iter().filter(owned).take(claimed) {
                    thread.release_kill_claim();
                }
                return false;
            }
            claimed += 1;
        }
        true
    }

    /// Wake every blocked thread of `owner_pid` for a SIGKILL left pending
    /// because one of them is inside a kill-custody section, and mark each so
    /// that it does not sleep again (`Thread::mark_kill_pending`). Each syscall
    /// wait checks for an interrupting signal when it runs, so the thread
    /// returns from its syscall and dies there, as Linux's signal_wake_up
    /// wakes a fatally signalled task's interruptible and killable sleeps.
    pub fn wake_process_threads_for_kill(&mut self, owner_pid: u64) {
        for index in 0..self.threads.len() {
            let (thread_id, state) = {
                let thread = &self.threads[index];
                if thread.owner_pid != Some(owner_pid) {
                    continue;
                }
                thread.mark_kill_pending();
                (thread.id(), thread.state)
            };
            match state {
                ThreadState::BlockedOnChildExit => self.unblock_for_child_exit(thread_id),
                ThreadState::BlockedOnTimer => {
                    self.unblock(thread_id);
                }
                ThreadState::Blocked | ThreadState::BlockedOnSignal | ThreadState::BlockedOnIO => {
                    self.unblock_for_signal(thread_id)
                }
                ThreadState::Running | ThreadState::Ready | ThreadState::Terminated => {}
            }
        }
    }

    /// Observe the exit kick of every victim `terminate_process_threads` has
    /// watched and no peer has yet observed. Every scheduling pass runs this,
    /// and the kick's reschedule request makes every peer run one after the
    /// publication, so a peer observes the kick whatever became of the
    /// victim's threads: one that left its CPU before the publication, one
    /// that was queued when the kill came, or a token on a queue no peer
    /// looks at (#1413). A bucket is released once the kick is observed, or
    /// once a later publication has displaced it.
    fn observe_watched_exit_kicks(&mut self) {
        // x86_64: the watch is kept outside the scheduler, observed and
        // released without a lock (`rq::observe_exit_kicks`).
        #[cfg(target_arch = "x86_64")]
        if rq::is_live(self) {
            rq::observe_exit_kicks();
            return;
        }
        let mut watched = self.exit_kick_watched;
        while watched != 0 {
            let bucket = watched.trailing_zeros() as usize;
            watched &= watched - 1;
            let (pid, since) = self.exit_kick_watch[bucket];
            if observe_exit_kick(pid)
                || crate::tracing::providers::teardown::EXIT_KICK_SLOTS[bucket]
                    .superseded_for(pid, since)
            {
                self.exit_kick_watched &= !(1 << bucket);
            }
        }
    }

    /// Make every scheduler-owned thread for a process non-runnable.
    pub fn terminate_process_threads(&mut self, owner_pid: u64) {
        crate::tracing::providers::teardown::record_quarantine(owner_pid);
        {
            use crate::tracing::providers::teardown::{EXIT_KICK_BUCKETS, EXIT_KICK_SLOTS};
            const _: () = assert!(EXIT_KICK_BUCKETS <= u64::BITS as usize);
            let bucket = owner_pid as usize % EXIT_KICK_BUCKETS;
            #[cfg(target_arch = "x86_64")]
            let outside = rq::is_live(self);
            #[cfg(not(target_arch = "x86_64"))]
            let outside = false;
            if outside {
                #[cfg(target_arch = "x86_64")]
                rq::watch_exit_kick(bucket, owner_pid, EXIT_KICK_SLOTS[bucket].generation());
            } else {
                self.exit_kick_watch[bucket] = (owner_pid, EXIT_KICK_SLOTS[bucket].generation());
                self.exit_kick_watched |= 1 << bucket;
            }
        }
        if crate::process::process_manager_held_on_current_cpu() {
            crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_LOCK_ORDER_SUSPECT);
        }
        // Preserve one scheduler-visible quarantine token per victim thread. A
        // peer can take SCHEDULER in the intentional gap before EXIT_KICK is
        // published; a pre-publication decline requeues this token. The kick
        // itself is observed through the watch above, whichever queue the
        // token is on; a token stops being declined once that has happened.
        let online_cpus = self.online_cpu_count();
        let now = crate::time::get_cpu_ticks();
        for index in 0..self.threads.len() {
            let thread_id = {
                let thread = &mut self.threads[index];
                if thread.owner_pid != Some(owner_pid) {
                    continue;
                }
                // A victim running on a CPU keeps the time it ran up to the
                // kill, charged before its row can be reaped.
                thread.charge_cpu_if_running(now);
                thread.set_terminated();
                thread.id()
            };
            if !self
                .per_cpu_queues
                .iter()
                .any(|queue| queue.contains(&thread_id))
            {
                // A quarantine pass may not allocate while SCHEDULER is held.
                // A running thread was previously popped from a queue, so the
                // normal path has retained capacity for this token. If every
                // queue is genuinely full, the watch above still observes
                // the kick.
                if let Some(target) = (0..online_cpus)
                    .filter(|&cpu| {
                        self.per_cpu_queues[cpu].len() < self.per_cpu_queues[cpu].capacity()
                    })
                    .min_by_key(|&cpu| self.per_cpu_queues[cpu].len())
                {
                    // Slice 3e: the pin is consulted here as at the other 10
                    // sites, and its answer is "no constraint" on 1 of 1 arm
                    // reachable from this loop -- the loop above has just
                    // published `Terminated`, and the guard's second test
                    // declines for a terminated thread because a pin
                    // constrains where a thread runs. That is what keeps this
                    // token on a queue with spare capacity, which the
                    // no-allocation rule above requires.
                    if !self.retain_cpu_affine_thread(thread_id, target) {
                        self.per_cpu_queues[target].push_back(thread_id);
                    }
                }
            }
        }
    }

    /// Remove a thread from all per-CPU queues (used when blocking)
    pub fn remove_from_ready_queue(&mut self, thread_id: u64) {
        for q in self.per_cpu_queues.iter_mut() {
            q.retain(|&id| id != thread_id);
        }
    }

    /// Whether this CPU has a thread queued to run, or a pinned wake held for
    /// it.
    pub fn has_queued_work_here(&self) -> bool {
        let cpu = Self::current_cpu_id();
        cpu < MAX_CPUS
            && (!self.per_cpu_queues[cpu].is_empty()
                || PINNED_HOLDS_OUTSTANDING[cpu].load(Ordering::Relaxed) != 0)
    }

    /// Get the total ready queue length across all CPUs (for tracing)
    pub fn ready_queue_length(&self) -> usize {
        self.per_cpu_queues.iter().map(|q| q.len()).sum()
    }

    /// Find which CPU this thread last ran on, or the least-loaded CPU if unknown.
    /// Used by wakeup paths for cache-affinity routing.
    ///
    /// A `None` result reports an unacceptable target: the thread is pinned to
    /// a CPU that is offline or has stopped dispatching, and its pin is the
    /// kind that must not be honoured by migration. The caller holds the wake
    /// for that CPU; it does not discard it.
    /// claim-lint:ok: the placement rule, and the three mutation legs that
    /// redden on it, are in tests/loopback_pump_structure.rs
    fn find_target_cpu_for_wakeup(&mut self, tid: u64) -> Option<usize> {
        let current_cpu = Self::current_cpu_id();
        if let Some(pin) = self.wake_thread_ref(tid).and_then(|thread| thread.cpu_affinity) {
            // The pinned CPU is a placement decision like the other arms in
            // this function, so it is judged by the same liveness filter: a
            // wake is not routed onto a CPU the scheduler has already
            // classified as not accepting wakeups.
            //
            // The one exception is the CPU running this code. A per-CPU
            // worker's wake comes from its own CPU -- the softirq wake runs on
            // the IRQ-exit path -- and there cpu_accepts_wakeups falls through
            // to the staleness test, because arch_can_dispatch_here() is false
            // inside a handler. That test asks whether this CPU has entered the
            // scheduler in the last CPU_STALL_TICKS, which is the wrong
            // question for a CPU that is demonstrably executing. A pinned
            // thread has no alternative placement anyway, so the liveness
            // filter is doing its job on the case it exists for: a FOREIGN home
            // CPU that has stopped dispatching.
            let home_is_this_cpu = pin.cpu == current_cpu;
            if pin.cpu < self.online_cpu_count()
                && (home_is_this_cpu || self.cpu_accepts_wakeups(pin.cpu))
            {
                self.end_pin_relocation(tid);
                return Some(pin.cpu);
            }
            // The home CPU cannot take it, and here the two pin kinds part
            // company. A per-CPU worker services that CPU's per-CPU state, so
            // running it elsewhere would read the wrong state: refuse the
            // placement, and the caller holds the wake FOR the home CPU rather
            // than consuming it.
            if pin.per_cpu_worker {
                return None;
            }
            // A hold pen is placement only, released by whoever set it. Holding
            // its wake would strand whatever the pen is holding, so the pin is
            // overridden and the thread is placed where it can run. Doing that
            // in silence is the state slice 3c left representable, so it is
            // counted and both gates fail on it.
            PINNED_HOLD_PEN_MIGRATED.fetch_add(1, Ordering::Relaxed);
        }
        // If the thread is still "current" on a CPU, use that CPU (affinity).
        for cpu in 0..MAX_CPUS {
            if self.cpu_state[cpu].current_thread == Some(tid) {
                return Some(cpu);
            }
        }
        // Otherwise pick the least-loaded CPU, by the same key as
        // `least_loaded_cpu`.
        Some(
            (0..self.online_cpu_count())
                .filter(|&cpu| self.cpu_accepts_wakeups(cpu))
                .min_by_key(|&cpu| (self.cpu_load(cpu), cpu != current_cpu))
                .unwrap_or(current_cpu),
        )
    }

    /// Hold a per-CPU worker's wake for its home CPU, which is not dispatching.
    ///
    /// The receiver is `&self`, and that is the point rather than a detail: a
    /// hold cannot write thread state and cannot write a queue, so it cannot
    /// undo the `Ready` its caller has just published, cannot collapse the
    /// blocked kind the thread woke from having, and cannot reverse a
    /// publication some other path made.
    ///
    /// 5 of 5 callers reach this after establishing that the thread is `Ready`,
    /// is current on no CPU, is not in a deferred requeue, and is on no per-CPU
    /// queue -- so there is nothing to remove, and the wake is intact and
    /// waiting.
    /// claim-lint:ok: 5 of 5 call sites are the `else` arm of a placement whose
    /// guard is `!already_queued` and whose current-CPU test has already
    /// passed, counted by grep over this file in this round
    ///
    /// `deliver_pinned_wakes_for_this_cpu` is what ends the hold: the home CPU,
    /// on its next scheduler entry, finds the thread in exactly that shape and
    /// queues it. Until then the thread is genuinely unreachable, and the
    /// strand oracle is left free to say so -- a per-CPU worker whose home CPU
    /// has stopped dispatching IS stranded, and no reachability dimension is
    /// added here to talk it out of reporting one.
    ///
    /// It writes no pin either. `Thread::cpu_affinity` exists in two copies --
    /// the process-table row and the scheduler's publication clone -- so a hold
    /// that cleared one would leave the other naming a CPU the thread is not
    /// pinned to.
    fn hold_pinned_wake_for_home(&self, thread_id: u64) {
        let home = self
            .wake_thread_ref(thread_id)
            .and_then(|thread| thread.cpu_affinity)
            .map(|pin| pin.cpu)
            .unwrap_or(usize::MAX);
        if rq::is_live(self) {
            note_pinned_hold(thread_id, home);
            return;
        }
        if home < MAX_CPUS {
            PINNED_HOLDS_OUTSTANDING[home].fetch_add(1, Ordering::Relaxed);
        }
        // Even the injected hold needs the real credit and home scan.
        #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
        if super::window_pin::held(thread_id, Self::current_cpu_id(), home) {
            return;
        }
        let holds = PINNED_HOME_CPU_UNAVAILABLE.fetch_add(1, Ordering::Relaxed) + 1;
        if !PINNED_HOME_CPU_UNAVAILABLE_MARKED.swap(true, Ordering::Relaxed) {
            // The logger would deadlock under the masked scheduler lock.
            // Identify the first affected worker and its unavailable home.
            let mut line = crate::tracing::output::Record::new();
            line.text("[PINNED_HOME_CPU_UNAVAILABLE:first:tid=");
            line.dec(thread_id);
            line.text(":home=");
            line.dec(home as u64);
            line.text(":cpu=");
            line.dec(Self::current_cpu_id() as u64);
            line.text(":count=");
            line.dec(holds);
            line.text("]\r\n");
        }
    }

    /// Whether `tid` is a wake this CPU is holding, in the exact shape
    /// `hold_pinned_wake_for_home` leaves behind.
    ///
    /// Derive this from live state so a wake, requeue or termination cannot
    /// leave a stale entry in a separate list. Check the same reachability
    /// dimensions as the strand oracle
    /// -- queued, current, previous, pending_next, deferred -- plus the pin.
    /// claim-lint:ok: 5 of 5 dimensions of `reachability_dimensions` in this
    /// file are tested here, counted by reading both lists in this round
    fn pinned_wake_is_waiting_here(&self, tid: u64, cpu: usize) -> bool {
        let Some(thread) = self.get_thread(tid) else {
            return false;
        };
        if thread.state != ThreadState::Ready {
            return false;
        }
        let Some(pin) = thread.cpu_affinity else {
            return false;
        };
        if !pin.per_cpu_worker || pin.cpu != cpu {
            return false;
        }
        if self.per_cpu_queues.iter().any(|queue| queue.contains(&tid)) {
            return false;
        }
        if self.cpu_state.iter().any(|state| {
            state.current_thread == Some(tid)
                || state.previous_thread == Some(tid)
                || state.pending_next == Some(tid)
        }) {
            return false;
        }
        #[cfg(target_arch = "aarch64")]
        if self.is_in_deferred_requeue(tid) {
            return false;
        }
        true
    }

    /// Place any wake this CPU is holding for a per-CPU worker pinned to it.
    ///
    /// This is the re-arm. `hold_pinned_wake_for_home` refuses a placement
    /// without consuming the wake; this runs at both scheduler entry points,
    /// which is the event "the home CPU is dispatching again", and completes
    /// the placement that was refused. A held wake therefore needs no later
    /// wake to rescue it -- which matters, because the wake that was refused
    /// may have been the only one its waiter was ever going to get.
    ///
    /// The scan runs only while this CPU has outstanding holds, so a hold for
    /// one CPU does not make every later scheduler entry on every CPU walk the
    /// thread table. One full pass under the scheduler lock queues every wake
    /// held here; a hold whose wake another path already placed, terminated or
    /// requeued has nothing left to deliver. Either way the pass resolves all
    /// of this CPU's holds, so it clears them. A thread that later returns to
    /// the held shape gets there through a placement that holds again.
    fn deliver_pinned_wakes_for_this_cpu(&mut self) {
        if rq::is_live(self) {
            return;
        }
        let cpu = Self::current_cpu_id();
        if PINNED_HOLDS_OUTSTANDING[cpu].load(Ordering::Relaxed) == 0 {
            return;
        }
        let mut index = 0;
        while index < self.threads.len() {
            let tid = self.threads[index].id();
            index += 1;
            if !self.pinned_wake_is_waiting_here(tid, cpu) {
                continue;
            }
            if let Some(pin) = self.threads[index - 1].cpu_affinity.as_mut() {
                pin.relocating = false;
            }
            self.per_cpu_queues[cpu].push_back(tid);
            #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
            let injected = super::window_pin::delivered(tid, cpu);
            #[cfg(not(all(feature = "boot_tests", target_arch = "aarch64")))]
            let injected = false;
            if !injected {
                PINNED_WAKES_DELIVERED.fetch_add(1, Ordering::Relaxed);
            }
            ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);
        }
        PINNED_HOLDS_OUTSTANDING[cpu].store(0, Ordering::Relaxed);
    }

    /// Keep a CPU-pinned thread on the CPU its pin names, instead of letting a
    /// migration site move it somewhere else.
    ///
    /// Rescue pops first consult `retain_pinned_worker_on_source_queue` to
    /// restore workers already on their online home. Candidates it declines
    /// reach this guard, as do the migration census' other placement paths.
    /// The answer decides whether the caller's proposed placement stands:
    ///
    /// * `false` lets the caller place the thread as proposed.
    /// * `true` means the guard queued or held it for its home CPU.
    ///   The caller must not place it again.
    ///
    /// A `per_cpu_worker` services CPU-local state. If its CPU cannot take
    /// work now, the guard must preserve the placement until it can.
    /// claim-lint:ok: 11 of 11 sites of the slice 3d census call this before
    /// their push, counted by
    /// `tests/loopback_pump_structure.rs::pin_blind_migration_census_matches_the_slice_3e_table`
    ///
    /// 0 locks are taken and 0 allocations are made beyond the `VecDeque`
    /// growth the caller's own `push_back` would have caused on the queue it
    /// chose: this runs under the scheduler lock the caller already holds.
    ///
    /// The cost at a site on a kernel that has stamped no pin is 1 relaxed load
    /// and 1 compare, not a thread lookup. `CPU_PINS_STAMPED` counts the
    /// `CpuPin` values its constructors have built, so a 0 reading says 0
    /// threads carry a pin and the guard has nothing to decide -- the same
    /// shape `deliver_pinned_wakes_for_this_cpu` uses to skip its own scan.
    /// claim-lint:ok: every `CpuPin` constructor increments that counter,
    /// pinned by
    /// `tests/loopback_pump_structure.rs::every_cpu_pin_is_minted_by_a_counting_constructor`
    fn retain_cpu_affine_thread(&mut self, thread_id: u64, taking_cpu: usize) -> bool {
        // The constant-cost arm. It is not an approximation of the arms below:
        // each of those answers `false` for a thread with no pin, and on a 0
        // reading no thread can hold one, so this returns the answer the full
        // path would return -- without the linear search of `self.threads`
        // that reaching it site by site would cost.
        if super::thread::CPU_PINS_STAMPED.load(Ordering::Relaxed) == 0 {
            return false;
        }
        let Some(thread) = self.get_thread(thread_id) else {
            return false;
        };
        let state = thread.state;
        let affinity = thread.cpu_affinity;
        #[cfg(target_arch = "aarch64")]
        let saved_sp = thread.context.sp;

        // A pin constrains where a thread RUNS. A `Terminated` thread has 0
        // CPUs it can run on: the dispatch loop is the 1 admission point in
        // this file and it refuses a `Terminated` candidate on each of the
        // queues it pops from, so the pin is read here and correctly reports no
        // constraint. This is what keeps the teardown quarantine in
        // `terminate_process_threads` placing its token on a queue with spare
        // capacity, which it must, because a quarantine pass may not allocate
        // while SCHEDULER is held.
        // claim-lint:ok: 4 of 4 pop-and-admit loops in `schedule` and
        // `schedule_deferred_requeue` test `state == ThreadState::Terminated`
        // before breaking to a dispatch
        if state == ThreadState::Terminated {
            return false;
        }
        let Some(pin) = affinity else {
            return false;
        };
        if !pin.per_cpu_worker {
            // Slice 3d ruling M1: a hold pen is placement only, released by
            // whoever set it, so a migration site may override it -- holding it
            // would strand whatever the pen is holding. Overriding it in
            // silence is the state that ruling forbade, so it is counted and
            // both aarch64 gates fail on the count.
            if pin.cpu != taking_cpu {
                PINNED_HOLD_PEN_MIGRATED.fetch_add(1, Ordering::Relaxed);
            }
            return false;
        }
        if pin.cpu == taking_cpu {
            // The destination the caller chose IS the home CPU: 0 CPUs are
            // crossed, so there is no migration to refuse. A move the pin
            // asked for ends here too: the thread is being placed at home.
            if pin.relocating {
                self.end_pin_relocation(thread_id);
            }
            return false;
        }
        if pin.cpu >= self.online_cpu_count() {
            // Count and clear even an injected pin if its home is offline.
            // Leaving it in place would name a queue that cannot dispatch.
            PINNED_PUBLISH_DISCARDED.fetch_add(1, Ordering::Relaxed);
            if let Some(thread) = self.get_thread_mut(thread_id) {
                thread.cpu_affinity = None;
            }
            return false;
        }
        // A saved kernel SP standing in a per-CPU stack slot outranks the pin:
        // that stack belongs to one CPU, and resuming the thread anywhere else
        // puts two CPUs on one stack, which is the corruption family PR #645
        // repaired. The slot can only disagree with the pin if the pin has
        // already been violated, so the disagreement is counted and gate-failing
        // rather than assumed away.
        #[cfg(target_arch = "aarch64")]
        if let Some(slot) = crate::arch_impl::aarch64::constants::percpu_stack_slot_of(saved_sp) {
            if slot != pin.cpu {
                PINNED_STACK_HOME_CONFLICT.fetch_add(1, Ordering::Relaxed);
                return false;
            }
        }
        // A pin set while its thread stood on another CPU asks for exactly
        // this move, so carrying it out refuses no migration: the thread has
        // not been at home since the pin was set. A foreign destination for an
        // unmarked pin is a site proposing to move a thread off its home, and
        // that is what the census counts.
        if pin.relocating {
            self.end_pin_relocation(thread_id);
        } else {
            // A second proposal from A before T runs on B can arrive
            // after the first placement consumed the relocation mark.
            #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
            let injected = super::window_pin::refused(thread_id, taking_cpu, pin.cpu);
            #[cfg(not(all(feature = "boot_tests", target_arch = "aarch64")))]
            let injected = false;
            if !injected {
                count_pinned_migration_refusal(thread_id);
            }
        }
        if self.cpu_accepts_wakeups(pin.cpu) {
            // The home CPU can take it. Place it there rather than where the
            // caller proposed: a placement needs no delivery, so a hold here
            // would only add a step.
            self.per_cpu_queues[pin.cpu].push_back(thread_id);
            self.send_resched_ipi_to_cpu(pin.cpu);
            return true;
        }
        // The home CPU is not accepting wakeups, which is slice 3d's hold: the
        // hold writes no thread row and no queue, so the thread stays runnable-
        // pending, and `deliver_pinned_wakes_for_this_cpu` completes the
        // placement at the home CPU's next scheduler entry.
        //
        // The hold is taken only when the thread is in the exact shape that
        // delivery recognises. It is not in that shape while 1 or more of the
        // other reachability records still names it -- a `previous_thread`
        // slot, a `pending_next` handoff, a deferred requeue -- and holding it
        // then would leave a wake with 0 deliverers. The thread then goes onto
        // its home CPU's queue instead: it waits there for the home CPU to come
        // back, which is what a per-CPU worker must do, and the strand oracle is
        // left free to report it if the home does not return.
        // claim-lint:ok: 5 of 5 dimensions of `reachability_dimensions` are
        // tested by `pinned_wake_is_waiting_here`, which slice 3d recorded
        if self.pinned_wake_is_waiting_here(thread_id, pin.cpu) {
            self.hold_pinned_wake_for_home(thread_id);
            self.send_resched_ipi_to_cpu(pin.cpu);
        } else {
            self.per_cpu_queues[pin.cpu].push_back(thread_id);
            self.send_resched_ipi_to_cpu(pin.cpu);
        }
        true
    }

    /// Whether a CPU other than `home` is running `tid` or holds it in a
    /// handoff record, or any CPU still has to requeue it once its context is
    /// saved: the records whose resolution places the thread through the
    /// migration guard on that CPU's behalf. A requeue on `home` itself reaches
    /// the guard's same-CPU arm, which ends the relocation.
    fn stands_on_another_cpu(&self, tid: u64, home: usize) -> bool {
        let named_elsewhere = self.cpu_state.iter().enumerate().any(|(cpu, state)| {
            cpu != home
                && (state.current_thread == Some(tid)
                    || state.previous_thread == Some(tid)
                    || state.pending_next == Some(tid))
        });
        #[cfg(target_arch = "aarch64")]
        let named_elsewhere = named_elsewhere
            || crate::arch_impl::aarch64::context_switch::deferred_requeue_contains(tid);
        named_elsewhere
    }

    /// The thread has reached, or is being placed on, the CPU its pin names:
    /// the move `set_user_affinity` asked for is done.
    fn end_pin_relocation(&mut self, thread_id: u64) {
        if let Some(pin) = self
            .wake_thread_mut(thread_id)
            .and_then(|thread| thread.cpu_affinity.as_mut())
        {
            pin.relocating = false;
        }
    }

    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
    fn pin_guard_oracle_where(&self, tid: u64) -> usize {
        (0..MAX_CPUS)
            .find(|&cpu| self.per_cpu_queues[cpu].contains(&tid))
            .unwrap_or(PIN_GUARD_ORACLE_HELD)
    }

    /// Drive three of the eleven migration sites against a thread that carries a
    /// per-CPU worker pin, and report where each one put it.
    ///
    /// This is slice 3e's oracle. It is red on a kernel whose migration sites do
    /// not consult the pin -- each of the three lands the thread on the CPU running
    /// the probe rather than on the CPU the pin names -- and green on one whose
    /// sites do. It reads the destinations out of the queues themselves rather than
    /// out of a counter, so the same probe answers on a kernel that has no counter.
    ///
    /// It runs under 1 scheduler-lock acquisition with interrupts masked, and
    /// the probe thread it is handed is published, driven and taken back out
    /// again inside that window: 0 of the other CPUs can see it, and it takes 0
    /// dispatches.
    /// claim-lint:ok: 1 of 1 dispatch path in this file selects a candidate
    /// under `lock_scheduler()`, which this window holds throughout
    ///
    /// An `Err` means the probe declined to run and names no verdict; the caller
    /// prints a SKIP with the reason.
    /// claim-lint:ok: 3 of the 11 census sites are driven here --
    /// `reclaim_unschedulable_cpu_queues`, `requeue_thread_after_save_onto` and
    /// `resolve_exception_cleanup_previous_thread`; the other 8 are covered by the
    /// source rules in tests/loopback_pump_structure.rs
    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
    fn run_pin_guard_oracle(
        &mut self,
        mut thread: Box<Thread>,
    ) -> Result<(PinGuardOracleReport, Box<Thread>), (&'static str, Box<Thread>)> {
        let here = Self::current_cpu_id();
        let online = self.online_cpu_count();
        // The probe needs a peer CPU to pin to and a queue index past the
        // online range to stage the reclaim leg on. Both are properties of the
        // machine, not of this change.
        if online < 2 || online >= MAX_CPUS {
            return Err(("no_offline_slot_or_peer_cpu", thread));
        }
        // The home CPU must be one a wake may be routed to, or the guard's
        // correct answer is slice 3d's hold -- which is a gate-failing census
        // reading, and this probe must not manufacture one.
        let Some(home) = (0..online).find(|&cpu| cpu != here && self.cpu_accepts_wakeups(cpu))
        else {
            return Err(("no_peer_cpu_accepts_wakeups", thread));
        };
        // Legs 2 and 3 write this CPU's own handoff slots. Refuse to run rather
        // than overwrite a live record.
        if self.cpu_state[here].previous_thread.is_some() {
            return Err(("previous_thread_slot_in_use", thread));
        }
        let offline = online;

        let tid = thread.id();
        thread.cpu_affinity = Some(super::thread::CpuPin::per_cpu_worker(home));
        // Published beside the pin, inside this masked scheduler-lock window,
        // so the refusal site can attribute the 3 refusals below to the probe.
        PIN_GUARD_ORACLE_PROBE_TID.store(tid, Ordering::Relaxed);
        thread.set_ready();
        self.admit_thread_unindexed(thread, AdmissionRoom::unreserved());

        let census_before = (
            PINNED_HOME_CPU_UNAVAILABLE.load(Ordering::Relaxed),
            PINNED_PUBLISH_DISCARDED.load(Ordering::Relaxed),
            PINNED_HOLD_PEN_MIGRATED.load(Ordering::Relaxed),
            PINNED_WAKES_DELIVERED.load(Ordering::Relaxed),
            PINNED_MIGRATION_REFUSED.load(Ordering::Relaxed),
            PINNED_STACK_HOME_CONFLICT.load(Ordering::Relaxed),
        );

        // Leg 1 -- census site 1: a reclaim of a queue past the online range.
        // The probe is the 1 thread on that queue, so the pass has exactly 1
        // candidate there and moves 0 other threads off it.
        self.per_cpu_queues[offline].push_back(tid);
        self.reclaim_unschedulable_cpu_queues();
        let reclaim = self.pin_guard_oracle_where(tid);
        self.remove_from_ready_queue(tid);

        // Leg 2 -- census site 7: a requeue after context save, named onto this
        // CPU by its caller.
        self.requeue_thread_after_save_onto(tid, true, here);
        let requeue = self.pin_guard_oracle_where(tid);
        self.remove_from_ready_queue(tid);

        // Leg 3 -- census site 9: the drain of this CPU's previous-thread slot.
        self.cpu_state[here].previous_thread = Some(tid);
        self.resolve_exception_cleanup_previous_thread(here);
        let previous = self.pin_guard_oracle_where(tid);
        self.remove_from_ready_queue(tid);
        self.cpu_state[here].previous_thread = None;

        let census_after = (
            PINNED_HOME_CPU_UNAVAILABLE.load(Ordering::Relaxed),
            PINNED_PUBLISH_DISCARDED.load(Ordering::Relaxed),
            PINNED_HOLD_PEN_MIGRATED.load(Ordering::Relaxed),
            PINNED_WAKES_DELIVERED.load(Ordering::Relaxed),
            PINNED_MIGRATION_REFUSED.load(Ordering::Relaxed),
            PINNED_STACK_HOME_CONFLICT.load(Ordering::Relaxed),
        );

        let on_home = [reclaim, requeue, previous]
            .iter()
            .filter(|&&cpu| cpu == home)
            .count();

        // Take the probe back out. It took 0 dispatches, so 0 CPUs have
        // touched its stack, and the caller drops it outside this lock.
        let index = self
            .threads
            .iter()
            .position(|candidate| candidate.id() == tid)
            .expect("the probe thread was published above");
        let mut probe = self.threads.remove(index);
        probe.cpu_affinity = None;
        // Cleared beside the pin clear: past this point a refusal of any tid is
        // a real one and belongs in the census.
        PIN_GUARD_ORACLE_PROBE_TID.store(0, Ordering::Relaxed);

        Ok((
            PinGuardOracleReport {
                home,
                here,
                reclaim,
                requeue,
                previous,
                on_home,
                census_clean: census_before == census_after,
            },
            probe,
        ))
    }

    /// Whether `cpu` is running its idle thread or is committed to switching to
    /// it, so a thread queued there runs as soon as that CPU is woken.
    ///
    /// x86_64: not while its idle loop runs housekeeping, which holds
    /// preemption off (`set_idle_housekeeping`).
    fn cpu_is_idle(&self, cpu: usize) -> bool {
        let state = &self.cpu_state[cpu];
        let idle = state.pending_next.or(state.current_thread) == Some(state.idle_thread);
        #[cfg(target_arch = "x86_64")]
        let idle = idle && !IDLE_HOUSEKEEPING[cpu].load(Ordering::Acquire);
        idle
    }

    /// Threads `cpu` already has to run: its queue, plus the thread it is
    /// running or about to run unless that is its idle thread.
    ///
    /// Counting the running thread is what lets placement tell an idle CPU from
    /// a busy one whose queue happens to be empty. By queue length alone the two
    /// tie, and a woken thread placed on the busy one preempts the thread
    /// running there while the idle CPU stays idle (#1172).
    fn cpu_load(&self, cpu: usize) -> usize {
        let state = &self.cpu_state[cpu];
        let busy = state.pending_next.or(state.current_thread).is_some() && !self.cpu_is_idle(cpu);
        self.per_cpu_queues[cpu].len() + busy as usize
    }

    /// The least-loaded CPU that accepts wakeups, preferring the current CPU
    /// among equals; the current CPU when none accepts them.
    /// Used when spawning new threads and when waking threads without a home.
    fn least_loaded_cpu(&self) -> usize {
        let current_cpu = Self::current_cpu_id();
        (0..self.online_cpu_count())
            .filter(|&cpu| self.cpu_accepts_wakeups(cpu))
            .min_by_key(|&cpu| (self.cpu_load(cpu), cpu != current_cpu))
            .unwrap_or(current_cpu)
    }

    /// Whether thread `id` is some CPU's current thread. A thread killed from
    /// another CPU stays current there, and may be in user mode, until that
    /// CPU switches away.
    pub fn is_current_on_any_cpu(&self, id: u64) -> bool {
        self.cpu_state.iter().any(|cpu| cpu.current_thread == Some(id))
    }

    /// Get a thread by ID (public for timer.rs)
    pub fn get_thread(&self, id: u64) -> Option<&Thread> {
        self.threads
            .iter()
            .find(|t| t.id() == id)
            .map(|t| t.as_ref())
    }

    /// Emit where a thread sits in the scheduler for placement diagnostics.
    ///
    /// The scheduler state is snapshotted under one lock acquisition, then
    /// emitted after the lock is released so serial output cannot invert the
    /// scheduler/serial lock ordering. This is diagnostic-only and intended
    /// for thread context.
    fn dump_thread_placement(tid: u64, label: &str) {
        const QUEUE_PREVIEW: usize = 4;

        struct PlacementSnapshot {
            state: Option<ThreadState>,
            current_cpus: [bool; MAX_CPUS],
            queue_cpus: [bool; MAX_CPUS],
            queue_indices: [usize; MAX_CPUS],
            deferred_requeue: bool,
            current_threads: [u64; MAX_CPUS],
            idle_threads: [u64; MAX_CPUS],
            ready_lengths: [usize; MAX_CPUS],
            ready_first: [[u64; QUEUE_PREVIEW]; MAX_CPUS],
            ready_first_lengths: [usize; MAX_CPUS],
            need_resched: [bool; MAX_CPUS],
        }

        let snapshot = with_scheduler(|scheduler| {
            let mut snapshot = PlacementSnapshot {
                state: scheduler.get_thread(tid).map(|thread| thread.state),
                current_cpus: [false; MAX_CPUS],
                queue_cpus: [false; MAX_CPUS],
                queue_indices: [usize::MAX; MAX_CPUS],
                deferred_requeue: false,
                current_threads: [0; MAX_CPUS],
                idle_threads: [0; MAX_CPUS],
                ready_lengths: [0; MAX_CPUS],
                ready_first: [[0; QUEUE_PREVIEW]; MAX_CPUS],
                ready_first_lengths: [0; MAX_CPUS],
                need_resched: [false; MAX_CPUS],
            };

            #[cfg(target_arch = "aarch64")]
            {
                snapshot.deferred_requeue = scheduler.is_in_deferred_requeue(tid);
            }

            for cpu in 0..MAX_CPUS {
                let cpu_state = &scheduler.cpu_state[cpu];
                snapshot.current_threads[cpu] = cpu_state.current_thread.unwrap_or(0);
                snapshot.idle_threads[cpu] = cpu_state.idle_thread;
                snapshot.current_cpus[cpu] = cpu_state.current_thread == Some(tid);
                snapshot.ready_lengths[cpu] = scheduler.per_cpu_queues[cpu].len();
                snapshot.need_resched[cpu] = {
                    #[cfg(target_arch = "aarch64")]
                    {
                        crate::per_cpu_aarch64::need_resched_for_cpu(cpu)
                    }
                    #[cfg(not(target_arch = "aarch64"))]
                    {
                        cpu == 0 && crate::per_cpu::need_resched()
                    }
                };

                for (index, queued_tid) in scheduler.per_cpu_queues[cpu]
                    .iter()
                    .take(QUEUE_PREVIEW)
                    .enumerate()
                {
                    snapshot.ready_first[cpu][index] = *queued_tid;
                    snapshot.ready_first_lengths[cpu] += 1;
                }

                if let Some(index) = scheduler.per_cpu_queues[cpu]
                    .iter()
                    .position(|&queued_tid| queued_tid == tid)
                {
                    snapshot.queue_cpus[cpu] = true;
                    snapshot.queue_indices[cpu] = index;
                }
            }

            snapshot
        });

        let Some(snapshot) = snapshot else {
            crate::serial_println!(
                "[sched-placement] label={} tid={} scheduler=unavailable",
                label,
                tid
            );
            return;
        };

        crate::serial_println!(
            "[sched-placement] label={} tid={} state={:?} current_cpus={:?} queue_cpus={:?} queue_indices={:?} deferred_requeue={}",
            label,
            tid,
            snapshot.state,
            snapshot.current_cpus,
            snapshot.queue_cpus,
            snapshot.queue_indices,
            snapshot.deferred_requeue,
        );
        for cpu in 0..MAX_CPUS {
            crate::serial_println!(
                "[sched-placement] label={} cpu={} current={} idle={} ready_len={} ready_first={:?} need_resched={}",
                label,
                cpu,
                snapshot.current_threads[cpu],
                snapshot.idle_threads[cpu],
                snapshot.ready_lengths[cpu],
                &snapshot.ready_first[cpu][..snapshot.ready_first_lengths[cpu]],
                snapshot.need_resched[cpu],
            );
        }
    }

    /// Get the idle thread ID
    pub fn idle_thread(&self) -> u64 {
        self.cpu_state[Self::current_cpu_id()].idle_thread
    }

    /// Get the current thread ID for a specific CPU (for diagnostics).
    /// Used by ARM64 exception handler to dump per-CPU state on crash.
    #[cfg(target_arch = "aarch64")]
    pub fn current_thread_for_cpu(&self, cpu: usize) -> Option<u64> {
        if cpu < MAX_CPUS {
            self.cpu_state[cpu].current_thread
        } else {
            None
        }
    }

    /// Set the current thread (used by spawn mechanism)
    #[allow(dead_code)]
    pub fn set_current_thread(&mut self, thread_id: u64) {
        #[cfg(target_arch = "aarch64")]
        {
            let cpu = Self::current_cpu_id();
            let old_val = self.cpu_state[cpu].current_thread.unwrap_or(0xDEAD);
            record_cpu_state_change(cpu, 6, old_val, thread_id);
        }
        self.cpu_state[Self::current_cpu_id()].current_thread = Some(thread_id);
    }

    /// Check if a thread is an idle thread on any CPU (called from within lock hold).
    ///
    /// Unlike the module-level `is_idle_thread()` which acquires the SCHEDULER lock,
    /// this method works directly on `&self` for use inside a single lock hold.
    #[cfg(target_arch = "aarch64")]
    pub fn is_idle_thread_inner(&self, thread_id: u64) -> bool {
        (0..MAX_CPUS).any(|cpu| self.cpu_state[cpu].idle_thread == thread_id)
    }

    /// Return whether any scheduler-owned thread still caches a matching
    /// userspace translation-table root. The caller supplies the root matcher
    /// so the scheduler lock is acquired exactly once for an entire receipt.
    pub(crate) fn any_cached_ttbr0_matches<F>(&self, mut root_matches: F) -> bool
    where
        F: FnMut(u64) -> bool,
    {
        self.threads.iter().any(|thread| {
            thread.state != ThreadState::Terminated
                && thread.cached_ttbr0 != 0
                && root_matches(thread.cached_ttbr0)
        })
    }

    /// Check if a thread is in the deferred requeue state on any CPU.
    ///
    /// Returns true if the thread was recently context-switched out on some CPU
    /// and that CPU's ERET hasn't completed yet (the thread's kernel stack is
    /// still in use). Wakeup paths must not add such threads to the ready_queue.
    #[cfg(target_arch = "aarch64")]
    pub fn is_in_deferred_requeue(&self, thread_id: u64) -> bool {
        (0..MAX_CPUS).any(|cpu| self.cpu_state[cpu].previous_thread == Some(thread_id))
    }

    /// Set this CPU's need_resched flag (called from within lock hold, no lock needed).
    #[cfg(target_arch = "aarch64")]
    pub fn set_need_resched_inner(&self) {
        crate::per_cpu_aarch64::set_need_resched(true);
    }

    /// Fix stale cpu_state where it says idle but a real thread is running.
    ///
    /// Called from within the consolidated context switch lock hold, before
    /// the scheduling decision. This prevents TOCTOU races where cpu_state
    /// is stale (says idle) but a real user thread is running on this CPU.
    #[cfg(target_arch = "aarch64")]
    pub fn fix_stale_idle_cpu_state(&mut self, real_tid: u64) {
        let cpu = Self::current_cpu_id();
        let current = self.cpu_state[cpu].current_thread;
        let idle = self.cpu_state[cpu].idle_thread;
        if current == Some(idle) && real_tid != idle {
            record_cpu_state_change(cpu, 8, idle, real_tid);
            self.cpu_state[cpu].current_thread = Some(real_tid);
        }
    }

    /// Fix stale cpu_state where it names a non-idle thread as current while
    /// idle is actually the thread executing (i.e. `current_thread_ptr` is
    /// NULL, the per-CPU fast-path marker for "idle is running").
    ///
    /// This is the inverse of `fix_stale_idle_cpu_state` above: that function
    /// corrects "cpu_state says idle, but a real thread is running"; this one
    /// corrects "cpu_state says a real (non-idle) thread, but idle is what's
    /// actually running" -- e.g. after an idle dispatch that branched directly
    /// into `idle_loop_arm64` without updating `cpu_state.current_thread`,
    /// followed by a timer IRQ re-entering `schedule_from_kernel` while idle
    /// is executing but `cpu_state[cpu].current_thread` still names whatever
    /// thread was current before that redirect.
    ///
    /// Without this correction, the stale non-idle `current_thread` would be
    /// read straight through as `old_id` (the save target) by the scheduling
    /// decision that follows, and idle's live register file would be written
    /// into that unrelated (still-alive) thread's context -- the confirmed
    /// "idle register file leaking into a non-idle thread's dispatch frame"
    /// mechanism behind the ERET_ANOMALY / EC=0x0 crash family (see
    /// planning/aarch64-launcher-spawn-crash/ROOT_CAUSE.md, candidate #1:
    /// "cpu_state / `old_id` save-target skew"). Callers must invoke this
    /// BEFORE the scheduling decision (`schedule_deferred_requeue`) runs.
    #[cfg(target_arch = "aarch64")]
    pub fn fix_stale_current_thread_when_idle_executing(&mut self) {
        let cpu = Self::current_cpu_id();
        // Only an idle CPU's inline schedule calls this, just before its
        // selection: the strand injection's victim may be chosen there.
        #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
        IDLE_INLINE_SELECT[cpu].store(true, Ordering::Relaxed);
        let idle = self.cpu_state[cpu].idle_thread;
        if let Some(current) = self.cpu_state[cpu].current_thread {
            if current != idle {
                record_cpu_state_change(cpu, 7, current, idle);
                self.cpu_state[cpu].current_thread = Some(idle);
            }
        }
    }

    #[cfg(target_arch = "aarch64")]
    fn resolve_exception_cleanup_previous_thread(&mut self, cpu: usize) {
        if cpu >= MAX_CPUS {
            return;
        }
        let Some(previous) = self.cpu_state[cpu].previous_thread else {
            return;
        };

        let is_idle = (0..MAX_CPUS).any(|c| self.cpu_state[c].idle_thread == previous);
        let is_ready = self
            .get_thread(previous)
            .map(|thread| thread.state == ThreadState::Ready)
            .unwrap_or(false);
        let is_queued = self.per_cpu_queues.iter().any(|q| q.contains(&previous));
        let is_current = (0..MAX_CPUS).any(|c| self.cpu_state[c].current_thread == Some(previous));
        let is_other_deferred =
            (0..MAX_CPUS).any(|c| c != cpu && self.cpu_state[c].previous_thread == Some(previous));

        // The slot is cleared before the placement below, not after it. All 5
        // predicates above are already read and `is_other_deferred` skips this
        // CPU, so 0 of them change value -- but the guard's hold arm asks
        // whether any reachability record still names the thread, and this slot
        // is 1 of the 5 records it asks about. Clearing after the guard ran
        // left this CPU's own about-to-be-cleared slot answering "yes" on 1 of
        // 1 pass, so the hold could not be taken from this site.
        self.cpu_state[cpu].previous_thread = None;

        if is_ready && !is_idle && !is_queued && !is_current && !is_other_deferred {
            // Slice 3e: the drain of this CPU's `previous_thread` slot places
            // the thread on this CPU by default. A per-CPU worker goes back to
            // its own CPU instead.
            if !self.retain_cpu_affine_thread(previous, cpu) {
                self.per_cpu_queues[cpu].push_back(previous);
            }
            ENQUEUE_DEFERRED_DRAINED_OK.fetch_add(1, Ordering::Relaxed);
            set_need_resched();
        }
    }

    /// Repair stale cpu_state after an exception handler redirected to idle.
    ///
    /// The exception path may have committed the per-CPU return state to the
    /// idle loop but failed to update scheduler cpu_state if the global lock was
    /// contended. Before the next save/dispatch, force the CPU's logical owner
    /// back to its idle thread so we do not save an idle-loop frame into the
    /// previously running user thread.
    #[cfg(target_arch = "aarch64")]
    pub fn fix_exception_cleanup_cpu_state(&mut self) {
        let cpu = Self::current_cpu_id();
        let idle = self.cpu_state[cpu].idle_thread;
        let current = self.cpu_state[cpu].current_thread.unwrap_or(0xDEAD);
        if current != idle {
            record_cpu_state_change(cpu, 9, current, idle);
            self.cpu_state[cpu].current_thread = Some(idle);
        }
        self.resolve_exception_cleanup_previous_thread(cpu);
        set_cpu_idle(cpu, true);
    }
}

/// Initialize the global scheduler.
///
/// The mask covers the whole guard lifetime for the reason spelled out on
/// `try_liveness_snapshot`: a scheduler guard held on this CPU with interrupts
/// enabled is a same-CPU self-deadlock window. `lock_scheduler` blocks, so here
/// that window is a hang rather than a failed `try_lock` (#790, R153).
#[allow(dead_code)]
pub fn init(idle_thread: Box<Thread>) {
    without_interrupts(|| {
        let mut scheduler_lock = lock_scheduler();
        *scheduler_lock = Some(Scheduler::new(idle_thread));
        if let Some(scheduler) = scheduler_lock.as_mut() {
            #[cfg(target_arch = "aarch64")]
            scheduler.publish_wake_index();
            rq::publish_live(scheduler);
        }
        // CRITICAL: Only log on x86_64 to avoid deadlock on ARM64
        #[cfg(target_arch = "x86_64")]
        log_serial_println!("Scheduler initialized");
    });
}

/// Initialize scheduler with the current thread as the idle task (Linux-style).
/// This is used during boot where the boot thread becomes the idle task.
///
/// Masked for the whole guard lifetime, same reason as `init`. This is the one
/// acquisition changed by #790's repair that a shipped AArch64 kernel actually
/// executes -- it runs on the boot path -- so the masked window here is the one
/// part of that repair with runtime coverage. See
/// planning/green-program/aarch64-testing/789-SLICE2-2026-09-04.md.
pub fn init_with_current(current_thread: Box<Thread>) {
    without_interrupts(|| {
        let mut scheduler_lock = lock_scheduler();
        let thread_id = current_thread.id();

        // Create scheduler with current thread as both idle and current
        let mut scheduler = Scheduler::new(current_thread);
        #[cfg(all(target_arch = "aarch64", feature = "ec0_fault_inject"))]
        install_ec0_fault_inject_thread(&mut scheduler);
        #[cfg(target_arch = "aarch64")]
        {
            let old_val = scheduler.cpu_state[0].current_thread.unwrap_or(0xDEAD);
            record_cpu_state_change(0, 5, old_val, thread_id);
        }
        scheduler.cpu_state[0].current_thread = Some(thread_id);

        *scheduler_lock = Some(scheduler);
        if let Some(scheduler) = scheduler_lock.as_mut() {
            #[cfg(target_arch = "aarch64")]
            scheduler.publish_wake_index();
            rq::publish_live(scheduler);
        }
        // CRITICAL: Only log on x86_64 to avoid deadlock on ARM64
        #[cfg(target_arch = "x86_64")]
        log_serial_println!(
            "Scheduler initialized with current thread {} as idle task",
            thread_id
        );
        #[cfg(not(target_arch = "x86_64"))]
        let _ = thread_id;
    });
}

/// Register an idle thread for a secondary CPU.
/// Called during SMP bringup from each architecture's secondary entry.
pub fn register_cpu_idle_thread(cpu_id: usize, idle_thread: Box<Thread>) {
    without_interrupts(|| {
        let mut scheduler_lock = lock_scheduler();
        if let Some(scheduler) = scheduler_lock.as_mut() {
            scheduler.register_idle_thread(cpu_id, idle_thread);
        }
    });
}

/// x86_64: publish `thread` under the lock of the CPU it is queued on
/// (`rq::spawn`), not the whole scheduler (#1649), and interrupt that CPU.
/// The thread and its room back before the run-queue locks exist.
#[cfg(target_arch = "x86_64")]
fn spawn_x86(
    thread: Box<Thread>,
    room: AdmissionRoom,
    node: Box<core::mem::MaybeUninit<rq::Spawned>>,
    front: bool,
) -> Result<(), (Box<Thread>, AdmissionRoom)> {
    let is_user = thread.privilege == super::thread::ThreadPrivilege::User;
    let thread_id = thread.id();
    // The name is copied for the line below without allocating: a refused
    // allocation here would come after the thread was admitted.
    let mut name = [0u8; 32];
    let name_len = if is_user {
        0
    } else {
        let bytes = thread.name.as_bytes();
        let len = bytes.len().min(name.len());
        name[..len].copy_from_slice(&bytes[..len]);
        len
    };
    let target = without_interrupts(|| -> Result<usize, (Box<Thread>, AdmissionRoom)> {
        let spot = rq::spawn(thread, room, node, front)?;
        // A fork child left behind its parent is not announced: it runs when
        // the parent blocks or gives up this CPU (`placement::fork_child`).
        // Otherwise the thread was queued under its CPU's lock, so an awake
        // idle CPU sees it without an interrupt (`resched_elided_x86`).
        if spot.announce {
            if spot.cpu == current_cpu_id_raw() {
                set_need_resched();
            } else {
                request_resched_queued_x86(spot.cpu);
            }
        }
        Ok(spot.cpu)
    })?;
    // Kernel threads only, as `add_thread_inner` logs them, and with no
    // scheduler lock held: the strand census and the ext2 lock-race gate
    // read these lines.
    if !is_user {
        log_serial_println!(
            "Added thread {} '{}' to scheduler (user: {}, target_cpu: {})",
            thread_id,
            core::str::from_utf8(&name[..name_len]).unwrap_or("?"),
            is_user,
            target
        );
    }
    Ok(())
}

/// Thread entries admission has reserved room for and not yet admitted
/// (`Admission`). The thread list and the MAX_CPUS ready queues and timer
/// heaps hold room for the listed threads plus this many (DEV-68(2), #3369), so
/// admitting a thread, queueing it and pushing its deadline do not allocate.
static ADMISSION_RESERVED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Interval-timer groups `Scheduler::register_signal_timers` found no room for
/// even after admission's reservation and pruning (E1-13).
pub(crate) static SIGNAL_TIMER_GROUPS_REFUSED: AtomicU64 = AtomicU64::new(0);

/// One entry of admission room, counted in `ADMISSION_RESERVED` and given
/// back if its thread is not admitted.
pub(crate) struct AdmissionRoom {
    counted: bool,
}

impl AdmissionRoom {
    /// No room reserved yet: a boot or test admission, which reserves its
    /// room as it admits (`Scheduler::admit_thread_unindexed`).
    pub(crate) const fn unreserved() -> Self {
        Self { counted: false }
    }

    /// Spend the room on the thread being admitted under the scheduler lock.
    /// False when it was not reserved.
    fn spend(mut self) -> bool {
        let counted = core::mem::replace(&mut self.counted, false);
        if counted {
            ADMISSION_RESERVED.fetch_sub(1, Ordering::AcqRel);
        }
        counted
    }

    /// The room is counted in `ADMISSION_RESERVED`.
    #[cfg(target_arch = "x86_64")]
    fn is_counted(&self) -> bool {
        self.counted
    }
}

/// Reserve one thread's room under the whole scheduler (`lock_scheduler`
/// takes the MAX_CPUS run-queue locks), so the thread list and each CPU's
/// ready queue and timer heap grow under their locks
/// (`reserve_admission_capacity`). Unreserved before the scheduler
/// exists: that thread is admitted under the whole scheduler, which reserves.
fn reserve_room() -> Result<AdmissionRoom, super::fallible::NoMemory> {
    with_scheduler(|scheduler| -> Result<AdmissionRoom, super::fallible::NoMemory> {
        scheduler.reserve_admission_capacity()?;
        ADMISSION_RESERVED.fetch_add(1, Ordering::AcqRel);
        Ok(AdmissionRoom { counted: true })
    })
    .unwrap_or(Ok(AdmissionRoom::unreserved()))
}

impl Drop for AdmissionRoom {
    fn drop(&mut self) {
        if self.counted {
            ADMISSION_RESERVED.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Why `reserve_admission` refused a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionRefused {
    /// x86_64's thread index has only its kernel-thread reserve left: EAGAIN,
    /// as fork(2) and clone(2) give past the system's thread limit.
    Threads,
    /// An allocation was refused: ENOMEM, as fork(2) and clone(2) give when
    /// the kernel cannot allocate a task's structures.
    NoMemory,
}

impl AdmissionRefused {
    pub fn errno(self) -> u64 {
        match self {
            Self::Threads => crate::syscall::errno::EAGAIN as u64,
            Self::NoMemory => crate::syscall::errno::ENOMEM as u64,
        }
    }
}

impl From<super::fallible::NoMemory> for AdmissionRefused {
    fn from(_: super::fallible::NoMemory) -> Self {
        Self::NoMemory
    }
}


/// x86_64: a thread-index slot held for a user thread being created
/// (`rq::reserve`), released once the thread is indexed or not created.
#[cfg(target_arch = "x86_64")]
struct IndexSlot;

#[cfg(target_arch = "x86_64")]
impl Drop for IndexSlot {
    fn drop(&mut self) {
        rq::unreserve();
    }
}

/// Everything admitting one thread allocates, taken before the thread is
/// published (DEV-68(2)): the scheduler's box for it, its wake record,
/// x86_64's publication node and thread-index slot, and room in the thread
/// list, each ready queue and each timer heap (#3369). Publishing with it
/// (`spawn_admitted` and its siblings) cannot fail. Dropped unused, it gives
/// everything back.
pub struct Admission {
    thread: Box<core::mem::MaybeUninit<Thread>>,
    wake: alloc::sync::Arc<core::mem::MaybeUninit<super::thread::ThreadWake>>,
    #[cfg(target_arch = "x86_64")]
    node: Box<core::mem::MaybeUninit<rq::Spawned>>,
    #[cfg(target_arch = "x86_64")]
    index: Option<IndexSlot>,
    room: AdmissionRoom,
}

/// Reserve what admitting a thread of `privilege` needs, before the caller
/// publishes anything: a fork, clone or spawn before its child row exists or
/// its TID is written, a kernel thread before it is registered. Takes the
/// scheduler lock, so the caller holds no lock the scheduler nests inside.
pub fn reserve_admission(privilege: super::thread::ThreadPrivilege) -> Result<Admission, AdmissionRefused> {
    #[cfg(target_arch = "x86_64")]
    let index = if privilege == super::thread::ThreadPrivilege::User {
        if !rq::reserve() {
            return Err(AdmissionRefused::Threads);
        }
        Some(IndexSlot)
    } else {
        None
    };
    #[cfg(not(target_arch = "x86_64"))]
    let _ = privilege;
    let thread = Box::try_new_uninit().map_err(|_| AdmissionRefused::NoMemory)?;
    let wake = alloc::sync::Arc::try_new_uninit().map_err(|_| AdmissionRefused::NoMemory)?;
    #[cfg(target_arch = "x86_64")]
    let node = Box::try_new_uninit().map_err(|_| AdmissionRefused::NoMemory)?;
    let room = reserve_room()?;
    Ok(Admission {
        thread,
        wake,
        #[cfg(target_arch = "x86_64")]
        node,
        #[cfg(target_arch = "x86_64")]
        index,
        room,
    })
}

/// Fill a reserved wake record for `thread`, which is in its scheduler box.
fn write_wake(
    mut wake: alloc::sync::Arc<core::mem::MaybeUninit<super::thread::ThreadWake>>,
    thread: &mut Thread,
) -> alloc::sync::Arc<super::thread::ThreadWake> {
    let record = super::thread::ThreadWake::new(
        thread.id(),
        #[cfg(target_arch = "aarch64")]
        core::ptr::from_mut(thread),
    );
    alloc::sync::Arc::get_mut(&mut wake)
        .expect("a reserved wake record is not shared")
        .write(record);
    // SAFETY: written just above.
    unsafe { wake.assume_init() }
}

/// Give a boxed thread the scheduler did not reserve for (the boot threads
/// and the boot and test publications) its wake record. A refusal stops the
/// boot (plan 7.4).
pub(super) fn give_boot_wake(thread: &mut Thread) {
    if thread.wake.is_none() {
        let wake = alloc::sync::Arc::try_new_uninit().expect("boot: thread wake record");
        thread.wake = Some(write_wake(wake, thread));
    }
}

/// Where `publish` queues a thread.
#[derive(Clone, Copy)]
enum Placement {
    Back,
    Front,
    Cpu(usize),
}

impl Admission {
    /// `thread` in the reserved box, with its wake record. The rest of the
    /// reservation is given back: for test placements, which admit the box
    /// themselves.
    #[cfg(all(target_arch = "aarch64", any(feature = "boot_tests", feature = "arm_a_609")))]
    pub(crate) fn into_box(self, thread: Thread) -> Box<Thread> {
        let Admission { thread: slot, wake, .. } = self;
        place(slot, wake, thread)
    }

    fn publish(self, thread: Thread, placement: Placement) {
        let Admission {
            thread: slot,
            wake,
            #[cfg(target_arch = "x86_64")]
            node,
            #[cfg(target_arch = "x86_64")]
            index,
            room,
        } = self;
        let thread = place(slot, wake, thread);
        #[cfg(target_arch = "x86_64")]
        {
            let published = spawn_x86(thread, room, node, matches!(placement, Placement::Front));
            // Indexed now, or published through the whole scheduler below.
            drop(index);
            if let Err((thread, room)) = published {
                publish_locked(thread, room, placement);
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        publish_locked(thread, room, placement);
    }
}

/// Move `thread` into its reserved box and give it its wake record.
fn place(
    slot: Box<core::mem::MaybeUninit<Thread>>,
    wake: alloc::sync::Arc<core::mem::MaybeUninit<super::thread::ThreadWake>>,
    thread: Thread,
) -> Box<Thread> {
    let mut thread = Box::write(slot, thread);
    let wake = write_wake(wake, &mut thread);
    thread.wake = Some(wake);
    thread
}

/// Queue `thread` holding the whole scheduler: on aarch64, and on x86_64
/// before its run-queue locks exist.
fn publish_locked(thread: Box<Thread>, room: AdmissionRoom, placement: Placement) {
    // Disable interrupts to prevent timer interrupt deadlock
    without_interrupts(|| {
        let mut scheduler_lock = lock_scheduler();
        let Some(scheduler) = scheduler_lock.as_mut() else {
            panic!("Scheduler not initialized");
        };
        match placement {
            Placement::Back | Placement::Front => {
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let spawned = thread.id();
                let spot = scheduler.add_thread_inner(thread, room, matches!(placement, Placement::Front));
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                crate::profile::calltrace::record(
                    crate::profile::calltrace::SPAWN,
                    spawned as u32,
                    spot.cpu as u64 | (spot.announce as u64) << 8,
                );
                // A fork child left behind its parent is not announced: it
                // runs when the parent blocks or gives up this CPU
                // (`placement::fork_child`).
                if spot.announce {
                    // Reschedule this CPU only if the thread was queued here;
                    // a thread queued on another CPU is that CPU's to run, and
                    // asking this one to reschedule would only preempt whatever
                    // it is running (#1172).
                    if spot.cpu == Scheduler::current_cpu_id() {
                        set_need_resched();
                    }
                    // Wake a CPU to pick up the new thread immediately rather
                    // than at its next timer tick.
                    scheduler.announce_queued(spot.cpu);
                }
            }
            Placement::Cpu(cpu) => {
                assert!(
                    cpu < scheduler.online_cpu_count(),
                    "CPU-affine spawn target {} is offline",
                    cpu
                );
                scheduler.add_thread_inner(thread, room, false);
                if cpu == Scheduler::current_cpu_id() {
                    set_need_resched();
                }
                scheduler.send_resched_ipi_to_cpu(cpu);
            }
        }
    });
}

/// Publish a thread into the room `admission` reserved. Cannot fail.
pub fn spawn_admitted(thread: Thread, admission: Admission) {
    note_scheduler_publication();
    admission.publish(thread, Placement::Back);
}

/// Publish a fork child into the room `admission` reserved, at the front of
/// its queue so it runs before other waiting threads, following the
/// convention that children exec quickly and exit. Cannot fail.
pub fn spawn_front_admitted(thread: Thread, admission: Admission) {
    note_scheduler_publication();
    admission.publish(thread, Placement::Front);
}

/// Add a thread to the scheduler: the boot and test form. It reserves the
/// thread's room (on x86_64 before it publishes, elsewhere as it admits) and
/// stops the kernel if that is refused (plan 7.4). Runtime callers reserve first (`reserve_admission`) and
/// publish with `spawn_admitted`.
pub fn spawn(mut thread: Box<Thread>) {
    note_scheduler_publication();
    give_boot_wake(&mut thread);
    // x86_64: the room is reserved before the thread is published, because
    // the idle loop's reclamation admits a published thread holding the
    // scheduler-wide lock alone, which may not grow another CPU's queue or
    // heap (`Scheduler::admit_reserved`; PR #3386 review).
    #[cfg(target_arch = "x86_64")]
    {
        let room = reserve_room().expect("boot: scheduler admission room");
        let node = Box::try_new_uninit().expect("boot: scheduler publication node");
        if let Err((thread, room)) = spawn_x86(thread, room, node, false) {
            publish_locked(thread, room, Placement::Back);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    publish_locked(thread, AdmissionRoom::unreserved(), Placement::Back);
}

/// Add a production thread that must remain on `cpu`, into the room
/// `admission` reserved.
///
/// The pin it stamps is a `per_cpu_worker` pin: the caller is publishing a
/// thread whose work lives in that CPU's per-CPU state. It has 0 callers in
/// this tree -- the per-CPU softirq daemons that will use it are a separate
/// change -- so no thread the kernel builds carries a pin today.
pub fn spawn_on_cpu_admitted(mut thread: Thread, admission: Admission, cpu: usize) {
    note_scheduler_publication();
    #[cfg(target_arch = "x86_64")]
    assert!(cpu < online_cpus(), "CPU-affine spawn target {} is offline", cpu);
    thread.cpu_affinity = Some(super::thread::CpuPin::per_cpu_worker(cpu));
    admission.publish(thread, Placement::Cpu(cpu));
}

/// Test-only deterministic placement for concurrent protocol gates.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub(crate) fn spawn_on_cpu_for_test(thread: Box<Thread>, cpu: usize) {
    without_interrupts(|| {
        let thread_id = thread.id();
        let mut scheduler_lock = lock_scheduler();
        let scheduler = scheduler_lock
            .as_mut()
            .expect("scheduler not initialized for test placement");
        BOOT_TEST_CPU_AFFINITY[cpu].store(thread_id, Ordering::Release);
        scheduler.add_thread_on_cpu_for_test(thread, cpu);
        crate::per_cpu_aarch64::set_need_resched(true);
        scheduler.send_resched_ipi_to_cpu(cpu);
    });
}

/// Release a forced-placement probe and make it runnable on this CPU.
///
/// A Ready probe that a CPU still names as current, as being switched in or
/// as being switched out, or whose requeue that CPU has deferred, is left to
/// that CPU: it queues the probe once the switch has finished, and with the
/// pin cleared any CPU may then take it. A switched-out thread is Ready while
/// its CPU is still on its kernel stack, so queueing it here let this CPU run
/// it on that stack (#1454).
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
pub fn release_cpu_affine_thread_for_test(thread_id: u64) -> bool {
    without_interrupts(|| {
        let mut scheduler_lock = lock_scheduler();
        let scheduler = scheduler_lock
            .as_mut()
            .expect("scheduler not initialized for test release");
        clear_cpu_affinity_for_test(thread_id);
        if !scheduler
            .get_thread(thread_id)
            .is_some_and(|thread| thread.state == ThreadState::Ready)
        {
            return false;
        }
        if scheduler.cpu_state.iter().any(|state| {
            state.current_thread == Some(thread_id)
                || state.pending_next == Some(thread_id)
                || state.previous_thread == Some(thread_id)
        }) || crate::arch_impl::aarch64::context_switch::deferred_requeue_contains(thread_id)
        {
            return true;
        }

        for queue in scheduler.per_cpu_queues.iter_mut() {
            queue.retain(|queued_tid| *queued_tid != thread_id);
        }
        let current_cpu = Scheduler::current_cpu_id();
        scheduler.per_cpu_queues[current_cpu].push_back(thread_id);
        set_need_resched();
        true
    })
}

/// Test-only placement oracle: publish through the PRODUCTION placement path,
/// then pin the thread to whatever CPU that path chose.
///
/// This is the arm-A stimulus for #609. It deliberately does NOT choose a CPU:
/// `add_thread` runs `least_loaded_cpu()` exactly as production does, and only
/// afterwards is the resulting queue recorded in the existing boot-test affinity
/// table, so peers stop rescuing the thread off it. The pin is symmetric — it
/// names whichever CPU placement picked, never CPU 0 specifically — so the arm
/// asks one question and nothing else: can the CPU that placement chose
/// actually dispatch this thread? Weakening or removing the pin would make the
/// arm measure the rescue instead of the placement, so the pin never moves.
///
/// Returns the CPU the production placement path selected.
#[cfg(all(target_arch = "aarch64", feature = "arm_a_609"))]
pub(crate) fn spawn_pinned_where_placed_for_test(thread: Box<Thread>) -> usize {
    note_scheduler_publication();
    without_interrupts(|| {
        let thread_id = thread.id();
        let mut scheduler_lock = lock_scheduler();
        let scheduler = scheduler_lock
            .as_mut()
            .expect("scheduler not initialized for the placement oracle");
        scheduler.add_thread(thread);
        let placed_cpu = scheduler
            .per_cpu_queues
            .iter()
            .position(|queue| queue.contains(&thread_id))
            .unwrap_or_else(Scheduler::current_cpu_id);
        BOOT_TEST_CPU_AFFINITY[placed_cpu].store(thread_id, Ordering::Release);
        crate::per_cpu_aarch64::set_need_resched(true);
        scheduler.send_resched_ipi_toward(placed_cpu);
        placed_cpu
    })
}

/// x86_64: how many threads may be Terminated and not yet reclaimed, so the
/// idle loop reclaims only when there is something to reclaim. Raised when a
/// thread terminates; a reclamation pass takes it before reading the thread
/// index and adds back what it left (`rq::reclaim`). A pass that stored its
/// own count instead overwrote a termination counted meanwhile whose thread
/// its read of the index had missed, and the idle loop, which reclaims on a
/// count, left that thread and its kernel stack until another thread
/// terminated (#2233).
#[cfg(target_arch = "x86_64")]
static TERMINATED_UNRECLAIMED: AtomicU64 = AtomicU64::new(0);

/// x86_64: the tick each CPU's idle loop last tried to reclaim at.
#[cfg(target_arch = "x86_64")]
static IDLE_RECLAIM_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(u64::MAX) }; MAX_CPUS];

/// x86_64: `thread` has just been marked Terminated (`Thread::set_terminated`):
/// it is to be reclaimed, caches no page-table root, and the thread index
/// says it has terminated.
#[cfg(target_arch = "x86_64")]
pub fn note_thread_terminated(thread: &Thread) {
    // Published before it is counted: a pass that takes the count after this
    // finds the thread in the index, and one that took it before leaves the
    // count it adds to.
    rq::publish_terminated(thread);
    TERMINATED_UNRECLAIMED.fetch_add(1, Ordering::Release);
}

/// x86_64: reclaim under the scheduler-wide lock alone, which covers the
/// thread list, and the run-queue lock of the thread freed, taken without
/// waiting (`rq::reclaim`): never every run-queue lock (#1649). The
/// scheduler-wide lock is only tried: a busy one means another CPU is
/// reclaiming, or holds the whole scheduler. None before the run-queue locks
/// exist.
#[cfg(target_arch = "x86_64")]
fn reclaim_x86() -> Option<alloc::vec::Vec<Box<Thread>>> {
    without_interrupts(|| {
        let Some(mut guard) = try_lock_scheduler_list() else {
            return Some(alloc::vec::Vec::new());
        };
        let scheduler = guard.as_mut()?;
        if !rq::is_live(scheduler) {
            return None;
        }
        Some(rq::reclaim(scheduler))
    })
}

/// x86_64: the idle loop's reclamation, while a thread waits to be
/// reclaimed, at most once a tick per CPU, and only when no other CPU is
/// reclaiming (`reclaim_x86`). Then the flush of the kernel windows' pending
/// unmaps once the oldest has waited `PENDING_FLUSH_TICKS` (`kva::flush_aged`):
/// a freed kernel stack's frames come back only after a flush, and short of
/// 16 MiB pending only memory pressure made one, so exited threads' stacks
/// outlasted a suite's memory reading (#3696).
#[cfg(target_arch = "x86_64")]
pub fn reclaim_terminated_threads_from_idle() {
    if TERMINATED_UNRECLAIMED.load(Ordering::Acquire) != 0 {
        reclaim_terminated_threads_from_idle_pass();
    }
    crate::memory::kva::flush_aged(crate::time::get_ticks());
}

/// x86_64: one idle reclamation pass, at most once a tick per CPU.
#[cfg(target_arch = "x86_64")]
fn reclaim_terminated_threads_from_idle_pass() {
    let cpu = current_cpu_id_raw();
    let tick = crate::time::get_ticks();
    if cpu < MAX_CPUS && IDLE_RECLAIM_TICK[cpu].swap(tick, Ordering::Relaxed) == tick {
        return;
    }
    crate::per_cpu::preempt_disable();
    let reclaimed_threads = reclaim_x86().unwrap_or_default();
    #[cfg(feature = "testing")]
    idle_release_probe::hold();
    release_reclaimed_threads(reclaimed_threads);
    crate::per_cpu::preempt_enable();
}

pub fn reclaim_terminated_threads() {
    // Between the harvest and the release, the harvested threads are held only
    // on this caller's stack, so the caller keeps its CPU until it has freed
    // them. x86 resumes idle at its entry point after a dispatch, abandoning the
    // interrupted continuation. On ARM64 the caller may be a thread that has
    // exited, on its way out through `schedule`: a timer interrupt in between
    // switched away from it for good, and the threads it harvested stayed
    // allocated (#1712).
    crate::per_cpu::preempt_disable();

    // Harvest with interrupts masked, then release outside the scheduler lock.
    // ARM64 also masks interrupts during release; x86 keeps them available
    // throughout the page teardown while preemption remains disabled.
    let reclaimed_threads = without_interrupts(|| {
        // x86_64: only tried, as the idle loop's is: a CPU stopped while it
        // reclaims must not hold up a fork or exec on another (#1649).
        #[cfg(target_arch = "x86_64")]
        if let Some(harvested) = reclaim_x86() {
            return harvested;
        }
        let mut scheduler_lock = lock_scheduler();
        if let Some(scheduler) = scheduler_lock.as_mut() {
            scheduler.reclaim_terminated_threads()
        } else {
            alloc::vec::Vec::new()
        }
    });
    #[cfg(all(target_arch = "x86_64", feature = "testing"))]
    idle_release_probe::hold();
    release_reclaimed_threads(reclaimed_threads);
    crate::per_cpu::preempt_enable();
}

/// Forced reproduction of the window the x86 bracket above closes.
///
/// Once Ring 3 is confirmed, a dispatch of the x86 idle thread does not resume
/// it where it stopped, so a release interrupted by one is never finished.
/// Idle's first reclamation pass after that point stays inside the bracket,
/// halting with interrupts enabled until a timer tick is taken while a
/// reschedule is pending. With the bracket, the timer cannot dispatch idle,
/// the pass finishes and prints `IDLE_RELEASE_PROBE: release kept its CPU`.
/// Without its `preempt_disable()`, that tick dispatches idle, the pass never
/// finishes, and the next reclamation by any thread more than `ABANDONED_MS`
/// later panics. Without its `preempt_enable()`, idle's count grows by one per
/// pass, and idle's next pass panics on that. Either panic fails the testing
/// boot.
#[cfg(all(target_arch = "x86_64", feature = "testing"))]
mod idle_release_probe {
    use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

    const ARMED: u8 = 0;
    const HOLDING: u8 = 1;
    const FINISHED: u8 = 2;
    /// Claimed by one CPU, which records itself and the start time before it
    /// publishes `HOLDING`, so a peer that sees `HOLDING` reads both.
    const CLAIMING: u8 = 3;
    /// Halts to wait for a request and a tick before trying a later pass.
    const HOLD_HALTS: u32 = 500;

    /// A hold that has not finished this long after it began was cut short:
    /// with the bracket a hold ends within `HOLD_HALTS` interrupts.
    const ABANDONED_MS: u64 = 10_000;

    static STATE: AtomicU8 = AtomicU8::new(ARMED);
    static HELD_SINCE_MS: AtomicU64 = AtomicU64::new(0);
    /// The CPU whose idle thread holds; only that CPU's idle can be
    /// dispatched inside the hold.
    static HOLDER_CPU: AtomicU64 = AtomicU64::new(u64::MAX);

    pub(super) fn hold() {
        if !crate::syscall::handler::is_ring3_confirmed() {
            return;
        }
        // Every reclaiming context checks, so an idle that is never dispatched
        // again, or one restarted elsewhere, still fails the boot.
        if STATE.load(Ordering::Acquire) == HOLDING
            && crate::time::get_monotonic_time()
                .saturating_sub(HELD_SINCE_MS.load(Ordering::Acquire))
                > ABANDONED_MS
        {
            panic!("x86 idle release was cut short inside reclaim_terminated_threads");
        }
        let on_idle = super::with_scheduler(|scheduler| {
            scheduler.current_thread_id_inner() == Some(scheduler.idle_thread())
        });
        if on_idle != Some(true) {
            return;
        }
        // Idle runs at a count of zero, so the bracket alone accounts for one.
        if crate::per_cpu::preempt_count() & 0xFF > 1 {
            panic!("x86 idle reclamation left preemption disabled");
        }
        let cpu = crate::per_cpu::cpu_id() as u64;
        match STATE.load(Ordering::Acquire) {
            FINISHED => return,
            HOLDING if HOLDER_CPU.load(Ordering::Acquire) == cpu => {
                panic!("x86 idle was dispatched inside reclaim_terminated_threads")
            }
            HOLDING => return,
            _ => {
                if STATE
                    .compare_exchange(ARMED, CLAIMING, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return;
                }
                HOLDER_CPU.store(cpu, Ordering::Relaxed);
                HELD_SINCE_MS.store(crate::time::get_monotonic_time(), Ordering::Relaxed);
                STATE.store(HOLDING, Ordering::Release);
            }
        }
        crate::serial::write_str_bounded("IDLE_RELEASE_PROBE: holding\n");
        let masked = !x86_64::instructions::interrupts::are_enabled();
        // A request can be raised by an interrupt that does not reschedule on
        // its way out, so the pass ends only after this CPU has taken its timer
        // entry, which always does, with the request still pending. The witness
        // is the tick this CPU's own timer entry last charged its quantum at:
        // the global tick count also moves with every peer CPU's timer.
        let mut requested_at = None;
        for _ in 0..HOLD_HALTS {
            let tick = crate::arch_impl::x86_64::percpu::X86PerCpu::quantum_tick();
            match requested_at {
                Some(at) if tick != at => {
                    STATE.store(FINISHED, Ordering::Release);
                    crate::serial::write_str_bounded("IDLE_RELEASE_PROBE: release kept its CPU\n");
                    break;
                }
                None if super::is_need_resched() => requested_at = Some(tick),
                _ => {}
            }
            x86_64::instructions::interrupts::enable_and_hlt();
        }
        let _ = STATE.compare_exchange(HOLDING, ARMED, Ordering::AcqRel, Ordering::Acquire);
        if masked {
            x86_64::instructions::interrupts::disable();
        }
    }
}

/// Free reclaimed control blocks with interrupts MASKED.
///
/// Dropping a `Box<Thread>` reaches `KernelStack::drop`, which takes the
/// kernel-stack window's lock in `kva` (E1-10; until then the slot bitmap
/// `ARM64_STACK_BITMAP`). Doing that preemptibly is link 1 of the `#609` chain
/// (planning/teardown-unification/609-RCA-RETRACTION-2026-08-21.md §2.3,
/// which names this exact drop): a timer interrupt taken part-way through
/// leaves a lock holder preemptible, and builds its exception frame on
/// whatever stack the reaper is standing on. Masking closes that link, and the
/// lock being taken with interrupts masked (`#632` made the bitmap's an
/// `IrqSafeMutex`; `kva` masks around the window's) is what makes the masked
/// wait bounded rather than a spin on an orphaned lock.
///
/// The masked work here is, per thread, unmapping its stack's pages (on
/// ARM64 the window flushes them at once: one `TLBI` per page and the frames
/// back to the page caches) plus a lock-free tracing recorder: bounded work.
#[cfg(target_arch = "aarch64")]
fn release_reclaimed_threads(reclaimed_threads: alloc::vec::Vec<Box<Thread>>) {
    #[cfg(feature = "coreproof")]
    if !reclaimed_threads.is_empty() {
        crate::proof_cover!(MaskedLock);
        #[cfg(feature = "coreproof_mut_masked_lock_bare")]
        crate::proof_cover!(MaskedLockBare);
    }
    // CORE-PROOF MUTATION LEG `coreproof_mut_masked_lock` (#609, fixed by PR
    // #645; PR #632 made the bitmap lock irq-safe): the release runs
    // preemptibly again, so a timer interrupt taken
    // part-way through leaves an `ARM64_STACK_BITMAP` holder preemptible and
    // builds its exception frame on whatever stack the reaper is standing on —
    // link 1 of the #609 chain, restored. Test profiles only. Expected
    // predicate: PERCPU_STACK_ALIEN.
    //
    // ROUND 3 MEASUREMENT, recorded where the leg is rather than only in the
    // register: this half of link 1 is no longer sufficient on its own. PR #632
    // typed `ARM64_STACK_BITMAP` as an `IrqSafeMutex`, so the holder cannot be
    // preempted however this call is entered, and the orphaned lock the field
    // failure needed cannot form. 15 mutated boots moved no existing census.
    // A faithful re-introduction has to restore the bare `spin::Mutex` too.
    //
    // M7 (`coreproof_mut_masked_lock_bare`, rung 2): the bare-mutex half of
    // #609's real defect, planted alongside `kva.rs`'s unmasked hold of the
    // stack window's lock in `with_window` (both must move together, see that
    // file; before E1-10 it was `kernel_stack.rs`'s `ARM64_STACK_BITMAP` type
    // swap). This arm is REUSED, not duplicated: M7 shares M6's unmasked drop
    // exactly, because the drop being unmasked is only half of what M7 needs
    // to reopen. Expected outcome for M7 is NOT a `[COREPROOF:VIOLATION:...]`
    // line — it is the gate's own missing-RUN-record detector, because a
    // bitmap holder preempted mid-drop while the bitmap is a bare `spin::Mutex`
    // is exactly the #609 field failure: a wedged boot, not a marker. See
    // `kernel/src/proof/mutations.rs`'s M7 entry.
    #[cfg(any(
        feature = "coreproof_mut_masked_lock",
        feature = "coreproof_mut_masked_lock_bare"
    ))]
    drop(reclaimed_threads);
    #[cfg(not(any(
        feature = "coreproof_mut_masked_lock",
        feature = "coreproof_mut_masked_lock_bare"
    )))]
    without_interrupts(|| {
        drop(reclaimed_threads);
    });
}

/// Free reclaimed control blocks with interrupts as the caller left them.
///
/// On x86_64 the caller must keep preemption disabled throughout this call:
/// idle dispatch restarts its entry point and can abandon an interrupted drop.
///
/// The `#609` race the masked aarch64 release closes does not exist here: the
/// stack window's lock is taken with interrupts masked inside `kva`. What does
/// exist here is the cost: the x86_64 `KernelStack::drop` unmaps
/// `KERNEL_STACK_SIZE / 4096` pages, and once the window's pending list passes
/// 16 MiB it waits for one shootdown of the batch on each CPU. Masking that
/// would put the shootdown inside a no-interrupt window on a path reachable
/// from `interrupts/context_switch.rs`, for no gain. Mask what correctness
/// requires and no more.
#[cfg(not(target_arch = "aarch64"))]
fn release_reclaimed_threads(mut reclaimed_threads: alloc::vec::Vec<Box<Thread>>) {
    // They are past dispatch for good: their TLS entries go now (#3703).
    crate::tls::forget_thread_tls(reclaimed_threads.iter().map(|thread| thread.id));
    // Their kernel stacks go together, so the window flushes them as one
    // batch; without memory for the list, each goes with its thread.
    let mut stacks = alloc::vec::Vec::new();
    if stacks.try_reserve_exact(reclaimed_threads.len()).is_ok() {
        stacks.extend(
            reclaimed_threads
                .iter_mut()
                .filter_map(|thread| thread.kernel_stack_allocation.take()),
        );
    }
    crate::memory::kernel_stack::release_batch(stacks);
    drop(reclaimed_threads);
}

/// Add a thread as the current running thread without scheduling.
///
/// Used when manually starting the first userspace thread (init process).
/// The thread is added to the scheduler's thread list and marked as current,
/// but NOT added to the ready queue and need_resched is NOT set.
/// This allows the thread to run without the scheduler trying to preempt it.
#[allow(dead_code)]
pub fn spawn_as_current(thread: Box<Thread>) {
    note_scheduler_publication();
    without_interrupts(|| {
        let mut scheduler_lock = lock_scheduler();
        if let Some(scheduler) = scheduler_lock.as_mut() {
            scheduler.add_thread_as_current(thread);
            // NOTE: Do NOT set need_resched - we want this thread to run
        } else {
            panic!("Scheduler not initialized");
        }
    });
}

/// Perform scheduling inline from Rust kernel context (AArch64).
#[cfg(target_arch = "aarch64")]
pub fn schedule() {
    // Component C's two scheduler seams (rung 2). Every caller reaches both
    // points with interrupts ENABLED — masking is `schedule_from_kernel`'s own
    // job, further down a call chain this harness may never seam
    // (`context_switch.rs` is permanently prohibited,
    // `scripts/check-coreproof-seams.sh`) — so `SiteClass::Open` admits every
    // stimulus action, including a `TimerSqueeze` with the Open-site-biased
    // tick range described in `kernel/src/proof/stimulus.rs`.
    // This is also the exact function the existing `KernelSchedule` and
    // `Steal` adversarial ops already call on every peer step, so no new call
    // site is needed to reach it. See `kernel/src/proof/driver_c.rs`.
    //
    // Gated additionally on `coreproof_component_c`: Component A's build
    // compiles a DIFFERENT `SiteId` (twelve variants, neither scheduler-seam
    // name present), so these invocations must not exist at all outside a
    // Component C build — see `kernel/src/proof/sites.rs`.
    #[cfg(feature = "coreproof_component_c")]
    crate::proof_point!(ScheduleEntry);
    crate::arch_impl::aarch64::context_switch::run_deferred_reclamation();
    // Second Component C seam (rung 2 review, M4a): `run_deferred_reclamation()` is five
    // separate drains (`context_switch.rs`'s own doc on that function) — an unbounded amount
    // of work between `ScheduleEntry` above and the actual ~3-instruction pre-mask window at
    // `schedule_from_kernel`'s own entry. A squeeze armed here has a much shorter distance to
    // travel: only the call overhead of `schedule_from_kernel` itself stands between this
    // point and the window `coreproof_mut_cpu_identity` targets. Same `SiteClass::Open`
    // reasoning as `ScheduleEntry` above (interrupts are still enabled here — masking is
    // `schedule_from_kernel`'s own job, further in).
    #[cfg(feature = "coreproof_component_c")]
    crate::proof_point!(PreDispatchMask);
    crate::arch_impl::aarch64::context_switch::schedule_from_kernel();
}

/// Perform scheduling and return threads to switch between
///
/// x86_64: under this CPU's run-queue lock alone (`rq::schedule`), so a peer
/// whose vCPU stopped while it held its lock does not hold this pass up
/// (#1649). The whole scheduler is taken only before the run-queue locks
/// exist.
#[cfg(not(target_arch = "aarch64"))]
pub fn schedule() -> Option<(u64, u64)> {
    #[cfg(target_arch = "x86_64")]
    {
        whole_scheduler_housekeeping(current_cpu_id_raw());
        if let Some(local) = without_interrupts(|| rq::local().map(|mut local| rq::schedule(&mut local))) {
            return local;
        }
    }
    // Check if interrupts are already disabled (i.e., we're in interrupt context)
    let interrupts_were_enabled = are_enabled();

    let result = if interrupts_were_enabled {
        // Normal case: disable interrupts to prevent deadlock
        without_interrupts(|| {
            let mut scheduler_lock = lock_scheduler();
            if let Some(scheduler) = scheduler_lock.as_mut() {
                scheduler.schedule().map(|(old, new)| (old.id(), new.id()))
            } else {
                None
            }
        })
    } else {
        // Already in interrupt context - don't try to disable interrupts again
        let mut scheduler_lock = lock_scheduler();
        if let Some(scheduler) = scheduler_lock.as_mut() {
            scheduler.schedule().map(|(old, new)| (old.id(), new.id()))
        } else {
            None
        }
    };

    result
}

/// Special scheduling point called from IRQ exit path
/// This is safe to call from IRQ context when returning to user or idle
#[allow(dead_code)]
pub fn preempt_schedule_irq() {
    // IMPORTANT: This function must NOT call schedule()!
    //
    // The schedule() function updates scheduler.current_thread, but the actual
    // context switch only happens on the assembly IRETQ path. Calling schedule()
    // here would desync scheduler state from reality:
    //   1. Thread A is running
    //   2. preempt_schedule_irq calls schedule(), sets current_thread = B
    //   3. We return through softirq_exit -> irq_exit -> timer ISR -> IRETQ
    //   4. IRETQ returns to thread A's context (no switch happened)
    //   5. Scheduler thinks B is running, but A is actually running
    //   6. Next schedule() saves A's regs to B's context -> corruption
    //
    // Instead, we leave need_resched set. The assembly interrupt return path
    // (check_need_resched_and_switch) will:
    //   1. Check need_resched
    //   2. Call schedule() to decide what to switch to
    //   3. Perform the actual context switch before IRETQ
    //
    // See also: yield_current() which similarly just sets need_resched
    // and the ARCHITECTURAL CONSTRAINT comment near schedule().

    // No-op: Let the assembly IRETQ path handle context switching
}

/// Check whether the current thread is the idle thread.
///
/// The returned `Option` is `None` when the scheduler lock is busy or
/// uninitialized. claim-lint:ok: `None` here is Rust's `Option` variant, not a
/// universal claim (#790).
///
/// The comment that used to sit here claimed the `try_lock` was what made this
/// "safe to call from IRQ context" and what avoided deadlock. That belief is the
/// defect ruling R153 named, tracked as #790: a `try_lock` bounds the
/// ACQUISITION and does not affect an interrupt arriving while this CPU holds
/// the guard. The mask does, it covers the guard's whole lifetime, and it
/// restores the caller's prior DAIF/IF state on the way out, so a caller that
/// had already masked is unaffected.
///
/// Callers: the GPU PCI lock's sleep check, which refuses to put an idle thread
/// to sleep (#1785). `task::idle_sleep`'s idle-block refusal is to call it
/// too, in slice 3. The GPU PCI driver is built for AArch64 only, so x86_64
/// has no caller until then, and the dead-code allowance is scoped to it.
///
/// Review round 3. The mask delivers a SECOND repair beyond the self-deadlock
/// R153 named. The comparison below reads the CPU index twice --
/// `current_thread_id_inner()` and `idle_thread_id()` each index
/// `cpu_state[Self::current_cpu_id()]` independently -- so with interrupts
/// enabled a preemption and migration between the two reads could compare one
/// CPU's current thread against another CPU's idle thread and answer about a
/// pair that did not coexist. Masked, that window does not exist. No such
/// mis-answer has been observed; this is a window closed by construction, not
/// a bug reproduced and fixed.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub fn is_current_idle_thread() -> Option<bool> {
    without_interrupts(|| {
        if let Some(scheduler_lock) = try_lock_scheduler() {
            if let Some(scheduler) = scheduler_lock.as_ref() {
                return Some(
                    scheduler
                        .current_thread_id_inner()
                        .map(|id| id == scheduler.idle_thread_id())
                        .unwrap_or(false),
                );
            }
        }
        None
    })
}

/// Get access to the scheduler
/// This function disables interrupts to prevent deadlock with timer interrupt
pub fn with_scheduler<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&mut Scheduler) -> R,
{
    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::timer_interrupt::CPU0_BREADCRUMB_ID;
        use core::sync::atomic::Ordering;
        let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id();
        if cpu_id == 0 {
            CPU0_BREADCRUMB_ID.store(20, Ordering::Relaxed); // with_scheduler entry
        }
    }
    with_scheduler_lock(|scheduler_lock| {
        let _scheduler_scope = crate::tracing::providers::teardown::SchedulerScope::enter();
        #[cfg(target_arch = "aarch64")]
        {
            use crate::arch_impl::aarch64::timer_interrupt::CPU0_BREADCRUMB_ID;
            use core::sync::atomic::Ordering;
            let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id();
            if cpu_id == 0 {
                CPU0_BREADCRUMB_ID.store(21, Ordering::Relaxed); // after lock acquisition
            }
        }
        let result = scheduler_lock.as_mut().map(f);
        #[cfg(target_arch = "aarch64")]
        {
            use crate::arch_impl::aarch64::timer_interrupt::CPU0_BREADCRUMB_ID;
            use core::sync::atomic::Ordering;
            let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id();
            if cpu_id == 0 {
                CPU0_BREADCRUMB_ID.store(22, Ordering::Relaxed); // after closure
            }
        }
        result
    })
}

/// Emit scheduler placement facts for one thread.
pub fn dump_thread_placement(tid: u64, label: &str) {
    Scheduler::dump_thread_placement(tid, label);
}

/// Where one thread sits, and which CPUs were idle when it was asked.
///
/// #586: `Scheduler::dump_thread_placement` already computes the reader's
/// queue slot (the `position` scan in its snapshot loop) but only prints it,
/// so a test that wants the two numbers on its own one-line marker has to
/// re-scan. This accessor is that scan and nothing else -- it takes one
/// snapshot under `with_scheduler` and writes no scheduler state -- plus the
/// per-CPU idle flags, so a boot that missed its wake budget can say whether a
/// CPU was free while the reader sat queued.
/// claim-lint:ok: "nothing else" names the body of this one function, 1 of 1
/// -- loopback_wake_budget_placement_accessor_is_read_only in
/// tests/loopback_pump_structure.rs censuses that body against 6 mutating
/// call names; see #586.
#[cfg(any(feature = "boot_tests", feature = "btrt"))]
#[derive(Clone, Copy)]
pub struct ThreadPlacementFacts {
    /// The CPU whose ready queue holds this thread, or `None` if no ready
    /// queue holds it (it is running, blocked, terminated, or has no row).
    /// claim-lint:ok: the 4 non-queued dispositions listed are the states a
    /// thread can be in while absent from all MAX_CPUS ready queues scanned
    /// by `thread_placement_facts` below; see #586.
    pub queued_cpu: Option<usize>,
    /// The thread's index within `queued_cpu`'s ready queue, or `None`.
    /// claim-lint:ok: `None` here is 1 of the 2 values this field takes and
    /// it is set from the same scan as `queued_cpu`, 1 of 1 producer; see
    /// #586.
    pub queued_index: Option<usize>,
    /// Bit `n` is set when `is_cpu_idle_raw(n)` answered true at sample time.
    ///
    /// AArch64 answers from the lock-free `CPU_IS_IDLE` flag. x86_64 keeps no
    /// such flag and `is_cpu_idle_raw` returns `false` for every CPU there, so
    /// this field is informative on AArch64 and constantly 0 on x86_64. That
    /// is a stated limitation of the field, not a measured claim about x86.
    /// claim-lint:ok: "every CPU" is read off the 1 of 1 x86_64 arm of
    /// `is_cpu_idle_raw` in this file, which returns a constant `false`
    /// without consulting the cpu_id it is passed; PLAN-586 Q5 records the
    /// same limitation. See #586.
    pub idle_cpu_bitmap: u32,
}

/// Read-only placement facts for one thread (#586 wake-budget marker).
///
/// Returns `None` when `with_scheduler` declined -- the caller cannot tell
/// "not queued anywhere" from "the scheduler was unavailable" from a
/// `queued_cpu` of `None` alone, so the two are separate.
/// claim-lint:ok: the 2 distinguished outcomes are this function's own 2
/// return shapes, 1 of 1 producer each; see #586.
#[cfg(any(feature = "boot_tests", feature = "btrt"))]
pub fn thread_placement_facts(tid: u64) -> Option<ThreadPlacementFacts> {
    let queued = with_scheduler(|scheduler| {
        for cpu in 0..MAX_CPUS {
            if let Some(index) = scheduler.per_cpu_queues[cpu]
                .iter()
                .position(|&queued_tid| queued_tid == tid)
            {
                return Some((cpu, index));
            }
        }
        None
    })?;

    let mut idle_cpu_bitmap = 0u32;
    for cpu in 0..MAX_CPUS.min(32) {
        if is_cpu_idle_raw(cpu) {
            idle_cpu_bitmap |= 1u32 << cpu;
        }
    }

    Some(ThreadPlacementFacts {
        queued_cpu: queued.map(|(cpu, _)| cpu),
        queued_index: queued.map(|(_, index)| index),
        idle_cpu_bitmap,
    })
}

/// Collect the idle thread ID for each online CPU into a fixed-size buffer.
///
/// Returns the number of idle thread IDs written into `out` (one per online CPU).
/// The caller must pass a buffer large enough for `cpus_online` entries.
/// Safe to call from kernel context; disables interrupts internally.
pub fn collect_idle_thread_ids(out: &mut [u64]) -> usize {
    without_interrupts(|| {
        let scheduler_lock = lock_scheduler();
        if let Some(sched) = scheduler_lock.as_ref() {
            let count = out.len().min(MAX_CPUS);
            for i in 0..count {
                out[i] = sched.cpu_state[i].idle_thread;
            }
            count
        } else {
            0
        }
    })
}

/// Get mutable access to a specific thread (for timer interrupt handler)
/// This function disables interrupts to prevent deadlock with timer interrupt
pub fn with_thread_mut<F, R>(thread_id: u64, f: F) -> Option<R>
where
    F: FnOnce(&mut super::thread::Thread) -> R,
{
    // x86_64: under the lock of the CPU that owns the thread, which covers its
    // fields, never the whole scheduler (#1649).
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return without_interrupts(|| rq::with_thread(thread_id, |_, thread| f(thread)));
    }
    with_scheduler_lock(|scheduler_lock| {
        scheduler_lock
            .as_mut()
            .and_then(|sched| sched.get_thread_mut(thread_id).map(f))
    })
}

/// Borrow an off-CPU thread's saved state for a fork of a published row.
/// Use a try-lock because the caller may hold PROCESS_MANAGER.
#[cfg(target_arch = "x86_64")]
pub(crate) fn with_off_cpu_thread<R>(
    tid: u64,
    read: impl FnOnce(&super::thread::Thread) -> R,
) -> Option<R> {
    without_interrupts(|| {
        let guard = try_lock_scheduler()?;
        let sched = guard.as_ref()?;
        if sched.is_current_on_any_cpu(tid)
            || LEAVING_STACK.iter().any(|owner| owner.load(Ordering::Acquire) == tid)
        {
            return None;
        }
        sched.get_thread(tid).map(read)
    })
}

/// An exec by a thread other than its process's first one moved the thread's
/// row to the process's ID, `pid` (`ProcessManager::exec_take_over_group`):
/// the thread's scheduler copy, its kernel stack and its index entry name
/// that row from here on. Called by the thread itself, in that exec, once
/// PROCESS_MANAGER is released.
pub fn adopt_exec_owner(thread_id: u64, pid: u64) {
    with_thread_mut(thread_id, |thread| {
        thread.owner_pid = Some(pid);
        if let Some(stack) = thread.kernel_stack_allocation.as_mut() {
            stack.set_owner_pid(Some(pid));
        }
        #[cfg(target_arch = "x86_64")]
        rq::publish_owner(thread);
    });
}

static CREATION_PUBLICATIONS: AtomicU64 = AtomicU64::new(0);
static CREATION_PUBLICATIONS_PM_HELD: AtomicU64 = AtomicU64::new(0);
static CREATION_PUBLICATIONS_PM_HELD_INJECTED: AtomicU64 = AtomicU64::new(0);

#[inline]
fn account_creation_publication_pm_held() -> bool {
    let pm_held = crate::process::process_manager_held_on_current_cpu();
    if pm_held {
        CREATION_PUBLICATIONS_PM_HELD.fetch_add(1, Ordering::Relaxed);
    }
    pm_held
}

/// Publishing a thread to the scheduler while this CPU still holds the
/// process-manager lock is the PM->SCHEDULER nesting PR #577 removed from the
/// exec path. Detect it at the publication seam so the creation paths carry the
/// same evidence the exec commit path does.
#[inline]
fn note_scheduler_publication() {
    CREATION_PUBLICATIONS.fetch_add(1, Ordering::Relaxed);
    if account_creation_publication_pm_held() {
        crate::serial_println!("[CREATION_LOCK_ORDER:VIOLATION:PM_HELD]");
    }
}

/// Drive the publication-seam lock-order detector deliberately, through the same
/// process-manager-held predicate the production seam uses, so the production
/// counter's zero is asserted against a demonstrated ability to fire.
#[cfg(feature = "boot_tests")]
pub fn probe_publication_lock_order_injection() -> bool {
    let pm_held = account_creation_publication_pm_held();
    if pm_held {
        CREATION_PUBLICATIONS_PM_HELD_INJECTED.fetch_add(1, Ordering::Relaxed);
        crate::serial_println!("[CREATION_LOCK_ORDER:INJECTED:PM_HELD]");
    }
    pm_held
}

#[derive(Clone, Copy)]
pub struct CreationLockOrderCounters {
    pub publications: u64,
    pub pm_held: u64,
    pub pm_held_injected: u64,
}

/// Read by the boot-test oracle.
pub fn creation_lock_order_counters() -> CreationLockOrderCounters {
    CreationLockOrderCounters {
        publications: CREATION_PUBLICATIONS.load(Ordering::Relaxed),
        pm_held: CREATION_PUBLICATIONS_PM_HELD.load(Ordering::Relaxed),
        pm_held_injected: CREATION_PUBLICATIONS_PM_HELD_INJECTED.load(Ordering::Relaxed),
    }
}

/// Number of exec scheduler-side commits applied (floor oracle: proves the path ran).
pub static EXEC_SCHED_COMMITS: AtomicU64 = AtomicU64::new(0);

/// Times a commit ran while this CPU still owned the process-manager lock (must stay 0).
pub static SCHED_AFTER_PM_VIOLATIONS: AtomicU64 = AtomicU64::new(0);

/// Times a commit ran while the exec'd thread was NOT this CPU's current thread (must stay 0).
pub static EXEC_COMMIT_UNPINNED: AtomicU64 = AtomicU64::new(0);

/// Times a commit found no scheduler-side thread to write to (must stay 0).
///
/// The old in-manager `with_thread_mut` swallowed this case silently; the guaranteed consequence
/// is that the exec'd thread keeps its pre-exec context and faults on the first restore (the
/// historical `elr_el1 = 0` crash on aarch64; the analogous x86_64 failure is a resume into a
/// pre-exec `rip`/`cr3` pair). Report it, never swallow it.
pub static EXEC_COMMIT_MISSING_THREAD: AtomicU64 = AtomicU64::new(0);

/// Scheduler-side half of an exec, staged under the process-manager lock and committed
/// after it is released.
///
/// `manager.rs` finalizes the process-manager copy of `main_thread`, snapshots it into this
/// receipt, and returns it. The caller drops the process-manager guard and then calls
/// [`ExecSchedCommit::apply`], which is the only place the SCHEDULER lock is taken for exec.
/// This keeps the Level 1 (SCHEDULER) / Level 2 (PROCESS_MANAGER) hierarchy un-nested.
///
/// Shared by both architectures (#721): the receipt shape and `apply()` logic are 100%
/// arch-neutral (`CpuContext` is the per-arch type already resolved by `cfg` in
/// `task::thread`; `new_page_table_root` carries CR3 on x86_64 and TTBR0_EL1 on aarch64 —
/// the caller installs it via whichever arch register that is). A per-arch twin was
/// considered and rejected: `tests/exec_lock_order_structure.rs` pins both the struct
/// declaration and the `apply` function body to an exact count of one in
/// `kernel/src/task/scheduler.rs`, so a same-name (or differently-named) x86 twin would
/// redden that ratchet; generalizing keeps the count truthful without touching the test.
#[must_use = "the scheduler-side exec state must be committed after the process-manager lock is released"]
pub struct ExecSchedCommit {
    thread_id: u64,
    context: CpuContext,
    stack_top: VirtAddr,
    stack_bottom: VirtAddr,
    kernel_stack_top: Option<VirtAddr>,
    tls_block: VirtAddr,
    new_page_table_root: u64,
    cpu_account: Option<alloc::sync::Arc<super::thread::CpuAccount>>,
    signal_timers: Option<alloc::sync::Arc<crate::signal::IntervalTimers>>,
    /// The exec's new address space, which replaces the thread's (E2.8).
    address_space: Option<alloc::sync::Arc<crate::memory::address_space::AddressSpace>>,
}

impl ExecSchedCommit {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        thread_id: u64,
        context: CpuContext,
        stack_top: VirtAddr,
        stack_bottom: VirtAddr,
        kernel_stack_top: Option<VirtAddr>,
        tls_block: VirtAddr,
        new_page_table_root: u64,
        cpu_account: Option<alloc::sync::Arc<super::thread::CpuAccount>>,
        signal_timers: Option<alloc::sync::Arc<crate::signal::IntervalTimers>>,
        address_space: Option<alloc::sync::Arc<crate::memory::address_space::AddressSpace>>,
    ) -> Self {
        Self {
            thread_id,
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top,
            tls_block,
            new_page_table_root,
            cpu_account,
            signal_timers,
            address_space,
        }
    }

    pub fn new_page_table_root(&self) -> u64 {
        self.new_page_table_root
    }

    /// x86_64: the commit under this CPU's run-queue lock, which covers the
    /// exec'd thread, this CPU's current thread; its timers are registered
    /// once the thread receives them, so the timer pass finds a live thread
    /// for them. Returns the account and timers the thread had, to be
    /// dropped by the caller; the receipt back when the thread is not this
    /// CPU's current thread, for the whole scheduler to commit and report.
    #[cfg(target_arch = "x86_64")]
    fn commit_on_this_cpu(
        self,
    ) -> Result<
        (
            Option<alloc::sync::Arc<super::thread::CpuAccount>>,
            Option<alloc::sync::Arc<crate::signal::IntervalTimers>>,
            Option<alloc::sync::Arc<crate::memory::address_space::AddressSpace>>,
        ),
        Self,
    > {
        let Some(mut local) = rq::local() else {
            return Err(self);
        };
        if local.state().current_thread != Some(self.thread_id) {
            return Err(self);
        }
        let Some(t) = local.thread(self.thread_id) else {
            return Err(self);
        };
        t.context = self.context;
        t.clear_inline_schedule_state();
        t.stack_top = self.stack_top;
        t.stack_bottom = self.stack_bottom;
        t.kernel_stack_top = self.kernel_stack_top;
        t.tls_block = self.tls_block;
        t.set_dispatch_root(self.new_page_table_root);
        t.futex_group.store(0, core::sync::atomic::Ordering::Release);
        t.charge_cpu(crate::time::get_cpu_ticks());
        let account = core::mem::replace(&mut t.cpu_account, self.cpu_account.clone());
        let timers = core::mem::replace(&mut t.signal_timers, self.signal_timers.clone());
        let space = core::mem::replace(&mut t.address_space, self.address_space.clone());
        t.state = crate::task::thread::ThreadState::Ready;
        rq::publish_group(t);
        drop(local);
        if let (Some(timers), Some(cpu)) = (&self.signal_timers, &self.cpu_account) {
            register_signal_timers(timers, cpu);
        }
        Ok((account, timers, space))
    }

    pub fn apply(self) {
        without_interrupts(|| {
            // Oracle 1: the whole point of the receipt is that the process-manager lock is gone.
            let pm_held = crate::process::process_manager_held_on_current_cpu();

            // Oracle 2: the safety argument rests on the exec'd thread being this CPU's current
            // thread (a current thread is in no run queue, so no peer can dispatch it in the gap).
            let mut unpinned = false;
            let mut applied = false;
            // The account the thread charged before, dropped once SCHEDULER is released.
            let mut replaced_account = None;
            let mut replaced_timers = None;
            // The superseded address space, dropped after the locks as well.
            let mut replaced_space = None;
            // x86_64: the exec'd thread is this CPU's current thread, which
            // this CPU's run-queue lock covers (#1649).
            #[cfg(target_arch = "x86_64")]
            let pending = match self.commit_on_this_cpu() {
                Ok((account, timers, space)) => {
                    applied = true;
                    replaced_account = account;
                    replaced_timers = timers;
                    replaced_space = space;
                    None
                }
                Err(this) => Some(this),
            };
            #[cfg(not(target_arch = "x86_64"))]
            let pending = Some(self);
            if let Some(this) = pending {
                let mut scheduler_lock = lock_scheduler();
                if let Some(sched) = scheduler_lock.as_mut() {
                    unpinned = sched.current_thread_id_inner() != Some(this.thread_id);
                    if let (Some(timers), Some(cpu)) = (&this.signal_timers, &this.cpu_account) {
                        // x86_64: in the timer table, which needs no lock
                        // (`register_signal_timers`).
                        #[cfg(target_arch = "x86_64")]
                        let listed = rq::is_live(sched) && timer_groups::register(timers, cpu);
                        #[cfg(not(target_arch = "x86_64"))]
                        let listed = false;
                        if !listed {
                            #[cfg(target_arch = "x86_64")]
                            if rq::is_live(sched) {
                                timer_groups::OVERFLOWED.store(true, Ordering::Release);
                            }
                            sched.register_signal_timers(timers, cpu);
                        }
                    }
                    if let Some(t) = sched.get_thread_mut(this.thread_id) {
                        #[cfg(all(target_arch = "aarch64", feature = "ret_zero_pc_oracle_exec"))]
                        crate::task::ret_zero_pc_oracle::inject_exec_commit_if_armed(t);
                        t.context = this.context;
                        t.clear_inline_schedule_state();
                        t.stack_top = this.stack_top;
                        t.stack_bottom = this.stack_bottom;
                        t.kernel_stack_top = this.kernel_stack_top;
                        t.tls_block = this.tls_block;
                        // x86_64 dispatches a user thread on the root cached
                        // here (`dispatch_root`), so exec replaces it in the
                        // same hold that replaces the context. aarch64 caches
                        // the root a thread last ran on, which the reclaim
                        // pass checks: a thread that only blocks in system
                        // calls would keep the superseded root named, and the
                        // receipt for it would park.
                        t.set_dispatch_root(this.new_page_table_root);
                        // A new address space: the futex key group is read
                        // again from the process row.
                        #[cfg(target_arch = "x86_64")]
                        t.futex_group.store(0, core::sync::atomic::Ordering::Release);
                        // The interval before exec belongs to the old thread group.
                        t.charge_cpu(crate::time::get_cpu_ticks());
                        replaced_account = core::mem::replace(&mut t.cpu_account, this.cpu_account);
                        replaced_timers = core::mem::replace(&mut t.signal_timers, this.signal_timers);
                        replaced_space = core::mem::replace(&mut t.address_space, this.address_space);
                        #[cfg(target_arch = "x86_64")]
                        rq::publish_group(t);
                        #[cfg(target_arch = "aarch64")]
                        wake_index::publish_group(t);
                        #[cfg(target_arch = "aarch64")]
                        t.wait_site.clear();
                        t.state = crate::task::thread::ThreadState::Ready;
                        #[cfg(all(target_arch = "aarch64", feature = "ret_zero_pc_oracle_exec"))]
                        crate::task::ret_zero_pc_oracle::record_exec_commit_inline_state(t);
                        applied = true;
                    }
                }
            }
            drop(replaced_account);
            drop(replaced_timers);
            drop(replaced_space);

            // Gate-pinned lines must take the serial lock so a concurrent writer cannot
            // tear their bytes. The scheduler guard above is already out of scope.
            if pm_held {
                SCHED_AFTER_PM_VIOLATIONS.fetch_add(1, Ordering::Relaxed);
                crate::serial_println!("[EXEC_LOCK_ORDER:VIOLATION:PM_HELD]");
            }
            if unpinned {
                EXEC_COMMIT_UNPINNED.fetch_add(1, Ordering::Relaxed);
                crate::serial_println!("[EXEC_LOCK_ORDER:VIOLATION:UNPINNED]");
            }
            if !applied {
                EXEC_COMMIT_MISSING_THREAD.fetch_add(1, Ordering::Relaxed);
                crate::serial_println!("[EXEC_LOCK_ORDER:VIOLATION:NO_SCHED_THREAD]");
            }
            if applied && EXEC_SCHED_COMMITS.fetch_add(1, Ordering::Relaxed) == 0 {
                crate::serial_println!("[EXEC_LOCK_ORDER:FIRST_COMMIT]");
            }
        })
    }
}

/// Debug and test code that execs another process through the legacy x86_64
/// `ProcessManager::exec_process`, which rewrites only the process row,
/// installs that exec in the thread's scheduler row with this, from the row it
/// just rewrote, while PROCESS_MANAGER is still held: dispatch reads a user
/// thread's context, stacks and page-table root from its scheduler row. A
/// thread not yet published to the scheduler is published from the rewritten
/// row and needs nothing here.
#[cfg(target_arch = "x86_64")]
pub fn adopt_legacy_exec(row_thread: &Thread, root: u64) {
    with_thread_mut(row_thread.id, |thread| {
        thread.context = row_thread.context.clone();
        thread.stack_top = row_thread.stack_top;
        thread.stack_bottom = row_thread.stack_bottom;
        thread.kernel_stack_top = row_thread.kernel_stack_top;
        thread.set_dispatch_root(root);
    });
}

/// Task-context wake of an event-queue waiter
/// (`Scheduler::wake_waitqueue_thread`). x86_64: under the lock of the CPU
/// that owns it, or held for that CPU when its lock stays busy, not under the
/// whole scheduler (#1649). Elsewhere, and on x86_64 before the run-queue
/// locks exist, under the whole scheduler lock. The caller must not hold the
/// scheduler lock.
pub fn wake_waitqueue_thread(tid: u64) {
    if owner_wake(tid, rq::Wake::Io { from_isr_buffer: false }) {
        return;
    }
    with_scheduler(|sched| sched.wake_waitqueue_thread(tid));
}

/// x86_64: wake `tid` under the lock of the CPU that owns it, with this CPU's
/// for placement, or hold the wake for that CPU when its lock stays busy
/// (`rq::wake_or_hold`): never the whole scheduler (#1649). False before the
/// run-queue locks exist.
fn owner_wake(tid: u64, kind: rq::Wake) -> bool {
    if !rq_live() {
        return false;
    }
    without_interrupts(|| rq::wake_or_hold(tid, kind));
    true
}

/// x86_64: whether the run-queue locks exist.
fn rq_live() -> bool {
    rq::live()
}

/// x86_64: `set_user_affinity` under the lock of the CPU that owns the
/// thread (`rq::repin`), never the whole scheduler (#1649).
#[cfg(target_arch = "x86_64")]
fn set_user_affinity_x86(tid: u64, pin: Option<super::thread::CpuPin>) -> bool {
    without_interrupts(|| {
        rq::with_thread(tid, |held, thread| {
            thread.cpu_affinity = pin;
            rq::repin(held, tid);
        })
        .is_some()
    })
}

/// `Scheduler::unblock` for `tid`. x86_64: under the lock of the CPU that
/// owns it, or held for that CPU when its lock stays busy; the outcome is
/// then `Transitioned`, the wake being as good as made.
pub fn unblock_thread(tid: u64) -> Option<UnblockOutcome> {
    if rq_live() {
        // Counted as `Scheduler::unblock` counts the calls it takes.
        UNBLOCK_CALL_COUNT.fetch_add(1, Ordering::SeqCst);
        if rq::owner(tid).is_none() {
            return Some(UnblockOutcome::NotFound);
        }
        let outcome = without_interrupts(|| rq::wake_or_hold(tid, rq::Wake::Generic));
        return Some(outcome.unwrap_or(UnblockOutcome::Transitioned));
    }
    with_scheduler(|sched| sched.unblock(tid))
}

/// Wake `tid` for a signal (`Scheduler::unblock_for_signal`) and, with
/// `child_exit`, for a child's exit too (`unblock_for_child_exit`). x86_64:
/// under the lock of the CPU that owns it, or held for that CPU when its lock
/// stays busy.
pub fn wake_for_signal(tid: u64, child_exit: bool) {
    {
        let notices: &[rq::Notice] = if child_exit {
            &[rq::Notice::Signal, rq::Notice::ChildExit]
        } else {
            &[rq::Notice::Signal]
        };
        if without_interrupts(|| rq::notify_or_hold(tid, notices)) {
            return;
        }
    }
    with_scheduler(|sched| {
        sched.unblock_for_signal(tid);
        if child_exit {
            sched.unblock_for_child_exit(tid);
        }
    });
}

/// Wake `tid` for a child's exit (`Scheduler::unblock_for_child_exit`).
pub fn wake_for_child_exit(tid: u64) {
    if without_interrupts(|| rq::notify_or_hold(tid, &[rq::Notice::ChildExit])) {
        return;
    }
    with_scheduler(|sched| sched.unblock_for_child_exit(tid));
}

/// Mark `tid` Terminated. If it is running, the interval it is running in is
/// charged first: a thread that dies where it runs keeps that time, and its
/// parent can reap it only after this.
pub fn terminate_thread(tid: u64) -> Option<()> {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return without_interrupts(|| {
            rq::with_thread(tid, |_, thread| {
                thread.charge_cpu_if_running(crate::time::get_cpu_ticks());
                thread.set_terminated();
            })
        });
    }
    with_scheduler(|scheduler| {
        let thread = scheduler.get_thread_mut(tid)?;
        thread.charge_cpu_if_running(crate::time::get_cpu_ticks());
        thread.set_terminated();
        Some(())
    })
    .flatten()
}

/// Charge the calling thread's CPU time up to now, to it and its process, so
/// an account read next includes the interval it is running in. Returns the
/// thread's own total, in ticks.
pub fn charge_current_cpu() -> u64 {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return without_interrupts(|| {
            let mut local = rq::local()?;
            let tid = local.state().current_thread?;
            local.thread(tid).map(|thread| {
                thread.charge_cpu(crate::time::get_cpu_ticks());
                thread.cpu_ticks_total
            })
        })
        .unwrap_or(0);
    }
    with_scheduler(|scheduler| {
        scheduler.current_thread_mut().map_or(0, |thread| {
            thread.charge_cpu(crate::time::get_cpu_ticks());
            thread.cpu_ticks_total
        })
    })
    .unwrap_or(0)
}

/// The calling process's CPU time in nanoseconds, user and system together,
/// with every running thread of it charged first: the counters
/// CLOCK_PROCESS_CPUTIME_ID and the process CPU-time timers read. No
/// process-manager lock is needed for this query.
pub fn process_cpu_ns() -> Option<u64> {
    // x86_64: the account from the calling thread, and its runnable threads
    // charged under each CPU's own lock (`rq::charge_account`).
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        let account = current_cpu_account()?;
        without_interrupts(|| rq::charge_account(&account));
        let (user, system) = account.split_ns();
        return Some(user.saturating_add(system));
    }
    with_scheduler(|scheduler| {
        let account = scheduler.current_thread()?.cpu_account.clone()?;
        scheduler.charge_account_threads(&account);
        let (user, system) = account.split_ns();
        Some(user.saturating_add(system))
    })
    .flatten()
}

/// The CPU the caller runs on.
pub fn current_cpu() -> usize {
    Scheduler::current_cpu_id()
}

/// How many CPUs can schedule, as placement counts them. Lock-free.
pub fn online_cpus() -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        (crate::arch_impl::aarch64::smp::cpus_online() as usize).clamp(1, MAX_CPUS)
    }
    #[cfg(target_arch = "x86_64")]
    {
        (crate::arch_impl::x86_64::smp::cpus_online() as usize).clamp(1, MAX_CPUS)
    }
}

/// sched_setaffinity's placement of thread `tid`: `pin` keeps it on the CPU
/// the pin names, `None` lets it run anywhere. A queued thread moves to the
/// pinned CPU's queue now; a running one moves when it is next switched out,
/// which for the caller is its return to user mode. A wake held for the CPU
/// the old pin named is placed now: only that pin's CPU delivers it, so once
/// the pin changes nothing else would. False when the scheduler has no such
/// thread.
pub fn set_user_affinity(tid: u64, pin: Option<super::thread::CpuPin>) -> bool {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return set_user_affinity_x86(tid, pin);
    }
    with_scheduler(|sched| {
        let Some(old) = sched.get_thread(tid).map(|thread| thread.cpu_affinity) else {
            return false;
        };
        let held = old.is_some_and(|old| sched.pinned_wake_is_waiting_here(tid, old.cpu));
        // A thread that stands on another CPU -- running there, named by its
        // handoff records, or with its wake held there -- reaches the new home
        // at its next placement, through the migration guard. That placement
        // is the move this call asks for, so the pin says so and the guard
        // does not count it as a migration it refused.
        let pin = pin.map(|mut pin| {
            pin.relocating =
                pin.per_cpu_worker && (held || sched.stands_on_another_cpu(tid, pin.cpu));
            pin
        });
        if let Some(thread) = sched.get_thread_mut(tid) {
            thread.cpu_affinity = pin;
        }
        if held {
            let here = Scheduler::current_cpu_id();
            if !sched.retain_cpu_affine_thread(tid, here) {
                sched.per_cpu_queues[here].push_back(tid);
            }
        }
        let Some(pin) = pin else {
            return true;
        };
        let home = pin.cpu;
        let queued_elsewhere = sched
            .per_cpu_queues
            .iter()
            .enumerate()
            .any(|(cpu, queue)| cpu != home && queue.contains(&tid));
        if queued_elsewhere {
            for queue in sched.per_cpu_queues.iter_mut() {
                queue.retain(|&id| id != tid);
            }
            sched.per_cpu_queues[home].push_back(tid);
            sched.send_resched_ipi_to_cpu(home);
        }
        if let Some(cpu) = (0..MAX_CPUS).find(|&cpu| sched.cpu_state[cpu].current_thread == Some(tid)) {
            if cpu != home {
                if cpu == Scheduler::current_cpu_id() {
                    set_need_resched();
                } else {
                    sched.send_resched_ipi_to_cpu(cpu);
                }
            }
        }
        true
    })
    .unwrap_or(false)
}

/// Switch the calling thread out until it runs on a CPU of `mask`, which
/// reads its affinity mask now (`placement::leave_for_mask`). For
/// sched_setaffinity's caller, after its pin is set. Each switch releases the
/// syscall's preemption level as a sleep does, and takes it back after. The
/// caller holds no lock and is not blocked, so each switch is `schedule`'s:
/// deferred reclamation, then the inline switch.
#[cfg(target_arch = "aarch64")]
pub fn leave_for_affinity(mask: impl FnMut() -> u64) -> u32 {
    placement::leave_for_mask(mask, current_cpu, || {
        let released = super::park::release_for_sleep();
        schedule();
        super::park::retake_after_sleep(released);
    })
}

/// Register `timers`, which count `cpu`, after a timer syscall or exec changed
/// them, so the scheduler's timer pass expires them. x86_64: in the timer
/// table (`timer_groups`), which no scheduler lock covers (#1649); in the
/// scheduler's own list only when that table is full.
pub fn register_signal_timers(
    timers: &alloc::sync::Arc<crate::signal::IntervalTimers>,
    cpu: &alloc::sync::Arc<super::thread::CpuAccount>,
) {
    if rq_live() {
        if timer_groups::register(timers, cpu) {
            return;
        }
        timer_groups::OVERFLOWED.store(true, Ordering::Release);
    }
    with_scheduler(|scheduler| scheduler.register_signal_timers(timers, cpu));
}

/// x86_64: the calling thread's interval timers and the CPU account they
/// count, which its process row holds too, read under this CPU's lock: a
/// timer syscall needs no process manager for them (#1650). None for a
/// thread with no timers, or before the run-queue locks exist.
#[cfg(target_arch = "x86_64")]
pub fn current_signal_timers() -> Option<(
    alloc::sync::Arc<crate::signal::IntervalTimers>,
    alloc::sync::Arc<super::thread::CpuAccount>,
)> {
    without_interrupts(|| {
        let mut local = rq::local()?;
        let tid = local.state().current_thread?;
        let thread = local.thread(tid)?;
        Some((thread.signal_timers.clone()?, thread.cpu_account.clone()?))
    })
}

/// x86_64: a job stop's handling of thread `tid`, under the lock of the CPU
/// that owns it (#1649): parked when it is Ready to resume user code
/// (`Scheduler::block_ready_user_thread`); else, unless `spare` says it is
/// the stopping thread, the CPU running it is asked to reach a scheduling
/// point (`Scheduler::kick_thread`). Returns whether it was parked.
#[cfg(target_arch = "x86_64")]
pub fn park_for_stop(tid: u64, spare: bool) -> bool {
    without_interrupts(|| {
        rq::with_thread(tid, |held, _| {
            let parks = rq::block_ready_user_thread(held, tid);
            if !parks && !spare && held.state().current_thread == Some(tid) {
                rq::choose_again(held, tid);
            }
            parks
        })
        .unwrap_or(false)
    })
}

/// x86_64: whether thread `tid` is running or ready to run
/// (`Scheduler::thread_may_run`), under its owner's lock.
#[cfg(target_arch = "x86_64")]
pub fn thread_may_run(tid: u64) -> bool {
    without_interrupts(|| {
        rq::with_thread(tid, |_, thread| matches!(thread.state, ThreadState::Running | ThreadState::Ready))
            .unwrap_or(false)
    })
}

/// Make the signal recipient `tid` run soon
/// (`Scheduler::expedite_signal_recipient`). x86_64: under this CPU's lock
/// and, tried, the lock of the CPU that owns it (#1649).
pub fn expedite_thread(tid: u64) {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        without_interrupts(|| rq::expedite_thread(tid));
        return;
    }
    with_scheduler(|sched| sched.expedite_signal_recipient(tid));
}

/// Wake every thread sleeping to a CLOCK_REALTIME deadline, after that clock
/// was set (`Scheduler::wake_realtime_sleepers`). x86_64: each under the
/// lock of the CPU that owns it (#1649).
pub fn wake_realtime_sleepers() {
    timer_groups::request_check();
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        rq::each_live(|tid| {
            if without_interrupts(|| rq::with_thread(tid, |_, thread| thread.realtime_sleep)) == Some(true) {
                let _ = unblock_thread(tid);
            }
        });
        return;
    }
    with_scheduler(|sched| sched.wake_realtime_sleepers());
}

/// Wake every blocked thread of process row `pid` for a SIGKILL left pending,
/// and mark each so that it does not sleep again
/// (`Scheduler::wake_process_threads_for_kill`). x86_64: each under the lock
/// of the CPU that owns it, or held for it (#1649).
pub fn wake_process_threads_for_kill(pid: u64) {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        rq::each_live_of_pid(pid, |tid| {
            let state = without_interrupts(|| {
                rq::with_thread(tid, |_, thread| {
                    thread.mark_kill_pending();
                    thread.state
                })
            });
            match state {
                Some(ThreadState::BlockedOnChildExit) => wake_for_child_exit(tid),
                Some(ThreadState::BlockedOnTimer) => {
                    let _ = unblock_thread(tid);
                }
                Some(ThreadState::Blocked | ThreadState::BlockedOnSignal | ThreadState::BlockedOnIO) => {
                    wake_for_signal(tid, false)
                }
                _ => {}
            }
        });
        return;
    }
    with_scheduler(|scheduler| scheduler.wake_process_threads_for_kill(pid));
}

/// Claim every thread of process row `pid` for an immediate kill, or none
/// (`Scheduler::claim_process_threads_for_kill`). x86_64: through the thread
/// index, whose threads a pin keeps allocated; the claims are atomics on the
/// threads, so no scheduler lock is taken (#1649).
pub fn claim_process_threads_for_kill(pid: u64) -> bool {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        let pin = rq::Pin::new();
        let mut threads = alloc::vec::Vec::new();
        // A refused list makes no claim, as a thread in kill custody does,
        // and the kill takes its other path (E1-13).
        let mut refused = false;
        rq::each_tid_of_pid(pid, |tid| {
            if let Some(thread) = pin.thread(tid) {
                if threads.try_reserve(1).is_ok() {
                    threads.push(thread);
                } else {
                    refused = true;
                }
            }
        });
        if refused || threads.iter().any(|thread| thread.in_kill_custody()) {
            return false;
        }
        // A thread running on another CPU can still open a section between
        // the check and its claim; that claim fails and the others are undone.
        for (claimed, thread) in threads.iter().enumerate() {
            if !thread.claim_for_kill() {
                for thread in threads.iter().take(claimed) {
                    thread.release_kill_claim();
                }
                super::thread::wake_kill_claim_waiters();
                return false;
            }
        }
        return true;
    }
    let claimed = with_scheduler(|scheduler| scheduler.claim_process_threads_for_kill(pid)).unwrap_or(true);
    if !claimed {
        // Outside the scheduler lock: a waiter publishes under the custody
        // queue's lock and then takes the scheduler's.
        super::thread::wake_kill_claim_waiters();
    }
    claimed
}

/// x86_64: make every scheduler thread of process row `pid` non-runnable
/// (`Scheduler::terminate_process_threads`): each under the lock of the CPU
/// that owns it, a quarantine token on that CPU's queue, and the exit kick
/// watched outside the scheduler (#1649). False, doing nothing, before the
/// run-queue locks exist: the caller takes the whole scheduler.
#[cfg(target_arch = "x86_64")]
pub fn terminate_process_threads(pid: u64) -> bool {
    if rq_live() {
        use crate::tracing::providers::teardown::{EXIT_KICK_BUCKETS, EXIT_KICK_SLOTS};
        crate::tracing::providers::teardown::record_quarantine(pid);
        let bucket = pid as usize % EXIT_KICK_BUCKETS;
        rq::watch_exit_kick(bucket, pid, EXIT_KICK_SLOTS[bucket].generation());
        if crate::process::process_manager_held_on_current_cpu() {
            crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_LOCK_ORDER_SUSPECT);
        }
        let now = crate::time::get_cpu_ticks();
        rq::each_tid_of_pid(pid, |tid| {
            without_interrupts(|| {
                rq::with_thread(tid, |held, thread| {
                    // A victim running on a CPU keeps the time it ran up to
                    // the kill, charged before its row can be reaped.
                    thread.charge_cpu_if_running(now);
                    thread.set_terminated();
                    rq::quarantine_token(held, tid);
                })
            });
        });
        return true;
    }
    false
}

/// x86_64: the signal state of live thread `tid` and the process row it
/// belongs to, read from the thread index without any lock: what a signal
/// sent without PROCESS_MANAGER writes (#1650).
#[cfg(target_arch = "x86_64")]
pub fn thread_signals(tid: u64) -> Option<(u64, alloc::sync::Arc<crate::signal::ThreadSignals>)> {
    if !rq_live() {
        return None;
    }
    let pin = rq::Pin::new();
    rq::live_signals(&pin, tid)
}

/// x86_64: the live thread of process row `pid`, from the thread index.
#[cfg(target_arch = "x86_64")]
pub fn row_thread(pid: u64) -> Option<u64> {
    rq_live().then(|| rq::row_thread(pid)).flatten()
}

/// x86_64: the live threads with the process row each belongs to and its
/// signal state, from the thread index without a lock. No list when it
/// cannot be allocated: the caller then takes its process-manager path.
#[cfg(target_arch = "x86_64")]
pub fn live_signals() -> Option<alloc::vec::Vec<(u64, u64, alloc::sync::Arc<crate::signal::ThreadSignals>)>> {
    let mut out = alloc::vec::Vec::new();
    if !rq_live() {
        return Some(out);
    }
    let pin = rq::Pin::new();
    let mut refused = false;
    rq::each_live(|tid| {
        if let Some((row, signals)) = rq::live_signals(&pin, tid) {
            if out.try_reserve(1).is_ok() {
                out.push((tid, row, signals));
            } else {
                refused = true;
            }
        }
    });
    (!refused).then_some(out)
}

/// x86_64: the first live thread of `tid`'s thread group, `tid` included,
/// whose signal state `accept` takes, from the thread index without any lock
/// or allocation (E1-13).
#[cfg(target_arch = "x86_64")]
pub fn find_group_signals(
    tid: u64,
    mut accept: impl FnMut(u64, &alloc::sync::Arc<crate::signal::ThreadSignals>) -> bool,
) -> Option<(u64, alloc::sync::Arc<crate::signal::ThreadSignals>)> {
    if !rq_live() {
        return None;
    }
    let pin = rq::Pin::new();
    let mut found = None;
    rq::visit_group_threads(tid, |member| {
        if let Some((_, signals)) = rq::live_signals(&pin, member) {
            if accept(member, &signals) {
                found = Some((member, signals));
                return false;
            }
        }
        true
    });
    found
}

/// Thread `tid`'s state. x86_64: read under the lock of the CPU that owns
/// it, not the whole scheduler (#1649).
pub fn thread_state(tid: u64) -> Option<ThreadState> {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return without_interrupts(|| rq::with_thread(tid, |_, thread| thread.state));
    }
    with_scheduler(|sched| sched.get_thread(tid).map(|thread| thread.state)).flatten()
}

/// Thread `tid`'s state and deadline in one nonblocking lock hold. A busy
/// owner or concurrent migration leaves the census sample unavailable.
#[cfg(target_arch = "x86_64")]
pub(crate) fn thread_wait(tid: u64) -> Option<(ThreadState, Option<u64>)> {
    without_interrupts(|| {
        if rq_live() {
            return rq::thread_wait(tid);
        }
        let mut scheduler = try_lock_scheduler()?;
        let thread = scheduler.as_mut()?.get_thread(tid)?;
        Some((thread.state, thread.wake_time_ns))
    })
}

/// Failure-only wait evidence, using try-locks for scheduler ownership. On x86 the
/// CPU is the revalidated run-queue owner, including for a blocked thread. On
/// ARM it is the current/queued CPU or a pin; otherwise the CPU is unavailable.
pub(crate) fn try_thread_wait(tid: u64) -> Option<(ThreadState, Option<usize>, Option<u64>)> {
    without_interrupts(|| {
        #[cfg(target_arch = "x86_64")]
        if rq_live() {
            return rq::thread_wait_cpu(tid);
        }
        let scheduler = try_lock_scheduler()?;
        let sched = scheduler.as_ref()?;
        let thread = sched.get_thread(tid)?;
        let cpu = (0..MAX_CPUS).find(|&cpu| {
            sched.cpu_state[cpu].current_thread == Some(tid)
                || sched.per_cpu_queues[cpu].contains(&tid)
        }).or_else(|| thread.cpu_affinity.as_ref().map(|pin| pin.cpu));
        Some((thread.state, cpu, thread.wake_time_ns))
    })
}

/// First serial-overflow evidence. Never wait for an owner held by the failure.
#[cfg(target_arch = "x86_64")]
pub(crate) fn input_thread_snapshot(tid: u64) -> crate::input::host::diagnostics::ThreadSample {
    without_interrupts(|| rq::input_thread_snapshot(tid))
}

/// Whether a user thread has not terminated. x86_64: read from the thread
/// index without a lock.
pub fn has_live_user_threads() -> bool {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return rq::any_live_user_thread();
    }
    with_scheduler(|sched| sched.has_userspace_threads()).unwrap_or(false)
}

/// What has become of thread `tid`, for a priority-inheritance futex whose
/// owner it is: None when the scheduler has no such thread, else whether it
/// has left its PI futexes (`SchedPolicy::pi_exited`), whether it has
/// terminated, and whether a CPU still runs it. x86_64: read without a lock.
pub fn thread_fate(tid: u64) -> Option<(bool, bool, bool)> {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        let dead = rq::is_dead(tid)?;
        let pi_exited = rq::policy(tid).is_some_and(|sched| sched.pi_exited);
        return Some((pi_exited, dead, rq::is_current_anywhere(tid)));
    }
    with_scheduler(|sched| {
        let thread = sched.get_thread(tid)?;
        Some((
            thread.sched.pi_exited,
            thread.state == ThreadState::Terminated,
            sched.is_current_on_any_cpu(tid),
        ))
    })
    .flatten()
}

/// Whether any thread has ever been given SCHED_FIFO, SCHED_RR or
/// SCHED_IDLE, a boosted rank, or a nonzero nice value. Until one has, each
/// run queue is in arrival order and the scheduler keeps it that way without
/// looking at policies, and a turn ends at each reschedule.
static POLICIES_IN_USE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// A process's nice value was set to `nice` (setpriority, sched_setattr): from
/// the first nonzero one, a SCHED_OTHER or SCHED_BATCH thread's turn lasts its
/// quantum against threads of other nice values (`nice_quantum::keeps_turn`).
pub fn note_nice(nice: i8) {
    if nice != 0 {
        POLICIES_IN_USE.store(true, Ordering::Release);
    }
}

/// The executing CPU's current thread, switched out and holding its turn
/// (`Thread::turn_left`), has `ticks` of it left: count the CPU's quantum
/// from there. When the timer ended the quantum it restarted the count at
/// the default 10 ticks, which a thread kept on the CPU would otherwise run
/// whatever its own quantum. A thread that does not stay is replaced by a
/// dispatch, which sets the quantum for the thread it installs.
fn rearm_quantum(ticks: u32) {
    #[cfg(target_arch = "x86_64")]
    crate::per_cpu::set_quantum(ticks);
    #[cfg(target_arch = "aarch64")]
    crate::arch_impl::aarch64::timer_interrupt::set_quantum(ticks);
}

/// Change thread `tid`'s scheduling policy in one scheduler transaction
/// (#1320): `change` is given the policy the thread has and returns the one
/// it is to have, or an error that leaves it unchanged. The CPU the thread
/// runs or waits on chooses again under the new policy. `Err(None)` when the
/// scheduler has no such thread.
pub fn update_sched_policy<E>(
    tid: u64,
    change: impl FnOnce(super::thread::SchedPolicy) -> Result<super::thread::SchedPolicy, E>,
) -> Result<(), Option<E>> {
    // x86_64: under the lock of the CPU that owns the thread (#1649).
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return without_interrupts(|| {
            rq::with_thread(tid, |held, thread| {
                let mut sched = thread.sched.keeping_boosts(change(thread.sched).map_err(Some)?);
                if sched.is_realtime() || sched.policy == SchedPolicy::IDLE || sched.is_boosted() {
                    POLICIES_IN_USE.store(true, Ordering::Release);
                }
                sched.rr_used = 0;
                sched.rr_seen = thread.cpu_ticks_total;
                sched.yielded = false;
                sched.head_on_requeue = false;
                thread.sched = sched;
                rq::publish_policy(thread);
                rq::choose_again(held, tid);
                Ok(())
            })
            .unwrap_or(Err(None))
        });
    }
    with_scheduler(|scheduler| {
        let Some(thread) = scheduler.get_thread_mut(tid) else {
            return Err(None);
        };
        // An inherited priority or a ceiling outlasts the change.
        let mut sched = thread.sched.keeping_boosts(change(thread.sched).map_err(Some)?);
        if sched.is_realtime() || sched.policy == SchedPolicy::IDLE || sched.is_boosted() {
            POLICIES_IN_USE.store(true, Ordering::Release);
        }
        // A quantum is counted from the thread's CPU time as it stands now.
        sched.rr_used = 0;
        sched.rr_seen = thread.cpu_ticks_total;
        sched.yielded = false;
        sched.head_on_requeue = false;
        thread.sched = sched;
        let here = Scheduler::current_cpu_id();
        let running = (0..MAX_CPUS).find(|&cpu| scheduler.cpu_state[cpu].current_thread == Some(tid));
        let queued = (0..MAX_CPUS).find(|&cpu| scheduler.per_cpu_queues[cpu].contains(&tid));
        for cpu in [running, queued].into_iter().flatten() {
            if cpu == here {
                set_need_resched();
            } else {
                scheduler.send_resched_ipi_to_cpu(cpu);
            }
        }
        Ok(())
    })
    .unwrap_or(Err(None))
}

/// Change what thread `tid` runs above its own priority with: the rank it
/// inherits through priority-inheritance futexes or takes from a
/// priority-protect ceiling (`SchedPolicy::inherited`, `ceiling`, and the
/// exit mark). When its rank changes, the CPU it runs or waits on chooses
/// again. Returns the thread's policy as it stands after, None when the
/// scheduler has no such thread.
pub fn update_sched_boost(
    tid: u64,
    change: impl FnOnce(&mut super::thread::SchedPolicy),
) -> Option<super::thread::SchedPolicy> {
    // x86_64: under the lock of the CPU that owns the thread (#1649).
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return without_interrupts(|| {
            rq::with_thread(tid, |held, thread| {
                let before = thread.sched.rank();
                change(&mut thread.sched);
                let sched = thread.sched;
                rq::publish_policy(thread);
                if sched.rank() != before {
                    if sched.rank() > SchedPolicy::DEFAULT.rank() {
                        POLICIES_IN_USE.store(true, Ordering::Release);
                    }
                    rq::choose_again(held, tid);
                }
                sched
            })
        });
    }
    with_scheduler(|scheduler| {
        let thread = scheduler.get_thread_mut(tid)?;
        let before = thread.sched.rank();
        change(&mut thread.sched);
        let sched = thread.sched;
        if sched.rank() != before {
            if sched.rank() > SchedPolicy::DEFAULT.rank() {
                POLICIES_IN_USE.store(true, Ordering::Release);
            }
            let here = Scheduler::current_cpu_id();
            let running = (0..MAX_CPUS).find(|&cpu| scheduler.cpu_state[cpu].current_thread == Some(tid));
            let queued = (0..MAX_CPUS).find(|&cpu| scheduler.per_cpu_queues[cpu].contains(&tid));
            for cpu in [running, queued].into_iter().flatten() {
                if cpu == here {
                    set_need_resched();
                } else {
                    scheduler.send_resched_ipi_to_cpu(cpu);
                }
            }
        }
        Some(sched)
    })
    .flatten()
}

/// Give thread `tid` scheduling policy `sched` (`update_sched_policy`).
/// False when the scheduler has no such thread.
pub fn set_sched_policy(tid: u64, sched: super::thread::SchedPolicy) -> bool {
    update_sched_policy::<()>(tid, |_| Ok(sched)).is_ok()
}

/// Thread `tid`'s scheduling policy.
///
/// x86_64: read without a lock from the thread index, which publishes every
/// change; the run-time fields (`rr_used`, `yielded`, ...) read as their
/// defaults.
pub fn sched_policy(tid: u64) -> Option<super::thread::SchedPolicy> {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return rq::policy(tid);
    }
    with_scheduler(|scheduler| scheduler.get_thread(tid).map(|thread| thread.sched)).flatten()
}

/// Whether any CPU's run queue held a thread, or a pinned wake was held for
/// its home CPU, when the scheduler lock was last released. Read without the
/// lock. A thread queued after the read is placed with its own reschedule
/// request, so a caller that finds no queued thread is not what dispatches it.
pub fn thread_queued_anywhere() -> bool {
    QUEUED_CPUS.load(Ordering::Acquire) != 0
        || PINNED_HOLDS_OUTSTANDING
            .iter()
            .any(|holds| holds.load(Ordering::Relaxed) != 0)
}

/// The calling thread asked to yield: the next reschedule puts it behind the
/// other threads of its priority. Until some thread has a policy that ranks
/// it, every thread goes behind the rest anyway, and nothing is recorded.
pub fn note_sched_yield() {
    if !POLICIES_IN_USE.load(Ordering::Acquire) {
        return;
    }
    with_current(|scheduler| {
        if let Some(thread) = scheduler.current_thread_mut() {
            thread.sched.yielded = true;
        }
    });
}

/// Charge the open run interval of every thread that shares `account` to its
/// user and system time, so a read of the account that follows includes the
/// time its threads running on other CPUs have used. Called without the
/// process-manager lock held.
pub fn charge_account_cpu(account: &alloc::sync::Arc<super::thread::CpuAccount>) {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        without_interrupts(|| rq::charge_account(account));
        return;
    }
    with_scheduler(|scheduler| scheduler.charge_account_threads(account));
}

/// x86_64: the calling thread's CPU account, read under this CPU's lock.
#[cfg(target_arch = "x86_64")]
fn current_cpu_account() -> Option<alloc::sync::Arc<super::thread::CpuAccount>> {
    without_interrupts(|| {
        let mut local = rq::local()?;
        let tid = local.state().current_thread?;
        local.thread(tid)?.cpu_account.clone()
    })
}

/// `charge_account_cpu` for the caller's own process, found from the calling
/// thread rather than the process table, so it needs no process-manager lock
/// and is called before that lock is taken.
pub fn charge_current_process_cpu() {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        if let Some(account) = current_cpu_account() {
            without_interrupts(|| rq::charge_account(&account));
        }
        return;
    }
    with_scheduler(|scheduler| {
        if let Some(account) = scheduler.current_thread().and_then(|thread| thread.cpu_account.clone()) {
            scheduler.charge_account_threads(&account);
        }
    });
}

/// Charge a process's running threads before reading its shared CPU account.
/// Exited threads remain in that account; procfs must not sum only live threads.
/// Called before taking the process-manager lock, preserving lock order.
pub fn charge_process_cpu(pid: u64) {
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        without_interrupts(|| rq::charge_pid(pid));
        return;
    }
    with_scheduler(|scheduler| {
        let now = crate::time::get_cpu_ticks();
        for thread in scheduler.threads.iter_mut() {
            if thread.owner_pid == Some(pid) {
                thread.charge_cpu_if_running(now);
            }
        }
    });
}

/// Get a process display state from its scheduler-owned threads.
///
/// The process manager's coarse state can remain Ready even when the last
/// runnable thread blocks in a syscall. Procfs consumers such as top
/// need the thread-level runtime state to avoid presenting sleepers as CPU-bound.
pub fn get_process_display_state(owner_pid: u64) -> Option<&'static str> {
    // x86_64: from each thread under its owner's lock, tried, never the whole
    // scheduler (#1649).
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        return without_interrupts(|| rq::display_state(owner_pid));
    }
    without_interrupts(|| {
        let scheduler_lock = try_lock_scheduler()?;
        let scheduler = scheduler_lock.as_ref()?;

        let mut saw_ready = false;
        let mut saw_disk_sleep = false;
        let mut saw_blocked = false;
        let mut saw_terminated = false;

        for thread in scheduler
            .threads
            .iter()
            .filter(|thread| thread.owner_pid == Some(owner_pid))
        {
            match thread.state {
                super::thread::ThreadState::Running => return Some("Running"),
                super::thread::ThreadState::Ready => saw_ready = true,
                super::thread::ThreadState::BlockedOnIO if thread.uninterruptible_io => {
                    saw_disk_sleep = true
                }
                super::thread::ThreadState::Blocked
                | super::thread::ThreadState::BlockedOnSignal
                | super::thread::ThreadState::BlockedOnChildExit
                | super::thread::ThreadState::BlockedOnTimer
                | super::thread::ThreadState::BlockedOnIO => saw_blocked = true,
                super::thread::ThreadState::Terminated => saw_terminated = true,
            }
        }

        if saw_ready {
            Some("Ready")
        } else if saw_disk_sleep {
            Some("Disk sleep")
        } else if saw_blocked {
            Some("Blocked")
        } else if saw_terminated {
            Some("Terminated")
        } else {
            None
        }
    })
}

/// Get the current thread ID
/// This function disables interrupts to prevent deadlock with timer interrupt
pub fn current_thread_id() -> Option<u64> {
    // This CPU's state is under its own run-queue lock (E9 plan 3.2). The
    // whole scheduler adds the peers' locks, a refresh of their summaries and
    // a reschedule SGI to a peer owed a pass, on each return to EL0 (#3287).
    let local = without_interrupts(|| rq::local().map(|mut local| local.state().current_thread));
    if let Some(current) = local {
        return current;
    }
    // Before the run-queue locks exist.
    with_scheduler_lock(|scheduler_lock| {
        scheduler_lock
            .as_ref()
            .and_then(|s| s.cpu_state[Scheduler::current_cpu_id()].current_thread)
    })
}

/// Whether `thread_id` is a thread the scheduler runs in user mode. Boot code
/// that runs before its thread is registered is not one.
pub fn thread_is_user(thread_id: u64) -> bool {
    with_thread_mut(thread_id, |thread| thread.privilege == super::thread::ThreadPrivilege::User)
        .unwrap_or(false)
}

/// Set the current thread ID
/// Used during boot to establish the initial userspace thread as current
/// before jumping to userspace.
#[allow(dead_code)]
pub fn set_current_thread(thread_id: u64) {
    without_interrupts(|| {
        let mut scheduler_lock = lock_scheduler();
        if let Some(scheduler) = scheduler_lock.as_mut() {
            scheduler.set_current_thread(thread_id);
        }
    });
}

/// Yield the current thread
pub fn yield_current() {
    // CRITICAL FIX: Do NOT call schedule() here!
    // schedule() updates self.cpu_state[Self::current_cpu_id()].current_thread, but no actual context switch happens.
    // This caused the scheduler to get out of sync with reality:
    //   1. Thread A is running
    //   2. yield_current() calls schedule(), returns (A, B), sets current_thread = B
    //   3. No actual context switch - thread A continues running
    //   4. Timer fires, schedule() returns (B, C), saves thread A's regs to thread B's context
    //   5. Thread B's context is now corrupted with thread A's registers
    //
    // Instead, just set need_resched flag. The actual scheduling decision and context
    // switch will happen at the next interrupt return via check_need_resched_and_switch.
    set_need_resched();
}

// NOTE: get_pending_switch() was removed because it called schedule() which mutates
// self.cpu_state[Self::current_cpu_id()].current_thread. Calling it "just to peek" would corrupt scheduler state.
// If needed in future, implement a true peek function that doesn't mutate state.
//
// ARCHITECTURAL CONSTRAINT: Never add a function that calls schedule() "just to look"
// at what would happen. The schedule() function MUST only be called when an actual
// context switch will follow immediately. Violating this invariant will desync
// scheduler.current_thread from reality, causing register corruption in child processes.
// See commit f59bccd for the full bug investigation.

/// Set on a CPU whose next selection is its idle thread's inline schedule
/// (`fix_stale_current_thread_when_idle_executing`); that selection takes it.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
static IDLE_INLINE_SELECT: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// Allocate a new thread ID
#[allow(dead_code)]
pub fn allocate_thread_id() -> Option<u64> {
    Some(super::thread::allocate_thread_id())
}

#[cfg(target_arch = "aarch64")]
static RESCHED_REQUESTED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

#[cfg(target_arch = "aarch64")]
fn post_resched_arm64(cpu: usize) {
    RESCHED_REQUESTED[cpu].store(true, Ordering::Release);
}

#[cfg(target_arch = "aarch64")]
fn request_resched_arm64(cpu: usize) {
    post_resched_arm64(cpu);
    if cpu == current_cpu_id_raw() {
        set_need_resched();
    } else if cpu < online_cpus() {
        send_sgi_outside_scheduler_lock(crate::arch_impl::aarch64::constants::SGI_RESCHEDULE, cpu);
    }
}

/// `request_resched_arm64` for a thread just queued on `cpu` under its
/// run-queue lock (`rq::kick_queued`): an awake idle `cpu` is not sent the SGI.
#[cfg(target_arch = "aarch64")]
pub(super) fn request_resched_queued_arm64(cpu: usize) {
    post_resched_arm64(cpu);
    if cpu == current_cpu_id_raw() {
        set_need_resched();
    } else if cpu < online_cpus() {
        send_elidable_resched_outside_scheduler_lock(cpu);
    }
}

/// Ask this CPU to reschedule at its next preemption point.
///
/// The request is this CPU's alone. Another CPU is asked with a reschedule
/// IPI, whose handler sets that CPU's own flag. There used to be a global flag
/// beside the per-CPU one, set by every request and cleared by whichever CPU
/// looked first: an idle CPU's tick, a quantum expiring or a spawn on one CPU
/// then made a busy thread on another CPU give up its CPU at its next syscall
/// return, once a millisecond on a machine with an idle CPU (#1172).
pub fn set_need_resched() {
    #[cfg(target_arch = "x86_64")]
    crate::per_cpu::set_need_resched(true);
    #[cfg(target_arch = "aarch64")]
    crate::per_cpu_aarch64::set_need_resched(true);
}

/// Check and clear this CPU's need_resched flag (called from interrupt return path)
pub fn check_and_clear_need_resched() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let per_cpu = crate::per_cpu::need_resched();
        if per_cpu {
            crate::per_cpu::set_need_resched(false);
        }
        per_cpu || wake_inbox_pending_here()
    }
    #[cfg(target_arch = "aarch64")]
    {
        let per_cpu = crate::per_cpu_aarch64::need_resched();
        if per_cpu {
            crate::per_cpu_aarch64::set_need_resched(false);
        }
        per_cpu
            || RESCHED_REQUESTED.get(current_cpu_id_raw()).is_some_and(|flag| flag.load(Ordering::Acquire))
            || wake_inbox_pending_here()
    }
}

/// Check if this CPU's need_resched flag is set (without clearing it)
/// Used by can_schedule() to determine if kernel threads should be rescheduled
pub fn is_need_resched() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::per_cpu::need_resched() || wake_inbox_pending_here()
    }
    #[cfg(target_arch = "aarch64")]
    {
        crate::per_cpu_aarch64::need_resched()
            || RESCHED_REQUESTED.get(current_cpu_id_raw()).is_some_and(|flag| flag.load(Ordering::Acquire))
            || wake_inbox_pending_here()
    }
}

/// Count pending wake nodes for one CPU, for diagnosis.
pub fn isr_wakeup_depth(cpu: usize) -> usize {
    WAKE_INBOXES.get(cpu).map_or(0, WakeInbox::depth)
}

/// Whether this CPU has published work for its next scheduling pass.
#[cfg(target_arch = "aarch64")]
pub fn isr_wakeups_pending() -> bool {
    wake_inbox_pending_here()
}

/// The legacy overflow statistic. Admission reserves a node for each task.
pub fn isr_wakeup_buffer_full() -> u64 {
    0
}

/// Number of interrupt-context wakes coalesced into an already pending node.
pub fn isr_wakeup_buffer_dedup() -> u64 {
    ENQUEUE_ISR_BUFFER_DEDUP.load(Ordering::Relaxed)
}

/// Number of threads recovered from ready queues belonging to offline CPUs.
pub fn enqueue_offline_reclaimed() -> u64 {
    ENQUEUE_OFFLINE_RECLAIMED.load(Ordering::Relaxed)
}

/// Number of threads recovered from ready queues belonging to stalled CPUs.
pub fn enqueue_stalled_reclaimed() -> u64 {
    ENQUEUE_STALLED_RECLAIMED.load(Ordering::Relaxed)
}

/// Return the first offline ready queue that still contains threads.
pub fn offline_queue_occupancy() -> Option<(usize, usize)> {
    with_scheduler(|scheduler| {
        (scheduler.online_cpu_count()..MAX_CPUS).find_map(|cpu| {
            let occupancy = scheduler.per_cpu_queues[cpu].len();
            (occupancy != 0).then_some((cpu, occupancy))
        })
    })
    .flatten()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeOutcome {
    /// State transition applied inline under the scheduler lock.
    Applied,
    /// The target thread exists and is already Ready or Running.
    AlreadyRunnable,
    /// Published to its CPU's wake inbox or coalesced with a pending wake.
    Buffered,
    /// The TID has no live waiter for this wake.
    NoTarget,
}

/// Wake `tid` from any context.
pub fn wake_thread_any_context(tid: u64) -> WakeOutcome {
    if crate::per_cpu::is_initialized() && crate::per_cpu::in_interrupt() {
        if publish_irq_wake(tid, WAKE_GENERIC).is_some() {
            WakeOutcome::Buffered
        } else {
            WakeOutcome::NoTarget
        }
    } else {
        match unblock_thread(tid) {
            Some(UnblockOutcome::Transitioned) => {
                set_need_resched();
                WakeOutcome::Applied
            }
            Some(UnblockOutcome::AlreadyRunnable) => WakeOutcome::AlreadyRunnable,
            Some(UnblockOutcome::NotFound) | None => WakeOutcome::NoTarget,
        }
    }
}

/// Post an I/O wake before the caller gives up ownership of its wait entry.
/// Every live waiter has room for a wake. A missing or retired TID needs no
/// delivery, so the caller can remove that entry too.
pub fn isr_unblock_for_io(tid: u64) {
    publish_irq_wake(tid, WAKE_IO);
}

fn publish_irq_wake(tid: u64, bits: u64) -> Option<u64> {
    crate::arch_without_interrupts(|| {
        let previous = publish_wake(tid, bits, None)?;
        WAKE_SITE_ISR_UNBLOCK.fetch_add(1, Ordering::Relaxed);
        let count = if previous == 0 { &ENQUEUE_ISR_BUFFER } else { &ENQUEUE_ISR_BUFFER_DEDUP };
        count.fetch_add(1, Ordering::Relaxed);
        Some(previous)
    })
}

/// Run `f` on `tid`'s park wait word (`task::park`) without the scheduler
/// lock, through the same lock-free index wakes use. Returns no value when
/// the index cannot reach the thread.
pub(crate) fn with_park_word<R>(tid: u64, f: impl FnOnce(&crate::task::park_core::WaitWord) -> R) -> Option<R> {
    crate::arch_without_interrupts(|| {
        #[cfg(target_arch = "x86_64")]
        let pin = rq::Pin::new();
        #[cfg(target_arch = "aarch64")]
        let pin = wake_index::Pin::new();
        pin.thread(tid).map(|thread| f(&thread.park.word))
    })
}

/// IRQs stay masked from the first producer's claim through the link
/// publication. A concurrent producer may coalesce while that claim is
/// in flight: the first producer remains responsible for completing it.
fn publish_wake(tid: u64, bits: u64, placement_home: Option<usize>) -> Option<u64> {
    #[cfg(target_arch = "x86_64")]
    let pin = rq::Pin::new();
    #[cfg(target_arch = "aarch64")]
    let pin = wake_index::Pin::new();
    let (node, owner) = pin.lookup(tid)?;
    let cpu = placement_home.unwrap_or(owner);
    let inbox = WAKE_INBOXES.get(cpu)?;
    #[cfg(target_arch = "aarch64")]
    post_resched_arm64(cpu);
    let replace = placement_home.map_or(0, |_| WAKE_HOME_MASK);
    // SAFETY: the lookup pin protects the publisher and a pending node
    // keeps its thread in retirement until the consumer unlinks it.
    let previous = unsafe { inbox.publish(node, bits, replace) }?;
    if previous == 0 {
        WAKE_INBOX_CPUS.fetch_or(1 << cpu, Ordering::Release);
        kick_wake_inbox(cpu);
    }
    Some(previous)
}

fn kick_wake_inbox(cpu: usize) {
    if cpu == current_cpu_id_raw() {
        set_need_resched();
        return;
    }
    // An awake idle CPU sees the entry at its gate check, or, leaving idle,
    // in its own inbox (`note_cpu_left_idle`), so it need not be sent the SGI.
    #[cfg(target_arch = "aarch64")]
    if cpu < online_cpus() {
        send_elidable_resched_outside_scheduler_lock(cpu);
    }
    #[cfg(target_arch = "x86_64")]
    kick_irq_wake_x86(cpu);
}

fn wake_inbox_advertised(cpu: usize) -> bool {
    WAKE_INBOX_CPUS.load(Ordering::Acquire) & (1 << cpu) != 0
}

#[cfg(target_arch = "x86_64")]
fn stalled_wake_inbox_advertised(here: usize) -> bool {
    let mut pending = WAKE_INBOX_CPUS.load(Ordering::Acquire) & !(1 << here);
    while pending != 0 {
        let cpu = pending.trailing_zeros() as usize;
        pending &= pending - 1;
        if !rq::dispatching(cpu) {
            return true;
        }
    }
    false
}

/// Caller has the owner run-queue lock, or the full scheduler lock.
fn drain_wake_inbox(cpu: usize, apply: impl FnMut(u64, u64)) {
    let inbox = &WAKE_INBOXES[cpu];
    if !inbox.has_work() && !wake_inbox_advertised(cpu) {
        return;
    }
    // Clear before taking the batch. A publisher racing this pass either
    // contributes to the detached batch or sets the bit for a later pass.
    let bit = 1 << cpu;
    WAKE_INBOX_CPUS.fetch_and(!bit, Ordering::AcqRel);
    // SAFETY: callers serialize the drain with the inbox owner's lock.
    if unsafe { inbox.drain(apply) } {
        WAKE_INBOX_CPUS.fetch_or(bit, Ordering::Release);
        set_need_resched();
    }
}

#[inline]
/// Whether `cpu`'s wake inbox holds entries (`note_cpu_left_idle`).
fn wake_inbox_pending(cpu: usize) -> bool {
    WAKE_INBOXES.get(cpu).is_some_and(WakeInbox::has_work)
}

fn wake_inbox_pending_here() -> bool {
    #[cfg(target_arch = "x86_64")]
    if !crate::per_cpu::is_initialized() {
        return false;
    }
    WAKE_INBOXES.get(current_cpu_id_raw()).is_some_and(WakeInbox::has_work)
}

/// Read the current CPU ID without taking a lock. ARM64 reads MPIDR_EL1;
/// x86_64 reads the logical CPU number from this CPU's GS-relative per-CPU
/// data, which both GS bases name in kernel and user mode alike.
/// Safe to call from ISR context.
#[inline]
fn current_cpu_id_raw() -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        let mpidr: u64;
        unsafe {
            core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack));
        }
        (mpidr & 0xFF) as usize
    }
    #[cfg(target_arch = "x86_64")]
    {
        use crate::arch_impl::PerCpuOps;
        crate::arch_impl::x86_64::percpu::X86PerCpu::cpu_id() as usize
    }
}

/// Check if a CPU is idle without acquiring any lock (raw version for ISR use).
/// On non-aarch64, always returns false.
#[allow(dead_code)]
pub fn is_cpu_idle_raw(cpu_id: usize) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        is_cpu_idle(cpu_id)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = cpu_id;
        false
    }
}

/// Switch to idle thread immediately (for use by exception handlers)
/// This updates scheduler state so subsequent timer interrupts can properly schedule.
/// Call this before modifying exception frame to return to idle_loop.
pub fn switch_to_idle() {
    #[cfg(target_arch = "x86_64")]
    if without_interrupts(|| rq::local().is_some_and(|mut local| rq::switch_to_idle(&mut local))) {
        return;
    }
    with_scheduler(|sched| {
        let cpu_id = Scheduler::current_cpu_id();
        let idle_id = sched.cpu_state[cpu_id].idle_thread;
        let old_val = sched.cpu_state[cpu_id].current_thread.unwrap_or(0xDEAD);
        #[cfg(target_arch = "aarch64")]
        record_cpu_state_change(cpu_id, 2, old_val, idle_id);
        #[cfg(target_arch = "x86_64")]
        crate::arch_impl::x86_64::fpu::hand_over(sched, sched.cpu_state[cpu_id].current_thread, idle_id);
        let _ = old_val; // suppress unused warning on non-aarch64
        sched.cpu_state[cpu_id].current_thread = Some(idle_id);

        // Also update per-CPU current thread pointer. No routine serial line
        // here: this runs with the scheduler lock held and interrupts masked,
        // and a fatal signal taken on interrupt return comes through here, so
        // a line would stall every CPU's scheduling for as long as the UART
        // takes to accept it.
        #[cfg(target_arch = "x86_64")]
        if let Some(thread) = sched.get_thread_mut(idle_id) {
            let thread_ptr = thread as *const _ as *mut crate::task::thread::Thread;
            crate::per_cpu::set_current_thread(thread_ptr);
        } else {
            log::error!(
                "Exception handler: Failed to get idle thread {} from scheduler!",
                idle_id
            );
        }
    });
}

/// Make a thread that the dispatch path refused queue-reachable again.
///
/// x86_64 counterpart of the aarch64 `requeue_thread_after_save` call in the
/// `RowUnpublished`/`PmLockBusy` dispatch arm: a retry-only refusal must leave the
/// refused thread reachable, or it is stranded (neither current nor queued) forever.
/// Callers must have already redirected this CPU to idle, so `current_thread` no
/// longer names the refused thread.
#[cfg(target_arch = "x86_64")]
pub fn requeue_refused_dispatch(thread_id: u64) {
    if without_interrupts(|| {
        rq::local().is_some_and(|mut local| rq::requeue_refused_dispatch(&mut local, thread_id))
    }) {
        return;
    }
    with_scheduler(|sched| {
        if (0..MAX_CPUS).any(|cpu| sched.cpu_state[cpu].idle_thread == thread_id) {
            return;
        }
        if (0..MAX_CPUS).any(|cpu| sched.cpu_state[cpu].current_thread == Some(thread_id)) {
            return;
        }
        let Some(thread) = sched.get_thread(thread_id) else {
            return;
        };
        if thread.state != ThreadState::Ready {
            return;
        }
        if sched
            .per_cpu_queues
            .iter()
            .any(|queue| queue.contains(&thread_id))
        {
            return;
        }
        let cpu = Scheduler::current_cpu_id();
        // Slice 3e: this CPU refused the dispatch, so the thread goes back onto
        // this CPU's queue -- unless its pin names another, in which case the
        // dispatch that was refused was already on the wrong CPU and the guard
        // returns it to the right one among the online CPUs.
        if !sched.retain_cpu_affine_thread(thread_id, cpu) {
            sched.per_cpu_queues[cpu].push_back(thread_id);
        }
    });
}

/// Undo a dispatch the interrupt-return path could not complete: return the
/// undispatched thread to the ready queue and restore the interrupted thread's
/// pre-dispatch state. Only a runnable interrupted thread is transitioned back to
/// Running and dequeued. The scheduler's current_thread still records the context
/// IRETQ will actually resume; handing the CPU to idle here would strand whatever
/// lock the interrupted thread holds - which is the condition that aborts dispatch.
///
/// The dispatch may already have loaded the undispatched thread's user FS base
/// (`switch_tls`), so a resumed user thread gets its own back. Without that it
/// returned to user mode on the other thread's thread pointer: a thread
/// creating threads went on with a new thread's, and faulted once that thread
/// ended and its stack and descriptor were unmapped.
#[cfg(target_arch = "x86_64")]
pub fn abort_dispatch_and_resume(aborted_thread_id: u64, resume_thread_id: u64) {
    if without_interrupts(|| {
        rq::local().is_some_and(|mut local| {
            rq::abort_dispatch_and_resume(&mut local, aborted_thread_id, resume_thread_id)
        })
    }) {
        restore_resumed_fs_base(resume_thread_id);
        return;
    }
    with_scheduler(|sched| {
        let cpu_id = Scheduler::current_cpu_id();

        if sched.get_thread(aborted_thread_id).is_none()
            || sched.get_thread(resume_thread_id).is_none()
        {
            log::error!(
                "Cannot abort dispatch of thread {} and resume thread {}: scheduler thread missing",
                aborted_thread_id,
                resume_thread_id
            );
            return;
        }

        let should_queue = match sched.get_thread_mut(aborted_thread_id) {
            Some(thread) if thread.state != ThreadState::Terminated => {
                thread.set_ready();
                true
            }
            _ => false,
        };
        let in_queue = sched
            .per_cpu_queues
            .iter()
            .any(|queue| queue.contains(&aborted_thread_id));
        if should_queue && !in_queue {
            // Slice 3e: same disposition as `requeue_refused_dispatch`, and
            // respects the same CPU-affinity constraint on SMP.
            if !sched.retain_cpu_affine_thread(aborted_thread_id, cpu_id) {
                sched.per_cpu_queues[cpu_id].push_back(aborted_thread_id);
            }
        }

        let (resume_runnable, kernel_stack_top, thread_ptr) =
            match sched.get_thread_mut(resume_thread_id) {
                Some(thread) => {
                    let resume_runnable =
                        matches!(thread.state, ThreadState::Ready | ThreadState::Running);
                    // A wake before rollback is already visible as Ready, so taking the
                    // runnable transition preserves it; preserving Blocked keeps the
                    // thread matchable by the next wake. No wake can land between
                    // schedule and rollback while interrupts and the scheduler lock are
                    // held; buffered ISR wakes drain at the next schedule.
                    if resume_runnable {
                        thread.set_running();
                    }
                    (
                        resume_runnable,
                        thread.kernel_stack_top,
                        thread as *const _ as *mut crate::task::thread::Thread,
                    )
                }
                None => return,
            };

        if resume_runnable {
            for queue in sched.per_cpu_queues.iter_mut() {
                if let Some(position) = queue.iter().position(|&id| id == resume_thread_id) {
                    queue.remove(position);
                }
            }
        }

        sched.cpu_state[cpu_id].current_thread = Some(resume_thread_id);
        // The x87/SSE registers go back with the CPU, if the aborted dispatch
        // had already handed them over.
        crate::arch_impl::x86_64::fpu::hand_over(sched, None, resume_thread_id);
        crate::per_cpu::set_current_thread(thread_ptr);
        if let Some(kernel_stack_top) = kernel_stack_top {
            crate::per_cpu::update_tss_rsp0(kernel_stack_top.as_u64());
        }
    });
    restore_resumed_fs_base(resume_thread_id);
}

/// x86_64: load the user FS base of `resume_thread_id`, a thread an aborted
/// dispatch handed this CPU back to, when it is the current user thread again.
#[cfg(target_arch = "x86_64")]
fn restore_resumed_fs_base(resume_thread_id: u64) {
    let resumed_user = crate::per_cpu::current_thread().is_some_and(|thread| {
        thread.id == resume_thread_id && thread.privilege == super::thread::ThreadPrivilege::User
    });
    if resumed_user && crate::tls::switch_tls(resume_thread_id).is_err() {
        // No TLS block to restore, as after an exec that left none
        // (`install_exec_fs_base`): no base rather than the other thread's.
        x86_64::registers::model_specific::FsBase::write(x86_64::VirtAddr::new(0));
    }
}

/// Best-effort thread termination for EL1 crash recovery.
///
/// A fatal exception may interrupt a context that already owns SCHEDULER, so
/// this helper refuses to wait for the lock and leaves cleanup to a later path.
#[cfg(target_arch = "aarch64")]
pub fn terminate_thread_best_effort(thread_id: u64) -> bool {
    let Some(mut scheduler_lock) = try_lock_scheduler() else {
        return false;
    };
    let Some(sched) = scheduler_lock.as_mut() else {
        return false;
    };

    if let Some(thread) = sched.get_thread_mut(thread_id) {
        thread.set_terminated();
    }
    sched.remove_from_ready_queue(thread_id);
    true
}

/// Best-effort switch to idle — uses try_lock to avoid deadlock in crash handlers.
///
/// When an INSTRUCTION_ABORT or DATA_ABORT occurs from EL1, the SCHEDULER lock
/// may already be held. A local owner cannot discard the faulting stack with
/// its guard still live. When a peer owns the lock, use the ordinary fallback
/// so the idle loop can reconcile scheduler state after the peer releases it.
#[cfg(target_arch = "aarch64")]
pub fn switch_to_idle_best_effort() {
    let cpu = Scheduler::current_cpu_id();
    if cpu >= MAX_CPUS {
        return;
    }
    if SCHEDULER_HELD[cpu].load(Ordering::Relaxed) != 0 {
        crate::gpu::panic::park();
    }
    if let Some(mut scheduler_lock) = try_lock_scheduler() {
        if let Some(sched) = scheduler_lock.as_mut() {
            let cpu_id = Scheduler::current_cpu_id();
            let idle_id = sched.cpu_state[cpu_id].idle_thread;
            let old_val = sched.cpu_state[cpu_id].current_thread.unwrap_or(0xDEAD);
            record_cpu_state_change(cpu_id, 3, old_val, idle_id);
            sched.cpu_state[cpu_id].current_thread = Some(idle_id);
            // Resolve previous_thread before returning to idle. If it is a stranded
            // Ready thread, make it queue-reachable instead of simply dropping the marker.
            sched.resolve_exception_cleanup_previous_thread(cpu_id);
            unsafe {
                crate::arch_impl::aarch64::percpu::Aarch64PerCpu::set_exception_cleanup_context(
                    false,
                );
            }
        }
    } else {
        unsafe {
            crate::arch_impl::aarch64::percpu::Aarch64PerCpu::set_exception_cleanup_context(true);
        }
    }
    // If try_lock fails, the scheduler state will be stale. This function
    // is only safe for exception handlers where the lock might be held by
    // this CPU. The consolidated context switch path handles dispatch failures
    // directly under the scheduler lock hold.
}

/// Test module for scheduler state invariants
/// These tests use x86_64-specific types (VirtAddr) and are only compiled for x86_64
#[cfg(all(test, target_arch = "x86_64"))]
pub mod tests {
    use super::*;
    use crate::task::thread::{Thread, ThreadPrivilege, ThreadState};
    use alloc::boxed::Box;
    use alloc::string::String;
    use x86_64::VirtAddr;

    fn dummy_entry() {}

    fn make_thread(id: u64, state: ThreadState) -> Box<Thread> {
        let mut thread = Thread::new_with_id(
            id,
            String::from("scheduler-test-thread"),
            dummy_entry,
            VirtAddr::new(0x2000),
            VirtAddr::new(0x1000),
            VirtAddr::new(0),
            ThreadPrivilege::Kernel,
        ).expect("scheduler fixture xstate");
        thread.state = state;
        Box::new(thread)
    }

    pub fn test_unblock_does_not_duplicate_ready_queue() {
        log::info!("=== TEST: unblock avoids duplicate ready_queue entries ===");

        let idle_thread = make_thread(1, ThreadState::Ready);
        let mut scheduler = Scheduler::new(idle_thread);

        let blocked_thread_id = 2;
        let blocked_thread = make_thread(blocked_thread_id, ThreadState::Blocked);
        scheduler.add_thread(blocked_thread);
        if let Some(thread) = scheduler.get_thread_mut(blocked_thread_id) {
            thread.stop_timer_cpu();
            thread.state = ThreadState::Blocked;
        }
        scheduler.remove_from_ready_queue(blocked_thread_id);

        scheduler.unblock(blocked_thread_id);
        scheduler.unblock(blocked_thread_id);

        let count = scheduler
            .per_cpu_queues
            .iter()
            .flat_map(|q| q.iter())
            .filter(|&&id| id == blocked_thread_id)
            .count();
        assert_eq!(count, 1);

        log::info!("=== TEST PASSED: unblock avoids duplicate ready_queue entries ===");
    }

    pub fn test_schedule_does_not_duplicate_ready_queue() {
        log::info!("=== TEST: schedule avoids duplicate ready_queue entries ===");

        let idle_thread = make_thread(1, ThreadState::Ready);
        let mut scheduler = Scheduler::new(idle_thread);

        let current_thread_id = 2;
        let current_thread = make_thread(current_thread_id, ThreadState::Running);
        scheduler.add_thread(current_thread);

        let other_thread_id = 3;
        let other_thread = make_thread(other_thread_id, ThreadState::Ready);
        scheduler.add_thread(other_thread);

        scheduler.cpu_state[0].current_thread = Some(current_thread_id);
        if let Some(thread) = scheduler.get_thread_mut(current_thread_id) {
            thread.state = ThreadState::Running;
        }

        let scheduled = scheduler.schedule();
        assert_eq!(scheduled.is_some(), true);

        let count = scheduler
            .per_cpu_queues
            .iter()
            .flat_map(|q| q.iter())
            .filter(|&&id| id == current_thread_id)
            .count();
        assert_eq!(count, 1);

        log::info!("=== TEST PASSED: schedule avoids duplicate ready_queue entries ===");
    }

    /// Test that yield_current() does NOT modify scheduler.current_thread.
    ///
    /// This test validates the fix for the bug where yield_current() called schedule(),
    /// which updated self.cpu_state[Self::current_cpu_id()].current_thread without an actual context switch occurring.
    /// This caused scheduler state to desync from reality, corrupting child process
    /// register state during fork.
    ///
    /// The fix changed yield_current() to only set the need_resched flag, deferring
    /// the actual scheduling decision to the next interrupt return.
    pub fn test_yield_current_does_not_modify_scheduler_state() {
        log::info!("=== TEST: yield_current() scheduler state invariant ===");

        // Capture the current thread ID before yield
        let thread_id_before = current_thread_id();
        log::info!("Thread ID before yield_current(): {:?}", thread_id_before);

        // Call yield_current() - this should ONLY set need_resched flag
        yield_current();

        // Capture the current thread ID after yield
        let thread_id_after = current_thread_id();
        log::info!("Thread ID after yield_current(): {:?}", thread_id_after);

        // CRITICAL ASSERTION: current_thread should NOT have changed
        // If this fails, it means yield_current() is calling schedule() which
        // would cause the register corruption bug to return.
        assert_eq!(
            thread_id_before, thread_id_after,
            "BUG: yield_current() modified scheduler.current_thread! \
             This will cause fork to corrupt child registers. \
             yield_current() must ONLY set need_resched flag, not call schedule()."
        );

        // Verify that need_resched was set
        let need_resched = crate::per_cpu::need_resched();
        assert!(
            need_resched,
            "yield_current() should have set the need_resched flag"
        );

        // Clean up: clear the need_resched flag to avoid affecting other tests
        crate::per_cpu::set_need_resched(false);

        log::info!("=== TEST PASSED: yield_current() correctly preserves scheduler state ===");
    }
}

/// Public wrapper for running scheduler tests (callable from kernel main)
/// This is intentionally available but not automatically called - it can be
/// invoked manually during debugging to verify scheduler invariants.
/// Only available on x86_64 since tests use architecture-specific types.
#[cfg(target_arch = "x86_64")]
#[allow(dead_code)]
pub fn run_scheduler_tests() {
    #[cfg(test)]
    {
        tests::test_yield_current_does_not_modify_scheduler_state();
    }
    #[cfg(not(test))]
    {
        // In non-test builds, run a simplified version that doesn't use assert
        log::info!("=== Scheduler invariant check (non-test mode) ===");

        let thread_id_before = current_thread_id();
        yield_current();
        let thread_id_after = current_thread_id();

        if thread_id_before != thread_id_after {
            log::error!(
                "SCHEDULER BUG: yield_current() changed current_thread from {:?} to {:?}!",
                thread_id_before,
                thread_id_after
            );
        } else {
            log::info!("Scheduler invariant check passed: yield_current() preserves state");
        }

        // Clean up
        crate::per_cpu::set_need_resched(false);
    }
}

/// Boot-test entry point for the blocked-yet-dispatchable probe.
///
/// Runs at `SerialBoot` because the probe deliberately mutates shared scheduler
/// state and restores it exactly.
#[cfg(feature = "boot_tests")]
pub fn block_current_departure_gate_test() -> crate::test_framework::registry::TestResult {
    use crate::test_framework::registry::TestResult;
    match with_scheduler(|sched| sched.block_current_departure_gate()) {
        Some(Ok(())) => TestResult::Pass,
        Some(Err(reason)) => TestResult::Fail(reason),
        None => TestResult::Fail("departure gate could not reach the scheduler"),
    }
}

/// Boot test for #1173: a scheduling pass must not dispatch the teardown token
/// of a thread that still runs on another CPU.
///
/// The ARM64 EL0 fault kill path marks the faulting thread Terminated and
/// queues its teardown token in `terminate_process_threads`, and publishes the
/// exit kick only afterwards, in `send_exit_expedite_sgi`; the thread is still
/// this CPU's `current_thread` in between. A peer that schedules in that gap
/// meets the token with its kick unobserved. Rather than wait for a peer to
/// land in the gap, the test builds that state in a scheduler of its own and
/// runs the real ARM64 selection on it, on this CPU, twice:
///
/// * this CPU is idle, so its search declines the token and falls through to
///   idle -- the same-thread branch took a second pick from there and
///   dispatched the token;
/// * this CPU runs a thread that was queued again while running, ahead of the
///   token -- the same-thread branch's second pick met the token as its next
///   entry.
///
/// Either way the dying thread must stay Terminated and its token queued.
#[cfg(feature = "boot_tests")]
pub fn idle_pick_teardown_token_gate_test() -> crate::test_framework::registry::TestResult {
    use crate::test_framework::registry::TestResult;
    #[cfg(target_arch = "aarch64")]
    {
        without_interrupts(|| {
            let cpu = Scheduler::current_cpu_id();
            let was_idle = is_cpu_idle(cpu);
            let result =
                teardown_token_pick(cpu, false).and_then(|()| teardown_token_pick(cpu, true));
            set_cpu_idle(cpu, was_idle);
            match result {
                Ok(()) => TestResult::Pass,
                Err(reason) => TestResult::Fail(reason),
            }
        })
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Pass
    }
}

#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
fn boot_test_thread(privilege: ThreadPrivilege) -> Result<Box<Thread>, &'static str> {
    fn never_runs() {}
    let id = allocate_thread_id().ok_or("no thread id for the test scheduler")?;
    let thread = Thread::new_with_id(
        id,
        alloc::string::String::from("sched-test"),
        never_runs,
        VirtAddr::new(0x2000),
        VirtAddr::new(0x1000),
        VirtAddr::new(0),
        privilege,
    )?;
    Ok(Box::new(thread))
}

/// One pass of `idle_pick_teardown_token_gate_test`, in a scheduler built for
/// it. `cpu` is the CPU the pass runs on; `running_requeued` selects the case
/// where `cpu` runs a queued thread instead of idling.
#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
fn teardown_token_pick(cpu: usize, running_requeued: bool) -> Result<(), &'static str> {
    // A pid no process has, so its exit kick is never published.
    const DYING_PID: u64 = u64::MAX - 1173;
    let other = if cpu == 0 { 1 } else { 0 };

    let mut idle = boot_test_thread(ThreadPrivilege::Kernel)?;
    idle.set_running();
    let idle_id = idle.id();
    let mut sched = Scheduler::new(idle);
    sched.drains_wake_inboxes = false;
    sched.cpu_state[0].current_thread = None;
    sched.cpu_state[0].idle_thread = 0;
    sched.cpu_state[cpu].idle_thread = idle_id;
    sched.cpu_state[cpu].current_thread = Some(idle_id);

    let mut dying = boot_test_thread(ThreadPrivilege::User)?;
    dying.set_terminated();
    dying.owner_pid = Some(DYING_PID);
    let dying_id = dying.id();
    sched.admit_thread(dying, AdmissionRoom::unreserved());
    sched.cpu_state[other].current_thread = Some(dying_id);

    let mut running_id = None;
    if running_requeued {
        let mut running = boot_test_thread(ThreadPrivilege::Kernel)?;
        running.set_running();
        let id = running.id();
        sched.admit_thread(running, AdmissionRoom::unreserved());
        sched.cpu_state[cpu].current_thread = Some(id);
        sched.per_cpu_queues[cpu].push_back(id);
        running_id = Some(id);
    }
    sched.per_cpu_queues[cpu].push_back(dying_id);

    if let Some((_, next, _)) = sched.schedule_deferred_requeue() {
        if next == dying_id {
            return Err("a scheduling pass dispatched a teardown token whose thread runs on another CPU");
        }
        return Err("a scheduling pass switched away with nothing but a teardown token to run");
    }
    if sched.get_thread(dying_id).map(|t| t.state) != Some(ThreadState::Terminated) {
        return Err("a scheduling pass changed a teardown token's Terminated state");
    }
    let queued: alloc::vec::Vec<u64> = sched.per_cpu_queues.iter().flatten().copied().collect();
    if queued != [dying_id] {
        return Err("a scheduling pass left the queues holding more or less than the teardown token");
    }
    if let Some(id) = running_id {
        if sched.get_thread(id).map(|t| t.state) != Some(ThreadState::Running)
            || sched.cpu_state[cpu].previous_thread.is_some()
        {
            return Err("the running thread kept its CPU but was left published as switching out");
        }
    }
    Ok(())
}

/// Boot test for the ownership records the dispatch assertion reads
/// (`Scheduler::foreign_owner`).
///
/// The record it must not miss is the ARM64 switch-out one: after
/// `commit_cpu_state_after_save` the old CPU names the outgoing thread only in
/// `previous_thread`, while it still returns through the exception frame on
/// that thread's kernel stack. The selecting CPU's own records are not a
/// foreign owner, and neither is any CPU's idle thread.
#[cfg(feature = "boot_tests")]
pub fn switched_out_owner_gate_test() -> crate::test_framework::registry::TestResult {
    use crate::test_framework::registry::TestResult;
    #[cfg(target_arch = "aarch64")]
    {
        match switched_out_owner() {
            Ok(()) => TestResult::Pass,
            Err(reason) => TestResult::Fail(reason),
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Pass
    }
}

#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
fn switched_out_owner() -> Result<(), &'static str> {
    const SELECTING: usize = 1;
    const OWNER: usize = 2;

    let mut idle = boot_test_thread(ThreadPrivilege::Kernel)?;
    idle.set_running();
    let idle_id = idle.id();
    let mut sched = Scheduler::new(idle);
    let thread = boot_test_thread(ThreadPrivilege::User)?;
    let tid = thread.id();
    sched.admit_thread(thread, AdmissionRoom::unreserved());

    if sched.foreign_owner(tid, SELECTING).is_some() {
        return Err("a thread no CPU names was reported owned by another CPU");
    }
    sched.cpu_state[SELECTING].previous_thread = Some(tid);
    sched.cpu_state[SELECTING].pending_next = Some(tid);
    if sched.foreign_owner(tid, SELECTING).is_some() {
        return Err("the selecting CPU's own records were reported as another CPU's");
    }
    sched.cpu_state[SELECTING].previous_thread = None;
    sched.cpu_state[SELECTING].pending_next = None;

    sched.cpu_state[OWNER].previous_thread = Some(tid);
    if sched.foreign_owner(tid, SELECTING) != Some((OWNER, "is being switched out")) {
        return Err("a thread another CPU is still switching out was not reported owned by it");
    }
    sched.cpu_state[OWNER].previous_thread = None;
    sched.cpu_state[OWNER].pending_next = Some(tid);
    if sched.foreign_owner(tid, SELECTING) != Some((OWNER, "is being switched in")) {
        return Err("a thread another CPU has selected was not reported owned by it");
    }
    sched.cpu_state[OWNER].pending_next = None;
    sched.cpu_state[OWNER].current_thread = Some(tid);
    if sched.foreign_owner(tid, SELECTING) != Some((OWNER, "runs")) {
        return Err("a thread another CPU runs was not reported owned by it");
    }
    if sched.foreign_owner(idle_id, SELECTING).is_some() {
        return Err("an idle thread was reported owned by another CPU");
    }
    Ok(())
}

/// Drive real scheduler boundaries on every online CPU for teardown grace-period
/// boot tests. This must not use the idle-only wake helper: a retiring thread's
/// last recorded owner can still appear non-idle until that CPU crosses a
/// scheduler boundary and republishes its live-stack snapshot.
#[cfg(feature = "boot_tests")]
pub fn nudge_retirement_grace_for_test() {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::{constants::SGI_RESCHEDULE, gic, smp};

        let current_cpu = Scheduler::current_cpu_id();
        let online = smp::cpus_online() as usize;
        for cpu in 0..online.min(MAX_CPUS) {
            if cpu != current_cpu {
                gic::send_sgi(SGI_RESCHEDULE as u8, cpu as u8);
            }
        }
    }
    set_need_resched();
}

/// proc_stat(5) and proc_loadavg(5) exclude the idle tasks.
pub(crate) fn task_counts() -> super::usage::Tasks {
    let mut counts = super::usage::Tasks::default();
    #[cfg(target_arch = "x86_64")]
    if rq_live() {
        let mut idle = [0; MAX_CPUS];
        let n = collect_idle_thread_ids(&mut idle);
        without_interrupts(|| rq::count_tasks(&idle[..n], &mut counts));
        return counts;
    }
    without_interrupts(|| {
        let guard = lock_scheduler();
        if let Some(s) = guard.as_ref() {
            for t in s.threads.iter() {
                if !(0..MAX_CPUS).any(|cpu| s.cpu_state[cpu].idle_thread == t.id) {
                    counts.count(t);
                }
            }
        }
    });
    counts
}
