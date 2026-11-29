//! E1-13 (#3369, DEV-94(2)): a deadline wait does not grow the scheduler's
//! timer heap. Admission reserves one slot per thread in each CPU's heap, and a
//! push into a full heap first drops the entries that no longer time out a
//! wait: a wait that a wake ended early leaves its entry behind.
//!
//! The model drives the production `DeadlineHeap` with the waits of a fixed
//! set of threads, each of which has at most one live deadline, and checks
//! that the heap's buffer does not move or grow. `e1_13_lifecycle.rs` holds
//! the scheduler to that heap.
#[allow(dead_code)] // The host model drives push, pop and reservation only.
#[path = "../../../kernel/src/task/scheduler/deadline_heap.rs"]
mod deadline_heap;

extern crate alloc;

use core::cmp::Reverse;
use deadline_heap::DeadlineHeap;

/// Each thread's current deadline wait, if it has one. An entry is live when
/// it names its thread's current deadline, as `Scheduler::timer_entry_live`
/// decides from the thread's state.
struct Waits {
    current: Vec<Option<u64>>,
}

impl Waits {
    fn live(&self, deadline: u64, tid: u64) -> bool {
        self.current.get(tid as usize).copied().flatten() == Some(deadline)
    }
}

#[test]
fn early_wakes_do_not_grow_a_reserved_heap() {
    const THREADS: usize = 64;
    let mut heap = DeadlineHeap::new();
    heap.reserve_total(THREADS).unwrap();
    let capacity = heap.capacity();
    let buffer = heap.buffer();
    let mut waits = Waits { current: vec![None; THREADS] };
    let mut clock = 1_000u64;
    // Each of the 64 threads sleeps, is woken before its deadline and sleeps
    // again with a later one, so the heap fills with entries of ended waits.
    for round in 0..2_000u64 {
        for tid in 0..THREADS as u64 {
            if (tid + round) % 3 == 0 {
                // A wake ends the wait early; its entry stays in the heap.
                waits.current[tid as usize] = None;
                continue;
            }
            clock += 7;
            let deadline = clock + 1_000_000 + tid;
            waits.current[tid as usize] = Some(deadline);
            heap.push(Reverse((deadline, tid)), |d, t| waits.live(d, t));
            assert_eq!(heap.capacity(), capacity, "round {round}: a deadline push grew the heap");
            assert_eq!(heap.buffer(), buffer, "round {round}: a deadline push moved the heap");
        }
    }
    // The live waits are still there, each once.
    let mut live: Vec<(u64, u64)> = heap.iter().map(|e| e.0).filter(|&(d, t)| waits.live(d, t)).collect();
    live.sort_unstable();
    live.dedup();
    let expected = waits.current.iter().filter(|w| w.is_some()).count();
    assert_eq!(live.len(), expected, "a live deadline was lost");
}

#[test]
fn a_repeated_deadline_fits_a_full_heap() {
    // One thread re-arms the same deadline while the heap is full of live
    // entries of others: the entry it already has times out its wait.
    let mut heap = DeadlineHeap::new();
    heap.reserve_total(4).unwrap();
    let capacity = heap.capacity();
    let waits = Waits { current: (0..capacity as u64).map(|t| Some(100 + t)).collect() };
    for tid in 0..capacity as u64 {
        heap.push(Reverse((100 + tid, tid)), |d, t| waits.live(d, t));
    }
    heap.push(Reverse((100, 0)), |d, t| waits.live(d, t));
    assert_eq!(heap.capacity(), capacity);
    assert_eq!(heap.len(), capacity);
    // Expiry still pops in deadline order.
    let order: Vec<u64> = std::iter::from_fn(|| heap.pop()).map(|e| e.0 .0).collect();
    assert!(order.windows(2).all(|w| w[0] <= w[1]), "{order:?}");
}
