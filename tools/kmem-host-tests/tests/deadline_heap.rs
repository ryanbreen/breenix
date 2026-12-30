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
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    /// On the testing thread: whether allocations are refused, and how many were.
    static REFUSING: Cell<bool> = const { Cell::new(false) };
    static REFUSED: Cell<usize> = const { Cell::new(0) };
}

/// The heap a timed wait publishes into after memory has run out: an
/// allocation on the refusing thread returns null, which an infallible
/// allocation turns into an abort of the test process (a red result).
struct Refusing;

unsafe impl GlobalAlloc for Refusing {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSING.try_with(Cell::get).unwrap_or(false) {
            let _ = REFUSED.try_with(|n| n.set(n.get() + 1));
            return core::ptr::null_mut();
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Refusing = Refusing;

/// Run `f` with this thread's allocations refused, and return how many
/// were attempted.
fn refusing(f: impl FnOnce()) -> usize {
    REFUSED.with(|n| n.set(0));
    REFUSING.with(|r| r.set(true));
    f();
    REFUSING.with(|r| r.set(false));
    REFUSED.with(Cell::get)
}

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
fn a_heap_gives_back_the_room_past_its_threads() {
    let mut heap = DeadlineHeap::new();
    heap.reserve_total(500).unwrap();
    for tid in 0..6 {
        heap.push(Reverse((100 - tid, tid)), |_, _| true);
    }
    assert_eq!(refusing(|| assert!(!heap.keep_total(8))), 1);
    assert!(heap.capacity() >= 500 && heap.len() == 6);
    assert!(heap.keep_total(8));
    assert_eq!(heap.capacity(), 8);
    // The room it keeps is enough for the threads it has it for.
    assert_eq!(refusing(|| (6..8).for_each(|tid| heap.push(Reverse((100 - tid, tid)), |_, _| true))), 0);
    assert!(heap.keep_total(3) && heap.len() == 8);
    assert_eq!(std::iter::from_fn(|| heap.pop()).map(|entry| entry.0 .1).collect::<Vec<_>>(), [7, 6, 5, 4, 3, 2, 1, 0]);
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

/// The expiry pass, as `Scheduler::wake_expired_timers` and `rq::expire_heap`
/// run it: pop each entry due by `now`, skip the ones that no longer time out
/// a wait, and end the others' waits as timed out. Returns the threads timed
/// out, in order, into the fixed `out`.
fn expire(heap: &mut DeadlineHeap, waits: &mut Waits, now: u64, out: &mut [u64; 8]) -> usize {
    let mut n = 0;
    while let Some(&Reverse((deadline, tid))) = heap.peek() {
        if deadline > now {
            break;
        }
        heap.pop();
        if !waits.live(deadline, tid) {
            continue;
        }
        waits.current[tid as usize] = None;
        out[n] = tid;
        n += 1;
    }
    n
}

/// #3369's check (DEV-110(2)): with memory exhausted and the timer heap's
/// storage full of the entries of ended waits, so that a push would have to
/// grow it, a block waiter publishes its deadline with its command in flight.
/// The publication makes 0 allocation attempts, and the command either retires or
/// times out through the expiry pass at its deadline, with other threads'
/// waits compacting the heap around it the whole time.
#[test]
fn a_command_in_flight_publishes_its_deadline_with_memory_refused() {
    const THREADS: usize = 8;
    const WAITER: u64 = 1;
    const TIMEOUT: u64 = 5_000_000;
    for completes in [true, false] {
        let mut heap = DeadlineHeap::new();
        heap.reserve_total(THREADS).unwrap();
        let capacity = heap.capacity();
        let buffer = heap.buffer();
        let mut waits = Waits { current: vec![None; THREADS] };
        // Each of the `capacity` slots holds the entry of a wait a wake ended early.
        for slot in 0..capacity as u64 {
            let tid = 2 + slot % (THREADS as u64 - 2);
            waits.current[tid as usize] = Some(1_000 + slot);
            heap.push(Reverse((1_000 + slot, tid)), |d, t| waits.live(d, t));
            waits.current[tid as usize] = None;
        }
        assert_eq!(heap.len(), capacity, "the heap is not full before the waiter publishes");

        let mut clock = 2_000u64;
        let deadline = clock + TIMEOUT;
        let mut timed_out = [0u64; 8];
        let mut timeouts = 0;
        let mut early_timeout = false;
        let refused = refusing(|| {
            // The waiter's command is submitted; it publishes BlockedOnIO with
            // its deadline (`Completion::sleep`).
            waits.current[WAITER as usize] = Some(deadline);
            heap.push(Reverse((deadline, WAITER)), |d, t| waits.live(d, t));
            // Other threads sleep and are woken early while the command is in
            // flight, so the full heap compacts with the waiter's entry in it.
            for round in 0..64u64 {
                let tid = 2 + round % (THREADS as u64 - 2);
                clock += 1_000;
                waits.current[tid as usize] = Some(clock + 10 * TIMEOUT);
                heap.push(Reverse((clock + 10 * TIMEOUT, tid)), |d, t| waits.live(d, t));
                waits.current[tid as usize] = None;
                if round == 31 && completes {
                    // The device completes the command: `complete()` ends the
                    // wait and leaves its entry behind.
                    waits.current[WAITER as usize] = None;
                }
                let mut early = [0u64; 8];
                early_timeout |= expire(&mut heap, &mut waits, clock, &mut early) != 0;
            }
            // The waiter's deadline passes.
            timeouts = expire(&mut heap, &mut waits, deadline, &mut timed_out);
        });
        assert_eq!(refused, 0, "completes={completes}: publishing or expiring a deadline allocated");
        assert_eq!(heap.capacity(), capacity, "completes={completes}: the heap grew");
        assert_eq!(heap.buffer(), buffer, "completes={completes}: the heap moved");
        assert!(!early_timeout, "completes={completes}: a wait timed out before its deadline");
        if completes {
            assert_eq!(timeouts, 0, "the retired command was timed out as well");
        } else {
            assert_eq!(&timed_out[..timeouts], &[WAITER], "the command in flight lost its timeout");
        }
    }
}

/// #3369: a full heap's compaction drops the entry of a wait a wake ended,
/// and the thread's `timer_pop` record still calls that entry armed (a sleep
/// stopped and continued keeps its deadline). When the sleep re-arms at the
/// same deadline, the entry counts only if the heap still holds it; the
/// re-arm pushes it again otherwise, and expiry ends the sleep at its
/// deadline. `e1_13_lifecycle.rs` holds both block paths to that check.
#[test]
fn a_rearmed_sleep_keeps_its_deadline_after_a_compaction() {
    const SLEEPER: u64 = 0;
    const DEADLINE: u64 = 50_000;
    let mut heap = DeadlineHeap::new();
    heap.reserve_total(4).unwrap();
    let capacity = heap.capacity();
    // As many threads as the heap has room for: the sleeper and the others.
    let mut waits = Waits { current: vec![None; capacity] };
    let entry = Reverse((DEADLINE, SLEEPER));
    // The sleep blocks with its deadline; its record says the entry is armed.
    waits.current[SLEEPER as usize] = Some(DEADLINE);
    heap.push(entry, |d, t| waits.live(d, t));
    let record_armed = true;
    // A stop ends the wait early, before the deadline.
    waits.current[SLEEPER as usize] = None;
    // The other threads sleep and fill the heap.
    for tid in 1..capacity as u64 {
        waits.current[tid as usize] = Some(100_000 + tid);
        heap.push(Reverse((100_000 + tid, tid)), |d, t| waits.live(d, t));
    }
    assert_eq!(heap.len(), capacity);
    // One of them is woken and sleeps again: its push compacts the full heap.
    waits.current[1] = Some(200_000);
    heap.push(Reverse((200_000, 1)), |d, t| waits.live(d, t));
    assert!(!heap.holds(entry), "the compaction kept the entry of an ended wait");
    // The continued sleep re-arms at the same deadline. Trusting the record
    // alone would skip the push and leave it with no entry.
    let already_armed = record_armed && heap.holds(entry);
    waits.current[SLEEPER as usize] = Some(DEADLINE);
    if !already_armed {
        heap.push(entry, |d, t| waits.live(d, t));
    }
    let mut timed_out = [0u64; 8];
    let n = expire(&mut heap, &mut waits, DEADLINE, &mut timed_out);
    assert_eq!(&timed_out[..n], &[SLEEPER], "the re-armed sleep lost its deadline");
}
