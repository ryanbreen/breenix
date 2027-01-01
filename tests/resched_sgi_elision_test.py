#!/usr/bin/env python3
"""Model-check the ARM64 reschedule-SGI elision for lost wakes.

An elidable reschedule request (a thread queued under the target's run-queue
lock, or a wake inbox entry) to an idle CPU whose idle loop is awake is posted
and not sent as an SGI (`deliver_resched_sgi`, `idle_looks_again`, `note_cpu_left_idle`,
`idle_mark_asleep`, `idle_mark_awake`, `set_cpu_idle` and `is_cpu_idle` in
kernel/src/task/scheduler.rs). This test compiles those functions as they
are, against a memory model in which each thread's plain stores wait in a
store buffer until a fence, a sequentially consistent store or a
read-modify-write drains it (the reordering a fence pair has to forbid), and
runs them under a deterministic scheduler that explores every interleaving and
store-buffer drain order with up to two preemptions. The run-queue lock is a
word in that memory whose release waits in the holder's buffer. The queue itself
is seen by the lock's holder alone; everyone else reads what the holder
publishes just before the release.

One CPU wakes a thread on an idle, awake CPU: queued under that CPU's
run-queue lock, published to its wake inbox, behind a request that is not
elidable, or queued while the idle CPU came for the lock and went round
(`kick_owed`). The request for a queued thread comes with no lock held, or
while the waker holds one: that of the idle CPU's queue, whose new length is not
published yet, or its own (`request_resched_queued_arm64`, `send_deferred_sgis`).
A request for a thread that its CPU has already taken is not made at all
(`work_waits_on`). The idle CPU runs the idle loop's order: poll, mark itself
asleep and check for work with interrupts masked, wait for an interrupt, and take
it. Work or an interrupt leads to a scheduling pass, which runs the woken thread
if it is there; else the loop goes round. An interrupt may also arrive during the
poll; its return's pass runs the woken thread if it sees it and otherwise leaves
idle for another thread. In one more case the woken thread waits in a halt as its
CPU's current thread, and its wake only makes it ready (`mark_ready_and_place`).
Every run must end with the woken thread run, or with an SGI pending at its CPU.

In two more cases what is to come is the check of the interval and POSIX timers, and
a CPU's own timer interrupts it: a system call arms a timer, or a pass publishes the
next check, while the other CPU looks for what to set its timer for and halts
(`own_deadline`). Every run must end with the check set on a CPU.

Eleven seeded defects must each be caught, and the idle loop must keep the order this
model assumes.
"""

import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SCHEDULER = ROOT / "kernel/src/task/scheduler.rs"
RQ = ROOT / "kernel/src/task/scheduler/rq.rs"
TIMERS = ROOT / "kernel/src/task/scheduler/timer_groups.rs"
SWITCH = ROOT / "kernel/src/arch_impl/aarch64/context_switch.rs"

HARNESS = r"""
#![allow(dead_code, unused_imports)]

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Condvar as HostCondvar, Mutex as HostMutex};

const MAX_CPUS: usize = 2;
const WAKER: usize = 0;
const IDLE: usize = 1;

// ------------------------------------------------------------ scheduler

#[derive(Clone, Copy, PartialEq, Debug)]
enum Status { Runnable, Wfi, Blocked, Finished }

#[derive(Clone, Copy, Debug)]
enum Choice { Run(usize), Drain(usize) }

struct State {
    running: usize,
    status: Vec<Status>,
    buffers: Vec<VecDeque<(usize, u64)>>,
    memory: HashMap<usize, u64>,
    sgi_pending: bool,
    /// The woken thread is on the idle CPU's queue: for the holder of its lock.
    queued: bool,
    ran: bool,
    busy: bool,
    irq_left: usize,
    trail: Vec<(usize, usize)>,
    position: usize,
    preemptions: usize,
    over: bool,
    log: Vec<String>,
}

struct Sched { state: HostMutex<Option<State>>, turn: HostCondvar }
static SCHED: Sched = Sched { state: HostMutex::new(None), turn: HostCondvar::new() };

thread_local! {
    static ME: RefCell<usize> = const { RefCell::new(usize::MAX) };
    static CLOCK: RefCell<u64> = const { RefCell::new(0) };
}

struct Abort;
struct SwitchedAway;

fn me() -> usize { ME.with(|m| *m.borrow()) }

fn lock() -> std::sync::MutexGuard<'static, Option<State>> {
    SCHED.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn decide(state: &mut State, options: usize) -> usize {
    if options == 1 { return 0; }
    if state.position < state.trail.len() {
        let (choice, recorded) = state.trail[state.position];
        assert_eq!(recorded, options, "schedule replay diverged");
        state.position += 1;
        choice
    } else {
        state.trail.push((0, options));
        state.position += 1;
        0
    }
}

fn drain_one(state: &mut State, t: usize) {
    if let Some((addr, value)) = state.buffers[t].pop_front() {
        state.memory.insert(addr, value);
        if addr == RQ_LOCK && value == 0 {
            for status in state.status.iter_mut() {
                if *status == Status::Blocked { *status = Status::Runnable; }
            }
        }
    }
}

fn drain_all(state: &mut State, t: usize) {
    while !state.buffers[t].is_empty() { drain_one(state, t); }
}

/// Choose the next thread to run, and any buffered stores to drain first.
fn schedule(state: &mut State, current: usize) {
    // Nothing that follows can lose a thread that has run.
    if state.ran { state.over = true; return; }
    loop {
        let current_runnable = state.status[current] == Status::Runnable;
        let mut options = Vec::new();
        if current_runnable { options.push(Choice::Run(current)); }
        for t in 0..state.status.len() {
            if t != current && state.status[t] == Status::Runnable
                && (!current_runnable || state.preemptions < 2)
            {
                options.push(Choice::Run(t));
            }
        }
        for t in 0..state.buffers.len() {
            if !state.buffers[t].is_empty() { options.push(Choice::Drain(t)); }
        }
        if options.is_empty() { state.over = true; return; }
        let choice = options[decide(state, options.len())];
        state.log.push(format!("{:?}", choice));
        match choice {
            Choice::Run(t) => {
                if t != current && current_runnable { state.preemptions += 1; }
                state.running = t;
                return;
            }
            Choice::Drain(t) => drain_one(state, t),
        }
    }
}

fn wait_turn(mut guard: std::sync::MutexGuard<'static, Option<State>>, t: usize)
    -> std::sync::MutexGuard<'static, Option<State>>
{
    SCHED.turn.notify_all();
    loop {
        let state = guard.as_ref().unwrap();
        if state.over {
            drop(guard);
            std::panic::resume_unwind(Box::new(Abort));
        }
        if state.running == t { return guard; }
        guard = SCHED.turn.wait(guard).unwrap();
    }
}

/// A scheduling point, then `op` on the state as one step.
fn step<R>(op: impl FnOnce(&mut State, usize) -> R) -> R {
    let t = me();
    let mut guard = lock();
    schedule(guard.as_mut().unwrap(), t);
    guard = wait_turn(guard, t);
    op(guard.as_mut().unwrap(), t)
}

/// `op` on what only this thread can reach now: no scheduling point.
fn alone<R>(op: impl FnOnce(&mut State) -> R) -> R {
    op(lock().as_mut().unwrap())
}

// ------------------------------------------------------------ memory model

pub struct AtomicBool(u8);

impl AtomicBool {
    pub const fn new(_: bool) -> Self { AtomicBool(0) }
    fn addr(&self) -> usize { self as *const Self as usize }
    pub fn load(&self, _: Ordering) -> bool {
        let addr = self.addr();
        step(|state, t| {
            let buffered = state.buffers[t].iter().rev().find(|&&(a, _)| a == addr).map(|&(_, v)| v);
            buffered.or_else(|| state.memory.get(&addr).copied()).unwrap_or(0) != 0
        })
    }
    pub fn store(&self, value: bool, order: Ordering) {
        let addr = self.addr();
        step(|state, t| {
            if order == Ordering::SeqCst {
                drain_all(state, t);
                state.memory.insert(addr, value as u64);
            } else {
                state.buffers[t].push_back((addr, value as u64));
            }
        })
    }
    /// A read-modify-write: drains this thread's buffer, then reads and writes memory.
    pub fn swap(&self, value: bool, _: Ordering) -> bool {
        let addr = self.addr();
        step(|state, t| {
            drain_all(state, t);
            state.memory.insert(addr, value as u64).unwrap_or(0) != 0
        })
    }
    fn init(&self, state: &mut State, value: bool) {
        state.memory.insert(self.addr(), value as u64);
    }
}

/// A word that CPUs share, modeled as `AtomicBool` is. It holds 0 until `init`.
pub struct Shared(u8);

impl Shared {
    pub const fn new(_: u64) -> Self { Shared(0) }
    fn addr(&self) -> usize { self as *const Self as usize }
    pub fn load(&self, _: Ordering) -> u64 {
        let addr = self.addr();
        step(|state, t| {
            let buffered = state.buffers[t].iter().rev().find(|&&(a, _)| a == addr).map(|&(_, v)| v);
            buffered.or_else(|| state.memory.get(&addr).copied()).unwrap_or(0)
        })
    }
    pub fn store(&self, value: u64, _: Ordering) {
        let addr = self.addr();
        step(|state, t| state.buffers[t].push_back((addr, value)))
    }
    pub fn swap(&self, value: u64, o: Ordering) -> u64 { self.fetch_update(o, o, |_| Some(value)).unwrap() }
    pub fn fetch_update(&self, _: Ordering, _: Ordering, f: impl FnOnce(u64) -> Option<u64>) -> Result<u64, u64> {
        let addr = self.addr();
        step(|state, t| {
            drain_all(state, t);
            let old = state.memory.get(&addr).copied().unwrap_or(0);
            match f(old) {
                Some(new) => { state.memory.insert(addr, new); Ok(old) }
                None => Err(old),
            }
        })
    }
    fn init(&self, state: &mut State, value: u64) { state.memory.insert(self.addr(), value); }
}

/// Counters, and words that only the waker's CPU uses: no scheduling points.
pub struct AtomicU64(std::sync::atomic::AtomicU64);
impl AtomicU64 {
    pub const fn new(v: u64) -> Self { AtomicU64(std::sync::atomic::AtomicU64::new(v)) }
    pub fn fetch_add(&self, v: u64, o: Ordering) -> u64 { self.0.fetch_add(v, o) }
    pub fn load(&self, o: Ordering) -> u64 { self.0.load(o) }
    pub fn store(&self, v: u64, o: Ordering) { self.0.store(v, o) }
    pub fn fetch_sub(&self, v: u64, o: Ordering) -> u64 { self.0.fetch_sub(v, o) }
    pub fn fetch_or(&self, v: u64, o: Ordering) -> u64 { self.0.fetch_or(v, o) }
    pub fn swap(&self, v: u64, o: Ordering) -> u64 { self.0.swap(v, o) }
}

fn model_fence(_: Ordering) {
    step(|state, t| drain_all(state, t));
}

mod arch_impl {
    pub mod aarch64 {
        pub mod constants { pub const SGI_RESCHEDULE: u32 = 0; pub const SGI_WAKE: u32 = 1; }
        pub mod percpu {
            pub struct Aarch64PerCpu;
            impl Aarch64PerCpu { pub fn cpu_id() -> u64 { crate::me() as u64 } }
        }
        pub mod timer_interrupt { pub fn note_cpu_idle_change(_: usize, _: bool) {} }
        pub mod gic {
            pub fn send_sgi(sgi: u8, target: u8) {
                assert_eq!((sgi, target as usize), (0, crate::IDLE));
                crate::step(|state, t| {
                    // `dsb ishst` precedes the register's write.
                    crate::drain_all(state, t);
                    state.sgi_pending = true;
                    if state.status[crate::IDLE] == crate::Status::Wfi {
                        state.status[crate::IDLE] = crate::Status::Runnable;
                    }
                });
            }
        }
    }
}

/// What a sent interrupt tells the stall checks; no part of the protocol.
mod tickless { pub fn note_kick(_: usize) {} }

/// `kick_scheduling_epoch` (exit-time retirement), extracted with the section,
/// sends through this; it is no part of the wake protocol modeled here.
fn send_sgi_outside_scheduler_lock(_: u32, _: usize) {
    unreachable!("kick_scheduling_epoch is outside the modeled protocol");
}

/// The scheduler's idle-state publication (`set_cpu_idle`, extracted below).
static CPU_IS_IDLE: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// Two reads of the clock span the poll window, so the poll checks twice.
fn arch_read_timestamp() -> u64 {
    CLOCK.with(|c| { *c.borrow_mut() += 1; *c.borrow() })
}
fn arch_ticks_to_nanos(ticks: u64) -> u64 { ticks * (IDLE_POLL_NS / 2) }

static RESCHED_REQUESTED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Whether the run queue held a thread when its lock was last released
/// (`QUEUED_CPUS`, `CPU_QUEUE_LEN`).
static PUBLISHED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// How many scheduler locks a CPU holds.
static SCHEDULER_HELD: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
fn current_cpu_id_raw() -> usize { me() }
fn online_cpus() -> usize { MAX_CPUS }
fn set_resched_wanted() { unreachable!("the waker asks the other CPU"); }
/// A wake inbox entry, published without the run-queue lock.
static INBOX: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Work behind a request that is not elidable (a global path).
static OTHER: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// Which wake the waker makes: queued under the target's run-queue lock
/// (`QUEUED_WAKE`), published to its wake inbox (`INBOX_WAKE`), or behind a
/// request that is not elidable (`OTHER_WAKE`). `HELD_WAKE` is the first with the
/// request made while the waker holds a lock.
const QUEUED_WAKE: usize = 0;
const INBOX_WAKE: usize = 1;
const OTHER_WAKE: usize = 2;
/// Queued like the first, with a pass owed to the idle CPU (`kick_owed`).
const OWED_WAKE: usize = 3;
const HELD_WAKE: usize = 4;
/// `HELD_WAKE` to a CPU that runs another thread, with an interrupt alone asked
/// for under the same lock (`interrupt_alone`).
const BUSY_WAKE: usize = 5;
/// The woken thread is its CPU's current thread, which waits in a halt
/// (`arch_halt_while_blocked`): `State::queued` stands for its Ready state.
const HALTED_WAKE: usize = 6;
static ENQUEUE_DEFERRED: AtomicU64 = AtomicU64::new(0);
/// The waker's system call arms a timer that expires at `CHECK`, or its pass
/// publishes that check again, which the other CPU had claimed and then given up.
const ARMED_TIMER: usize = 7;
const PUBLISHED_CHECK: usize = 8;
const CHECK: u64 = 301_000;
static REGISTRATIONS: AtomicU64 = AtomicU64::new(0);
mod signal { pub fn monotonic_nanos() -> u64 { 1_000 } }
mod time { pub mod timer { pub const MS_PER_TICK: u64 = 5; } }
/// No thread sleeps on either CPU.
fn next_deadline(_: usize) -> u64 { u64::MAX }
/// This CPU's timer is set: at `CHECK` its interrupt has a pass expire the timer.
fn wake_scheduler(deadline: u64) {
    assert_eq!(deadline, CHECK);
    step(|state, _| state.ran = true);
}
fn arm_check() { arm_own_deadline(me()); }
static WAKE_KIND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(QUEUED_WAKE);

/// The idle loop's gate (`idle_gate_state`): a posted request or queued work, as
/// published. x86-64's last look takes the lock instead, and sees no less.
fn gate(cpu: usize) -> bool {
    RESCHED_REQUESTED[cpu].load(Ordering::Acquire) || PUBLISHED[cpu].load(Ordering::Acquire)
        || INBOX[cpu].load(Ordering::Acquire) || OTHER[cpu].load(Ordering::Acquire)
}

/// `WakeInbox::has_work` for `note_cpu_left_idle`.
fn wake_inbox_pending(cpu: usize) -> bool {
    INBOX[cpu].load(Ordering::Acquire)
}

/// The idle CPU's run-queue lock, a word in the modeled memory. Taking it is
/// a read-modify-write, which drains the taker's buffer; a taker that finds it
/// held blocks until the release reaches memory. The release is a plain store
/// that waits in the holder's buffer behind the stores made under the lock,
/// as a release store orders those but not the holder's later reads.
const RQ_LOCK: usize = 1;
fn rq_lock() {
    while !step(|state, t| {
        drain_all(state, t);
        if state.memory.get(&RQ_LOCK).copied().unwrap_or(0) != 0 {
            state.status[t] = Status::Blocked;
            false
        } else {
            state.memory.insert(RQ_LOCK, 1);
            true
        }
    }) {}
}
fn rq_unlock() {
    step(|state, t| state.buffers[t].push_back((RQ_LOCK, 0)));
}

/// The waker, with the idle CPU's run-queue lock: queue the thread (`Held::enqueue`),
/// then `ask`, and release the lock as `Held`'s drop does.
fn queue_thread(ask: impl FnOnce()) {
    rq_lock();
    alone(|state| state.queued = true);
    ask();
    PUBLISHED[IDLE].store(true, Ordering::Release);
    rq_unlock();
}

/// A scheduling pass of the idle CPU: it takes the request, and runs the woken
/// thread if it is there. One step, as nobody else has the lock meanwhile.
fn pass() -> bool {
    RESCHED_REQUESTED[IDLE].swap(false, Ordering::AcqRel);
    loop {
        let found = step(|state, t| {
            drain_all(state, t);
            let word = |addr: usize| state.memory.get(&addr).copied().unwrap_or(0) != 0;
            if word(RQ_LOCK) {
                state.status[t] = Status::Blocked;
                return None;
            }
            let found = state.queued || word(INBOX[IDLE].addr()) || word(OTHER[IDLE].addr());
            state.ran = found;
            Some(found)
        });
        if let Some(found) = found { return found; }
    }
}

// ------------------------------------------------------------ the two CPUs

fn waker() {
    match WAKE_KIND.load(Ordering::Relaxed) {
        QUEUED_WAKE => {
            // A thread queued under the target's lock, whose release
            // publishes the queue, and a request by a CPU that holds nothing.
            queue_thread(|| {});
            request_queued(IDLE);
        }
        kind @ (HELD_WAKE | BUSY_WAKE) => {
            // `kick_queued` while the waker's pass still holds the lock that the
            // thread was queued under, or after `place` released that one and the
            // waker holds its own queue's.
            let released = alone(|state| decide(state, 2) == 1);
            SCHEDULER_HELD[WAKER].fetch_add(1, Ordering::Relaxed);
            queue_thread(|| if !released { request_queued(IDLE) });
            if released { request_queued(IDLE); }
            if kind == BUSY_WAKE { interrupt_alone(IDLE); }
            SCHEDULER_HELD[WAKER].fetch_sub(1, Ordering::Relaxed);
            send_deferred();
        }
        INBOX_WAKE => {
            // An inbox entry, published without the lock (`publish_wake`),
            // then `kick_wake_inbox`.
            INBOX[IDLE].store(true, Ordering::Release);
            deliver(IDLE, true);
        }
        OWED_WAKE => {
            queue_thread(|| {});
            kick_owed(IDLE);
        }
        ARMED_TIMER => timer_armed(CHECK, 1_000 + TICK_NS),
        PUBLISHED_CHECK => check_published(CHECK),
        HALTED_WAKE => {
            SCHEDULER_HELD[WAKER].fetch_add(1, Ordering::Relaxed);
            rq_lock();
            alone(|state| state.queued = true);
            wake_current(IDLE);
            rq_unlock();
            SCHEDULER_HELD[WAKER].fetch_sub(1, Ordering::Relaxed);
            send_deferred();
        }
        _ => {
            OTHER[IDLE].store(true, Ordering::Release);
            deliver(IDLE, false);
        }
    }
}

/// An interrupt taken at a poll check. Its return runs a scheduling pass
/// under the run-queue lock, which drains the inbox and reads the queue, takes
/// and runs the woken thread if it sees it, and otherwise commits the CPU to another
/// thread: the CPU leaves idle (`leave_idle`).
fn interrupt_may_arrive() {
    let take = { let mut guard = lock(); let state = guard.as_mut().unwrap();
        state.irq_left > 0 && decide(state, 2) == 1 };
    if !take { return; }
    step(|state, _| state.irq_left -= 1);
    rq_lock();
    let sees = INBOX[IDLE].load(Ordering::Acquire) || alone(|state| state.queued)
        || OTHER[IDLE].load(Ordering::Acquire);
    if sees {
        alone(|state| state.ran = true);
    } else {
        leave_idle(IDLE);
        rq_unlock();
        step(|state, _| state.busy = true);
    }
    std::panic::resume_unwind(Box::new(SwitchedAway));
}

fn idle_cpu() {
    // Back from running a thread, idle and awake: poll first (`idle_loop_arm64`).
    idle_poll_for_work(IDLE, || { interrupt_may_arrive(); gate(IDLE) });
    loop {
        // Interrupts masked: asleep for senders, then check again before waiting.
        idle_mark_asleep(IDLE);
        if !gate(IDLE) {
            // WFI: sleep until an SGI is pending, then take it.
            step(|state, t| if !state.sgi_pending { state.status[t] = Status::Wfi; });
            step(|state, _| { assert!(state.sgi_pending); state.sgi_pending = false; });
        }
        if pass() { return; }
        idle_mark_awake(IDLE);
    }
}

/// The woken thread's CPU, when it runs another thread: an interrupt's return goes
/// through the scheduler only if a request is posted.
fn busy_cpu() {
    loop {
        // The other thread runs until an interrupt is pending, which is then taken.
        step(|state, t| if !state.sgi_pending { state.status[t] = Status::Wfi; });
        step(|state, _| { assert!(state.sgi_pending); state.sgi_pending = false; });
        if RESCHED_REQUESTED[IDLE].load(Ordering::Acquire) && pass() { return; }
    }
}

/// The woken thread, blocked as its CPU's current thread: with interrupts masked it
/// reads its state under the lock, and halts while it is blocked.
fn halted_cpu() {
    loop {
        rq_lock();
        let ready = alone(|state| state.queued);
        rq_unlock();
        if ready { alone(|state| state.ran = true); return; }
        step(|state, t| if !state.sgi_pending { state.status[t] = Status::Wfi; });
        step(|state, _| { assert!(state.sgi_pending); state.sgi_pending = false; });
    }
}

/// The other CPU while the waker asks for a check: it may look for what to set its timer
/// for, and then does nothing before its next tick.
fn timer_cpu() {
    if WAKE_KIND.load(Ordering::Relaxed) == ARMED_TIMER { arm_before_halt(IDLE); }
}

fn run_once(irqs: usize, trail: Vec<(usize, usize)>) -> (Vec<(usize, usize)>, Option<String>) {
    SCHEDULER_HELD[WAKER].store(0, Ordering::Relaxed);
    forget_deferred();
    let halted = WAKE_KIND.load(Ordering::Relaxed) == HALTED_WAKE;
    let timer = WAKE_KIND.load(Ordering::Relaxed) >= ARMED_TIMER;
    let given_up = WAKE_KIND.load(Ordering::Relaxed) == PUBLISHED_CHECK;
    let busy = halted || WAKE_KIND.load(Ordering::Relaxed) == BUSY_WAKE;
    {
        let mut guard = lock();
        let mut state = State {
            running: 0,
            status: vec![Status::Runnable; 2],
            buffers: vec![VecDeque::new(), VecDeque::new()],
            memory: HashMap::new(),
            sgi_pending: false,
            queued: false,
            ran: false,
            busy,
            irq_left: irqs,
            trail,
            position: 0,
            preemptions: 0,
            over: false,
            log: Vec::new(),
        };
        // The idle CPU has selected its idle thread, whose loop is awake.
        CPU_IS_IDLE[IDLE].init(&mut state, !busy);
        IDLE_AWAKE[IDLE].init(&mut state, !busy);
        SIGNAL_TIMERS_NEXT.init(&mut state, if given_up { 0 } else { u64::MAX });
        SIGNAL_TIMERS_ARMED.init(&mut state, if given_up { CHECK } else { u64::MAX });
        for here in &SIGNAL_TIMERS_ARMED_HERE { here.init(&mut state, u64::MAX); }
        state.running = decide(&mut state, 2);
        *guard = Some(state);
    }
    let roles: [fn(); 2] = [waker, if timer { timer_cpu } else if halted { halted_cpu } else if busy { busy_cpu } else { idle_cpu }];
    let handles: Vec<_> = roles.iter().enumerate().map(|(t, &role)| {
        std::thread::spawn(move || {
            ME.with(|m| *m.borrow_mut() = t);
            CLOCK.with(|c| *c.borrow_mut() = 0);
            let outcome = std::panic::catch_unwind(|| {
                drop(wait_turn(lock(), t));
                role();
            });
            match outcome {
                Ok(()) => {}
                Err(p) if p.is::<SwitchedAway>() => {}
                Err(p) if p.is::<Abort>() => return,
                Err(p) => std::panic::resume_unwind(p),
            }
            let mut guard = lock();
            let state = guard.as_mut().unwrap();
            state.status[t] = Status::Finished;
            schedule(state, t);
            SCHED.turn.notify_all();
        })
    }).collect();
    for handle in handles { handle.join().expect("model thread panicked"); }
    let state = lock().take().unwrap();
    let failure = (!state.ran && !state.sgi_pending).then(|| format!(
        "lost wake: the woken thread did not run and no SGI is pending ({}); schedule {:?}",
        if timer { "no CPU's timer is set for the check" }
        else if halted { "it waits in a halt as its CPU's current thread" }
        else if state.busy { "its CPU runs another thread" } else { "its CPU waits in WFI" },
        state.log));
    let mut trail = state.trail;
    trail.truncate(state.position);
    (trail, failure)
}

fn explore(kind: usize, irqs: usize) -> usize {
    WAKE_KIND.store(kind, Ordering::Relaxed);
    let mut trail = Vec::new();
    let mut runs = 0;
    loop {
        let (taken, failure) = run_once(irqs, trail);
        runs += 1;
        if let Some(failure) = failure { panic!("{}", failure); }
        trail = taken;
        loop {
            match trail.pop() {
                None => return runs,
                Some((choice, options)) if choice + 1 < options => { trail.push((choice + 1, options)); break; }
                Some(_) => {}
            }
        }
    }
}

#[test]
fn a_queued_wake_of_an_awake_idle_cpu_is_never_lost() {
    eprintln!("queued, stays idle: {} schedules", explore(QUEUED_WAKE, 0));
}

#[test]
fn a_queued_wake_survives_the_cpu_leaving_idle() {
    eprintln!("queued, leaves idle: {} schedules", explore(QUEUED_WAKE, 1));
}

#[test]
fn a_wake_asked_for_under_a_lock_is_never_lost() {
    eprintln!("queued, a lock held, stays idle: {} schedules", explore(HELD_WAKE, 0));
}

#[test]
fn a_wake_asked_for_under_a_lock_survives_the_cpu_leaving_idle() {
    eprintln!("queued, a lock held, leaves idle: {} schedules", explore(HELD_WAKE, 1));
}

#[test]
fn an_inbox_wake_survives_the_cpu_leaving_idle() {
    eprintln!("inbox, leaves idle: {} schedules", explore(INBOX_WAKE, 1));
}

#[test]
fn a_wake_of_a_thread_that_halts_as_current_is_never_lost() {
    eprintln!("halted as current: {} schedules", explore(HALTED_WAKE, 0));
}

#[test]
fn an_armed_timer_has_its_check_on_a_cpu() {
    eprintln!("timer armed: {} schedules", explore(ARMED_TIMER, 0));
}

#[test]
fn a_published_check_is_on_a_cpu() {
    eprintln!("check published: {} schedules", explore(PUBLISHED_CHECK, 0));
}

#[test]
fn another_wake_survives_the_cpu_leaving_idle() {
    eprintln!("other, leaves idle: {} schedules", explore(OTHER_WAKE, 1));
}
"""

# What the harness calls by a name that fits both architectures.
ARM64 = r"""
static DEFERRED_SGIS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
fn forget_deferred() { DEFERRED_SGIS[WAKER].store(0, Ordering::Relaxed); }
fn deliver(target: usize, elidable: bool) { deliver_resched_sgi(target, elidable); }
fn request_queued(target: usize) { request_resched_queued_arm64(target); }
fn send_deferred() { send_deferred_sgis(WAKER); }
fn leave_idle(cpu: usize) { set_cpu_idle(cpu, false); }
/// A CPU that runs a thread, at its tick. An idle one sets its timer for every check.
fn arm_before_halt(cpu: usize) { arm_own_deadline(cpu); }
/// Sent once no lock is held, as `send_deferred_sgis` sends it.
fn send_reschedule(cpu: usize) { DEFERRED_SGIS[WAKER].fetch_or(1 << cpu, Ordering::Relaxed); }
fn interrupt_alone(_: usize) { unreachable!("x86-64 alone answers two requests with one interrupt"); }

/// `rq::kick_owed`, once the idle CPU has found the lock held.
fn kick_owed(cpu: usize) {
    if !idle_looks_again(cpu) { arch_impl::aarch64::gic::send_sgi(0, cpu as u8); }
}

#[test]
fn an_owed_pass_is_never_lost() {
    eprintln!("owed: {} schedules", explore(OWED_WAKE, 0) + explore(OWED_WAKE, 1));
}
"""

START = "/// Per CPU, set while its idle loop"
END_FN = "pub fn resched_sgi_counts()"
# Functions outside that section the protocol also uses, extracted whole.
EXTRA_FNS = ["fn post_resched_arm64(cpu: usize) {", "pub fn is_cpu_idle(cpu_id: usize) -> bool {",
             "fn set_cpu_idle(cpu_id: usize, idle: bool) {", "fn work_waits_on(target: usize) -> bool {",
             "fn request_resched_queued_arm64(cpu: usize) {", "fn send_deferred_sgis(cpu: usize) {",
             "fn send_elidable_resched_outside_scheduler_lock(target: usize) {"]

HALTED_MUTANT = (
    "the wake of a thread that halts as another CPU's current thread sends nothing",
    "        if held_cpu != current_cpu_id_raw() {",
    "        if false && held_cpu != current_cpu_id_raw() {",
    "a_wake_of_a_thread_that_halts_as_current_is_never_lost")
TIMER_MUTANTS = [
    ("the system call that arms a timer leaves its check to a CPU that has halted",
     "    arm_check();\n}\nfn check_published",
     "}\nfn check_published",
     "an_armed_timer_has_its_check_on_a_cpu"),
    ("a pass leaves the check to the CPU that had claimed it before",
     "        SIGNAL_TIMERS_ARMED.store(u64::MAX, Ordering::Relaxed);\n",
     "",
     "a_published_check_is_on_a_cpu"),
]

MUTANTS = [
    ("the sender reads the idle loop's state without a fence",
     "    if elidable {\n        model_fence(Ordering::SeqCst);\n",
     "    if elidable {\n",
     "a_queued_wake_of_an_awake_idle_cpu_is_never_lost"),
    ("the idle loop checks the gate without a fence after marking itself asleep",
     "        IDLE_AWAKE[cpu].store(false, Ordering::Relaxed);\n        model_fence(Ordering::SeqCst);\n",
     "        IDLE_AWAKE[cpu].store(false, Ordering::Relaxed);\n",
     "a_queued_wake_of_an_awake_idle_cpu_is_never_lost"),
    ("the sender elides to any idle CPU, awake or not",
     "        if awake && idle {",
     "        if (awake || idle) && idle {",
     "a_queued_wake_of_an_awake_idle_cpu_is_never_lost"),
    ("a CPU leaving idle does not check its wake inbox",
     "    if wake_inbox_pending(cpu) {",
     "    if false && wake_inbox_pending(cpu) {",
     "an_inbox_wake_survives_the_cpu_leaving_idle"),
    ("the sender elides a request that is not elidable",
     "    if elidable {\n",
     "    if elidable || target < MAX_CPUS {\n",
     "another_wake_survives_the_cpu_leaving_idle"),
    ("the sender takes a wake that is still in the inbox for taken",
     " || wake_inbox_pending(target)\n",
     "\n",
     "an_inbox_wake_survives_the_cpu_leaving_idle"),
    ("the sender decides while it holds the lock that the thread was queued under",
     "    if me < MAX_CPUS && SCHEDULER_HELD[me].load(Ordering::Relaxed) != 0 {",
     "    if false && me < MAX_CPUS && SCHEDULER_HELD[me].load(Ordering::Relaxed) != 0 {",
     "a_wake_asked_for_under_a_lock_is_never_lost"),
    ("the owed pass is elided without a fence",
     "    model_fence(Ordering::SeqCst);\n    let again",
     "    let again",
     "an_owed_pass_is_never_lost"),
    HALTED_MUTANT,
] + TIMER_MUTANTS


def wake_current():
    """`mark_ready_and_place`'s arm for a thread that is its CPU's current one."""
    source = RQ.read_text()
    start = source.index("    if current_here {", source.index("fn mark_ready_and_place("))
    arm = source[start:source.index("    } else if held.queue()", start)]
    arm = arm.replace("super::", "").replace("    if current_here {\n", "", 1)
    return f"fn wake_current(held_cpu: usize) {{\n{arm}}}\n"


def timer_checks(*functions):
    """`own_deadline` and what sets a CPU's timer by it, with the ends of the timer system
    call and of the timer pass, which ask for the check."""
    source = SCHEDULER.read_text()
    text = ""
    for head in ["const SIGNAL_CHECK_NS:", "const TICK_NS:", "static SIGNAL_TIMERS_NEXT:",
                 "static SIGNAL_TIMERS_ARMED:", "static SIGNAL_TIMERS_ARMED_HERE:"]:
        at = source.index(head)
        text += source[at:source.index(";\n", at) + 2].replace("AtomicU64", "Shared")
    for head in ["fn own_deadline(", "fn arm_own_deadline(", *functions]:
        at = source.index(head)
        text += source[at:source.index("\n}\n", at) + 3]
    timers = TIMERS.read_text()
    at = timers.index("    REGISTRATIONS.fetch_add(", timers.index("pub(super) fn arm<T>("))
    text += "fn timer_armed(next: u64, tick: u64) {\n" + timers[at:timers.index("    changed\n", at)] + "}\n"
    end = timers.index("        arm_check();\n", timers.index("pub(super) fn expire() {"))
    at = timers.rindex("        // Whoever", 0, end)
    text += ("fn check_published(next: u64) {\n    SIGNAL_TIMERS_NEXT.store(next, Ordering::SeqCst);\n"
             + timers[at:end] + "        arm_check();\n}\n")
    return (text.replace("super::", "").replace("rq::", "").replace("crate::arch_impl::x86_64::", "")
            .replace("<crate::arch_impl::current::Timer as crate::arch_impl::TimerOps>::", ""))


def extract(source):
    start = source.index(START)
    end = source.index("\n}\n", source.index(END_FN, start)) + 3
    text = source[start:end]
    for head in EXTRA_FNS:
        at = source.index(head)
        text += "\n" + source[at:source.index("\n}\n", at) + 3]
    return (text.replace('#[cfg(target_arch = "aarch64")]\n', "")
            .replace("core::sync::atomic::fence(", "model_fence(")
            .replace("rq::CPU_QUEUE_LEN[target].load(Ordering::Relaxed) != 0", "PUBLISHED[target].load(Ordering::Relaxed)"))


def idle_loop_order():
    """The idle loop starts awake, polls, marks itself asleep, rechecks masked,
    waits, and marks itself awake again: the order modeled above."""
    source = SWITCH.read_text()
    start = source.index("pub extern \"C\" fn idle_loop_arm64()")
    body = source[start:source.index("\n}\n", start)]
    awake = body.find("idle_mark_awake(")
    poll = body.find("idle_poll_for_work(")
    asleep = body.find("idle_mark_asleep(")
    recheck = body.find("if idle_enter_scheduler_if_needed()")
    wfi = body.find('"wfi"')
    woke = body.find("idle_mark_awake(", wfi)
    return 0 <= awake < poll < asleep < recheck < wfi < woke


def build(text, tmp, name):
    source = Path(tmp) / f"{name}.rs"
    binary = Path(tmp) / name
    source.write_text(text)
    subprocess.run([os.environ.get("RUSTC", "rustc"), "--edition=2021", "--test", "-O", "-Dwarnings",
                    str(source), "-o", str(binary)], check=True)
    return binary


def main():
    failed = False
    if not idle_loop_order():
        print("FAIL: idle_loop_arm64 no longer marks itself awake, polls, marks itself asleep, rechecks masked, waits and wakes, in that order")
        failed = True
    section = extract(SCHEDULER.read_text()) + wake_current() + timer_checks() + ARM64
    with tempfile.TemporaryDirectory(prefix="resched-sgi-") as tmp:
        binary = build(HARNESS + section, tmp, "model")
        if subprocess.run([str(binary), "--test-threads=1", "--nocapture"]).returncode != 0:
            print("FAIL: a reschedule request was lost")
            failed = True
        for index, (label, old, new, test) in enumerate(MUTANTS):
            if section.count(old) != 1:
                raise SystemExit(f"mutant '{label}': its anchor is not unique in the source")
            binary = build(HARNESS + section.replace(old, new), tmp, f"mutant{index}")
            result = subprocess.run([str(binary), "--test-threads=1", "--exact", test],
                                    capture_output=True, text=True)
            caught = result.returncode != 0 and "lost wake" in result.stdout + result.stderr
            print(f"mutant '{label}': {'caught' if caught else 'NOT CAUGHT'} by {test}")
            failed |= not caught
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
