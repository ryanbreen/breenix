//! Per-CPU run-queue locks and dispatch ownership.
//!
//! The scheduler was one lock, and a CPU whose vCPU the host stopped while it
//! held that lock stopped scheduling on every other CPU for as long as it was
//! stopped. Each CPU now has a run-queue lock of its own. What a CPU's lock
//! protects is that CPU's slice of the scheduler -- its queue, its
//! `CpuSchedulerState`, its timer heap -- and the scheduling state of every
//! thread it owns.
//!
//! A thread's owner is the CPU whose queue holds it or that runs it; a
//! blocked thread is owned by the CPU it blocked on. The owner is kept in the
//! thread index below, beside the thread's address, so a CPU that wants to
//! touch another thread reads its owner without dereferencing it, takes that
//! CPU's lock and checks the owner again.
//!
//! `with_scheduler` and every other user of the whole `Scheduler` still hold
//! every lock: the scheduler-wide lock and every run-queue lock. Those holders
//! may move threads anywhere; when they release, the owners and the lock-free
//! per-CPU summaries are recomputed from the queues and the current threads,
//! so a holder of a single run-queue lock always finds them consistent. No
//! frequent path takes the whole scheduler: a vCPU stopped while it held every
//! lock would stop scheduling everywhere.
//!
//! The scheduler-wide lock alone covers the thread list (`Scheduler::threads`)
//! and the reclamation state; reclamation takes it, and the run-queue lock of
//! each thread it frees, and nothing else. A new thread is published without
//! it: its box goes on a lock-free list that the next holder of the
//! scheduler-wide lock moves into the thread list (`splice_spawned`).

use super::{CpuSchedulerState, DeadlineHeap, Scheduler, MAX_CPUS, SCHEDULER_HELD};
use crate::task::nice_quantum::Rivals;
use crate::task::thread::{SchedPolicy, Thread, ThreadState};
#[cfg(target_arch = "x86_64")]
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use core::cmp::Reverse;
#[cfg(target_arch = "aarch64")]
use core::sync::atomic::AtomicU8;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};

#[cfg(target_arch = "aarch64")]
const RQ_HELD: u8 = 1;
#[cfg(target_arch = "aarch64")]
const RQ_PEER_WORK: u8 = 2;

/// One CPU's run-queue lock. Held only with interrupts masked, so the CPU
/// that took it releases it.
pub(super) struct RqLock {
    #[cfg(target_arch = "x86_64")]
    held: AtomicBool,
    #[cfg(target_arch = "aarch64")]
    state: AtomicU8,
    #[cfg(target_arch = "aarch64")]
    began: AtomicU64,
}

impl RqLock {
    const fn new() -> Self {
        Self {
            #[cfg(target_arch = "x86_64")]
            held: AtomicBool::new(false),
            #[cfg(target_arch = "aarch64")]
            state: AtomicU8::new(0),
            #[cfg(target_arch = "aarch64")]
            began: AtomicU64::new(0),
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    pub(super) fn try_lock(&self) -> bool {
        self.held.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok()
    }

    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    pub(super) fn try_lock(&self) -> bool {
        let state = self.state.load(Ordering::SeqCst);
        state & RQ_HELD == 0 && self.try_lock_from(state)
    }

    /// Claim the unlocked queue and its advertised work in the same operation.
    /// A peer that drained its last candidate can no longer be locked by a
    /// stealer acting on an earlier observation.
    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    fn try_lock_for_steal(&self) -> bool {
        self.state.load(Ordering::Relaxed) == RQ_PEER_WORK && self.try_lock_from(RQ_PEER_WORK)
    }

    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    fn try_lock_from(&self, state: u8) -> bool {
        let started = crate::tracing::trace_timestamp();
        let acquired = self.state
            .compare_exchange(state, state | RQ_HELD, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        if acquired {
            let entered = crate::tracing::trace_timestamp();
            self.began.store(entered, Ordering::Relaxed);
            arm64::note_lock_interval(true, entered.wrapping_sub(started));
        }
        acquired
    }

    #[inline(always)]
    pub(super) fn is_locked(&self) -> bool {
        #[cfg(target_arch = "x86_64")]
        let held = self.held.load(Ordering::Relaxed);
        #[cfg(target_arch = "aarch64")]
        let held = self.state.load(Ordering::Relaxed) & RQ_HELD != 0;
        held
    }

    #[cfg(target_arch = "aarch64")]
    fn publish_peer_work(&self, work: bool) {
        // The holder is the only writer while RQ_HELD is set.
        self.state.store(RQ_HELD | if work { RQ_PEER_WORK } else { 0 }, Ordering::Relaxed);
    }

    #[inline(always)]
    pub(super) fn unlock(&self) {
        #[cfg(target_arch = "x86_64")]
        self.held.store(false, Ordering::Release);
        #[cfg(target_arch = "aarch64")]
        {
            let began = self.began.load(Ordering::Relaxed);
            let work = self.state.load(Ordering::Relaxed) & RQ_PEER_WORK;
            self.state.store(work, Ordering::SeqCst);
            arm64::note_lock_interval(false, crate::tracing::trace_timestamp().wrapping_sub(began));
        }
    }
}

pub(super) static RQ_LOCKS: [RqLock; MAX_CPUS] = [const { RqLock::new() }; MAX_CPUS];

/// Take every run-queue lock, or none: a busy one releases those already
/// taken, so a holder whose vCPU has stopped holds up only this caller, never
/// a CPU waiting for one of the locks this caller took first.
pub(super) fn try_lock_all() -> bool {
    for cpu in 0..MAX_CPUS {
        if !RQ_LOCKS[cpu].try_lock() {
            for taken in 0..cpu {
                RQ_LOCKS[taken].unlock();
            }
            #[cfg(target_arch = "aarch64")]
            for taken in 0..cpu {
                if taken != super::current_cpu_id_raw() {
                    kick_owed(taken);
                }
            }
            return false;
        }
    }
    true
}

/// Take every run-queue lock, waiting with none of them held while one is
/// busy.
pub(super) fn lock_all() {
    while !try_lock_all() {
        while RQ_LOCKS.iter().any(RqLock::is_locked) {
            core::hint::spin_loop();
        }
    }
}

pub(super) fn unlock_all() {
    for lock in RQ_LOCKS.iter() {
        lock.unlock();
    }
    #[cfg(target_arch = "aarch64")]
    for cpu in 0..MAX_CPUS {
        if cpu != super::current_cpu_id_raw() {
            kick_owed(cpu);
        }
    }
}

#[cfg(target_arch = "aarch64")]
mod arm64;
#[cfg(target_arch = "aarch64")]
pub(crate) use arm64::{Dispatch, PivotToken};

#[cfg(target_arch = "x86_64")]
mod index;
#[cfg(target_arch = "x86_64")]
use index::*;
#[cfg(target_arch = "x86_64")]
pub(super) use index::{insert, owner, policy, publish_group, publish_owner, publish_policy, publish_root, publish_terminated, remove, unpinned, Pin};
#[cfg(target_arch = "x86_64")]
pub(crate) use index::{reserve, unreserve};

#[cfg(target_arch = "aarch64")]
use super::wake_index::{owned_thread, set_owner};
#[cfg(target_arch = "aarch64")]
pub(super) use super::wake_index::{Pin, unpinned};
#[cfg(target_arch = "x86_64")]
use crate::task::thread::ThreadPrivilege;

#[cfg(target_arch = "aarch64")]
pub(super) fn owner(tid: u64) -> Option<usize> {
    Pin::new().owner(tid)
}

// --------------------------------------------------------- per-CPU summary

/// Per CPU, as its slice stood when its lock was last released: how many
/// threads it has to run (its queue, plus the thread it runs unless that is
/// its idle thread), whether it runs its idle thread, and the tick it last
/// entered the scheduler at. Placement reads them without locks.
///
/// A reader can find the values from before a thread that the lock's holder,
/// this CPU included, has just queued. Placement then chooses less well, and a
/// CPU that looks for work finds none, which costs no wake: the CPU with the
/// thread is asked to run it. Whoever decides not to ask, because the queue is
/// empty, must have released the lock first (`work_waits_on`).
pub(super) static CPU_LOAD: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
pub(super) static CPU_IDLE: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
pub(super) static CPU_LAST_SCHEDULE: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
pub(super) static CPU_QUEUE_LEN: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
/// Per CPU, the thread it ran when its lock was last released, plus one; 0
/// for none.
static CURRENT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Whether `tid` was some CPU's current thread when that CPU's lock was last
/// released. Read without a lock.
#[cfg(target_arch = "x86_64")]
pub(super) fn is_current_anywhere(tid: u64) -> bool {
    CURRENT.iter().any(|current| current.load(Ordering::Acquire) == tid + 1)
}

/// The live scheduler, which `SCHEDULER` holds from `init` on.
static LIVE: AtomicPtr<Scheduler> = AtomicPtr::new(core::ptr::null_mut());

/// Record the live scheduler and index its threads. Called once, with every
/// lock held, when `init` installs it.
pub(super) fn publish_live(scheduler: &mut Scheduler) {
    #[cfg(target_arch = "aarch64")]
    arm64::register_lock_intervals();
    LIVE.store(scheduler, Ordering::Release);
    let idle: [u64; MAX_CPUS] = core::array::from_fn(|cpu| scheduler.cpu_state[cpu].idle_thread);
    for thread in scheduler.threads.iter_mut() {
        let owner = idle.iter().position(|&tid| tid == thread.id()).unwrap_or(0);
        #[cfg(target_arch = "x86_64")]
        {
            super::give_boot_wake(thread);
            insert(thread, owner);
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(wake) = &thread.wake {
            wake.cpu.store(owner, Ordering::Release);
        }
    }
    refresh(scheduler);
}

/// Whether `scheduler` is the live one, whose threads the index holds. A
/// scheduler a test builds is not.
pub(super) fn is_live(scheduler: &Scheduler) -> bool {
    core::ptr::eq(LIVE.load(Ordering::Acquire), scheduler)
}

/// Recompute what a single run-queue lock holder relies on from the whole
/// scheduler, before its locks are released: every queued or running thread
/// is owned by its CPU, and the per-CPU summaries are current.
pub(super) fn refresh(scheduler: &Scheduler) {
    if !is_live(scheduler) {
        return;
    }
    for cpu in 0..MAX_CPUS {
        for &tid in scheduler.per_cpu_queues[cpu].iter() {
            set_owner(tid, cpu);
        }
        let state = &scheduler.cpu_state[cpu];
        if let Some(tid) = state.current_thread {
            set_owner(tid, cpu);
        }
        #[cfg(target_arch = "aarch64")]
        RQ_LOCKS[cpu].publish_peer_work(has_peer_work(&scheduler.per_cpu_queues[cpu], state));
        let idle = state.pending_next.or(state.current_thread) == Some(state.idle_thread);
        let busy = state.pending_next.or(state.current_thread).is_some() && !idle;
        let len = scheduler.per_cpu_queues[cpu].len() as u32;
        CPU_LOAD[cpu].store(len + busy as u32, Ordering::Relaxed);
        CPU_QUEUE_LEN[cpu].store(len, Ordering::Relaxed);
        publish_idle(cpu, idle);
        CPU_LAST_SCHEDULE[cpu].store(state.last_schedule_ticks, Ordering::Relaxed);
        CURRENT[cpu].store(state.current_thread.map_or(0, |tid| tid + 1), Ordering::Release);
        publish_next_check(cpu, scheduler.timer_heap.heaps[cpu].peek().map_or(u64::MAX, |entry| entry.0 .0));
    }
}

// ------------------------------------------------------- one CPU's slice

/// A held run-queue lock: CPU `cpu`'s slice of the live scheduler and the
/// threads it owns, and nothing else. Interrupts are masked for as long as it
/// is held, so the CPU that took it releases it.
pub(super) struct Held {
    cpu: usize,
    sched: *mut Scheduler,
}

impl Held {
    fn take(cpu: usize, sched: *mut Scheduler) -> Self {
        let me = super::current_cpu_id_raw();
        if me < MAX_CPUS {
            SCHEDULER_HELD[me].fetch_add(1, Ordering::Relaxed);
        }
        Self { cpu, sched }
    }

    pub(super) fn queue(&mut self) -> &mut VecDeque<u64> {
        // SAFETY: this CPU's lock is held, and it protects its queue.
        unsafe { &mut *core::ptr::addr_of_mut!((*self.sched).per_cpu_queues[self.cpu]) }
    }

    pub(super) fn state(&mut self) -> &mut CpuSchedulerState {
        // SAFETY: as `queue`.
        unsafe { &mut *core::ptr::addr_of_mut!((*self.sched).cpu_state[self.cpu]) }
    }

    #[cfg(target_arch = "aarch64")]
    fn state_ref(&self) -> &CpuSchedulerState {
        // SAFETY: this guard still owns this CPU's state.
        unsafe { &*core::ptr::addr_of!((*self.sched).cpu_state[self.cpu]) }
    }

    #[cfg(target_arch = "aarch64")]
    fn thread_ref(&self, tid: u64) -> Option<&Thread> {
        // SAFETY: the guard keeps the index linked and excludes a change of
        // owner until the borrow ends.
        unsafe { super::wake_index::owned_thread_ref(tid, self.cpu) }
    }

    pub(super) fn heap(&mut self) -> &mut DeadlineHeap {
        // SAFETY: as `queue`.
        unsafe { &mut *core::ptr::addr_of_mut!((*self.sched).timer_heap.heaps[self.cpu]) }
    }

    /// `tid`, if this CPU owns it.
    pub(super) fn thread(&mut self, tid: u64) -> Option<&mut Thread> {
        // SAFETY: the lock is held for the borrow of `self`.
        unsafe { owned_thread(tid, self.cpu) }
    }

    /// Two different threads this CPU owns.
    #[cfg(target_arch = "x86_64")]
    pub(super) fn two(&mut self, a: u64, b: u64) -> (Option<&mut Thread>, Option<&mut Thread>) {
        if a == b {
            return (None, None);
        }
        // SAFETY: two different threads, both owned under the held lock.
        unsafe { (owned_thread(a, self.cpu), owned_thread(b, self.cpu)) }
    }

    /// Take `tid` off the ready queue: this CPU's, the only one a thread it
    /// owns can be on.
    pub(super) fn remove_from_ready_queue(&mut self, tid: u64) {
        self.queue().retain(|&queued| queued != tid);
    }

    /// Queue `tid`, a thread this CPU now owns, at the back or the front.
    pub(super) fn enqueue(&mut self, tid: u64, front: bool) {
        #[cfg(target_arch = "aarch64")]
        {
            let state = self.state_ref();
            if self.cpu != super::current_cpu_id_raw()
                || state.pending_next.or(state.current_thread) == Some(state.idle_thread)
            {
                super::post_resched_arm64(self.cpu);
            }
            let queue = self.queue();
            assert!(queue.len() < queue.capacity(), "ready queue exceeded its admission reservation");
        }
        set_owner(tid, self.cpu);
        if front {
            self.queue().push_front(tid);
        } else {
            self.queue().push_back(tid);
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        crate::profile::calltrace::record(crate::profile::calltrace::WAKE, tid as u32, self.cpu as u64);
    }

    /// Publish the summaries placement reads, before the lock is released. Returns
    /// whether the CPU's timer may have to be set for the earliest deadline: it is
    /// another one, or the CPU leaves idle, whose own wait set the timer.
    fn publish(&mut self) -> bool {
        let cpu = self.cpu;
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: this guard owns the queue and state.
            let queue = unsafe { &*core::ptr::addr_of!((*self.sched).per_cpu_queues[cpu]) };
            RQ_LOCKS[cpu].publish_peer_work(has_peer_work(queue, self.state_ref()));
        }
        let len = self.queue().len() as u32;
        let state = self.state();
        let idle = state.pending_next.or(state.current_thread) == Some(state.idle_thread);
        let busy = state.pending_next.or(state.current_thread).is_some() && !idle;
        let last = state.last_schedule_ticks;
        let current = state.current_thread.map_or(0, |tid| tid + 1);
        CPU_LOAD[cpu].store(len + busy as u32, Ordering::Relaxed);
        CPU_QUEUE_LEN[cpu].store(len, Ordering::Relaxed);
        let was_idle = CPU_IDLE[cpu].load(Ordering::Relaxed);
        publish_idle(cpu, idle);
        CPU_LAST_SCHEDULE[cpu].store(last, Ordering::Relaxed);
        CURRENT[cpu].store(current, Ordering::Release);
        let bit = 1u64 << cpu;
        let seen = super::QUEUED_CPUS.load(Ordering::Relaxed);
        let publish = || {
            if len != 0 {
                let was = super::QUEUED_CPUS.fetch_or(bit, Ordering::Release);
                (was, was | bit)
            } else {
                let was = super::QUEUED_CPUS.fetch_and(!bit, Ordering::Release);
                (was, was & !bit)
            }
        };
        // Only the holder of this lock changes the bit. x86_64 gets its barrier from the write.
        let (was, is) = if (seen & bit != 0) != (len != 0) {
            super::pressure::queued(cpu, publish)
        } else if cfg!(target_arch = "aarch64") {
            (seen, seen)
        } else {
            publish()
        };
        if super::pressure::watched() {
            let runs = self.state().pending_next.or(self.state().current_thread);
            let stall = runs.and_then(|tid| self.thread(tid)).map_or(0, |thread| thread.signals.usage.stall.load(Ordering::Relaxed));
            super::pressure::runs(cpu, stall, was_idle != idle || was != is);
        }
        let deadline = self.heap().peek().map_or(u64::MAX, |entry| entry.0 .0);
        let arm = deadline != u64::MAX && (next_deadline(cpu) != deadline || was_idle && !idle);
        publish_next_check(cpu, deadline);
        arm
    }
}

#[cfg(target_arch = "aarch64")]
fn is_peer_candidate(state: &CpuSchedulerState, tid: u64) -> bool {
    Some(tid) != state.current_thread && Some(tid) != state.pending_next
}

#[cfg(target_arch = "aarch64")]
fn has_peer_work(queue: &VecDeque<u64>, state: &CpuSchedulerState) -> bool {
    queue.iter().any(|&tid| is_peer_candidate(state, tid))
}

impl Drop for Held {
    fn drop(&mut self) {
        let arm = self.publish();
        RQ_LOCKS[self.cpu].unlock();
        let me = super::current_cpu_id_raw();
        #[cfg(target_arch = "aarch64")]
        if me != self.cpu {
            kick_owed(self.cpu);
        }
        if me < MAX_CPUS {
            SCHEDULER_HELD[me].fetch_sub(1, Ordering::Relaxed);
        }
        #[cfg(target_arch = "x86_64")]
        super::send_deferred_resched_ipis();
        #[cfg(target_arch = "aarch64")]
        super::send_deferred_sgis(me);
        // Another CPU only takes deadlines out, and this one's timer then asks again.
        if arm && me == self.cpu {
            super::arm_own_deadline(me);
        }
    }
}

#[cfg(target_arch = "aarch64")]
static DISPATCH_OWED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

#[cfg(target_arch = "aarch64")]
fn kick_owed(cpu: usize) {
    if DISPATCH_OWED[cpu].load(Ordering::SeqCst) && !super::idle_looks_again(cpu) {
        request_resched(cpu);
    }
}

/// Try the local lock twice, announcing an owed pass between the attempts.
/// A failed second attempt means a releaser will see the flag after unlock.
#[cfg(target_arch = "aarch64")]
pub(super) fn try_dispatch(cpu: usize) -> Option<Held> {
    if cpu >= MAX_CPUS || !live() {
        return None;
    }
    let held = try_remote(cpu).or_else(|| {
        DISPATCH_OWED[cpu].store(true, Ordering::SeqCst);
        try_remote(cpu)
    })?;
    DISPATCH_OWED[cpu].store(false, Ordering::SeqCst);
    Some(held)
}

/// This CPU's run-queue lock, waited for. None before the live scheduler
/// exists. Interrupts must be masked.
///
/// The only other holders of this lock are a peer that tried it, which holds
/// it briefly, and a holder of the whole scheduler.
pub(super) fn local() -> Option<Held> {
    let sched = LIVE.load(Ordering::Acquire);
    let cpu = super::current_cpu_id_raw();
    if sched.is_null() || cpu >= MAX_CPUS {
        return None;
    }
    if SCHEDULER_HELD[cpu].load(Ordering::Relaxed) != 0 {
        panic!("scheduler: CPU {} took its run-queue lock while holding a scheduler lock", cpu);
    }
    while !RQ_LOCKS[cpu].try_lock() {
        core::hint::spin_loop();
    }
    Some(Held::take(cpu, sched))
}

/// CPU `cpu`'s run-queue lock, if it is free now. Never waits: a CPU whose
/// vCPU has stopped while it holds its lock is passed over.
pub(super) fn try_remote(cpu: usize) -> Option<Held> {
    let sched = LIVE.load(Ordering::Acquire);
    if sched.is_null() || cpu >= MAX_CPUS || !RQ_LOCKS[cpu].try_lock() {
        return None;
    }
    Some(Held::take(cpu, sched))
}

fn try_steal_lock(cpu: usize) -> Option<Held> {
    #[cfg(target_arch = "x86_64")]
    return try_remote(cpu);
    #[cfg(target_arch = "aarch64")]
    {
        let sched = LIVE.load(Ordering::Acquire);
        if sched.is_null() || !RQ_LOCKS[cpu].try_lock_for_steal() {
            return None;
        }
        Some(Held::take(cpu, sched))
    }
}

// ------------------------------------------------------------- liveness

/// Per CPU, when a tick can request a pass for this timer heap. A claim can
/// move this later than the actual heap deadline.
static NEXT_CHECK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(u64::MAX) }; MAX_CPUS];

/// The heap minimum published by the queue owner. A tick's claim cannot hide
/// a due timer from a peer already running a dispatch pass.
static NEXT_DEADLINE: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(u64::MAX) }; MAX_CPUS];

/// The earliest deadline in `cpu`'s heap, for its timer.
pub(super) fn next_deadline(cpu: usize) -> u64 {
    NEXT_DEADLINE[cpu].load(Ordering::Acquire)
}

fn publish_next_check(cpu: usize, deadline: u64) {
    NEXT_DEADLINE[cpu].store(deadline, Ordering::Release);
    NEXT_CHECK[cpu].store(deadline, Ordering::Release);
}

/// Claim `cpu`'s due deadline for a pass on this CPU: it moves a tick later,
/// and the pass publishes the real next one (`timer_deadline_due`).
pub(super) fn claim_due(cpu: usize, now: u64, retry: u64) -> bool {
    let deadline = NEXT_CHECK[cpu].load(Ordering::Acquire);
    deadline != u64::MAX
        && now >= deadline
        && NEXT_CHECK[cpu]
            .compare_exchange(deadline, retry, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
}

/// Claim a due deadline of a CPU other than `me`, whose sleepers this CPU's
/// pass then wakes (`expire_timers`). With one heap any CPU's tick found every
/// due deadline, so a sleep waited for the next tick of any of them, not of
/// its own CPU alone.
pub(super) fn claim_other_due(me: usize, now: u64, retry: u64) -> bool {
    (0..MAX_CPUS).any(|cpu| {
        cpu != me && NEXT_CHECK[cpu].load(Ordering::Relaxed) <= now && claim_due(cpu, now, retry)
    })
}

/// Whether `cpu` is online and has entered the scheduler, or returned from an
/// interrupt, recently enough to dispatch newly runnable work: the staleness
/// test `Scheduler::cpu_accepts_wakeups` makes, from the published ticks.
pub(super) fn accepts_wakeups(cpu: usize) -> bool {
    let online = online();
    if cpu >= online {
        return false;
    }
    if cpu == super::current_cpu_id_raw() {
        return true;
    }
    #[cfg(target_arch = "x86_64")]
    if spinning(cpu) {
        return false;
    }
    let last = CPU_LAST_SCHEDULE[cpu].load(Ordering::Relaxed).max(super::last_interrupt_return_tick(cpu));
    crate::time::get_ticks().wrapping_sub(last) <= super::CPU_STALL_TICKS
}

/// Whether `cpu` can dispatch a thread queued on it now: it accepts wakeups,
/// and it has entered the scheduler, or returned from an interrupt with
/// preemption on, within `CPU_STALL_TICKS`. A CPU whose interrupts return with
/// preemption held off still runs and still takes the threads pinned to it,
/// but its queue waits for the section to end. In a testing boot under the x86
/// gate, CPU 0's boot thread, which is its idle thread, held preemption off
/// for 11.6 s while it created the boot's processes and waited for their
/// reads, and looked idle throughout; woken threads placed there waited up to
/// 1.5 s for a peer to take them. Placement passes such a CPU over for
/// unpinned threads, and peers take its unpinned queued ones.
pub(super) fn dispatching(cpu: usize) -> bool {
    if !accepts_wakeups(cpu) {
        return false;
    }
    if cpu == super::current_cpu_id_raw() {
        return true;
    }
    let last = CPU_LAST_SCHEDULE[cpu].load(Ordering::Relaxed).max(super::last_dispatchable_return_tick(cpu));
    crate::time::get_ticks().wrapping_sub(last) <= super::CPU_STALL_TICKS
}

/// Publish whether `cpu` runs its idle thread or has chosen it next, with
/// `cpu`'s lock held. x86_64: a CPU published leaving idle checks its wake
/// inbox (`note_cpu_left_idle`), which an awake idle CPU may have been left
/// to read without an interrupt.
fn publish_idle(cpu: usize, idle: bool) {
    #[cfg(target_arch = "x86_64")]
    let was = CPU_IDLE[cpu].load(Ordering::Relaxed);
    CPU_IDLE[cpu].store(idle, Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    if was && !idle {
        super::note_cpu_left_idle(cpu);
    }
}

/// x86_64: whether `cpu` runs its idle thread, or is committed to it, as of
/// its last release, idle housekeeping included (`resched_elided_x86`).
#[cfg(target_arch = "x86_64")]
pub(super) fn idle_published(cpu: usize) -> bool {
    CPU_IDLE[cpu].load(Ordering::Relaxed)
}

/// Whether `cpu` runs its idle thread and no idle housekeeping, as of its last
/// release.
pub(super) fn is_idle(cpu: usize) -> bool {
    let idle = CPU_IDLE[cpu].load(Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    let idle = idle && !super::IDLE_HOUSEKEEPING[cpu].load(Ordering::Acquire);
    idle
}

/// The least loaded CPU that is dispatching, `prefer` among equals; else the
/// least loaded that accepts wakeups; `prefer` when none does.
pub(super) fn least_loaded(prefer: usize) -> usize {
    let online = online();
    let pick = |usable: fn(usize) -> bool| {
        (0..online).filter(|&cpu| usable(cpu)).min_by_key(|&cpu| (load(cpu), cpu != prefer))
    };
    pick(dispatching).or_else(|| pick(accepts_wakeups)).unwrap_or(prefer)
}

/// `Scheduler::cpu_load` from the published summaries: the threads `cpu` has
/// to run as of its last release, with a CPU whose idle loop is running
/// housekeeping counted busy. That housekeeping holds preemption off, so a
/// thread queued there waits for all of it; it starts and ends without the
/// run-queue lock, so it is read here rather than published.
fn load(cpu: usize) -> u32 {
    let load = CPU_LOAD[cpu].load(Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    let load = load + (CPU_IDLE[cpu].load(Ordering::Relaxed)
        && super::IDLE_HOUSEKEEPING[cpu].load(Ordering::Acquire)) as u32;
    load
}

// ------------------------------------------------------ the dispatch path

use super::{
    count_pinned_migration_refusal, drain_wake_inbox, observe_exit_kick, publish_wake,
    record_ready_site, trace_sched_diag,
    UnblockOutcome, ENQUEUE_ALREADY_QUEUED_OK, ENQUEUE_DEFERRED,
    ENQUEUE_ISR_BUFFER_DRAINED_OK, ENQUEUE_SAME_LOCK_OK, ENQUEUE_STALLED_RECLAIMED,
    ENQUEUE_TIMER_WAKE, PINNED_HOLD_PEN_MIGRATED,
    PINNED_PUBLISH_DISCARDED, POLICIES_IN_USE, READY_SITE_SCHEDULE, READY_SITE_TIMER,
    READY_SITE_UNBLOCK, READY_SITE_WAKE_IO_ISR_DRAIN, READY_SITE_WAKE_IO_LOCKED,
    TRACE_SCHED_DIAG_WAKE_TIMER_ALREADY_QUEUED, TRACE_SCHED_DIAG_WAKE_TIMER_CURRENT,
    TRACE_SCHED_DIAG_WAKE_TIMER_ENQUEUE, WAKE_SITE_SCHEDULE, WAKE_SITE_TIMER, WAKE_SITE_UNBLOCK,
    WAKE_SITE_WAKE_IO_LOCKED, WAKE_IO, WAKE_GENERIC, WAKE_SIGNAL, WAKE_CHILD_EXIT, WAKE_PLACE,
    WAKE_HOME_MASK, WAKE_HOME_SHIFT,
};

#[cfg(target_arch = "x86_64")]
use super::{request_resched_x86 as request_resched, send_reschedule_vector_x86 as send_reschedule, x86_stack_owner_elsewhere as stack_owner_elsewhere, CONTEXT_SWITCH_COUNT, LEAVING_STACK};

#[cfg(target_arch = "aarch64")]
fn request_resched(cpu: usize) {
    super::request_resched_arm64(cpu);
}

#[cfg(target_arch = "aarch64")]
fn send_reschedule(cpu: usize) {
    super::request_resched_arm64(cpu);
}

/// Ask `cpu` to run a thread just queued on it under its lock. An idle CPU
/// whose idle loop is awake is not sent the SGI (`deliver_resched_sgi`).
#[cfg(target_arch = "aarch64")]
fn request_resched_queued(cpu: usize) {
    super::request_resched_queued_arm64(cpu);
}

/// Ask `cpu` to run a thread just queued on it under its lock. An idle CPU
/// whose idle loop is awake is not sent the interrupt
/// (`resched_elided_x86`).
#[cfg(target_arch = "x86_64")]
use super::request_resched_queued_x86 as request_resched_queued;

#[cfg(target_arch = "aarch64")]
fn stack_owner_elsewhere(tid: u64, _cpu: usize) -> Option<usize> {
    let owner = crate::arch_impl::aarch64::switch_save::saving_cpu(tid);
    if let Some(cpu) = owner {
        crate::arch_impl::aarch64::switch_save::note_skip();
        return Some(cpu);
    }
    None
}

#[cfg(target_arch = "aarch64")]
fn stack_home(source: &Held, tid: u64) -> Option<usize> {
    crate::arch_impl::aarch64::constants::percpu_stack_slot_of(source.thread_ref(tid)?.context.sp)
}

pub(super) fn online() -> usize {
    super::online_cpus().clamp(1, MAX_CPUS)
}

fn now_ns() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    secs as u64 * 1_000_000_000 + nanos as u64
}

/// The scheduling rank of `tid`, owned by `held`'s CPU (`SchedPolicy::rank`).
fn rank(held: &mut Held, tid: u64) -> u8 {
    held.thread(tid).map_or(0, |thread| thread.sched.rank())
}

/// `Scheduler::promote_best_of` on `held`'s queue.
fn promote_best_of(held: &mut Held, count: usize) {
    if !POLICIES_IN_USE.load(Ordering::Acquire) {
        return;
    }
    let mut best = 0;
    let mut best_rank = None;
    for index in 0..count.min(held.queue().len()) {
        let tid = held.queue()[index];
        let rank = rank(held, tid);
        if best_rank.map_or(true, |best_rank| rank > best_rank) {
            best = index;
            best_rank = Some(rank);
        }
    }
    if best > 0 {
        held.queue().make_contiguous()[..=best].rotate_right(1);
    }
}

/// `Scheduler::best_queued_rank` on `held`'s queue.
fn best_queued_rank(held: &mut Held, except: Option<u64>) -> u8 {
    let mut best = 0;
    for index in 0..held.queue().len() {
        let tid = held.queue()[index];
        if Some(tid) == except {
            continue;
        }
        if let Some(thread) = held.thread(tid).filter(|thread| thread.state != ThreadState::Terminated) {
            best = best.max(thread.sched.rank());
        }
    }
    best
}

/// `Scheduler::policy_keeps_cpu` on `held`'s CPU.
fn policy_keeps_cpu(held: &mut Held, tid: u64, holds_head: bool) -> bool {
    if !POLICIES_IN_USE.load(Ordering::Acquire) {
        return false;
    }
    let mine = rank(held, tid);
    let default = SchedPolicy::DEFAULT.rank();
    if mine < default || (mine == default && !holds_head) {
        return false;
    }
    let other = best_queued_rank(held, Some(tid));
    mine > other || (holds_head && mine >= other)
}

/// `Scheduler::turn_rivals` on `held`'s queue.
fn turn_rivals(held: &mut Held, tid: u64) -> Rivals {
    let Some(mine) = held.thread(tid).and_then(|thread| thread.turn_key()) else {
        return Rivals::None;
    };
    // One thread at a time: each lookup borrows `held`.
    let mut found = Rivals::None;
    for index in 0..held.queue().len() {
        let queued = held.queue()[index];
        if queued == tid {
            continue;
        }
        let key = held.thread(queued).and_then(|thread| thread.turn_key());
        match crate::task::nice_quantum::rivals(mine, core::iter::once(key)) {
            Rivals::OtherNice => return Rivals::OtherNice,
            Rivals::SameNice => found = Rivals::SameNice,
            Rivals::None => {}
        }
    }
    found
}

/// `Scheduler::settle_outgoing` for a thread `held`'s CPU owns.
fn settle_outgoing(held: &mut Held, tid: u64, runnable: bool) -> bool {
    if !POLICIES_IN_USE.load(Ordering::Acquire) {
        return false;
    }
    let rivals = if runnable { turn_rivals(held, tid) } else { Rivals::None };
    let Some(thread) = held.thread(tid) else {
        return false;
    };
    if runnable {
        let head = thread.settle_outgoing(crate::time::get_cpu_ticks(), rivals);
        if let Some(left) = thread.turn_left() {
            super::rearm_quantum(left);
        }
        head
    } else {
        thread.settle_blocked(crate::time::get_cpu_ticks());
        false
    }
}

/// `Scheduler::timer_wake_promotion_open` on `held`'s CPU.
fn promotion_open(held: &mut Held) -> bool {
    let promoted = held.state().promoted_wake;
    !held.state().last_dispatch_promoted
        && promoted.map_or(true, |tid| !held.queue().contains(&tid))
}

/// `Scheduler::retain_pinned_worker_on_source_queue`: a per-CPU worker popped
/// from its own home's queue goes back on it.
fn retain_on_home(source: &mut Held, tid: u64) -> bool {
    if crate::task::thread::CPU_PINS_STAMPED.load(Ordering::Relaxed) == 0 || source.cpu >= online() {
        return false;
    }
    let cpu = source.cpu;
    let home = source.thread(tid).and_then(|thread| {
        (thread.state != ThreadState::Terminated).then_some(thread.cpu_affinity).flatten()
    });
    if home.is_some_and(|pin| pin.per_cpu_worker && pin.cpu == cpu) {
        source.queue().push_back(tid);
        return true;
    }
    false
}

/// Return true if this guard placed the worker at home or held it for
/// delivery there. The caller may run it on `taking` only on false.
fn retain_affine(source: &mut Held, tid: u64, taking: usize) -> bool {
    if crate::task::thread::CPU_PINS_STAMPED.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let Some(thread) = source.thread(tid) else {
        return false;
    };
    if thread.state == ThreadState::Terminated {
        return false;
    }
    let Some(pin) = thread.cpu_affinity else {
        return false;
    };
    if !pin.per_cpu_worker {
        if pin.cpu != taking {
            PINNED_HOLD_PEN_MIGRATED.fetch_add(1, Ordering::Relaxed);
        }
        return false;
    }
    if pin.cpu == taking {
        return false;
    }
    if pin.cpu >= online() {
        PINNED_PUBLISH_DISCARDED.fetch_add(1, Ordering::Relaxed);
        thread.cpu_affinity = None;
        return false;
    }
    // ARM64 saves T on A's queue. A can pop it, or a peer can steal
    // from A. The source queue identifies the move in either case.
    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
    let injected = crate::task::window_pin::refused(tid, source.cpu, pin.cpu);
    #[cfg(not(all(target_arch = "aarch64", feature = "boot_tests")))]
    let injected = false;
    if !injected {
        count_pinned_migration_refusal(tid);
    }
    if pin.cpu == source.cpu {
        source.enqueue(tid, false);
        return true;
    }
    if let Some(mut home) = try_home(pin.cpu) {
        home.enqueue(tid, false);
        drop(home);
        request_resched(pin.cpu);
        return true;
    }
    // Both accounts publish the same held wake when the home lock is busy.
    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
    if injected && crate::task::window_pin::held(tid, source.cpu, pin.cpu) {
        hold(tid, WAKE_PLACE, pin.cpu);
        request_resched(pin.cpu);
        return true;
    }
    super::note_pinned_hold(tid, pin.cpu);
    request_resched(pin.cpu);
    true
}

/// Home lock attempts before holding a pinned wake.
#[cfg(target_arch = "x86_64")]
const HOME_TRIES: usize = 256;
#[cfg(target_arch = "aarch64")]
const HOME_TRIES: usize = 1;

/// Bound the wait even if the home CPU stops while holding the lock.
fn try_home(cpu: usize) -> Option<Held> {
    for _ in 0..HOME_TRIES {
        if let Some(held) = try_remote(cpu) {
            return Some(held);
        }
        core::hint::spin_loop();
    }
    None
}

/// Where a woken thread goes.
enum Target {
    /// This CPU's queue; true when the thread is pinned to it.
    Cpu(usize, bool),
    /// The pinned CPU cannot accept this wake yet.
    Hold(usize),
}

/// Choose a CPU for a noncurrent thread using the published summaries.
fn wake_target(source: &mut Held, tid: u64) -> Target {
    let me = super::current_cpu_id_raw();
    if let Some(pin) = source.thread(tid).and_then(|thread| thread.cpu_affinity) {
        if pin.cpu < online() && (pin.cpu == me || accepts_wakeups(pin.cpu)) {
            return Target::Cpu(pin.cpu, pin.per_cpu_worker);
        }
        if pin.per_cpu_worker {
            return Target::Hold(pin.cpu);
        }
        PINNED_HOLD_PEN_MIGRATED.fetch_add(1, Ordering::Relaxed);
    }
    Target::Cpu(least_loaded(me), false)
}

/// Queue and kick the destination CPU or hold the wake for later delivery.
fn place_woken(local: &mut Held, source: Option<&mut Held>, tid: u64, target: Target, promote: bool) -> Option<usize> {
    let home = match target {
        Target::Cpu(cpu, pinned) => match place(local, source, tid, cpu, promote, pinned) {
            Some(queued_on) => {
                kick_queued(queued_on);
                return Some(queued_on);
            }
            None => cpu,
        },
        Target::Hold(home) => home,
    };
    super::note_pinned_hold(tid, home);
    None
}

/// Queue on target, promoting late timers when eligible (#766). A busy
/// target sends unpinned work to local. Signal a held wake for pinned
/// work in that case. Otherwise return the CPU to interrupt.
fn place(
    local: &mut Held,
    mut source: Option<&mut Held>,
    tid: u64,
    target: usize,
    promote: bool,
    pinned: bool,
) -> Option<usize> {
    let ranked = POLICIES_IN_USE.load(Ordering::Acquire);
    let rank_of = match source.as_deref_mut() {
        Some(source) => rank(source, tid),
        None => rank(local, tid),
    };
    let put = |held: &mut Held| {
        let front = promote
            && !(ranked && rank_of > SchedPolicy::DEFAULT.rank())
            && promotion_open(held);
        held.enqueue(tid, front);
        if front {
            held.state().promoted_wake = Some(tid);
        }
        held.cpu
    };
    if let Some(source) = source {
        if target == source.cpu {
            return Some(put(source));
        }
    }
    if target == local.cpu {
        return Some(put(local));
    }
    let remote = if pinned { try_home(target) } else { try_remote(target) };
    match remote {
        Some(mut remote) => Some(put(&mut remote)),
        None if pinned => None,
        None => Some(put(local)),
    }
}

/// Ask `cpu` to pick up what was queued for it.
fn kick(cpu: usize) {
    if cpu != super::current_cpu_id_raw() {
        request_resched(cpu);
    }
}

/// The destination lock orders enqueue against idle selection. Either
/// selection sees the thread or this kick sees the CPU busy and sends.
fn kick_queued(cpu: usize) {
    if cpu != super::current_cpu_id_raw() {
        request_resched_queued(cpu);
    }
}

fn note_timer_pop(held: &mut Held, wake_time: u64, tid: u64) {
    if let Some(thread) = held.thread(tid) {
        let wake_time_set = thread.wake_time_ns == Some(wake_time);
        if let Some(record) = thread.timer_pop.as_mut() {
            if record.deadline_ns == wake_time {
                record.own_entry = if wake_time_set {
                    crate::task::thread::TimerPop::WakeTimeSet
                } else {
                    crate::task::thread::TimerPop::WakeTimeCleared
                };
            } else {
                record.stale_entries = record.stale_entries.saturating_add(1);
            }
        }
    }
}

/// `Scheduler::timer_entry_live`: the entry times out `tid`'s current wait, and
/// `held`'s CPU still owns it. An entry left behind when its thread moved is
/// stale: the thread moves only once it is woken.
fn timer_entry_live(held: &mut Held, wake_time: u64, tid: u64) -> bool {
    held.thread(tid).is_some_and(|thread| {
        (matches!(thread.state, ThreadState::BlockedOnTimer)
            || (thread.state == ThreadState::BlockedOnIO && thread.wake_time_ns.is_some()))
            && thread.wake_time_ns == Some(wake_time)
    })
}

/// `Scheduler::push_deadline` under this CPU's lock: add a deadline of a
/// thread blocking here to this CPU's heap, in the room admission reserved
/// (#3369). A full heap first drops the entries `timer_entry_live` rejects.
fn push_deadline(local: &mut Held, entry: core::cmp::Reverse<(u64, u64)>) {
    let mut heap = core::mem::replace(local.heap(), DeadlineHeap::new());
    heap.push(entry, |wake_time, tid| timer_entry_live(local, wake_time, tid));
    *local.heap() = heap;
}

/// Expire the deadlines due in `source`'s heap (`local` itself when `source` is
/// None): `Scheduler::wake_expired_timers` for the threads one CPU owns.
/// Stops once `work` is used up; the heap's minimum, which its CPU publishes
/// with the lock, then asks for another pass.
fn expire_heap(local: &mut Held, mut source: Option<&mut Held>, now: u64, work: &mut usize) {
    loop {
        let held: &mut Held = match source.as_deref_mut() {
            Some(source) => source,
            None => &mut *local,
        };
        let Some(&Reverse((wake_time, tid))) = held.heap().peek() else {
            break;
        };
        // The CPU's timer is set for what is left at the top, so an entry that
        // times out nothing any more goes now.
        if *work == 0 || wake_time > now && timer_entry_live(held, wake_time, tid) {
            break;
        }
        held.heap().pop();
        *work -= 1;
        note_timer_pop(held, wake_time, tid);
        if !timer_entry_live(held, wake_time, tid) {
            continue;
        }
        *work = work.saturating_sub(WAKE_WORK);
        let current_here = held.state().current_thread == Some(tid);
        let queued_len = held.queue().len() as u32;
        let Some(thread) = held.thread(tid) else {
            continue;
        };
        let was_blocked_on_io = thread.state == ThreadState::BlockedOnIO;
        if was_blocked_on_io {
            crate::task::park::arrive_timeout(thread);
        }
        thread.state = ThreadState::Ready;
        WAKE_SITE_TIMER.fetch_add(1, Ordering::Relaxed);
        record_ready_site(tid, READY_SITE_TIMER);
        thread.await_processor();
        thread.wake_time_ns = None;
        if !was_blocked_on_io {
            thread.blocked_in_syscall = false;
        }
        if current_here {
            // Still running its wait loop there: the state change ends it once
            // that CPU is out of its halt.
            ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
            trace_sched_diag(
                TRACE_SCHED_DIAG_WAKE_TIMER_CURRENT,
                tid,
                tid,
                0,
                ((was_blocked_on_io as u32) << 31) | queued_len,
            );
            let cpu = held.cpu;
            if cpu != super::current_cpu_id_raw() {
                send_reschedule(cpu);
            }
            continue;
        }
        let idle = tid == held.state().idle_thread;
        if held.queue().contains(&tid) {
            trace_sched_diag(
                TRACE_SCHED_DIAG_WAKE_TIMER_ALREADY_QUEUED,
                tid,
                tid,
                0,
                ((was_blocked_on_io as u32) << 31) | queued_len,
            );
            ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if idle {
            continue;
        }
        let target = wake_target(held, tid);
        let target_cpu = match target {
            Target::Cpu(cpu, _) | Target::Hold(cpu) => cpu,
        };
        trace_sched_diag(
            TRACE_SCHED_DIAG_WAKE_TIMER_ENQUEUE,
            tid,
            tid,
            target_cpu as u64,
            ((was_blocked_on_io as u32) << 31) | ((target_cpu as u32 & 0xF) << 16) | queued_len,
        );
        // Discovery must preempt even a busy destination, which placement
        // interrupts; otherwise its remaining quantum delays this deadline.
        let queued = match source.as_deref_mut() {
            Some(source) => place_woken(local, Some(source), tid, target, true),
            None => place_woken(local, None, tid, target, true),
        };
        if queued.is_some() {
            ENQUEUE_TIMER_WAKE.fetch_add(1, Ordering::Relaxed);
            ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Entries that one pass over the timer heaps takes at most, and how many of
/// them a wake counts for: it looks through the ready queue. A pass runs with
/// interrupts masked, and a program decides how many of its threads sleep to
/// one deadline.
const EXPIRY_WORK: usize = 512;
const WAKE_WORK: usize = 8;

/// Expire this CPU's due deadlines, and those of every other CPU whose lock
/// is free now: a sleep is woken by the first pass on any CPU after its
/// deadline, as with one heap, and a stopped vCPU's sleepers run on a CPU
/// that is running. The published heap minimum excludes peers
/// with only future deadlines. Recheck under the lock because another pass
/// can advance the heap between the summary read and lock acquisition.
pub(super) fn expire_timers(local: &mut Held) {
    let now = now_ns();
    let mut work = EXPIRY_WORK;
    expire_heap(local, None, now, &mut work);
    for cpu in 0..MAX_CPUS {
        if cpu == local.cpu {
            continue;
        }
        if next_deadline(cpu) > now {
            continue;
        }
        if let Some(mut remote) = try_remote(cpu) {
            let due = remote.heap().peek().is_some_and(|entry| entry.0 .0 <= now);
            if due {
                expire_heap(local, Some(&mut remote), now, &mut work);
            }
        }
    }
}

/// How a wake applies to the thread's state: `Scheduler::unblock` (Generic) or
/// `Scheduler::wake_io_thread_locked` (Io).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Wake {
    Generic,
    Io { from_isr_buffer: bool },
}

/// What a wake did, for the caller's accounting.
pub(super) enum Woken {
    /// The thread's lock was busy; nothing changed.
    Busy,
    Done(UnblockOutcome),
}

/// Wake `tid` with `kind` under the lock of the CPU that owns it: `local`'s, or
/// a peer's taken without waiting. Busy when the peer's lock is held.
pub(super) fn wake(local: &mut Held, tid: u64, kind: Wake) -> Woken {
    let Some(owner) = owner(tid) else {
        return Woken::Done(UnblockOutcome::NotFound);
    };
    if owner == local.cpu {
        return Woken::Done(wake_owned(local, None, tid, kind));
    }
    let Some(mut remote) = try_remote(owner) else {
        return Woken::Busy;
    };
    // The owner can have changed before its lock was taken.
    if self::owner(tid) != Some(owner) {
        return Woken::Busy;
    }
    Woken::Done(wake_owned(local, Some(&mut remote), tid, kind))
}

fn wake_owned(local: &mut Held, mut source: Option<&mut Held>, tid: u64, kind: Wake) -> UnblockOutcome {
    let held: &mut Held = match source.as_deref_mut() {
        Some(source) => source,
        None => &mut *local,
    };
    let current_here = held.state().current_thread == Some(tid);
    #[cfg(target_arch = "aarch64")]
    let handoff = held.state().previous_thread == Some(tid)
        || held.state().pending_next == Some(tid)
        || crate::arch_impl::aarch64::context_switch::deferred_requeue_contains(tid);
    let idle = tid == held.state().idle_thread;
    let Some(thread) = held.thread(tid) else {
        return UnblockOutcome::NotFound;
    };
    let should_queue = match kind {
        Wake::Generic => match thread.state {
            ThreadState::Blocked
            | ThreadState::BlockedOnSignal
            | ThreadState::BlockedOnTimer
            | ThreadState::BlockedOnIO => {
                thread.set_ready();
                WAKE_SITE_UNBLOCK.fetch_add(1, Ordering::Relaxed);
                record_ready_site(tid, READY_SITE_UNBLOCK);
                true
            }
            ThreadState::Ready | ThreadState::Running => return UnblockOutcome::AlreadyRunnable,
            _ => return UnblockOutcome::NotFound,
        },
        Wake::Io { from_isr_buffer } => {
            let site = if from_isr_buffer { READY_SITE_WAKE_IO_ISR_DRAIN } else { READY_SITE_WAKE_IO_LOCKED };
            match thread.state {
                ThreadState::BlockedOnIO => {
                    thread.set_ready();
                    WAKE_SITE_WAKE_IO_LOCKED.fetch_add(1, Ordering::Relaxed);
                    record_ready_site(tid, site);
                    thread.wake_time_ns = None;
                    true
                }
                ThreadState::Blocked => {
                    thread.set_ready();
                    WAKE_SITE_WAKE_IO_LOCKED.fetch_add(1, Ordering::Relaxed);
                    record_ready_site(tid, site);
                    thread.wake_time_ns = None;
                    thread.blocked_in_syscall = false;
                    true
                }
                _ => thread.state == ThreadState::Ready && thread.blocked_in_syscall,
            }
        }
    };
    #[cfg(target_arch = "aarch64")]
    if handoff {
        return UnblockOutcome::Transitioned;
    }
    if !should_queue {
        return UnblockOutcome::NotFound;
    }
    let held_cpu = held.cpu;
    if current_here {
        ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
        if held_cpu != super::current_cpu_id_raw() {
            send_reschedule(held_cpu);
        }
    } else if held.queue().contains(&tid) {
        ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
    } else if !idle {
        let target = wake_target(held, tid);
        let queued = match source.as_deref_mut() {
            Some(source) => place_woken(local, Some(source), tid, target, false),
            None => place_woken(local, None, tid, target, false),
        };
        if queued.is_some() {
            match kind {
                Wake::Io { from_isr_buffer: true } => ENQUEUE_ISR_BUFFER_DRAINED_OK.fetch_add(1, Ordering::Relaxed),
                _ => ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed),
            };
        }
    }
    if let Wake::Io { .. } = kind {
        super::set_resched_wanted();
    }
    UnblockOutcome::Transitioned
}

/// Retain work whose owner lock stayed busy. A pinned placement is routed
/// to its home; other requests go to the owner sampled at publication.
pub(super) fn hold(tid: u64, mut bits: u64, home: usize) {
    let placement = bits & WAKE_PLACE != 0;
    if placement {
        if home >= MAX_CPUS {
            return;
        }
        super::PINNED_HOLDS_OUTSTANDING[home].fetch_add(1, Ordering::AcqRel);
        bits |= (home as u64) << WAKE_HOME_SHIFT;
    }
    let previous = publish_wake(tid, bits, placement.then_some(home));
    if placement {
        // The previous placement (if any) was replaced, or this request
        // raced retirement and must give back its provisional count.
        release_held_place(previous.unwrap_or(bits));
    }
}

pub(super) fn release_held_place(bits: u64) -> usize {
    let home = ((bits & WAKE_HOME_MASK) >> WAKE_HOME_SHIFT) as usize;
    if bits & WAKE_PLACE != 0 {
        super::PINNED_HOLDS_OUTSTANDING[home].fetch_sub(1, Ordering::AcqRel);
    }
    home
}

fn apply_wake(local: &mut Held, tid: u64, bits: u64) {
    let mut again = 0;
    if bits & WAKE_IO != 0 && matches!(wake(local, tid, Wake::Io { from_isr_buffer: true }), Woken::Busy) {
        again |= WAKE_IO;
    }
    if bits & WAKE_GENERIC != 0 && matches!(wake(local, tid, Wake::Generic), Woken::Busy) {
        again |= WAKE_GENERIC;
    }
    if bits & WAKE_SIGNAL != 0 && !notify(local, tid, Notice::Signal) {
        again |= WAKE_SIGNAL;
    }
    if bits & WAKE_CHILD_EXIT != 0 && !notify(local, tid, Notice::ChildExit) {
        again |= WAKE_CHILD_EXIT;
    }
    if again != 0 {
        hold(tid, again, 0);
    }
    if bits & WAKE_PLACE != 0 {
        let home = release_held_place(bits);
        if !place_held(local, tid, home) {
            hold(tid, WAKE_PLACE, home);
        }
    }
}

/// Return true after delivery or if the thread stopped waiting. Keep the
/// wake held on a foreign CPU, while the owner lock is busy, or while
/// another CPU is leaving the stack.
fn place_held(local: &mut Held, tid: u64, home: usize) -> bool {
    if home != local.cpu {
        return false;
    }
    let Some(owner) = owner(tid) else {
        return true;
    };
    if stack_owner_elsewhere(tid, local.cpu).is_some() {
        return false;
    }
    let mut remote = None;
    let (current, queued, waiting) = {
        let source: &mut Held = if owner == local.cpu {
            &mut *local
        } else {
            match try_remote(owner) {
                Some(taken) if self::owner(tid) == Some(owner) => remote.insert(taken),
                _ => return false,
            }
        };
        let current = source.state().current_thread == Some(tid);
        let queued = source.queue().contains(&tid);
        let waiting = source.thread(tid).is_some_and(|thread| {
            thread.state == ThreadState::Ready
                && thread.cpu_affinity.is_some_and(|pin| pin.per_cpu_worker && pin.cpu == home)
        });
        (current, queued, waiting)
    };
    if !waiting || current || queued {
        return true;
    }
    // Moved with both locks held: the old owner's (`remote`) and this CPU's.
    local.enqueue(tid, false);
    drop(remote);
    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
    let injected = crate::task::window_pin::delivered(tid, home);
    #[cfg(not(all(target_arch = "aarch64", feature = "boot_tests")))]
    let injected = false;
    if !injected {
        super::PINNED_WAKES_DELIVERED.fetch_add(1, Ordering::Relaxed);
    }
    ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);
    true
}

/// Drain only this CPU's inbox. A notice that raced owner migration is tried
/// under the new owner's lock, or republished to that CPU if it is busy.
pub(super) fn apply_isr_wakeups(local: &mut Held) {
    drain_wake_inbox(local.cpu, |tid, bits| apply_wake(local, tid, bits));
}

/// Owner lock attempts before an external waker publishes to the inbox.
const OWNER_TRIES: usize = 256;

/// Wake `tid` with `kind` from outside a scheduling pass. When the lock of the
/// CPU that owns it stays busy, the wake is published to that CPU's inbox. None when the
/// wake was held, or the run-queue locks do not exist yet.
pub(super) fn wake_or_hold(tid: u64, kind: Wake) -> Option<UnblockOutcome> {
    #[cfg(target_arch = "x86_64")]
    let mut local = local()?;
    #[cfg(target_arch = "aarch64")]
    let Some(mut local) = (!crate::process::process_manager_held_on_current_cpu())
        .then(|| try_remote(super::current_cpu_id_raw()))
        .flatten()
    else {
        hold(tid, match kind {
            Wake::Generic => WAKE_GENERIC,
            Wake::Io { .. } => WAKE_IO,
        }, 0);
        return None;
    };
    for _ in 0..OWNER_TRIES {
        match wake(&mut local, tid, kind) {
            Woken::Done(outcome) => return Some(outcome),
            Woken::Busy => core::hint::spin_loop(),
        }
    }
    let bits = match kind {
        Wake::Generic => WAKE_GENERIC,
        Wake::Io { .. } => WAKE_IO,
    };
    hold(tid, bits, 0);
    None
}

/// Apply `notices` to `tid` from outside a scheduling pass, holding what its
/// owner's lock keeps out (`wake_or_hold`). False before the run-queue locks
/// exist.
pub(super) fn notify_or_hold(tid: u64, notices: &[Notice]) -> bool {
    #[cfg(target_arch = "x86_64")]
    let candidate = local();
    #[cfg(target_arch = "aarch64")]
    let candidate = (!crate::process::process_manager_held_on_current_cpu())
        .then(|| try_remote(super::current_cpu_id_raw()))
        .flatten();
    #[cfg(target_arch = "aarch64")]
    if candidate.is_none() && live() {
        let bits = notices.iter().fold(0, |bits, notice| bits | match notice {
            Notice::Signal => WAKE_SIGNAL,
            Notice::ChildExit => WAKE_CHILD_EXIT,
        });
        hold(tid, bits, 0);
        return true;
    }
    let Some(mut local) = candidate else {
        return false;
    };
    let mut left = 0;
    for &notice in notices {
        let bit = match notice {
            Notice::Signal => WAKE_SIGNAL,
            Notice::ChildExit => WAKE_CHILD_EXIT,
        };
        let mut done = false;
        for _ in 0..OWNER_TRIES {
            if notify(&mut local, tid, notice) {
                done = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !done {
            left |= bit;
        }
    }
    if left != 0 {
        hold(tid, left, 0);
    }
    true
}

/// Move what is queued on CPUs that have stopped scheduling, or are offline,
/// onto this one (`Scheduler::reclaim_unschedulable_cpu_queues`), and the
/// unpinned threads queued on CPUs that are not dispatching (`dispatching`).
/// A CPU whose lock is held is passed over.
fn reclaim_stalled(local: &mut Held) {
    let online = online();
    let mut rescued = false;
    for cpu in 0..MAX_CPUS {
        if cpu == local.cpu {
            continue;
        }
        let offline = cpu >= online;
        let accepting = !offline && accepts_wakeups(cpu);
        if accepting && dispatching(cpu) {
            continue;
        }
        let rescue = !rescued && super::wake_inbox_advertised(cpu);
        if offline && !rescue && CPU_LOAD[cpu].load(Ordering::Relaxed) == 0 {
            continue;
        }
        #[cfg(target_arch = "x86_64")]
        let remote = try_remote(cpu);
        #[cfg(target_arch = "aarch64")]
        let remote = if rescue { try_remote(cpu) } else { try_steal_lock(cpu) };
        let Some(mut remote) = remote else {
            continue;
        };
        if rescue {
            // Drain under the stopped CPU's lock, then reclaim the runnable
            // unpinned threads this just left on its queue.
            apply_isr_wakeups(&mut remote);
            rescued = true;
        }
        let candidates = remote.queue().len();
        let mut reclaimed = 0u64;
        for _ in 0..candidates {
            let Some(tid) = remote.queue().pop_front() else {
                break;
            };
            #[cfg(target_arch = "aarch64")]
            if !is_peer_candidate(remote.state_ref(), tid) {
                remote.queue().push_back(tid);
                continue;
            }
            // A boot-test probe pinned to this CPU stays on it, as
            // `steal_from` and `Scheduler::reclaim_unschedulable_cpu_queues`
            // keep it: `census_widen_oracle` pins one to a CPU that has
            // stopped scheduling so the strand census can see it queued there.
            #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
            if super::retain_cpu_affine_test_thread(remote.queue(), tid, local.cpu) {
                continue;
            }
            if accepting && remote.thread(tid).is_some_and(|thread| thread.cpu_affinity.is_some()) {
                remote.queue().push_back(tid);
                continue;
            }
            #[cfg(target_arch = "aarch64")]
            if stack_home(&remote, tid).is_some_and(|home| home != local.cpu) {
                remote.queue().push_back(tid);
                continue;
            }
            if retain_on_home(&mut remote, tid) || retain_affine(&mut remote, tid, local.cpu) {
                continue;
            }
            local.enqueue(tid, false);
            reclaimed += 1;
        }
        if reclaimed != 0 {
            if offline {
                super::ENQUEUE_OFFLINE_RECLAIMED.fetch_add(reclaimed, Ordering::Relaxed);
            } else {
                ENQUEUE_STALLED_RECLAIMED.fetch_add(reclaimed, Ordering::Relaxed);
            }
        }
    }
}

/// Take a runnable thread from `cpu`'s queue to run on `local`'s, if its lock
/// is free: the steal arms of `Scheduler::schedule`. `once` pops at most one
/// candidate, as the second pick does.
fn steal_from(local: &mut Held, cpu: usize, stack_waits: &mut u64, once: bool, skip: &mut impl FnMut(u64) -> bool) -> Option<u64> {
    let mut remote = try_steal_lock(cpu)?;
    let candidates = remote.queue().len();
    for tried in 0..candidates {
        promote_best_of(&mut remote, candidates - tried);
        let tid = remote.queue().pop_front()?;
        #[cfg(target_arch = "aarch64")]
        if !is_peer_candidate(remote.state_ref(), tid) {
            remote.queue().push_back(tid);
            if once {
                return None;
            }
            continue;
        }
        if let Some(owner) = stack_owner_elsewhere(tid, local.cpu) {
            remote.queue().push_back(tid);
            *stack_waits |= 1 << owner;
            if once {
                return None;
            }
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        {
            #[cfg(feature = "boot_tests")]
            if super::retain_cpu_affine_test_thread(remote.queue(), tid, local.cpu) {
                continue;
            }
            #[cfg(feature = "ec0_fault_inject")]
            if super::retain_ec0_fault_inject_on_cpu0(remote.queue(), tid, local.cpu) {
                continue;
            }
            if stack_home(&remote, tid).is_some_and(|home| home != local.cpu) {
                remote.queue().push_back(tid);
                continue;
            }
        }
        if retain_on_home(&mut remote, tid) || retain_affine(&mut remote, tid, local.cpu) {
            if once {
                return None;
            }
            continue;
        }
        let (terminated, owner_pid) = remote
            .thread(tid)
            .map(|thread| (thread.state == ThreadState::Terminated, thread.owner_pid))
            .unwrap_or((true, None));
        if terminated {
            if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                remote.queue().push_back(tid);
            }
            if once {
                return None;
            }
            continue;
        }
        if skip(tid) {
            remote.queue().push_back(tid);
            continue;
        }
        set_owner(tid, local.cpu);
        return Some(tid);
    }
    None
}

/// `Scheduler::steal_higher_ranked` from the CPUs whose locks are free.
fn steal_higher_ranked(local: &mut Held, floor: u8, stack_waits: &mut u64) -> Option<u64> {
    let floor = floor.max(SchedPolicy::DEFAULT.rank());
    let mut best: Option<(u8, usize, u64)> = None;
    for cpu in 0..MAX_CPUS {
        if cpu == local.cpu || is_idle(cpu) {
            continue;
        }
        let Some(mut remote) = try_steal_lock(cpu) else {
            continue;
        };
        for index in 0..remote.queue().len() {
            let tid = remote.queue()[index];
            #[cfg(target_arch = "aarch64")]
            if !is_peer_candidate(remote.state_ref(), tid) {
                continue;
            }
            let Some(thread) = remote.thread(tid) else {
                continue;
            };
            let rank = thread.sched.rank();
            let may_run_here = thread.state != ThreadState::Terminated
                && thread.cpu_affinity.map_or(true, |pin| pin.cpu == local.cpu);
            if may_run_here && rank > floor && best.map_or(true, |(best_rank, _, _)| rank > best_rank) {
                best = Some((rank, cpu, tid));
            }
        }
    }
    let (_, cpu, tid) = best?;
    let mut remote = try_steal_lock(cpu)?;
    #[cfg(target_arch = "aarch64")]
    if !is_peer_candidate(remote.state_ref(), tid) {
        return None;
    }
    let index = remote.queue().iter().position(|&queued| queued == tid)?;
    remote.queue().make_contiguous()[..=index].rotate_right(1);
    let tid = remote.queue().pop_front()?;
    if let Some(owner) = stack_owner_elsewhere(tid, local.cpu) {
        remote.queue().insert(index, tid);
        *stack_waits |= 1 << owner;
        return None;
    }
    #[cfg(target_arch = "aarch64")]
    if stack_home(&remote, tid).is_some_and(|cpu| cpu != local.cpu) {
        remote.queue().insert(index, tid);
        return None;
    }
    if retain_on_home(&mut remote, tid) || retain_affine(&mut remote, tid, local.cpu) {
        return None;
    }
    if remote.thread(tid).map_or(true, |thread| thread.state == ThreadState::Terminated) {
        remote.queue().insert(index, tid);
        return None;
    }
    set_owner(tid, local.cpu);
    Some(tid)
}

/// Pop a runnable thread from `local`'s own queue, passing over threads
/// another CPU is still leaving and terminated ones.
fn pop_local(local: &mut Held, stack_waits: &mut u64, skip: &mut impl FnMut(u64) -> bool) -> Option<u64> {
    let candidates = local.queue().len();
    for tried in 0..candidates {
        promote_best_of(local, candidates - tried);
        let tid = local.queue().pop_front()?;
        if let Some(owner) = stack_owner_elsewhere(tid, local.cpu) {
            local.queue().push_back(tid);
            *stack_waits |= 1 << owner;
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(home) = stack_home(local, tid).filter(|&home| home != local.cpu) {
            if let Some(mut target) = try_remote(home) {
                target.enqueue(tid, false);
                kick(home);
            } else {
                local.queue().push_back(tid);
            }
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        if retain_affine(local, tid, local.cpu) {
            continue;
        }
        let Some((terminated, owner_pid)) = local
            .thread(tid)
            .map(|thread| (thread.state == ThreadState::Terminated, thread.owner_pid))
        else {
            // Not this CPU's: a thread the whole-scheduler path moved without
            // dequeueing; whichever queue owns it now dispatches it.
            continue;
        };
        if terminated {
            if owner_pid.is_some_and(|pid| !observe_exit_kick(pid)) {
                local.queue().push_back(tid);
            }
            continue;
        }
        if skip(tid) {
            local.queue().push_back(tid);
            continue;
        }
        return Some(tid);
    }
    None
}

/// One quantum in ticks (`interrupts::timer::TIME_QUANTUM`): how long a CPU's
/// idle thread waits for the CPU while it carries boot work.
#[cfg(target_arch = "x86_64")]
const BOOT_IDLE_WAIT_TICKS: u64 = 10;

/// The tick at which each CPU last switched away from its idle thread.
#[cfg(target_arch = "x86_64")]
static IDLE_LEFT_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// `Scheduler::schedule` on x86_64 under this CPU's run-queue lock alone
/// (#1649). Returns the outgoing and the incoming thread, both owned here.
#[cfg(target_arch = "x86_64")]
pub(super) fn schedule(local: &mut Held) -> Option<(u64, u64)> {
    let cpu = local.cpu;
    let now = crate::time::get_ticks();
    local.state().last_schedule_ticks = now;
    reclaim_stalled(local);
    apply_isr_wakeups(local);
    if crate::net::loopback_queue_has_work() && crate::net::loopback_delivery_is_due_here() {
        let pump = crate::net::loopback_pump_tid();
        if pump != 0 {
            match wake(local, pump, Wake::Generic) {
                Woken::Done(UnblockOutcome::Transitioned) => crate::net::record_loopback_pump_rearm_from_sched(),
                Woken::Busy => super::set_resched_wanted(),
                Woken::Done(_) => {}
            }
        }
    }
    // Waking first: see `Scheduler::schedule` (#568).
    expire_timers(local);

    let mut outgoing_holds_head = false;
    if let Some(current_id) = local.state().current_thread {
        if current_id != local.state().idle_thread {
            let (is_terminated, is_blocked, published_ready) = match local.thread(current_id) {
                Some(current) => {
                    let was_terminated = current.state == ThreadState::Terminated;
                    let was_blocked = current.state.is_blocked();
                    let published_ready = if !was_blocked && !was_terminated {
                        current.charge_cpu(crate::time::get_cpu_ticks());
                        current.set_ready();
                        WAKE_SITE_SCHEDULE.fetch_add(1, Ordering::Relaxed);
                        record_ready_site(current_id, READY_SITE_SCHEDULE);
                        true
                    } else {
                        current.run_start_ticks = crate::time::get_cpu_ticks();
                        false
                    };
                    (was_terminated, was_blocked, published_ready)
                }
                None => (true, false, false),
            };
            let in_queue = local.queue().contains(&current_id);
            let will_add = !is_terminated && !is_blocked && !in_queue;
            outgoing_holds_head = settle_outgoing(local, current_id, published_ready);
            if will_add {
                // `retain_affine` may queue it on its home CPU, whose lock is
                // released at once: that CPU must find this one still on its
                // stack, or it dispatches the thread from a context not yet
                // saved while this CPU runs on its kernel stack.
                LEAVING_STACK[cpu].store(current_id, Ordering::Release);
                if !retain_affine(local, current_id, cpu) {
                    local.enqueue(current_id, outgoing_holds_head);
                }
                if published_ready {
                    ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);
                }
            } else if published_ready && in_queue {
                ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    // Until a thread reaches user mode, a CPU's idle thread resumes its saved
    // context when dispatched (`switch_to_thread`), and on the boot CPU that
    // context is the boot coordinator, which the boot tests' kernel threads
    // wait on. Idle is kept out of the run queues, so the picks below reach
    // it only when every queue is empty or through the lone-thread handoff
    // further down. A worker spinning for the coordinator's flag while
    // fbcon's render thread woke every 20 ms kept one or the other queued at
    // every pass, each switch began a fresh quantum, and the coordinator was
    // not picked again until something else set the flag (#1848: 5 of 5
    // forced preemptions). Here it gets the CPU once it has waited a quantum,
    // until its next tick.
    let idle_thread = local.state().idle_thread;
    let boot_idle_due = local.state().current_thread.is_some_and(|tid| tid != idle_thread)
        && !crate::syscall::handler::is_ring3_confirmed()
        && now.wrapping_sub(IDLE_LEFT_TICK[cpu].load(Ordering::Relaxed)) >= BOOT_IDLE_WAIT_TICKS;
    let mut stack_waits = 0u64;
    let stolen = if !boot_idle_due && POLICIES_IN_USE.load(Ordering::Acquire) {
        let floor = best_queued_rank(local, None);
        steal_higher_ranked(local, floor, &mut stack_waits)
    } else {
        None
    };
    let mut next = match stolen {
        Some(tid) => tid,
        None if boot_idle_due => idle_thread,
        None => match pop_local(local, &mut stack_waits, &mut |_| false) {
            Some(tid) => tid,
            None => (0..MAX_CPUS)
                .filter(|&other| other != cpu)
                .find_map(|other| steal_from(local, other, &mut stack_waits, false, &mut |_| false))
                .unwrap_or(idle_thread),
        },
    };
    super::wait_for_stacks_x86(core::mem::take(&mut stack_waits), cpu);

    let others_queued = super::QUEUED_CPUS.load(Ordering::Acquire) & !(1u64 << cpu) != 0;
    let any_queued = !local.queue().is_empty() || others_queued;
    let current = local.state().current_thread;
    let idle = local.state().idle_thread;
    if Some(next) == current && next != idle && any_queued && !policy_keeps_cpu(local, next, outgoing_holds_head) {
        // Keep the current thread out of the second search: putting it back
        // first lets pop_local select it again before trying a peer's queue.
        let found = pop_local(local, &mut stack_waits, &mut |_| false).or_else(|| {
            (0..MAX_CPUS)
                .filter(|&other| other != cpu && !is_idle(other))
                .find_map(|other| steal_from(local, other, &mut stack_waits, true, &mut |_| false))
        });
        super::wait_for_stacks_x86(core::mem::take(&mut stack_waits), cpu);
        // The current thread can still run. In particular, a normal-policy
        // thread must not give its CPU to SCHED_IDLE at a quantum boundary.
        let found = found.filter(|&tid| {
            if rank(local, tid) >= rank(local, next) {
                true
            } else {
                local.enqueue(tid, true);
                false
            }
        });
        match found {
            Some(tid) => {
                local.enqueue(next, outgoing_holds_head);
                next = tid;
            }
            None => {
                // Everything queued was declined: the current thread keeps
                // this CPU without publishing a queued copy of itself.
                if let Some(thread) = local.thread(next) {
                    thread.set_running();
                }
                return None;
            }
        }
    } else if Some(next) == current {
        if next == idle {
            return None;
        }
        let user = local
            .thread(next)
            .is_some_and(|thread| thread.privilege == crate::task::thread::ThreadPrivilege::User);
        if online() > 1 && user {
            if let Some(thread) = local.thread(next) {
                thread.set_running();
            }
            return None;
        }
        local.enqueue(next, false);
        next = idle;
        crate::per_cpu::set_resched_wanted(true);
    }

    let old = current.unwrap_or(idle);
    if old == idle {
        IDLE_LEFT_TICK[cpu].store(now, Ordering::Relaxed);
    }
    local.state().current_thread = Some(next);
    set_owner(next, cpu);
    LEAVING_STACK[cpu].store(old, Ordering::Release);
    crate::task::usage::switched_out();
    CONTEXT_SWITCH_COUNT.fetch_add(1, Ordering::Relaxed);
    if let Some(thread) = local.thread(next) {
        Scheduler::set_selected_running(thread, cpu);
    }
    let state = local.state();
    let promoted = state.promoted_wake == Some(next);
    if promoted {
        state.promoted_wake = None;
    }
    state.last_dispatch_promoted = promoted;
    if find(old).is_none() || find(next).is_none() {
        return None;
    }
    Some((old, next))
}

/// `x86_idle_pass` under this CPU's lock: entry stamp, buffered wakes and due
/// deadlines; whether a full pass has work to find.
#[cfg(target_arch = "x86_64")]
pub(super) fn idle_pass(local: &mut Held) -> bool {
    let cpu = local.cpu;
    local.state().last_schedule_ticks = crate::time::get_ticks();
    apply_isr_wakeups(local);
    expire_timers(local);
    super::PINNED_HOLDS_OUTSTANDING[cpu].load(Ordering::Relaxed) != 0
        || super::stalled_wake_inbox_advertised(cpu)
        || !local.queue().is_empty()
        || super::QUEUED_CPUS.load(Ordering::Acquire) & !(1u64 << cpu) != 0
}

// ------------------------------------------------- single-thread operations

/// Run `f` on `tid` under the lock of the CPU that owns it, waiting for that
/// lock and following the thread when it changes owner meanwhile; never the
/// whole scheduler. None when the thread is not indexed, or before the live
/// scheduler exists. The caller holds no run-queue lock and has interrupts
/// masked.
///
/// For changes to one thread's own scheduling state (its policy, its pin,
/// its termination): a CPU stopped while it holds its own lock delays only
/// callers that change a thread it owns. Wakes do not wait (`wake_or_hold`).
#[cfg(target_arch = "x86_64")]
pub(super) fn with_thread<R>(tid: u64, f: impl FnOnce(&mut Held, &mut Thread) -> R) -> Option<R> {
    let me = super::current_cpu_id_raw();
    if me < MAX_CPUS && SCHEDULER_HELD[me].load(Ordering::Relaxed) != 0 {
        panic!("scheduler: CPU {} waited for a thread's run-queue lock while holding a scheduler lock", me);
    }
    loop {
        let owner = owner(tid)?;
        let mut held = if owner == me {
            local()?
        } else {
            match try_remote(owner) {
                Some(held) => held,
                None if LIVE.load(Ordering::Acquire).is_null() => return None,
                None => {
                    // Waited for with this CPU's work handed to its peers
                    // meanwhile (`super::LockSpin`).
                    let mut spin = super::LockSpin::new();
                    let taken = loop {
                        if let Some(held) = try_remote(owner) {
                            break Some(held);
                        }
                        if self::owner(tid) != Some(owner) {
                            break None;
                        }
                        spin.tick();
                        core::hint::spin_loop();
                    };
                    match taken {
                        Some(held) => held,
                        None => continue,
                    }
                }
            }
        };
        if self::owner(tid) != Some(owner) {
            continue;
        }
        let thread: *mut Thread = held.thread(tid)?;
        // SAFETY: `held` covers the thread for this call; `f` gets the only
        // reference to it.
        return Some(f(&mut held, unsafe { &mut *thread }));
    }
}

/// `switch_to_idle` under this CPU's lock. False when its idle thread is not
/// its own, for the caller to take the whole scheduler.
#[cfg(target_arch = "x86_64")]
pub(super) fn switch_to_idle(local: &mut Held) -> bool {
    let idle = local.state().idle_thread;
    let Some(thread) = local.thread(idle) else {
        return false;
    };
    let ptr = thread as *mut Thread;
    let cpu = local.cpu;
    let outgoing = local.state().current_thread;
    crate::arch_impl::x86_64::fpu::hand_over_with(outgoing, idle, |tid| {
        local.thread(tid).map(|thread| thread as *mut Thread).or_else(|| leaving_thread(cpu, tid))
    });
    local.state().current_thread = Some(idle);
    crate::per_cpu::set_current_thread(ptr);
    true
}

/// `requeue_refused_dispatch` under this CPU's lock. False when the thread is
/// not this CPU's.
#[cfg(target_arch = "x86_64")]
pub(super) fn requeue_refused_dispatch(local: &mut Held, tid: u64) -> bool {
    if local.state().idle_thread == tid || local.state().current_thread == Some(tid) {
        return true;
    }
    let Some(thread) = local.thread(tid) else {
        return false;
    };
    if thread.state != ThreadState::Ready || local.queue().contains(&tid) {
        return true;
    }
    let cpu = local.cpu;
    if !retain_affine(local, tid, cpu) {
        local.enqueue(tid, false);
    }
    true
}

/// `abort_dispatch_and_resume` under this CPU's lock. False, changing
/// nothing, when either thread is not this CPU's.
#[cfg(target_arch = "x86_64")]
pub(super) fn abort_dispatch_and_resume(local: &mut Held, aborted: u64, resume: u64) -> bool {
    let cpu = local.cpu;
    {
        let (a, r) = local.two(aborted, resume);
        if a.is_none() || r.is_none() {
            return false;
        }
    }
    let should_queue = match local.thread(aborted) {
        Some(thread) if thread.state != ThreadState::Terminated => {
            thread.set_ready();
            true
        }
        _ => false,
    };
    if should_queue && !local.queue().contains(&aborted) && !retain_affine(local, aborted, cpu) {
        local.enqueue(aborted, false);
    }
    let Some(thread) = local.thread(resume) else {
        return true;
    };
    let resume_runnable = matches!(thread.state, ThreadState::Ready | ThreadState::Running);
    if resume_runnable {
        thread.set_running();
    }
    let kernel_stack_top = thread.kernel_stack_top;
    let ptr = thread as *mut Thread;
    if resume_runnable {
        if let Some(position) = local.queue().iter().position(|&tid| tid == resume) {
            local.queue().remove(position);
        }
    }
    local.state().current_thread = Some(resume);
    crate::arch_impl::x86_64::fpu::hand_over_with(None, resume, |tid| {
        local.thread(tid).map(|thread| thread as *mut Thread).or_else(|| leaving_thread(cpu, tid))
    });
    crate::per_cpu::set_current_thread(ptr);
    if let Some(top) = kernel_stack_top {
        crate::per_cpu::update_tss_rsp0(top.as_u64());
    }
    true
}

/// The switch's hand-over to `incoming` under this CPU's lock: the x87/SSE
/// registers, the per-CPU current thread and TSS.RSP0, and `f` reading how
/// the thread resumes. None when `incoming` is not this CPU's.
#[cfg(target_arch = "x86_64")]
pub(super) fn switch_in<R>(
    local: &mut Held,
    outgoing: Option<u64>,
    incoming: u64,
    f: impl FnOnce(&Thread, bool) -> R,
) -> Option<R> {
    let is_idle = local.state().idle_thread == incoming;
    local.thread(incoming)?;
    let cpu = local.cpu;
    crate::arch_impl::x86_64::fpu::hand_over_with(outgoing, incoming, |tid| {
        local.thread(tid).map(|thread| thread as *mut Thread).or_else(|| leaving_thread(cpu, tid))
    });
    let thread = local.thread(incoming)?;
    crate::per_cpu::set_current_thread(thread as *mut Thread);
    if let Some(top) = thread.kernel_stack_top {
        crate::per_cpu::update_tss_rsp0(top.as_u64());
    }
    Some(f(thread, is_idle))
}

/// `tid`, the thread `cpu` is switching away from, when another CPU owns it
/// already: the scheduling pass queued it on its home CPU (`retain_affine`),
/// or a wake moved it once the pass released this CPU's lock. Its x87/SSE
/// registers are still this CPU's to save. Only its `fpu` image may be
/// written through the pointer: no other CPU dispatches the thread while
/// `LEAVING_STACK` names it here, and every other reader of that image holds
/// the whole scheduler, as does reclamation; this CPU's lock, which the
/// caller holds, is part of that.
#[cfg(target_arch = "x86_64")]
fn leaving_thread(cpu: usize, tid: u64) -> Option<*mut Thread> {
    if tid == 0 || LEAVING_STACK[cpu].load(Ordering::Acquire) != tid {
        return None;
    }
    let thread = find(tid)?.thread.load(Ordering::Acquire);
    (!thread.is_null()).then_some(thread)
}

// ------------------------------------------- the current thread's waits

/// Block the thread this CPU runs, as `Scheduler::block_current_*` do, under
/// this CPU's lock: it is this CPU's, as is any deadline it sleeps to.
pub(super) enum Block {
    /// `block_current` / `block_current_in_syscall`.
    Plain { in_syscall: bool },
    /// `block_current_for_timer`.
    Timer { wake_time_ns: u64 },
    /// `block_current_for_io_with_timeout`.
    Io { wake_time_ns: Option<u64> },
    /// `block_current_for_signal_with_context`.
    Signal { context: Option<crate::task::thread::CpuContext> },
    /// `block_current_for_child_exit`.
    ChildExit,
}

/// Whether the current thread published the blocked state.
pub(super) fn block_current(local: &mut Held, block: Block) -> bool {
    let Some(tid) = local.state().current_thread else {
        return false;
    };
    let mut deadline_to_push = None;
    let entry_here = match block {
        Block::Timer { wake_time_ns } => local.heap().holds(Reverse((wake_time_ns, tid))),
        _ => false,
    };
    {
        let Some(thread) = local.thread(tid) else {
            return false;
        };
        // A terminated thread, or one a SIGKILL is pending for, is not
        // published blocked: `Thread::refuses_block`.
        if thread.refuses_block() {
            return false;
        }
        thread.charge_cpu(crate::time::get_cpu_ticks());
        match block {
            Block::Plain { in_syscall } => {
                thread.block_timer_cpu();
                thread.state = ThreadState::Blocked;
                if in_syscall {
                    thread.blocked_in_syscall = true;
                }
            }
            Block::Timer { wake_time_ns } => {
                // The entry an earlier block pushed counts only if it is in
                // this CPU's heap: a sleep stopped and continued before its
                // deadline can resume on another CPU, whose expiry would
                // never reach the entry the old CPU's heap keeps.
                let already_armed = thread.timer_pop.is_some_and(|record| {
                    entry_here
                        && record.deadline_ns == wake_time_ns
                        && record.own_entry == crate::task::thread::TimerPop::NotPopped
                });
                thread.block_timer_cpu();
                thread.state = ThreadState::BlockedOnTimer;
                thread.wake_time_ns = Some(wake_time_ns);
                if !already_armed {
                    thread.timer_pop = Some(crate::task::thread::TimerPopRecord::armed(wake_time_ns));
                    deadline_to_push = Some(wake_time_ns);
                }
                thread.blocked_in_syscall = thread.owner_pid.is_some();
            }
            Block::Io { wake_time_ns } => {
                thread.block_timer_cpu();
                thread.state = ThreadState::BlockedOnIO;
                thread.wake_time_ns = wake_time_ns;
                thread.timer_pop = wake_time_ns.map(crate::task::thread::TimerPopRecord::armed);
                thread.blocked_in_syscall = thread.owner_pid.is_some();
                deadline_to_push = wake_time_ns;
            }
            Block::Signal { context } => {
                if let Some(context) = context {
                    thread.saved_userspace_context = Some(context);
                }
                thread.block_timer_cpu();
                thread.state = ThreadState::BlockedOnSignal;
                thread.blocked_in_syscall = true;
            }
            Block::ChildExit => {
                thread.block_timer_cpu();
                thread.state = ThreadState::BlockedOnChildExit;
                thread.blocked_in_syscall = true;
            }
        }
    }
    if let Some(deadline) = deadline_to_push {
        push_deadline(local, Reverse((deadline, tid)));
    }
    local.remove_from_ready_queue(tid);
    // Publish the sleep state before later condition checks or schedule entry
    // observe wakeups (`Scheduler::block_current_for_io_publish`).
    core::sync::atomic::fence(Ordering::SeqCst);
    true
}

// --------------------------------------------- signal and child-exit wakes

/// What a wake for a signal or a child's exit does to `tid`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Notice {
    /// `Scheduler::unblock_for_signal`.
    Signal,
    /// `Scheduler::unblock_for_child_exit`.
    ChildExit,
}

/// Apply `notice` to `tid` under the lock of the CPU that owns it: `local`'s,
/// or a peer's taken without waiting. False when that lock is busy.
pub(super) fn notify(local: &mut Held, tid: u64, notice: Notice) -> bool {
    let Some(owner) = owner(tid) else {
        return true;
    };
    if owner == local.cpu {
        notify_owned(local, None, tid, notice);
        return true;
    }
    let Some(mut remote) = try_remote(owner) else {
        return false;
    };
    if self::owner(tid) != Some(owner) {
        return false;
    }
    notify_owned(local, Some(&mut remote), tid, notice);
    true
}

fn notify_owned(local: &mut Held, mut source: Option<&mut Held>, tid: u64, notice: Notice) {
    let held: &mut Held = match source.as_deref_mut() {
        Some(source) => source,
        None => &mut *local,
    };
    let Some(state) = held.thread(tid).map(|thread| (thread.state, thread.blocked_in_syscall)) else {
        return;
    };
    match (notice, state) {
        (Notice::Signal, (ThreadState::BlockedOnIO, _)) => {
            wake_owned(local, source.as_deref_mut(), tid, Wake::Io { from_isr_buffer: false });
            expedite(local, source, tid);
        }
        (Notice::Signal, (ThreadState::Blocked, true)) | (Notice::Signal, (ThreadState::BlockedOnTimer, _)) => {
            wake_owned(local, source.as_deref_mut(), tid, Wake::Generic);
            expedite(local, source, tid);
        }
        (Notice::Signal, (ThreadState::BlockedOnSignal, _)) => {
            mark_ready_and_place(local, source.as_deref_mut(), tid, &super::WAKE_SITE_SIGNAL, super::READY_SITE_SIGNAL);
            super::set_resched_wanted();
            expedite(local, source, tid);
        }
        (Notice::Signal, _) => expedite(local, source, tid),
        (Notice::ChildExit, (ThreadState::BlockedOnChildExit, _)) => {
            mark_ready_and_place(
                local,
                source.as_deref_mut(),
                tid,
                &super::WAKE_SITE_CHILD_EXIT,
                super::READY_SITE_CHILD_EXIT,
            );
            super::set_resched_wanted();
        }
        (Notice::ChildExit, _) => {}
    }
}

/// Make `tid`, blocked and owned by `source`'s CPU (`local`'s when None),
/// Ready, and queue it unless it is still current there or already queued:
/// the shared arm of the signal and child-exit wakes.
fn mark_ready_and_place(
    local: &mut Held,
    mut source: Option<&mut Held>,
    tid: u64,
    site: &AtomicU64,
    ready_site: u64,
) {
    let held: &mut Held = match source.as_deref_mut() {
        Some(source) => source,
        None => &mut *local,
    };
    let current_here = held.state().current_thread == Some(tid);
    let idle = held.state().idle_thread == tid;
    let Some(thread) = held.thread(tid) else {
        return;
    };
    thread.set_ready();
    site.fetch_add(1, Ordering::Relaxed);
    record_ready_site(tid, ready_site);
    let held_cpu = held.cpu;
    if current_here {
        ENQUEUE_DEFERRED.fetch_add(1, Ordering::Relaxed);
        // It may wait in a halt as that CPU's current thread
        // (`arch_halt_while_blocked`), which only an interrupt ends.
        if held_cpu != super::current_cpu_id_raw() {
            send_reschedule(held_cpu);
        }
    } else if held.queue().contains(&tid) {
        ENQUEUE_ALREADY_QUEUED_OK.fetch_add(1, Ordering::Relaxed);
    } else if !idle {
        let target = wake_target(held, tid);
        let queued = match source.as_deref_mut() {
            Some(source) => place_woken(local, Some(source), tid, target, false),
            None => place_woken(local, None, tid, target, false),
        };
        if queued.is_some() {
            ENQUEUE_SAME_LOCK_OK.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// `Scheduler::expedite_signal_recipient` for `tid`, on the CPU that owns it
/// now: the wake before this can have queued it on another CPU than
/// `source`'s (`local`'s when None), `local`'s included. A third CPU's lock is
/// only tried; when it is busy that CPU is asked to reschedule.
fn expedite(local: &mut Held, source: Option<&mut Held>, tid: u64) {
    let Some(cpu) = owner(tid) else {
        return;
    };
    let mut remote = None;
    let held: &mut Held = match source {
        Some(source) if source.cpu == cpu => source,
        _ if local.cpu == cpu => local,
        _ => match try_remote(cpu) {
            Some(taken) if owner(tid) == Some(cpu) => remote.insert(taken),
            _ => {
                kick(cpu);
                return;
            }
        },
    };
    let me = super::current_cpu_id_raw();
    if held.state().current_thread == Some(tid) {
        if cpu != me {
            send_reschedule(cpu);
        }
        return;
    }
    if !held.queue().contains(&tid) {
        return;
    }
    if !retain_affine(held, tid, cpu) && promotion_open(held) {
        held.queue().retain(|&queued| queued != tid);
        held.queue().push_front(tid);
        held.state().promoted_wake = Some(tid);
    }
    if cpu == me {
        super::set_resched_wanted();
    } else {
        request_resched(cpu);
    }
}

// ------------------------------------------------------- whole-index scans

/// Whether a thread that has not terminated caches a page-table root
/// `matches` accepts (`Scheduler::any_cached_ttbr0_matches`), from the roots
/// the thread index publishes (`publish_root`), without any lock. None before
/// the live scheduler exists. A dead process's roots are cached by fewer
/// threads over time, never more, and retirement asks again until none is.
#[cfg(target_arch = "x86_64")]
pub(super) fn any_cached_root(mut matches: impl FnMut(u64) -> bool) -> Option<bool> {
    if LIVE.load(Ordering::Acquire).is_null() {
        return None;
    }
    Some(slots_in_use().any(|slot| {
        let key = slot.key.load(Ordering::Acquire);
        let root = slot.root.load(Ordering::Acquire);
        key != EMPTY && key != REMOVED && root != 0 && matches(root)
    }))
}

// ------------------------------------------------------------ new threads

/// A published thread whose box the thread list does not hold yet, with the
/// admission room it is admitted into when it is spliced. Its node is
/// allocated with the rest of the admission (`scheduler::Admission`).
#[cfg(target_arch = "x86_64")]
pub(super) struct Spawned {
    thread: Box<Thread>,
    room: super::AdmissionRoom,
    next: *mut Spawned,
}

/// Threads published since the scheduler-wide lock was last taken, newest
/// first (`splice_spawned`).
#[cfg(target_arch = "x86_64")]
static SPAWNED: AtomicPtr<Spawned> = AtomicPtr::new(core::ptr::null_mut());

/// Move the boxes of the threads published since into `scheduler`'s thread
/// list, oldest first. The scheduler-wide lock is held, and perhaps no
/// run-queue lock (`reclaim`), so each thread brings the room it reserved
/// before it was published (`Scheduler::admit_reserved`).
#[cfg(target_arch = "x86_64")]
pub(super) fn splice_spawned(scheduler: &mut Scheduler) {
    let mut node = SPAWNED.swap(core::ptr::null_mut(), Ordering::AcqRel);
    let start = scheduler.threads.len();
    while !node.is_null() {
        // SAFETY: each node was leaked by `spawn` and is taken off the list
        // once, here, by the swap above.
        let Spawned { thread, room, next } = *unsafe { Box::from_raw(node) };
        node = next;
        scheduler.admit_reserved(thread, room);
    }
    scheduler.threads[start..].reverse();
}

/// Publish `thread` and queue it: on the CPU its pin names, behind its
/// parent for a fork child (`front`) when this CPU's load is its parent
/// alone (`placement::fork_child`), or on the least loaded CPU. Only that CPU's
/// lock is taken, or this CPU's when the target's stays busy; a pinned thread
/// whose home's lock stays busy is held for it. Returns the CPU it went to,
/// and whether a CPU is to be interrupted for it; the thread and its room back
/// before the live scheduler exists. `node` is the admission's reserved
/// publication node. Interrupts are masked.
#[cfg(target_arch = "x86_64")]
pub(super) fn spawn(
    thread: Box<Thread>,
    room: super::AdmissionRoom,
    node: Box<core::mem::MaybeUninit<Spawned>>,
    front: bool,
) -> Result<super::placement::Spot, (Box<Thread>, super::AdmissionRoom)> {
    if LIVE.load(Ordering::Acquire).is_null() {
        return Err((thread, room));
    }
    let me = super::current_cpu_id_raw();
    let online = online();
    let pin = thread.cpu_affinity;
    let pinned = pin.map(|pin| pin.cpu).filter(|&cpu| cpu < online);
    // A fork child is judged under this CPU's lock, which it is queued under
    // when it stays: the load counts the parent, which runs here.
    let mut kept = None;
    let spot = match pinned {
        Some(cpu) => super::placement::Spot { cpu, announce: true },
        None if front => match local() {
            Some(mut here) => {
                let state = here.state();
                let idle_thread = state.idle_thread;
                let parent = state.pending_next.or(state.current_thread).filter(|&tid| tid != idle_thread);
                let load = here.queue().len() + parent.is_some() as usize;
                let ranked = POLICIES_IN_USE.load(Ordering::Acquire)
                    && parent.is_some_and(|tid| rank(&mut here, tid) > SchedPolicy::DEFAULT.rank());
                let spot = super::placement::fork_child(me, load, accepts_wakeups(me), ranked, || least_loaded(me));
                if spot.cpu == me {
                    kept = Some(here);
                }
                spot
            }
            None => super::placement::Spot { cpu: least_loaded(me), announce: true },
        },
        None => super::placement::Spot { cpu: least_loaded(me), announce: true },
    };
    let target = spot.cpu;
    crate::task::usage::admit(&thread);
    let node = Box::into_raw(Box::write(node, Spawned { thread, room, next: core::ptr::null_mut() }));
    // SAFETY: the node is ours until it is pushed below.
    let thread: &mut Thread = unsafe { &mut *(*node).thread };
    if pin.is_some() && pinned.is_none() {
        // An out-of-range pin is counted and dropped (`Scheduler::add_thread`).
        super::PINNED_PUBLISH_DISCARDED.fetch_add(1, Ordering::Relaxed);
        thread.cpu_affinity = None;
    }
    let tid = thread.id();
    let held = if kept.is_some() {
        kept
    } else if target == me {
        local()
    } else {
        let mut taken = None;
        for _ in 0..OWNER_TRIES {
            taken = try_remote(target);
            if taken.is_some() {
                break;
            }
            core::hint::spin_loop();
        }
        match taken {
            Some(held) => Some(held),
            None => local(),
        }
    };
    let Some(mut held) = held else {
        // SAFETY: not pushed; the node is still ours.
        let Spawned { thread, room, .. } = *unsafe { Box::from_raw(node) };
        return Err((thread, room));
    };
    insert(thread, held.cpu);
    let queued_on = held.cpu;
    let held_for_home = pinned.is_some_and(|home| home != queued_on);
    if !held_for_home {
        held.enqueue(tid, front);
    }
    // The box goes on the list before this lock is released, so a holder of
    // the whole scheduler, which takes this lock too, finds it there.
    let mut head = SPAWNED.load(Ordering::Acquire);
    loop {
        // SAFETY: the node is not yet on the list.
        unsafe { (*node).next = head };
        match SPAWNED.compare_exchange_weak(head, node, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => break,
            Err(now) => head = now,
        }
    }
    drop(held);
    if let Some(home) = pinned.filter(|_| held_for_home) {
        super::note_pinned_hold(tid, home);
        kick(home);
        return Ok(super::placement::Spot { cpu: home, announce: true });
    }
    // A child kept behind its parent, which the local queue holds, is not
    // announced; one that fell back to this CPU's queue is.
    Ok(super::placement::Spot {
        cpu: queued_on,
        announce: spot.announce || queued_on != target,
    })
}

// ------------------------------------------------------------- reclamation

/// Terminated threads one reclamation pass takes. An x86 idle dispatch
/// restarts the idle loop rather than resuming it, so a pass's
/// non-preemptible release stays bounded; taking more than one lets their
/// kernel stacks share one flush of the kernel's translations
/// (`kernel_stack::release_batch`), most of what freeing a thread costs. One
/// a pass freed about 150 threads a second on the x86 gate, and a process
/// creating threads faster than that ran out of thread slots (#1712).
#[cfg(target_arch = "x86_64")]
const RECLAIM_BATCH: usize = 16;

/// Whether a CPU may still be on the kernel stack of `tid`, which has
/// terminated and is `held`'s CPU's. That CPU ran the thread last, and what
/// tells of its leaving changes under the lock held here: `schedule` replaces
/// `current_thread` and stores `LEAVING_STACK` in one hold, and `switch_in`
/// moves RSP0 in a later one. The CPU clears `LEAVING_STACK` itself, from
/// another stack. So all of it is read here, and none of it before the lock:
/// a CPU that switched away between an early read of `LEAVING_STACK` and the
/// lock looked as if it had left, while it was on the stack until its `iretq`.
/// The grace does not cover that, because the interrupts and system calls of
/// the thread's last stretch count towards it.
#[cfg(target_arch = "x86_64")]
fn stack_in_use(held: &mut Held, tid: u64) -> bool {
    let state = held.state();
    if state.current_thread == Some(tid) || state.idle_thread == tid {
        return true;
    }
    LEAVING_STACK.iter().any(|leaving| leaving.load(Ordering::Acquire) == tid)
        || held
            .thread(tid)
            .and_then(|thread| thread.kernel_stack_top)
            .is_some_and(|top| crate::memory::kernel_stack::is_kernel_stack_slot_live(top.as_u64()))
}

/// Free up to `RECLAIM_BATCH` terminated threads whose stacks a CPU can no
/// longer be on: the scheduler-wide lock is held (`scheduler`), and only the
/// run-queue lock of the CPU that owns each thread is taken, without waiting.
/// A thread dropped from the index while a pin is held is kept until the last
/// pin is released (`Scheduler::unpinned_free`). Returns the threads to free.
#[cfg(target_arch = "x86_64")]
pub(super) fn reclaim(scheduler: &mut Scheduler) -> alloc::vec::Vec<Box<Thread>> {
    use crate::task::fallible::push_reserved;
    splice_spawned(scheduler);
    // The pass's lists are reserved before it changes the scheduler: a pass
    // that cannot allocate them returns before it frees a thread, keeps the
    // unreclaimed count and is retried by the next one (plan 7.4, kernel
    // workers; E1-13).
    let dead_now = slots_in_use()
        .filter(|slot| live_key(slot.key.load(Ordering::Acquire)) && slot.flags.load(Ordering::Acquire) & DEAD != 0)
        .count();
    let mut freed = alloc::vec::Vec::new();
    let mut dead: alloc::vec::Vec<u64> = alloc::vec::Vec::new();
    let mut reclaimed = alloc::vec::Vec::new();
    if freed.try_reserve(scheduler.unpinned_free.len() + RECLAIM_BATCH).is_err()
        || dead.try_reserve_exact(dead_now).is_err()
        || reclaimed.try_reserve_exact(RECLAIM_BATCH).is_err()
        || scheduler.unpinned_free.try_reserve(RECLAIM_BATCH).is_err()
        || scheduler.retirement_grace.try_reserve(dead_now).is_err()
    {
        return freed;
    }
    scheduler.collect_unlinked_threads(&mut freed);
    // Taken before the index is read, and what is left added back below: a
    // thread that terminates meanwhile keeps its count (`TERMINATED_UNRECLAIMED`).
    super::TERMINATED_UNRECLAIMED.swap(0, Ordering::AcqRel);
    // Threads that died after the count above do not fit the reserved list;
    // they keep their count for the next pass.
    let mut unlisted = 0usize;
    for slot in slots_in_use() {
        let key = slot.key.load(Ordering::Acquire);
        if live_key(key) && slot.flags.load(Ordering::Acquire) & DEAD != 0 {
            if dead.len() < dead.capacity() {
                push_reserved(&mut dead, key - 1);
            } else {
                unlisted += 1;
            }
        }
    }
    scheduler.retirement_grace.list(&mut dead, super::retirement_grace_target());
    let me = super::current_cpu_id_raw();
    // `list` left an entry for each thread of `dead`, and for no other.
    let mut place = 0;
    while let Some((tid, fence)) = scheduler.retirement_grace.at(place) {
        if reclaimed.len() == RECLAIM_BATCH {
            break;
        }
        place += 1;
        // A fence once passed stays passed, so it needs no lock.
        if !super::retirement_grace_elapsed(fence) {
            continue;
        }
        let tid = *tid;
        let Some(owner) = owner(tid) else {
            continue;
        };
        let held = if owner == me { local() } else { try_remote(owner) };
        let Some(mut held) = held else {
            continue;
        };
        if self::owner(tid) != Some(owner) || stack_in_use(&mut held, tid) {
            continue;
        }
        let Some(thread) = held.thread(tid).filter(|thread| thread.state == ThreadState::Terminated) else {
            continue;
        };
        let address = thread as *const Thread;
        let Some(at) = scheduler.threads.iter().position(|boxed| core::ptr::eq(&**boxed, address)) else {
            continue;
        };
        held.remove_from_ready_queue(tid);
        remove(tid);
        drop(held);
        scheduler.retirement_grace.forget(&[tid]);
        place -= 1;
        push_reserved(&mut reclaimed, scheduler.threads.remove(at));
    }
    let reclaimed_count = reclaimed.len();
    scheduler.unpinned_free.append(&mut reclaimed);
    scheduler.collect_unlinked_threads(&mut freed);
    // What is left to do: terminated threads still indexed, and threads
    // waiting for the last pin to go.
    let left = dead.len() + unlisted - reclaimed_count + scheduler.unpinned_free.len();
    super::TERMINATED_UNRECLAIMED.fetch_add(left as u64, Ordering::Release);
    freed
}

// ------------------------------------------------------- lock-free scans

/// Whether a thread that runs user code has not terminated.
#[cfg(target_arch = "x86_64")]
pub(super) fn any_live_user_thread() -> bool {
    slots_in_use().any(|slot| {
        live_key(slot.key.load(Ordering::Acquire)) && slot.flags.load(Ordering::Acquire) & (USER | DEAD) == USER
    })
}

/// The threads of process row `pid`, as their tids, with whether each has
/// terminated, passed to `f`.
#[cfg(target_arch = "x86_64")]
fn each_of_pid(pid: u64, mut f: impl FnMut(u64, bool)) {
    if pid == 0 {
        return;
    }
    for slot in slots_in_use() {
        let key = slot.key.load(Ordering::Acquire);
        if live_key(key) && slot.pid.load(Ordering::Acquire) == pid {
            f(key - 1, slot.flags.load(Ordering::Acquire) & DEAD != 0);
        }
    }
}

/// Sample a wait with the scheduler's bounded owner-lock retry budget.
/// A single try can collide with an ordinary timer pass and misclassify a
/// parked thread as stranded. Use `OWNER_TRIES` as the other owner lookups
/// do, but try the lock even for the local CPU: `local()` waits unboundedly.
/// Ownership is rechecked under the lock before dereferencing the thread.
#[cfg(target_arch = "x86_64")]
pub(super) fn thread_wait(tid: u64) -> Option<(ThreadState, Option<u64>)> {
    thread_wait_cpu(tid).map(|(state, _, deadline)| (state, deadline))
}

/// Include the owner CPU from the same revalidated owner-lock hold.
#[cfg(target_arch = "x86_64")]
pub(super) fn thread_wait_cpu(tid: u64) -> Option<(ThreadState, Option<usize>, Option<u64>)> {
    for _ in 0..OWNER_TRIES {
        let owner = owner(tid)?;
        if let Some(mut held) = try_remote(owner) {
            if self::owner(tid) == Some(owner) {
                let thread = held.thread(tid)?;
                return Some((thread.state, Some(owner), thread.wake_time_ns));
            }
        }
        core::hint::spin_loop();
    }
    None
}

/// One try of the existing owner lock, revalidated before dereferencing. A
/// busy/moving owner retains the index facts and leaves state/name unavailable.
#[cfg(target_arch = "x86_64")]
pub(super) fn input_thread_snapshot(tid: u64) -> crate::input::host::diagnostics::ThreadSample {
    use crate::input::host::diagnostics::ThreadSample;
    let mut sample = ThreadSample::empty(tid);
    let Some(slot) = find(tid) else { return sample; };
    let owner = slot.owner.load(Ordering::Acquire) as usize;
    sample.owner = Some(owner);
    sample.pid = Some(slot.pid.load(Ordering::Acquire));
    if let Some((node, _)) = Pin::new().lookup(tid) {
        let bits = node.pending_bits();
        if bits != 0 {
            sample.held = (tid << 16) | bits;
        }
    }
    sample.current = is_current_anywhere(tid);
    // A retired index slot can be reused while these atomic facts are read.
    // TIDs are not reused: a changed key invalidates this provisional sample.
    if slot.key.load(Ordering::Acquire) != tid.wrapping_add(1) {
        return ThreadSample::empty(tid);
    }
    let sched = LIVE.load(Ordering::Acquire);
    if sched.is_null() || owner >= MAX_CPUS || !RQ_LOCKS[owner].try_lock() {
        return sample;
    }
    // A read-only guard must not use Held::drop: that publishes scheduler
    // summaries and flushes deferred IPIs. This observer only unlocks.
    struct ReadLock(&'static RqLock);
    impl Drop for ReadLock {
        fn drop(&mut self) { self.0.unlock(); }
    }
    let _lock = ReadLock(&RQ_LOCKS[owner]);
    if self::owner(tid) == Some(owner) {
        // SAFETY: the owner lock protects these fields and the indexed thread,
        // whose owner was revalidated. The caller masks interrupts throughout.
        unsafe {
            sample.queued = (*sched).per_cpu_queues[owner].contains(&tid);
            sample.current = (*sched).cpu_state[owner].current_thread == Some(tid);
            if let Some(thread) = owned_thread(tid, owner) { sample.identify(thread); }
        }
    }
    sample
}

/// `f` on `tid` under its owner's lock, tried `OWNER_TRIES` times: None when
/// that lock stays busy, the thread is not indexed, or before the live
/// scheduler exists. Interrupts masked.
#[cfg(target_arch = "x86_64")]
fn try_with_thread<R>(tid: u64, f: impl FnOnce(&mut Held, &mut Thread) -> R) -> Option<R> {
    let me = super::current_cpu_id_raw();
    for _ in 0..OWNER_TRIES {
        let owner = owner(tid)?;
        let held = if owner == me { local() } else { try_remote(owner) };
        let Some(mut held) = held else {
            core::hint::spin_loop();
            continue;
        };
        if self::owner(tid) != Some(owner) {
            continue;
        }
        let thread: *mut Thread = held.thread(tid)?;
        // SAFETY: as `with_thread`.
        return Some(f(&mut held, unsafe { &mut *thread }));
    }
    None
}

/// The display state of process row `pid` from its threads
/// (`get_process_display_state`): None when it has none, or a thread's
/// owner's lock stayed busy.
#[cfg(target_arch = "x86_64")]
pub(super) fn display_state(pid: u64) -> Option<&'static str> {
    let (mut found, mut running, mut ready, mut disk_sleep, mut blocked, mut terminated, mut unknown) =
        (false, false, false, false, false, false, false);
    each_of_pid(pid, |tid, dead| {
        found = true;
        if dead {
            terminated = true;
            return;
        }
        match try_with_thread(tid, |_, thread| (thread.state, thread.uninterruptible_io)) {
            Some((ThreadState::Running, _)) => running = true,
            Some((ThreadState::Ready, _)) => ready = true,
            Some((ThreadState::Terminated, _)) => terminated = true,
            Some((ThreadState::BlockedOnIO, true)) => disk_sleep = true,
            Some(_) => blocked = true,
            None => unknown = true,
        }
    });
    if !found || unknown {
        None
    } else if running {
        Some("Running")
    } else if ready {
        Some("Ready")
    } else if disk_sleep {
        Some("Disk sleep")
    } else if blocked {
        Some("Blocked")
    } else if terminated {
        Some("Terminated")
    } else {
        None
    }
}

/// Run `f` on the thread each online CPU runs and on those queued there,
/// under that CPU's lock; a CPU whose lock stays busy for `OWNER_TRIES` tries
/// is passed over, and its threads are charged at their own next charge.
/// Interrupts masked.
#[cfg(target_arch = "x86_64")]
fn each_runnable(mut f: impl FnMut(&mut Thread)) {
    let me = super::current_cpu_id_raw();
    for cpu in 0..online() {
        let held = if cpu == me {
            local()
        } else {
            (0..OWNER_TRIES).find_map(|_| {
                let taken = try_remote(cpu);
                if taken.is_none() {
                    core::hint::spin_loop();
                }
                taken
            })
        };
        let Some(mut held) = held else {
            continue;
        };
        if let Some(tid) = held.state().current_thread {
            if let Some(thread) = held.thread(tid) {
                f(thread);
            }
        }
        for index in 0..held.queue().len() {
            let tid = held.queue()[index];
            if let Some(thread) = held.thread(tid) {
                f(thread);
            }
        }
    }
}

/// Charge the open run interval of every runnable thread charged to
/// `account` (`Scheduler::charge_account_threads`).
#[cfg(target_arch = "x86_64")]
pub(super) fn charge_account(account: &alloc::sync::Arc<crate::task::thread::CpuAccount>) {
    each_runnable(|thread| {
        if thread.cpu_account.as_ref().is_some_and(|own| alloc::sync::Arc::ptr_eq(own, account)) {
            thread.charge_timer_cpu();
        }
    });
}

/// Charge the open run interval of the thread each CPU runs, before a pass
/// reads the accounts that CPU-time timers count.
pub(super) fn charge_running() {
    for cpu in 0..online() {
        let Some(mut held) = (0..OWNER_TRIES).find_map(|_| try_remote(cpu)) else {
            continue;
        };
        let running = held.state().current_thread;
        if let Some(thread) = running.and_then(|tid| held.thread(tid)) {
            thread.charge_timer_cpu();
        }
    }
}

/// Charge the running threads of process row `pid` (`charge_process_cpu`).
#[cfg(target_arch = "x86_64")]
pub(super) fn charge_pid(pid: u64) {
    let now = crate::time::get_cpu_ticks();
    each_runnable(|thread| {
        if thread.owner_pid == Some(pid) {
            thread.charge_cpu_if_running(now);
        }
    });
}

/// Each thread that receives the timers at `group`, with its signal state,
/// read through `pin`. Returns how many entries of the index it read.
#[cfg(target_arch = "x86_64")]
pub(super) fn each_of_group<'a>(pin: &'a Pin, group: usize, mut f: impl FnMut(u64, &'a crate::signal::ThreadSignals)) -> usize {
    let mut read = 0;
    for slot in slots_in_use() {
        read += 1;
        let key = slot.key.load(Ordering::Acquire);
        if !live_key(key) || slot.group.load(Ordering::Acquire) != group || slot.flags.load(Ordering::Acquire) & DEAD != 0 {
            continue;
        }
        if let Some(thread) = pin.thread(key - 1) {
            f(key - 1, &thread.signals);
        }
    }
    read
}

/// The threads of process row `pid` that have not terminated.
#[cfg(target_arch = "x86_64")]
pub(super) fn each_live_of_pid(pid: u64, mut f: impl FnMut(u64)) {
    each_of_pid(pid, |tid, dead| {
        if !dead {
            f(tid);
        }
    });
}

// ------------------------------------------------------------ exit kicks

/// Per kick bucket, the victim a kill quarantined whose exit kick no peer has
/// observed yet, plus one (0 for none), and the bucket's generation when it
/// was quarantined: `Scheduler::exit_kick_watch`, read and released without a
/// lock.
#[cfg(target_arch = "x86_64")]
static EXIT_WATCH: [AtomicU64; crate::tracing::providers::teardown::EXIT_KICK_BUCKETS] =
    [const { AtomicU64::new(0) }; crate::tracing::providers::teardown::EXIT_KICK_BUCKETS];
#[cfg(target_arch = "x86_64")]
static EXIT_SINCE: [AtomicU64; crate::tracing::providers::teardown::EXIT_KICK_BUCKETS] =
    [const { AtomicU64::new(0) }; crate::tracing::providers::teardown::EXIT_KICK_BUCKETS];
/// How many buckets watch a victim.
#[cfg(target_arch = "x86_64")]
static EXIT_WATCHED: AtomicU32 = AtomicU32::new(0);

/// Watch victim `pid`'s exit kick in its bucket, as of generation `since`.
#[cfg(target_arch = "x86_64")]
pub(super) fn watch_exit_kick(bucket: usize, pid: u64, since: u64) {
    EXIT_SINCE[bucket].store(since, Ordering::Release);
    if EXIT_WATCH[bucket].swap(pid + 1, Ordering::AcqRel) == 0 {
        EXIT_WATCHED.fetch_add(1, Ordering::AcqRel);
    }
}

/// Whether any exit kick is watched.
#[cfg(target_arch = "x86_64")]
pub(super) fn exit_kicks_watched() -> bool {
    EXIT_WATCHED.load(Ordering::Acquire) != 0
}

/// `Scheduler::observe_watched_exit_kicks`, from any CPU, with no lock: a
/// bucket is released once its kick is observed or displaced, unless a newer
/// watch replaced it meanwhile.
#[cfg(target_arch = "x86_64")]
pub(super) fn observe_exit_kicks() {
    if !exit_kicks_watched() {
        return;
    }
    for bucket in 0..EXIT_WATCH.len() {
        let watched = EXIT_WATCH[bucket].load(Ordering::Acquire);
        if watched == 0 {
            continue;
        }
        let since = EXIT_SINCE[bucket].load(Ordering::Acquire);
        if EXIT_WATCH[bucket].load(Ordering::Acquire) != watched {
            continue;
        }
        let pid = watched - 1;
        if super::observe_exit_kick(pid)
            || crate::tracing::providers::teardown::EXIT_KICK_SLOTS[bucket].superseded_for(pid, since)
        {
            if EXIT_WATCH[bucket]
                .compare_exchange(watched, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                EXIT_WATCHED.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

// ------------------------------------------------- one thread's settings

/// Whether the live scheduler exists, so the run-queue locks do.
pub(super) fn live() -> bool {
    !LIVE.load(Ordering::Acquire).is_null()
}

/// After `tid`'s policy changed under `held`, the lock of the CPU that owns
/// it: that CPU chooses again if the thread runs or is queued there.
#[cfg(target_arch = "x86_64")]
pub(super) fn choose_again(held: &mut Held, tid: u64) {
    if held.state().current_thread == Some(tid) || held.queue().contains(&tid) {
        if held.cpu == super::current_cpu_id_raw() {
            super::set_resched_wanted();
        } else {
            request_resched(held.cpu);
        }
    }
}

/// After `tid`'s pin changed under `held`, the lock of the CPU that owns it
/// (`set_user_affinity`): a thread queued, or woken and held, for a CPU the
/// pin no longer allows goes to its new home; one running elsewhere is moved
/// when it is next switched out (`retain_affine`), which that CPU is asked
/// for now.
#[cfg(target_arch = "x86_64")]
pub(super) fn repin(held: &mut Held, tid: u64) {
    let cpu = held.cpu;
    let Some(thread) = held.thread(tid) else {
        return;
    };
    let pin = thread.cpu_affinity.filter(|pin| pin.cpu < online());
    let ready = thread.state == ThreadState::Ready;
    let current = held.state().current_thread == Some(tid);
    let queued = held.queue().contains(&tid);
    if current {
        if pin.is_some_and(|pin| pin.cpu != cpu) {
            if cpu == super::current_cpu_id_raw() {
                super::set_resched_wanted();
            } else {
                request_resched(cpu);
            }
        }
        return;
    }
    // Queued here, or Ready on no queue: a wake held for the old pin's CPU,
    // which only that CPU would have placed.
    if !ready || (queued && pin.map_or(true, |pin| pin.cpu == cpu)) {
        return;
    }
    if queued {
        held.remove_from_ready_queue(tid);
    }
    match pin {
        None => {
            held.enqueue(tid, false);
            kick(cpu);
        }
        Some(pin) if pin.cpu == cpu => {
            held.enqueue(tid, false);
            kick(cpu);
        }
        Some(pin) => match try_home(pin.cpu) {
            Some(mut home) => {
                home.enqueue(tid, false);
                drop(home);
                kick(pin.cpu);
            }
            None => {
                super::note_pinned_hold(tid, pin.cpu);
                kick(pin.cpu);
            }
        },
    }
}

/// Whether `tid` is indexed and has terminated.
#[cfg(target_arch = "x86_64")]
pub(super) fn is_dead(tid: u64) -> Option<bool> {
    find(tid).map(|slot| slot.flags.load(Ordering::Acquire) & DEAD != 0)
}

/// `Scheduler::expedite_signal_recipient` for `tid`, from outside a
/// scheduling pass: under this CPU's lock and, tried, the lock of the CPU
/// that owns the thread (`expedite`).
#[cfg(target_arch = "x86_64")]
pub(super) fn expedite_thread(tid: u64) {
    if let Some(mut local) = local() {
        expedite(&mut local, None, tid);
    }
}

/// Every indexed thread that has not terminated, by tid.
#[cfg(target_arch = "x86_64")]
pub(super) fn each_live(mut f: impl FnMut(u64)) {
    for slot in slots_in_use() {
        let key = slot.key.load(Ordering::Acquire);
        if live_key(key) && slot.flags.load(Ordering::Acquire) & DEAD == 0 {
            f(key - 1);
        }
    }
}

/// Every indexed thread of process row `pid`, terminated or not, by tid.
#[cfg(target_arch = "x86_64")]
pub(super) fn each_tid_of_pid(pid: u64, mut f: impl FnMut(u64)) {
    each_of_pid(pid, |tid, _| f(tid));
}

/// Keep one scheduler-visible token for `tid`, a thread a kill has just
/// terminated, on the queue of `held`'s CPU, which owns it, when no queue
/// holds it yet and that queue has room without allocating
/// (`Scheduler::terminate_process_threads`): a pass that pops it declines it
/// until a peer has observed the kill's exit kick.
#[cfg(target_arch = "x86_64")]
pub(super) fn quarantine_token(held: &mut Held, tid: u64) {
    let queue = held.queue();
    if !queue.contains(&tid) && queue.len() < queue.capacity() {
        queue.push_back(tid);
    }
}

/// The signal state of `tid`, if it is indexed and has not terminated, with
/// the process row it belongs to, read through `pin`.
#[cfg(target_arch = "x86_64")]
pub(super) fn live_signals(pin: &Pin, tid: u64) -> Option<(u64, alloc::sync::Arc<crate::signal::ThreadSignals>)> {
    let slot = find(tid)?;
    if slot.flags.load(Ordering::Acquire) & DEAD != 0 {
        return None;
    }
    let pid = slot.pid.load(Ordering::Acquire);
    pin.thread(tid).map(|thread| (pid, thread.signals.clone()))
}

/// The live thread of process row `pid`, by tid.
#[cfg(target_arch = "x86_64")]
pub(super) fn row_thread(pid: u64) -> Option<u64> {
    let mut found = None;
    each_live_of_pid(pid, |tid| {
        found.get_or_insert(tid);
    });
    found
}

/// The process row of thread `tid`, which numbers it (`Thread::number`).
#[cfg(target_arch = "x86_64")]
pub(super) fn row_of(tid: u64) -> Option<u64> {
    find(tid).map(|slot| slot.pid.load(Ordering::Acquire)).filter(|&pid| pid != 0)
}

/// The thread of process row `pid`: the live one, else one that has ended.
#[cfg(target_arch = "x86_64")]
pub(super) fn numbered(pid: u64) -> Option<u64> {
    if row_of(pid) == Some(pid) && is_dead(pid) == Some(false) {
        return Some(pid);
    }
    let mut ended = None;
    let mut live = None;
    each_of_pid(pid, |tid, dead| {
        if dead { &mut ended } else { &mut live }.get_or_insert(tid);
    });
    live.or(ended)
}

/// Visit the live threads that receive the same interval timers as `tid`
/// (its thread group), `tid` included, by tid, until `visit` returns false.
/// Walks the index in place: the signal send path does not collect (E1-13).
#[cfg(target_arch = "x86_64")]
pub(super) fn visit_group_threads(tid: u64, mut visit: impl FnMut(u64) -> bool) {
    let Some(group) = find(tid).map(|slot| slot.group.load(Ordering::Acquire)) else {
        return;
    };
    if group == 0 {
        visit(tid);
        return;
    }
    for slot in slots_in_use() {
        let key = slot.key.load(Ordering::Acquire);
        if live_key(key)
            && slot.group.load(Ordering::Acquire) == group
            && slot.flags.load(Ordering::Acquire) & DEAD == 0
            && !visit(key - 1)
        {
            return;
        }
    }
}

/// `Scheduler::block_ready_user_thread` for `tid`, owned by `held`'s CPU: a
/// job stop parks a thread that is Ready to resume user code, Blocked and off
/// the queue, and returns true; one running, in a syscall or not Ready is
/// left alone.
#[cfg(target_arch = "x86_64")]
pub(super) fn block_ready_user_thread(held: &mut Held, tid: u64) -> bool {
    if held.state().current_thread == Some(tid) {
        return false;
    }
    let Some(thread) = held.thread(tid) else {
        return false;
    };
    let user_context = thread.context.cs & 3 == 3;
    if thread.state != ThreadState::Ready
        || thread.privilege != ThreadPrivilege::User
        || thread.blocked_in_syscall
        || !(user_context || !thread.has_started)
    {
        return false;
    }
    thread.block_timer_cpu();
    thread.state = ThreadState::Blocked;
    held.remove_from_ready_queue(tid);
    true
}

// ------------------------------------------------- CPUs spinning for a lock

/// Per CPU: spinning for a lock another CPU holds (`LockSpin`), and so
/// dispatching nothing until it gets it.
#[cfg(target_arch = "x86_64")]
static SPINNING: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// Whether `cpu` is spinning for a lock (`SPINNING`).
#[cfg(target_arch = "x86_64")]
fn spinning(cpu: usize) -> bool {
    SPINNING[cpu].load(Ordering::Acquire)
}

/// This CPU spins for a lock from now on: placement passes it over
/// (`accepts_wakeups`), and an idle peer is asked to take what is queued on
/// it (`reclaim_stalled`).
#[cfg(target_arch = "x86_64")]
pub(super) fn spinning_begin() {
    let me = super::current_cpu_id_raw();
    if me >= MAX_CPUS || LIVE.load(Ordering::Acquire).is_null() {
        return;
    }
    SPINNING[me].store(true, Ordering::Release);
    if super::QUEUED_CPUS.load(Ordering::Acquire) & 1 << me == 0 {
        return;
    }
    if let Some(peer) = (0..online()).find(|&cpu| cpu != me && is_idle(cpu) && accepts_wakeups(cpu)) {
        request_resched(peer);
    }
}

/// This CPU has the lock it spun for.
#[cfg(target_arch = "x86_64")]
pub(super) fn spinning_end() {
    let me = super::current_cpu_id_raw();
    if me < MAX_CPUS {
        SPINNING[me].store(false, Ordering::Release);
    }
}

#[cfg(target_arch = "aarch64")]
pub(super) fn each_of_group<'a>(pin: &'a Pin, group: usize, f: impl FnMut(u64, &'a crate::signal::ThreadSignals)) -> usize {
    pin.each_of_group(group, f)
}

#[cfg(target_arch = "x86_64")]
pub(super) fn count_tasks(idle: &[u64], counts: &mut crate::task::usage::Tasks) {
    // A terminated thread may have been a load when the sample was due.
    for slot in slots_in_use() {
        let key = slot.key.load(Ordering::Acquire);
        if live_key(key) && !idle.contains(&(key - 1)) {
            let _ = try_with_thread(key - 1, |_, t| counts.count(t));
        }
    }
}
