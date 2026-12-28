//! A thread that rests on a `Nudge` misses no raise, wherever between its look
//! and its sleep the raise falls, and rests until its deadline without one.

#[path = "../kernel/src/task/nudge.rs"]
mod nudge;

/// One thread on a clock that moves only while it sleeps.
mod scheduler {
    use super::thread::ThreadState;
    use std::cell::{Cell, RefCell};

    pub struct Scheduler;

    type Event = Box<dyn FnOnce()>;
    thread_local! {
        pub static CLOCK: Cell<u64> = const { Cell::new(0) };
        /// What the thread is blocked on, and until when.
        static BLOCKED: Cell<Option<(ThreadState, Option<u64>)>> = const { Cell::new(None) };
        /// What other CPUs do, by how many times the thread has come past a point where they can.
        pub static EVENTS: RefCell<Vec<(usize, Event)>> = const { RefCell::new(Vec::new()) };
        pub static POINT: Cell<usize> = const { Cell::new(0) };
    }

    fn point() {
        let at = POINT.replace(POINT.get() + 1);
        let due = EVENTS.with_borrow_mut(|events| {
            events.iter().position(|(when, _)| *when == at).map(|index| events.remove(index).1)
        });
        if let Some(event) = due { event(); }
    }

    impl Scheduler {
        pub fn block_current_for_timer(&mut self, until: u64) {
            BLOCKED.set(Some((ThreadState::BlockedOnTimer, Some(until))));
        }
        pub fn block_current_for_io_with_timeout(&mut self, until: Option<u64>) {
            point();
            BLOCKED.set(Some((ThreadState::BlockedOnIO, until)));
            point();
        }
        pub fn unblock(&mut self, _: u64) { BLOCKED.set(None); }
    }

    pub fn with_current<R>(run: impl FnOnce(&mut Scheduler) -> R) -> Option<R> { Some(run(&mut Scheduler)) }
    pub fn with_scheduler<R>(run: impl FnOnce(&mut Scheduler) -> R) -> Option<R> { with_current(run) }
    pub fn current_thread_id() -> Option<u64> { Some(7) }
    pub fn thread_state(_: u64) -> Option<ThreadState> {
        BLOCKED.get().map_or(Some(ThreadState::Running), |(state, _)| Some(state))
    }
    /// It wakes who waits for I/O, and leaves who waits for the time alone.
    pub fn isr_unblock_for_io(_: u64) {
        if thread_state(7) == Some(ThreadState::BlockedOnIO) { BLOCKED.set(None); }
    }
    #[allow(dead_code)] // The ARM64 half of `give_up_cpu`.
    pub fn take_resched_wanted() -> bool { false }
    #[allow(dead_code)]
    pub fn schedule() { sleep(); }
    #[allow(dead_code)] // The x86-64 half.
    pub fn yield_current() {}
    pub fn sleep() {
        point();
        if let Some((_, until)) = BLOCKED.get() {
            CLOCK.set(CLOCK.get().max(until.expect("asleep with nothing to wake it")));
            BLOCKED.set(None);
        }
    }
}
mod thread {
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum ThreadState { Running, BlockedOnTimer, BlockedOnIO }
}
mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) { (0, crate::scheduler::CLOCK.get()) }
}
#[allow(dead_code)]
fn arch_halt_while_blocked() { scheduler::sleep(); }

use nudge::Nudge;
use scheduler::{CLOCK, EVENTS, POINT};

#[test]
fn no_raise_is_lost_wherever_it_falls() {
    static NUDGE: Nudge = Nudge::new();
    // The points of a rest until 20 at least: its sleep for the time, then before it is
    // blocked for good, right after, and asleep.
    for at in 0..4 {
        let sleeper = NUDGE.sleeper().unwrap();
        sleeper.lower();
        (CLOCK.set(0), POINT.set(0));
        EVENTS.set(vec![(at, Box::new(|| NUDGE.raise()))]);
        sleeper.rest(20, None);
        assert!(EVENTS.with_borrow(Vec::is_empty), "{at}");
        assert_eq!(CLOCK.get(), 20, "{at}");
    }
    // One before the rest, as during the look.
    let sleeper = NUDGE.sleeper().unwrap();
    sleeper.lower();
    NUDGE.raise();
    sleeper.rest(0, None);
}

#[test]
fn without_a_raise_the_deadline_ends_it() {
    static NUDGE: Nudge = Nudge::new();
    let sleeper = NUDGE.sleeper().unwrap();
    sleeper.lower();
    sleeper.rest(20, Some(500));
    assert_eq!(CLOCK.get(), 500);
    sleeper.rest(520, Some(510));
    assert_eq!(CLOCK.get(), 520);
}
