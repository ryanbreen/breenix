//! The wait of a blocking socket call, `kernel/src/socket/wait.rs`, compiled
//! here unchanged on the production event queue and the recording scheduler.
//!
//! One host thread plays the waiter. What other contexts do meanwhile (a
//! notification, a signal, a passed deadline) runs at a named point of the
//! wait, so each order is exact.

use crate::budget::with_budget;
use crate::model::{Event, Model, State};
use crate::socket::object::Socket;
use crate::socket::wait::wait_until;
use crate::syscall::errno::{EAGAIN, EINTR, ENOMEM, ESRCH};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

const W: u64 = 10;
const K: u64 = 20;
/// What the restartable signal check returns here, to tell it from EINTR.
const RESTART: i32 = 512;

/// Where in the wait another context gets its turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Point {
    /// After the check looked at the protocol's state and before it returns.
    InCheck,
    /// At the signal check, with the thread registered and published blocked.
    BeforeSleep,
    /// With the thread off the CPU.
    Asleep,
}

type Turn = Box<dyn FnOnce()>;

/// The machine the kernel modules below act on.
pub(crate) struct Machine {
    pub(crate) model: Model,
    pub(crate) now_ns: Cell<u64>,
    pub(crate) signal: Cell<bool>,
    /// Another thread took a stop signal for the process.
    pub(crate) stopped: Cell<bool>,
    /// The preemption levels the calling thread holds.
    pub(crate) levels: Cell<u32>,
    turns: RefCell<VecDeque<(Point, Turn)>>,
    pub(crate) sleeps: Cell<u32>,
}

std::thread_local! {
    pub(crate) static MACHINE: Machine = Machine {
        model: Model::with_threads(&[W, K]),
        now_ns: Cell::new(0),
        signal: Cell::new(false),
        stopped: Cell::new(false),
        levels: Cell::new(1),
        turns: RefCell::new(VecDeque::new()),
        sleeps: Cell::new(0),
    };
}

/// Let another context run if the next planned turn is at `point`.
pub(crate) fn reach(point: Point) {
    let turn = MACHINE.with(|machine| {
        let mut turns = machine.turns.borrow_mut();
        if turns.front().is_some_and(|(at, _)| *at == point) {
            turns.pop_front()
        } else {
            None
        }
    });
    if let Some((_, turn)) = turn {
        turn();
        // A waiter that was made runnable goes on.
        MACHINE.with(|machine| machine.model.run(W));
    }
}

fn plan(point: Point, turn: impl FnOnce() + 'static) {
    MACHINE.with(|machine| machine.turns.borrow_mut().push_back((point, Box::new(turn))));
}

/// The thread is off the CPU until its wait has ended: `arch_halt_while_blocked`.
pub(crate) fn sleep() {
    MACHINE.with(|machine| {
        machine.sleeps.set(machine.sleeps.get() + 1);
        assert_eq!(machine.levels.get(), 0, "slept with a preemption level held");
        if matches!(machine.model.state(W), State::Blocked { .. }) {
            assert!(!machine.turns.borrow().is_empty(), "lost wake: nothing is left to end this sleep");
        }
    });
    reach(Point::Asleep);
}

fn socket() -> &'static Socket {
    Box::leak(Box::default())
}

fn signal() {
    MACHINE.with(|machine| {
        machine.signal.set(true);
        machine.model.signal(W);
    });
}

fn expire(at_ns: u64) {
    MACHINE.with(|machine| {
        machine.now_ns.set(at_ns);
        machine.model.expire(W);
    });
}

/// Wait for `sk.ready`, and check that no trace of the wait is left.
fn wait(sk: &Socket, nonblock: bool, deadline_ns: Option<u64>) -> (Result<u32, i32>, u32) {
    let mut checks = 0;
    let result = wait_until(sk, nonblock, deadline_ns, || {
        checks += 1;
        MACHINE.with(|machine| {
            assert_eq!(machine.model.state(W), State::Running, "the check ran in a blocked thread");
        });
        let ready = sk.ready.get();
        reach(Point::InCheck);
        ready.map(Ok)
    });
    MACHINE.with(|machine| {
        let thread = machine.model.thread(W);
        assert_eq!(thread.state, State::Running);
        assert!(!thread.blocked_in_syscall);
        assert_eq!(machine.levels.get(), 1, "the wait changed the caller's preemption level");
        assert!(!machine.model.masked());
    });
    assert!(!sk.common.wq.contains(W), "the wait left its registration behind");
    (result, checks)
}

fn sleeps() -> u32 {
    MACHINE.with(|machine| machine.sleeps.get())
}

fn published() -> usize {
    MACHINE.with(|machine| {
        machine.model.events().iter().filter(|event| matches!(event, Event::Publish { .. })).count()
    })
}

#[test]
fn a_change_at_any_point_of_the_wait_is_seen() {
    for point in [Point::InCheck, Point::BeforeSleep, Point::Asleep] {
        let sk = socket();
        plan(point, move || {
            sk.ready.set(Some(7));
            sk.common.notify();
        });
        let before = sleeps();
        assert_eq!(wait(sk, false, None), (Ok(7), 2), "{point:?}");
        assert_eq!(sleeps() - before, u32::from(point == Point::Asleep), "{point:?}");
    }
}

#[test]
fn a_change_that_finishes_nothing_leads_to_another_sleep() {
    let sk = socket();
    plan(Point::Asleep, move || sk.common.notify());
    plan(Point::Asleep, move || {
        sk.ready.set(Some(1));
        sk.common.notify();
    });
    assert_eq!(wait(sk, false, None), (Ok(1), 3));
    assert_eq!(sleeps(), 2);
}

/// POSIX recv and send: with O_NONBLOCK or MSG_DONTWAIT the call does not wait.
#[test]
fn a_call_that_does_not_block_checks_once_and_is_never_published() {
    let sk = socket();
    assert_eq!(wait(sk, true, None), (Err(EAGAIN), 1));
    assert_eq!(wait(sk, true, Some(5)), (Err(EAGAIN), 1));
    sk.ready.set(Some(3));
    assert_eq!(wait(sk, true, None), (Ok(3), 1));
    assert_eq!(published(), 0);
}

/// POSIX setsockopt, SO_RCVTIMEO: EAGAIN if the time passes without data.
#[test]
fn a_deadline_ends_the_wait_after_one_more_check() {
    let sk = socket();
    plan(Point::Asleep, || expire(100));
    assert_eq!(wait(sk, false, Some(100)), (Err(EAGAIN), 2));

    // Data that came with the deadline wins.
    plan(Point::Asleep, move || {
        sk.ready.set(Some(4));
        expire(200);
    });
    assert_eq!(wait(sk, false, Some(200)), (Ok(4), 2));

    // A blocking call gives EAGAIN for nothing but its deadline.
    sk.ready.set(None);
    plan(Point::Asleep, move || sk.common.notify());
    plan(Point::Asleep, || expire(300));
    assert_eq!(wait(sk, false, Some(300)), (Err(EAGAIN), 3));
}

/// signal(7): a socket call with a timeout is never restarted; without one,
/// the signal's disposition decides, which the restartable check does.
#[test]
fn a_signal_ends_the_wait_pending_or_new() {
    for (deadline, error) in [(None, RESTART), (Some(1_000), EINTR)] {
        for point in [Point::InCheck, Point::BeforeSleep, Point::Asleep] {
            let sk = socket();
            plan(point, signal);
            assert_eq!(wait(sk, false, deadline), (Err(error), 1), "{point:?}");
            MACHINE.with(|machine| machine.signal.set(false));
        }
    }
}

/// A stop is reported to the parent once every thread of the process is blocked
/// or held on its way to user mode. One taken while this thread still ran wakes
/// nothing later, so the thread must not sleep on it. With a timeout the call
/// then fails with EINTR (signal(7), "Interruption of system calls and library
/// functions by stop signals"), and without one it is made again.
#[test]
fn a_stop_taken_before_the_sleep_ends_the_wait() {
    for (deadline, error) in [(None, RESTART), (Some(1_000), EINTR)] {
        for point in [Point::InCheck, Point::BeforeSleep] {
            let sk = socket();
            plan(point, || MACHINE.with(|machine| machine.stopped.set(true)));
            assert_eq!(wait(sk, false, deadline), (Err(error), 1), "{point:?}, {deadline:?}");
            MACHINE.with(|machine| machine.stopped.set(false));
        }
    }
    assert_eq!(sleeps(), 0);
}

#[test]
fn a_wait_that_cannot_start_says_why() {
    let sk = socket();
    // The machine is made here. After that only the queue's entry allocates.
    assert_eq!(published(), 0);
    assert_eq!(with_budget(0, || wait(sk, false, None)), (Err(ENOMEM), 1));
    assert_eq!(published(), 0);
    MACHINE.with(|machine| machine.model.set_must_not_sleep(W));
    assert_eq!(wait(sk, false, None), (Err(ESRCH), 1));
}
