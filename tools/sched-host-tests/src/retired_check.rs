//! A pass over thousands of terminated threads (`scheduler/retired.rs`).

use crate::retired::Retired;
use std::time::{Duration, Instant};

/// The scheduler's lock is held with interrupts masked meanwhile, on every CPU
/// that waits for it. Comparing each thread with each entry takes seconds here.
#[test]
fn listing_thousands_of_terminated_threads_is_short() {
    const THREADS: u64 = 50_000;
    let mut retired = Retired::new();
    retired.try_reserve(THREADS as usize).unwrap();
    let mut dead: Vec<u64> = (0..THREADS).rev().collect();
    let start = Instant::now();
    retired.list(&mut dead, 1);
    assert!((0..THREADS).all(|tid| retired.fence(tid) == Some(&1)));
    let taken = start.elapsed();
    assert!(taken < Duration::from_secs(1), "{taken:?}");
}

#[test]
fn a_terminated_thread_keeps_its_first_fence_until_it_is_reclaimed() {
    let mut retired = Retired::new();
    retired.try_reserve(4).unwrap();
    retired.list(&mut [9, 3], 1);
    retired.list(&mut [5, 9, 3], 2);
    assert_eq!([3, 5, 9].map(|tid| retired.fence(tid).copied()), [Some(1), Some(2), Some(1)]);
    retired.forget(&[9]);
    assert_eq!(retired.fence(9), None);
    retired.list(&mut [5], 3);
    assert_eq!([3, 5].map(|tid| retired.fence(tid).copied()), [None, Some(2)]);
    retired.forget(&[5]);
    assert!(retired.is_empty());
}

/// The scheduler as far as the threads that wait for the last pin go.
struct Scheduler {
    unpinned_free: Vec<Box<Thread>>,
}

struct Thread {
    wake: Option<Wake>,
}

struct Wake {
    node: Node,
}

struct Node;

impl Node {
    fn is_pending(&self) -> bool {
        false
    }
}

mod wake_index {
    pub fn unpinned() -> bool {
        true
    }
}

include!(concat!(env!("OUT_DIR"), "/unlinked_threads.rs"));

/// A pass looks twice: for threads that a pin held back before, and again after
/// it has added those it reclaimed.
#[test]
fn both_looks_of_a_pass_share_one_limit() {
    let threads = |count| (0..count).map(|_| Box::new(Thread { wake: Some(Wake { node: Node }) }));
    let mut scheduler = Scheduler { unpinned_free: threads(100).collect() };
    let mut freed = Vec::new();
    scheduler.collect_unlinked_threads(&mut freed);
    scheduler.unpinned_free.extend(threads(FREED_BATCH));
    scheduler.collect_unlinked_threads(&mut freed);
    assert_eq!((freed.len(), scheduler.unpinned_free.len()), (FREED_BATCH, 100));
}
