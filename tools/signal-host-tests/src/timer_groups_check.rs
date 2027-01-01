//! The scheduler's pass over the processes whose timers are armed
//! (`scheduler/timer_groups.rs`), with a model of the thread index that counts
//! what a pass reads of it: a pass runs with interrupts masked, and programs
//! decide how many processes arm a timer and how many threads there are.
use crate::signal::constants::{sig_mask, SIGALRM, SIGUSR1, SIGUSR2};
use crate::signal::types::{IntervalTimer, Itimerval, Timeval};
use crate::signal::{IntervalTimers, ThreadSignals};
use crate::stubs::time::NOW_NS;
use crate::stubs::timers::TIMERS_READ;
use crate::task::thread::CpuAccount;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

#[path = "../../../kernel/src/task/scheduler/timer_groups.rs"]
mod timer_groups;

static SIGNAL_PASS_REQUESTED: AtomicBool = AtomicBool::new(false);
static SIGNAL_TIMERS_NEXT: AtomicU64 = AtomicU64::new(u64::MAX);
static SIGNAL_TIMERS_ARMED: AtomicU64 = AtomicU64::new(u64::MAX);
const MAX_CPUS: usize = 1;
const TICK_NS: u64 = crate::time::timer::MS_PER_TICK * 1_000_000;
fn current_cpu_id_raw() -> usize {
    0
}
/// The CPU's timer is set for the check that is asked for now, if it is near.
fn arm_own_deadline(_: usize) {
    TIMER_SET.set(SIGNAL_TIMERS_NEXT.load(Ordering::SeqCst));
}

/// The group of the thread and its signal state.
type Thread = (usize, &'static ThreadSignals);

/// The host's heap, which has no memory left for a thread that says so.
struct Heap;

#[global_allocator]
static HEAP: Heap = Heap;

// SAFETY: the system's allocator, or null, which reports that there is no memory.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if NO_MEMORY.get() {
            return std::ptr::null_mut();
        }
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        System.dealloc(at, layout)
    }
}

thread_local! {
    pub static NO_MEMORY: Cell<bool> = const { Cell::new(false) };
    static THREADS: RefCell<BTreeMap<u64, Thread>> = const { RefCell::new(BTreeMap::new()) };
    static READ: Cell<usize> = const { Cell::new(0) };
    static TIMER_SET: Cell<u64> = const { Cell::new(u64::MAX) };
    static WOKEN: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

mod rq {
    use super::*;

    pub struct Pin;

    impl Pin {
        pub fn new() -> Self {
            Self
        }

        pub fn member(&self, group: usize, tid: u64) -> Option<&ThreadSignals> {
            READ.set(READ.get() + 1);
            THREADS.with_borrow(|threads| threads.get(&tid).filter(|thread| thread.0 == group).map(|thread| thread.1))
        }
    }

    pub fn each_of_group<'a>(_: &'a Pin, group: usize, mut f: impl FnMut(u64, &'a ThreadSignals)) -> usize {
        THREADS.with_borrow(|threads| {
            READ.set(READ.get() + threads.len());
            threads.iter().filter(|(_, thread)| thread.0 == group).for_each(|(&tid, thread)| f(tid, thread.1));
            threads.len()
        })
    }

    pub fn unpinned() -> bool {
        true
    }

    pub fn charge_running() {}

    pub enum Notice {
        Signal,
        ChildExit,
    }

    pub fn notify_or_hold(tid: u64, _: &[Notice]) -> bool {
        WOKEN.with_borrow_mut(|woken| woken.push(tid));
        true
    }
}

/// One test at a time has the table, with an index of its own.
fn table() -> MutexGuard<'static, ()> {
    static TABLE: Mutex<()> = Mutex::new(());
    let table = TABLE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    NOW_NS.set(1_000_000_000);
    table
}

fn thread(timers: &Arc<IntervalTimers>, tid: u64, blocked: u64) -> &'static ThreadSignals {
    let signals: &ThreadSignals = Box::leak(Box::new(ThreadSignals::with_mask(blocked)));
    THREADS.with_borrow_mut(|threads| threads.insert(tid, (Arc::as_ptr(timers) as usize, signals)));
    signals
}

fn set(timer: &IntervalTimer, micros: u64) {
    let value = Itimerval { it_interval: Timeval::zero(), it_value: Timeval::from_micros(micros) };
    timer.set_value(&value, crate::signal::monotonic_micros());
}

fn arm(timers: &Arc<IntervalTimers>, micros: u64) {
    assert!(timer_groups::arm(timers, &Arc::new(CpuAccount), || set(&timers.real, micros)).is_some());
}

/// Run passes until the table lets go of the processes, which have no timer
/// armed or no thread left.
fn release<'a>(processes: impl Iterator<Item = &'a Arc<IntervalTimers>> + Clone) {
    while processes.clone().any(|timers| Arc::strong_count(timers) != 1) {
        timer_groups::expire();
    }
}

/// Run a pass whenever one is due until none is left to run, and return the
/// most that one of them read of the index and of tables of POSIX timers.
fn run() -> usize {
    let mut most = 0;
    while SIGNAL_TIMERS_NEXT.load(Ordering::SeqCst) != u64::MAX {
        NOW_NS.set(NOW_NS.get().max(SIGNAL_TIMERS_NEXT.load(Ordering::SeqCst)) + 1);
        READ.set(0);
        TIMERS_READ.set(0);
        timer_groups::expire();
        most = most.max(READ.get() + TIMERS_READ.get());
    }
    most
}

fn woken() -> Vec<u64> {
    let mut woken = WOKEN.take();
    woken.sort_unstable();
    woken
}

#[test]
fn a_pass_over_many_armed_processes_is_bounded_and_reaches_them_all() {
    const PROCESSES: u64 = 3_000;
    let _table = table();
    let processes: Vec<_> = (1..=PROCESSES).map(|tid| {
        let timers = Arc::new(IntervalTimers::default());
        // Half of them know no thread of theirs, so each takes a search.
        timers.member.store(tid * (tid % 2), Ordering::Relaxed);
        let signals = thread(&timers, tid, 0);
        arm(&timers, 50_000);
        (timers, signals)
    }).collect();
    let most = run();
    assert!(most <= 40_000, "one pass read {most} entries of the index");
    assert_eq!(woken(), (1..=PROCESSES).collect::<Vec<_>>());
    for (timers, signals) in &processes {
        assert_eq!(signals.timer_pending.load(Ordering::Relaxed), sig_mask(SIGALRM));
        assert!(!timers.is_active());
    }
    release(processes.iter().map(|(timers, _)| timers));
}

#[test]
fn timers_that_are_not_armed_count_as_work_too() {
    const PROCESSES: u64 = 300;
    let _table = table();
    let processes: Vec<_> = (1..=PROCESSES).map(|tid| {
        let timers = Arc::new(IntervalTimers::default());
        timers.member.store(tid, Ordering::Relaxed);
        timers.posix.idle.store(1_000, Ordering::Relaxed);
        timers.posix.due.lock().push((None, SIGUSR1));
        thread(&timers, tid, 0);
        arm(&timers, 50_000);
        timers
    }).collect();
    let most = run();
    assert!(most <= 40_000, "one pass read {most} entries");
    let mut woken = woken();
    woken.dedup();
    assert_eq!(woken, (1..=PROCESSES).collect::<Vec<_>>());
    release(processes.iter());
}

/// A timer that is armed or expires has the CPU's timer set for its group's next
/// expiry, with no tick in between, also when a pass is asked for at the next tick.
#[test]
fn the_next_check_is_known_when_a_timer_is_armed() {
    let _table = table();
    let now = NOW_NS.get();
    let processes = [(); 3].map(|()| Arc::new(IntervalTimers::default()));
    for (tid, timers) in (1..).zip(&processes) {
        thread(timers, tid, 0);
    }
    arm(&processes[0], 1_000_000);
    assert_eq!(TIMER_SET.take(), now + 1_000_000_000);
    arm(&processes[1], 2_000_000);
    assert_eq!(TIMER_SET.take(), now + 1_000_000_000);
    timer_groups::request_check();
    arm(&processes[1], 2_000_000);
    assert_eq!(TIMER_SET.take(), 0, "the next tick comes first");
    arm(&processes[2], 300);
    assert_eq!(TIMER_SET.take(), now + 300_000);
    NOW_NS.set(now + 300_000);
    timer_groups::expire();
    assert_eq!(woken(), [3]);
    assert_eq!(TIMER_SET.take(), now + 1_000_000_000);
    run();
    release(processes.iter());
    woken();
}

#[test]
fn a_timer_without_memory_to_list_it_leaves_the_others_of_its_process_armed() {
    let _table = table();
    let account = Arc::new(CpuAccount);
    let try_arm = |timers: &Arc<IntervalTimers>| {
        NO_MEMORY.set(true);
        let armed = timer_groups::arm(timers, &account, || set(&timers.real, 1_000_000));
        NO_MEMORY.set(false);
        armed.is_some()
    };
    let mut listed = Vec::new();
    let refused = loop {
        let timers = Arc::new(IntervalTimers::default());
        // Another thread of the process is between arming this and its slot.
        set(&timers.prof, 1_000_000);
        if !try_arm(&timers) {
            break timers;
        }
        listed.push(timers);
    };
    assert!(refused.prof.is_active() && !refused.real.is_active());
    // A process that has a slot needs no memory.
    assert!(listed.iter().all(try_arm));
    release(listed.iter());
}

#[test]
fn a_pass_between_the_slot_and_the_arming_keeps_the_slot() {
    let _table = table();
    let timers = Arc::new(IntervalTimers::default());
    thread(&timers, 1, 0);
    let armed = timer_groups::arm(&timers, &Arc::new(CpuAccount), || {
        timer_groups::expire();
        set(&timers.real, 1_000);
    });
    assert!(armed.is_some());
    run();
    assert_eq!(woken(), [1]);
}

#[test]
fn a_timer_signal_goes_to_a_thread_that_accepts_it() {
    let _table = table();
    let timers = Arc::new(IntervalTimers::default());
    timers.member.store(1, Ordering::Relaxed);
    let main = thread(&timers, 1, sig_mask(SIGALRM) | sig_mask(SIGUSR1));
    let worker = thread(&timers, 2, sig_mask(SIGALRM));
    let other = Arc::new(IntervalTimers::default());
    thread(&other, 3, 0);

    // Blocked everywhere: it waits with the first thread, which sleeps on.
    arm(&timers, 1_000);
    run();
    assert_eq!((main.timer_pending.swap(0, Ordering::Relaxed), woken()), (sig_mask(SIGALRM), vec![]));

    worker.blocked.store(0, Ordering::Relaxed);
    arm(&timers, 1_000);
    run();
    assert_eq!((worker.timer_pending.swap(0, Ordering::Relaxed), woken()), (sig_mask(SIGALRM), vec![2]));

    // One that waits to be told of the signal is, whichever thread is to have it.
    for (blocked, has, wakes) in [(0, worker, vec![1, 2]), (sig_mask(SIGALRM), main, vec![1])] {
        worker.blocked.store(blocked, Ordering::Relaxed);
        main.wait_to_be_told(sig_mask(SIGALRM));
        arm(&timers, 1_000);
        run();
        main.wait_to_be_told(0);
        let mut woken = woken();
        woken.dedup();
        assert_eq!((has.timer_pending.swap(0, Ordering::Relaxed), woken), (sig_mask(SIGALRM), wakes));
    }
    worker.blocked.store(0, Ordering::Relaxed);

    // SIGEV_THREAD_ID names a thread of the process, and of no other.
    timers.posix.due.lock().extend([(None, SIGUSR1), (Some(1), SIGUSR2), (Some(3), SIGUSR2)]);
    arm(&timers, 1_000);
    run();
    assert_eq!(main.posix_pending.load(Ordering::Relaxed), sig_mask(SIGUSR2));
    assert_eq!(worker.posix_pending.load(Ordering::Relaxed), sig_mask(SIGUSR1));
    assert_eq!(woken(), [1, 2, 2]);

    // The thread it knew has ended.
    THREADS.with_borrow_mut(|threads| threads.remove(&1));
    arm(&timers, 1_000);
    run();
    assert_eq!((woken(), timers.member.load(Ordering::Relaxed)), (vec![2], 2));

    // No thread is left: the timers stop.
    THREADS.with_borrow_mut(|threads| threads.remove(&2));
    arm(&timers, 1_000_000);
    run();
    assert!(!timers.is_active());
}
