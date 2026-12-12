//! An idle CPU's reclaim drain (DEV-359(3)(b)), driven through
//! `kernel/src/task/idle_reclaim.rs`, which x86-64's idle loop runs
//! (`process_task::reclaim_while_idle`), with a queue that counts each
//! bounded pass.
//!
//! R240 boot 20261212T195723Z-metal: three exited `llc` processes each left
//! about 23,600 leaves queued past the exit's own 1,024-frame retirement.
//! A production pass releases 16 leaves of one receipt, and the idle loop
//! ran one pass a wake, so the queue outlasted the suite's 5 s settle limit.
#[path = "../kernel/src/task/idle_reclaim.rs"]
mod idle_reclaim;

use idle_reclaim::{drain_while_idle, PassOutcome};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// Leaves one production pass releases (`PRODUCTION_RECLAIM_FRAME_BUDGET`).
const STEP: u32 = 16;

/// Receipts by queued leaves; a pass takes the first, releases one step, and
/// requeues it at the back unless it is done, as the drain's selection does.
struct Queue {
    receipts: RefCell<VecDeque<u32>>,
    passes: Cell<u64>,
    /// Receipts whose fence is open: the pass selects 0 of them.
    fenced: bool,
}

impl Queue {
    fn new(receipts: &[u32], fenced: bool) -> Self {
        Self { receipts: RefCell::new(receipts.iter().copied().collect()), passes: Cell::new(0), fenced }
    }

    fn pass(&self) -> PassOutcome {
        self.passes.set(self.passes.get() + 1);
        let mut receipts = self.receipts.borrow_mut();
        if self.fenced {
            return PassOutcome::Idle;
        }
        let Some(leaves) = receipts.pop_front() else {
            return PassOutcome::Idle;
        };
        if leaves > STEP {
            receipts.push_back(leaves - STEP);
        }
        PassOutcome::Progressed
    }

    fn leaves(&self) -> u32 {
        self.receipts.borrow().iter().sum()
    }
}

#[test]
fn one_idle_round_drains_three_exited_llc_spaces() {
    let queue = Queue::new(&[23_600; 3], false);
    let passes = drain_while_idle(|| queue.pass(), || false);
    assert_eq!(queue.leaves(), 0);
    // 1,475 steps a receipt, and the pass that found the queue empty.
    assert_eq!(passes, 3 * 1_475 + 1);
    assert_eq!(queue.passes.get(), passes);
}

#[test]
fn work_for_this_cpu_ends_the_round_after_the_pass_in_progress() {
    let queue = Queue::new(&[23_600; 3], false);
    let passes = drain_while_idle(|| queue.pass(), || queue.passes.get() == 5);
    assert_eq!(passes, 5);
    assert_eq!(queue.leaves(), 3 * 23_600 - 5 * STEP);
}

#[test]
fn receipts_waiting_on_their_fence_end_the_round() {
    let queue = Queue::new(&[23_600], true);
    assert_eq!(drain_while_idle(|| queue.pass(), || false), 1);
    assert_eq!(queue.leaves(), 23_600);
}

#[test]
fn an_empty_queue_takes_one_pass() {
    let queue = Queue::new(&[], false);
    assert_eq!(drain_while_idle(|| queue.pass(), || false), 1);
}
