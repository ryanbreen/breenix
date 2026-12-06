#!/usr/bin/env python3
"""Model-check libc's condition-variable protocol for lost wakeups.

The harness compiles the condition-variable section of src/pthread.rs as it
is, against a model of the futex, the mutex and cancellation, and runs it on
host threads under a deterministic scheduler. Every atomic operation, futex
call and mutex operation is a scheduling point. The scheduler explores every
schedule with at most two preemptions, and at each point may also fire a
timed wait's timeout, wake a sleeper spuriously, or cancel a waiter. A run
that ends with a waiter asleep while its predicate holds is a lost wakeup.

Each scenario must pass on the source as it is. Three seeded defects must
each be caught, which shows the scenarios reach the paths they are for.
"""

import os
from pathlib import Path
import subprocess
import sys
import tempfile

LIBC = Path(__file__).resolve().parents[1]
PTHREAD = LIBC / "src/pthread.rs"

HARNESS = r"""
#![allow(dead_code, unused_imports)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering::{self, AcqRel, Acquire, Relaxed, Release, SeqCst};
use std::sync::{Condvar as HostCondvar, Mutex as HostMutex};

const EINTR: i32 = 4;
const EAGAIN: i32 = 11;
const EINVAL: i32 = 22;
const ETIMEDOUT: i32 = 110;
const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const FUTEX_WAIT_BITSET: u64 = 9;
const FUTEX_CLOCK_REALTIME: u64 = 256;
const FUTEX_BITSET_MATCH_ANY: u32 = u32::MAX;

mod nr {
    pub const FUTEX: u64 = 98;
}

// ------------------------------------------------------------ scheduler

#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    Runnable,
    /// Asleep on a futex word; `timed` waits may time out.
    Futex { addr: usize, timed: bool, cancellable: bool },
    /// Waiting for the model mutex, which is handed over on unlock.
    Mutex,
    Finished,
}

#[derive(Clone, Copy, Debug)]
enum Choice {
    Run(usize),
    Timeout(usize),
    Spurious(usize),
    Cancel(usize),
}

struct Thread {
    status: Status,
    /// What the futex wait returns when the thread resumes.
    result: i32,
    cancel_pending: bool,
    /// Woken from a futex wait and not yet resumed.
    woken: bool,
}

struct State {
    running: usize,
    threads: Vec<Thread>,
    queue: VecDeque<(usize, usize)>,
    mutex_owner: Option<usize>,
    mutex_waiters: VecDeque<usize>,
    trail: Vec<(usize, usize)>,
    position: usize,
    preemptions: usize,
    bound: usize,
    spurious_left: usize,
    cancel_left: usize,
    cancellable: Vec<usize>,
    over: bool,
    failure: Option<String>,
    log: Vec<String>,
}

struct Sched {
    state: HostMutex<Option<State>>,
    turn: HostCondvar,
}

static SCHED: Sched = Sched { state: HostMutex::new(None), turn: HostCondvar::new() };

thread_local! {
    static ME: RefCell<usize> = const { RefCell::new(usize::MAX) };
    static CLEANUP: RefCell<Vec<(unsafe extern "C-unwind" fn(*mut u8), *mut u8)>> = const { RefCell::new(Vec::new()) };
}

struct Abort;
struct Cancelled;

fn me() -> usize {
    ME.with(|m| *m.borrow())
}

/// The scheduler's state. A model thread that fails an assertion poisons the
/// lock; the run is then ended through `over`, so the poison is ignored.
fn lock() -> std::sync::MutexGuard<'static, Option<State>> {
    SCHED.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Pick the next decision: replay the trail, then take the first option.
/// A point with one option is not a decision.
fn decide(state: &mut State, options: usize) -> usize {
    if options == 1 {
        return 0;
    }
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

/// Choose who runs next after `current` reaches a scheduling point, applying
/// any events chosen first. Ends the run when nothing can run.
fn schedule(state: &mut State, current: usize) {
    loop {
        let current_runnable = state.threads[current].status == Status::Runnable;
        let mut options = Vec::new();
        if current_runnable {
            options.push(Choice::Run(current));
        }
        for (t, thread) in state.threads.iter().enumerate() {
            if t != current && thread.status == Status::Runnable
                && (!current_runnable || state.preemptions < state.bound)
            {
                options.push(Choice::Run(t));
            }
        }
        for (t, thread) in state.threads.iter().enumerate() {
            if let Status::Futex { timed: true, .. } = thread.status {
                options.push(Choice::Timeout(t));
            }
            if state.spurious_left > 0 && matches!(thread.status, Status::Futex { .. }) {
                options.push(Choice::Spurious(t));
            }
            let cancellable_now = matches!(thread.status, Status::Futex { cancellable: true, .. })
                || (thread.woken && thread.status == Status::Runnable);
            if state.cancel_left > 0 && state.cancellable.contains(&t) && cancellable_now
                && !thread.cancel_pending
            {
                options.push(Choice::Cancel(t));
            }
        }
        if options.is_empty() {
            state.over = true;
            return;
        }
        let choice = options[decide(state, options.len())];
        state.log.push(format!("{:?}", choice));
        match choice {
            Choice::Run(t) => {
                if t != current && current_runnable {
                    state.preemptions += 1;
                }
                state.running = t;
                return;
            }
            Choice::Timeout(t) => resume(state, t, ETIMEDOUT),
            Choice::Spurious(t) => {
                state.spurious_left -= 1;
                resume(state, t, EINTR);
            }
            Choice::Cancel(t) => {
                state.cancel_left -= 1;
                state.threads[t].cancel_pending = true;
                if matches!(state.threads[t].status, Status::Futex { .. }) {
                    resume(state, t, EINTR);
                } else {
                    // Woken, but the cancel signal interrupts the return:
                    // the wait reports EINTR and the wake it took is gone.
                    state.threads[t].result = EINTR;
                }
            }
        }
    }
}

fn resume(state: &mut State, t: usize, result: i32) {
    state.queue.retain(|&(_, waiter)| waiter != t);
    state.threads[t].status = Status::Runnable;
    state.threads[t].result = result;
    state.threads[t].woken = true;
}

/// Block until this thread may run, or unwind when the run is over.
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
        if state.running == t {
            return guard;
        }
        guard = SCHED.turn.wait(guard).unwrap();
    }
}

/// A scheduling point before one shared-memory operation.
fn step() {
    let t = me();
    let mut guard = lock();
    schedule(guard.as_mut().unwrap(), t);
    drop(wait_turn(guard, t));
}

// ------------------------------------------------------------ the model

pub struct AtomicU32(std::sync::atomic::AtomicU32);

impl AtomicU32 {
    pub const fn new(v: u32) -> Self {
        Self(std::sync::atomic::AtomicU32::new(v))
    }
    pub fn load(&self, o: Ordering) -> u32 {
        step();
        self.0.load(o)
    }
    pub fn store(&self, v: u32, o: Ordering) {
        step();
        self.0.store(v, o)
    }
    pub fn fetch_add(&self, v: u32, o: Ordering) -> u32 {
        step();
        self.0.fetch_add(v, o)
    }
    pub fn fetch_sub(&self, v: u32, o: Ordering) -> u32 {
        step();
        self.0.fetch_sub(v, o)
    }
    pub fn fetch_or(&self, v: u32, o: Ordering) -> u32 {
        step();
        self.0.fetch_or(v, o)
    }
}

/// The kernel futex: compare and queue as one step, wake oldest first.
unsafe fn futex_op(addr: usize, op: u64, value: u32, timed: bool, cancellable: bool) -> i32 {
    let t = me();
    let mut guard = lock();
    schedule(guard.as_mut().unwrap(), t);
    guard = wait_turn(guard, t);
    let state = guard.as_mut().unwrap();
    if op & 127 == FUTEX_WAKE {
        let mut woken = 0;
        while woken < value {
            let Some(index) = state.queue.iter().position(|&(a, _)| a == addr) else { break };
            let (_, waiter) = state.queue.remove(index).unwrap();
            resume(state, waiter, 0);
            woken += 1;
        }
        return woken as i32;
    }
    let word = (*(addr as *const AtomicU32)).0.load(SeqCst);
    if word != value {
        return -EAGAIN;
    }
    state.queue.push_back((addr, t));
    state.threads[t].status = Status::Futex { addr, timed, cancellable };
    state.threads[t].woken = false;
    schedule(state, t);
    guard = wait_turn(guard, t);
    let state = guard.as_mut().unwrap();
    state.threads[t].woken = false;
    let result = state.threads[t].result;
    if result == 0 { 0 } else { -result }
}

unsafe fn futex(p: *const AtomicU32, op: u64, v: u32, timeout: *const i64) -> i32 {
    futex_op(p as usize, op, v, !timeout.is_null(), false)
}
unsafe fn wake(p: &AtomicU32, n: u32) {
    futex(p, FUTEX_WAKE, n, null());
}
unsafe fn wait(p: &AtomicU32, v: u32) {
    futex(p, FUTEX_WAIT, v, null());
}

unsafe fn cancel_syscall(number: u64, a: [u64; 6]) -> i64 {
    assert_eq!(number, nr::FUTEX);
    let r = futex_op(a[0] as usize, a[1], a[2] as u32, a[3] != 0, true);
    let pending = {
        let guard = lock();
        guard.as_ref().unwrap().threads[me()].cancel_pending
    };
    if pending && r == -EINTR {
        // Act on the request: run the cleanup handlers, then exit.
        while let Some((routine, arg)) = CLEANUP.with(|c| c.borrow_mut().pop()) {
            routine(arg);
        }
        std::panic::resume_unwind(Box::new(Cancelled));
    }
    r as i64
}

mod cancel {
    pub struct Cleanup;
    impl Cleanup {
        pub fn new() -> Self { Cleanup }
    }
    pub unsafe fn __breenix_cleanup_push(_: *mut Cleanup, routine: unsafe extern "C-unwind" fn(*mut u8), arg: *mut u8) {
        super::CLEANUP.with(|c| c.borrow_mut().push((routine, arg)));
    }
    pub unsafe fn __breenix_cleanup_pop(_: *mut Cleanup, execute: i32) {
        let (routine, arg) = super::CLEANUP.with(|c| c.borrow_mut().pop()).unwrap();
        if execute != 0 { routine(arg); }
    }
    pub fn pthread_testcancel() {}
}

fn valid_time(_: &[i64; 2]) -> bool { true }

unsafe extern "C-unwind" fn pthread_mutex_lock(_: *mut u8) -> i32 {
    let t = me();
    let mut guard = lock();
    schedule(guard.as_mut().unwrap(), t);
    guard = wait_turn(guard, t);
    let state = guard.as_mut().unwrap();
    if state.mutex_owner.is_none() {
        state.mutex_owner = Some(t);
        return 0;
    }
    state.mutex_waiters.push_back(t);
    state.threads[t].status = Status::Mutex;
    schedule(state, t);
    guard = wait_turn(guard, t);
    assert_eq!(guard.as_ref().unwrap().mutex_owner, Some(t));
    0
}

unsafe extern "C-unwind" fn pthread_mutex_unlock(_: *mut u8) -> i32 {
    let t = me();
    let mut guard = lock();
    schedule(guard.as_mut().unwrap(), t);
    guard = wait_turn(guard, t);
    let state = guard.as_mut().unwrap();
    assert_eq!(state.mutex_owner, Some(t));
    state.mutex_owner = state.mutex_waiters.pop_front();
    if let Some(next) = state.mutex_owner {
        state.threads[next].status = Status::Runnable;
    }
    0
}

// ------------------------------------------------------------ explorer

/// The application's shared state, read and written only under the mutex.
static TOKENS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

struct Storage {
    cond: [u8; 64],
    mutex: [u8; 64],
}
static mut STORAGE: Storage = Storage { cond: [0; 64], mutex: [0; 64] };

fn cond() -> *mut u8 { unsafe { std::ptr::addr_of_mut!(STORAGE.cond).cast() } }
fn mutex() -> *mut u8 { unsafe { std::ptr::addr_of_mut!(STORAGE.mutex).cast() } }

#[derive(Clone, Copy)]
enum Role {
    /// Takes one token, waiting while there is none.
    Waiter,
    /// Takes one token; gives up when its timed wait times out.
    TimedWaiter,
    /// Posts one token and signals after unlocking.
    Signal,
    /// Posts one token and signals before unlocking.
    SignalLocked,
    /// Posts one token for every waiter and broadcasts.
    Broadcast(u32),
}

fn run_role(role: Role) {
    unsafe {
        let (c, m) = (cond(), mutex());
        match role {
            Role::Waiter | Role::TimedWaiter => {
                pthread_mutex_lock(m);
                let deadline = [1i64, 0i64];
                loop {
                    if TOKENS.load(SeqCst) > 0 {
                        TOKENS.fetch_sub(1, SeqCst);
                        break;
                    }
                    let r = if matches!(role, Role::TimedWaiter) {
                        pthread_cond_timedwait(c, m, deadline.as_ptr())
                    } else {
                        pthread_cond_wait(c, m)
                    };
                    if r == ETIMEDOUT {
                        if TOKENS.load(SeqCst) > 0 {
                            TOKENS.fetch_sub(1, SeqCst);
                        }
                        break;
                    }
                }
                pthread_mutex_unlock(m);
            }
            Role::Signal | Role::SignalLocked => {
                pthread_mutex_lock(m);
                TOKENS.fetch_add(1, SeqCst);
                if matches!(role, Role::SignalLocked) {
                    pthread_cond_signal(c);
                    pthread_mutex_unlock(m);
                } else {
                    pthread_mutex_unlock(m);
                    pthread_cond_signal(c);
                }
            }
            Role::Broadcast(n) => {
                pthread_mutex_lock(m);
                TOKENS.fetch_add(n, SeqCst);
                pthread_mutex_unlock(m);
                pthread_cond_broadcast(c);
            }
        }
    }
}

struct Scenario {
    roles: Vec<Role>,
    spurious: usize,
    cancellable: Vec<usize>,
}

/// One run along `trail`. Returns the trail it took and any failure.
fn run_once(scenario: &Scenario, trail: Vec<(usize, usize)>) -> (Vec<(usize, usize)>, Option<String>) {
    TOKENS.store(0, SeqCst);
    unsafe {
        assert_eq!(pthread_cond_init(cond(), null()), 0);
    }
    let count = scenario.roles.len();
    {
        let mut guard = lock();
        let mut state = State {
            running: usize::MAX,
            threads: (0..count).map(|_| Thread {
                status: Status::Runnable, result: 0, cancel_pending: false, woken: false,
            }).collect(),
            queue: VecDeque::new(),
            mutex_owner: None,
            mutex_waiters: VecDeque::new(),
            trail,
            position: 0,
            preemptions: 0,
            bound: 2,
            spurious_left: scenario.spurious,
            cancel_left: if scenario.cancellable.is_empty() { 0 } else { 1 },
            cancellable: scenario.cancellable.clone(),
            over: false,
            failure: None,
            log: Vec::new(),
        };
        // The first thread to run is a free choice.
        let first = decide(&mut state, count);
        state.running = first;
        *guard = Some(state);
    }
    let handles: Vec<_> = scenario.roles.iter().enumerate().map(|(t, &role)| {
        std::thread::spawn(move || {
            ME.with(|m| *m.borrow_mut() = t);
            CLEANUP.with(|c| c.borrow_mut().clear());
            let outcome = std::panic::catch_unwind(|| {
                drop(wait_turn(lock(), t));
                run_role(role);
            });
            match outcome {
                Ok(()) => {}
                Err(payload) if payload.is::<Abort>() => return,
                Err(payload) if payload.is::<Cancelled>() => {
                    // The application's own cleanup handler releases the
                    // mutex the cancelled wait reacquired.
                    if std::panic::catch_unwind(|| unsafe { pthread_mutex_unlock(mutex()); }).is_err() {
                        return;
                    }
                }
                Err(payload) => {
                    let message = payload.downcast_ref::<String>().cloned()
                        .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_else(|| "model thread panicked".into());
                    let mut guard = lock();
                    let state = guard.as_mut().unwrap();
                    state.failure.get_or_insert(format!("thread {}: {}", t, message));
                    state.over = true;
                    SCHED.turn.notify_all();
                    return;
                }
            }
            let mut guard = lock();
            let state = guard.as_mut().unwrap();
            state.threads[t].status = Status::Finished;
            schedule(state, t);
            SCHED.turn.notify_all();
        })
    }).collect();
    for handle in handles {
        handle.join().expect("model thread panicked");
    }
    let mut guard = lock();
    let state = guard.take().unwrap();
    let mut failure = state.failure;
    let stuck: Vec<usize> = (0..count)
        .filter(|&t| state.threads[t].status != Status::Finished)
        .collect();
    let tokens = TOKENS.load(SeqCst);
    if failure.is_none() && !stuck.is_empty() && tokens > 0 {
        failure = Some(format!(
            "lost wakeup: threads {:?} asleep with {} token(s) posted; schedule {:?}",
            stuck, tokens, state.log
        ));
    }
    let mut trail = state.trail;
    trail.truncate(state.position);
    (trail, failure)
}

/// Explore every schedule within the preemption bound.
fn explore(scenario: Scenario) -> usize {
    let mut trail = Vec::new();
    let mut runs = 0;
    loop {
        let (taken, failure) = run_once(&scenario, trail);
        runs += 1;
        if let Some(failure) = failure {
            panic!("{}", failure);
        }
        trail = taken;
        loop {
            match trail.pop() {
                None => return runs,
                Some((choice, options)) if choice + 1 < options => {
                    trail.push((choice + 1, options));
                    break;
                }
                Some(_) => {}
            }
        }
    }
}

#[test]
fn signal_after_unlock_reaches_the_waiter() {
    let runs = explore(Scenario { roles: vec![Role::Waiter, Role::Signal], spurious: 1, cancellable: vec![] });
    eprintln!("signal_after_unlock: {} schedules", runs);
}

#[test]
fn two_signals_reach_two_waiters() {
    let runs = explore(Scenario {
        roles: vec![Role::Waiter, Role::Waiter, Role::Signal, Role::SignalLocked],
        spurious: 0,
        cancellable: vec![],
    });
    eprintln!("two_signals: {} schedules", runs);
}

#[test]
fn a_timeout_does_not_strand_the_other_waiter() {
    let runs = explore(Scenario {
        roles: vec![Role::TimedWaiter, Role::Waiter, Role::Signal],
        spurious: 0,
        cancellable: vec![],
    });
    eprintln!("timed: {} schedules", runs);
}

#[test]
fn broadcast_reaches_every_waiter() {
    let runs = explore(Scenario {
        roles: vec![Role::Waiter, Role::Waiter, Role::Broadcast(2)],
        spurious: 1,
        cancellable: vec![],
    });
    eprintln!("broadcast: {} schedules", runs);
}

#[test]
fn a_cancelled_waiter_passes_its_wake_on() {
    let runs = explore(Scenario {
        roles: vec![Role::Waiter, Role::Waiter, Role::Signal],
        spurious: 0,
        cancellable: vec![0],
    });
    eprintln!("cancel: {} schedules", runs);
}
"""

START = "/// Set in a waiter count while destroy waits for it to drain"
END = '#[no_mangle]\npub unsafe extern "C" fn pthread_condattr_init'

# Seeded defects, each a replacement in the extracted source, and the test
# that must catch it.
MUTANTS = [
    ("count the waiter after releasing the mutex",
     ["    c.waiting.fetch_add(1, SeqCst);\n    let seq = c.sequence.load(SeqCst);\n",
      "    let seq = c.sequence.load(SeqCst);\n"],
     ["    let r = pthread_mutex_unlock(m);\n",
      "    let r = pthread_mutex_unlock(m);\n    c.waiting.fetch_add(1, SeqCst);\n"],
     "signal_after_unlock_reaches_the_waiter"),
    ("a cancelled waiter keeps the wake it took",
     ["    if cond.sequence.load(Acquire) != state.seq && cond_has_waiters(cond, 1) {\n",
      "    if false {\n"],
     None,
     "a_cancelled_waiter_passes_its_wake_on"),
    ("signal skips the wake for a single waiter",
     ["    if cond_has_waiters(c, 0) {\n", "    if cond_has_waiters(c, 1) {\n"],
     None,
     "signal_after_unlock_reaches_the_waiter"),
]


def build(source_text, tmp, name):
    source = Path(tmp) / f"{name}.rs"
    binary = Path(tmp) / name
    source.write_text(source_text)
    subprocess.run(
        [os.environ.get("RUSTC", "rustc"), "--edition=2021", "--test", "-O", "-Dwarnings",
         str(source), "-o", str(binary)],
        cwd=LIBC, check=True,
    )
    return binary


def main():
    pthread = PTHREAD.read_text()
    start = pthread.index(START)
    end = pthread.index(END, start)
    # Exported names would replace the host libc's own condition variables,
    # which the harness's scheduler uses. A modeled cancellation unwinds
    # through the C entry points, as the real one leaves them by exiting.
    section = (pthread[start:end].replace("#[no_mangle]\n", "")
               .replace('extern "C" fn', 'extern "C-unwind" fn'))
    failed = False
    with tempfile.TemporaryDirectory(prefix="libc-cond-") as tmp:
        binary = build(HARNESS + section, tmp, "cond")
        if subprocess.run([str(binary), "--test-threads=1", "--nocapture"]).returncode != 0:
            print("FAIL: the condition-variable protocol lost a wakeup")
            failed = True
        for index, (label, first, second, test) in enumerate(MUTANTS):
            mutated = section
            for old, new in filter(None, (first, second)):
                if mutated.count(old) != 1:
                    raise SystemExit(f"mutant '{label}': its anchor is not unique in the source")
                mutated = mutated.replace(old, new)
            binary = build(HARNESS + mutated, tmp, f"mutant{index}")
            result = subprocess.run([str(binary), "--test-threads=1", "--exact", test],
                                    capture_output=True, text=True)
            # Caught only as a lost wakeup, not by some other failure.
            caught = result.returncode != 0 and "lost wakeup" in result.stdout + result.stderr
            print(f"mutant '{label}': {'caught' if caught else 'NOT CAUGHT'} by {test}")
            failed |= not caught
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
