//! The scheduler's pass over the processes whose timers are armed
//! (`scheduler/timer_groups.rs`), with a model of the thread index that counts
//! what a pass reads of it: a pass runs with interrupts masked, and programs
//! decide how many processes arm a timer and how many threads there are.
use crate::signal::constants::{sig_mask, SIGALRM, SIGUSR1, SIGUSR2};
use crate::signal::types::{Itimerval, Timeval};
use crate::signal::{IntervalTimers, ThreadSignals};
use crate::stubs::time::NOW_NS;
use crate::task::thread::CpuAccount;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

#[path = "../../../kernel/src/task/scheduler/timer_groups.rs"]
mod timer_groups;

static SIGNAL_PASS_REQUESTED: AtomicBool = AtomicBool::new(false);
static SIGNAL_TIMERS_NEXT: AtomicU64 = AtomicU64::new(u64::MAX);

/// The group of the thread and its signal state.
type Thread = (usize, &'static ThreadSignals);

thread_local! {
    static THREADS: RefCell<BTreeMap<u64, Thread>> = const { RefCell::new(BTreeMap::new()) };
    static READ: Cell<usize> = const { Cell::new(0) };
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

fn arm(timers: &Arc<IntervalTimers>, micros: u64) {
    let value = Itimerval { it_interval: Timeval::zero(), it_value: Timeval::from_micros(micros) };
    timers.real.set_value(&value, crate::signal::monotonic_micros());
    assert!(timer_groups::register(timers, &Arc::new(CpuAccount)));
}

/// Run a pass whenever one is due until none is left to run, and return the
/// most that one of them read of the index.
fn run() -> usize {
    let mut most = 0;
    while SIGNAL_TIMERS_NEXT.load(Ordering::SeqCst) != u64::MAX {
        NOW_NS.set(NOW_NS.get().max(SIGNAL_TIMERS_NEXT.load(Ordering::SeqCst)) + 1);
        READ.set(0);
        timer_groups::expire();
        most = most.max(READ.get());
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
    // The table lets go of them.
    while processes.iter().any(|(timers, _)| Arc::strong_count(timers) != 1) {
        timer_groups::expire();
    }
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
