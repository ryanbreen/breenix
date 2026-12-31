#[path = "../kernel/src/net/rx_claim.rs"]
mod rx_claim;

use rx_claim::{drain, rounds, PollOutcome};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

mod task {
    pub mod deferred_work {
        use std::cell::Cell;
        thread_local! { pub static RAISED: Cell<u32> = const { Cell::new(0) }; }
        pub enum DeferredKind { NetRx }
        pub fn post_deferred(_: DeferredKind) { RAISED.with(|count| count.set(count.get() + 1)); }
    }
}

/// ARM64's drain of several ports: `frames` is what each still has, and `arrives` can
/// add some and ask, as a card's interrupt does.
fn go_round(
    frames: &mut [u32],
    (budget, turn): (u32, u32),
    mut arrives: impl FnMut(usize, &mut [u32]) -> bool,
) -> ((u32, bool), Vec<usize>) {
    let requested = AtomicBool::new(false);
    let mut visits = Vec::new();
    let outcome = rounds(&requested, frames.len(), budget, turn, |port, most| {
        let taken = most.min(frames[port]);
        frames[port] -= taken;
        visits.push(port);
        if arrives(visits.len(), frames) {
            requested.store(true, SeqCst);
        }
        taken
    });
    assert!(!requested.load(SeqCst) || outcome.0 == 0, "a request is forgotten");
    (outcome, visits)
}

#[test]
fn a_request_has_every_port_looked_at_again() {
    // While the second port is drained, a frame comes to the first, whose turn is over.
    let mut frames = [1, 1];
    let (outcome, visits) = go_round(&mut frames, (64, 16), |visit, frames| {
        frames[0] += u32::from(visit == 2);
        visit == 2
    });
    assert_eq!((frames, visits), ([0, 0], vec![0, 1, 0, 1]));
    assert_eq!(outcome, (61, true), "and the deferred work is told, which turns the interrupt on again");
    // Nobody asked: once is enough, with one port and with three.
    for ports in [1, 3] {
        let mut frames = vec![1; ports];
        let (outcome, visits) = go_round(&mut frames, (64, 16), |_, _| false);
        assert_eq!((outcome, visits), ((64 - ports as u32, false), (0..ports).collect()));
    }
}

#[test]
fn a_busy_port_leaves_the_others_their_turns() {
    let mut frames = [100, 3];
    let (outcome, visits) = go_round(&mut frames, (64, 16), |_, _| false);
    assert_eq!((frames, outcome), ([39, 0], (0, false)));
    assert_eq!(visits[..4], [0, 1, 0, 1]);
}

#[test]
fn busy_holder_keeps_request_pending() {
    let requested = AtomicBool::new(false);
    let draining = AtomicBool::new(true);
    let outcome = drain(&requested, &draining, 4, |_| panic!("busy"), |_| panic!("busy"));
    assert_eq!(outcome, PollOutcome::InProgress);
    assert!(requested.load(SeqCst));
    assert!(draining.load(SeqCst));
}

#[test]
fn request_during_drain_causes_another_pass() {
    let requested = AtomicBool::new(false);
    let draining = AtomicBool::new(false);
    let calls = Cell::new(0);
    let delivered = Cell::new(0);
    let outcome = drain(&requested, &draining, 4, |buffer| {
        let call = calls.get();
        calls.set(call + 1);
        match call {
            0 => { requested.store(true, SeqCst); None }
            1 => { buffer[0] = 42; Some(1) }
            _ => None,
        }
    }, |frame| { assert_eq!(frame, &[42]); delivered.set(delivered.get() + 1); });
    assert_eq!(outcome, PollOutcome::Drained);
    assert_eq!(calls.get(), 3);
    assert_eq!(delivered.get(), 1);
    assert!(!draining.load(SeqCst));
}

#[test]
fn empty_ring_is_drained() {
    let requested = AtomicBool::new(false);
    let draining = AtomicBool::new(false);
    assert_eq!(drain(&requested, &draining, 4, |_| None, |_| panic!("empty")), PollOutcome::Drained);
    assert!(!draining.load(SeqCst));
}

#[test]
fn budget_limits_delivered_frames() {
    let requested = AtomicBool::new(false);
    let draining = AtomicBool::new(false);
    let delivered = Cell::new(0);
    let outcome = drain(&requested, &draining, 3, |buffer| { buffer[0] = 7; Some(1) }, |frame| {
        assert_eq!(frame, &[7]);
        delivered.set(delivered.get() + 1);
    });
    assert_eq!(outcome, PollOutcome::BudgetExhausted);
    assert_eq!(delivered.get(), 3);
    assert!(!draining.load(SeqCst));
}

#[test]
fn exhaustion_schedules_another_receive() {
    use task::deferred_work::{post_deferred, DeferredKind, RAISED};
    let _raise: fn(DeferredKind) = post_deferred;
    let _ = DeferredKind::NetRx;
    let requested = AtomicBool::new(false);
    let draining = AtomicBool::new(false);
    let queued = Cell::new(65);
    let delivered = Cell::new(0);
    RAISED.with(|count| count.set(0));
    let outcome = drain(&requested, &draining, 64, |buffer| {
        if queued.get() == 0 { return None; }
        queued.set(queued.get() - 1);
        buffer[0] = 7;
        Some(1)
    }, |_| delivered.set(delivered.get() + 1));
    assert_eq!(outcome, PollOutcome::BudgetExhausted);
    assert_eq!(delivered.get(), 64);
    assert_eq!(queued.get(), 1);
    RAISED.with(|count| assert_eq!(count.get(), 1));
}
