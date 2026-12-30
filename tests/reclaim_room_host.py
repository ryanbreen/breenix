#!/usr/bin/env python3
"""E1-13c: an exit queues its reclaim receipt into room its row held.

An exit cannot be refused once it has committed, so its reclaim receipt must
reach PENDING_PROCESS_RECLAIMS without growing it: a queue that cannot grow
abandons the receipt, and its page tables leak (E1 plan, E1-13c). The queue's
room (`ReclaimRoom`, `RECLAIM_ROOM_RESERVED`, `reserve_process_reclaim`) and its
queueing (`push_pending_or_abandon`, `enqueue_process_reclaim`, and what
the drain does with a receipt it takes, `taken_from_queue`, where it exists)
live in kernel/src/task/reclaim_queue.rs, which this harness compiles as
process_task.rs does (`use super::*`) against a stand-in receipt, with an
allocator that refuses every allocation while an exit runs.

A row is created as the creation paths create one: its room is reserved
before it is published and kept on the row (`exit_reclaim_room`); its exit's
receipt takes it, as `defer_process_resources` does. The schedule then has the
drain take receipts out of the queue while new rows are created, and puts the
taken receipts back, as a drain whose proof is still blocked does. Every exit
and every requeue must queue with no allocation, and nothing may be abandoned.

A second schedule parks the taken receipts and ends all but one park; the
unpark sweep (`unpark_sweep_with_snapshot`) must move each ended park back to
the pending queue with the allocator still refusing (#3385 review).

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


harness = r'''
#![feature(allocator_api)]
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unexpected_cfgs)]
extern crate alloc;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

thread_local! {
    /// While set, this thread's allocations are refused.
    static REFUSING: Cell<bool> = const { Cell::new(false) };
    /// Allocations refused on this thread.
    static REFUSED: Cell<usize> = const { Cell::new(0) };
}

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

/// Run `f` with every allocation on this thread refused.
fn refusing<T>(f: impl FnOnce() -> T) -> T {
    REFUSING.with(|on| on.set(true));
    let out = f();
    REFUSING.with(|on| on.set(false));
    out
}

#[macro_export]
macro_rules! trace_count {
    ($($counter:tt)*) => {};
}

pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}

pub mod irq_safe_mutex {
    pub struct IrqSafeMutex<T>(std::sync::Mutex<T>);
    impl<T> IrqSafeMutex<T> {
        pub const fn new(value: T) -> Self {
            Self(std::sync::Mutex::new(value))
        }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
        }
        pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> {
            self.0.try_lock().ok()
        }
    }
}

pub mod process {
    pub fn process_manager_held_on_current_cpu() -> bool {
        false
    }
}

/// Receipts abandoned because the queue could not take them.
pub static ABANDONED: AtomicUsize = AtomicUsize::new(0);

pub mod task {
    #[path = "@@ROOT@@/kernel/src/task/fallible.rs"]
    pub mod fallible;
    pub mod process_task {
        use core::sync::atomic::Ordering;

        /// The receipt's fields the queueing and the unpark sweep read.
        pub(crate) struct PendingProcessReclaim {
            pub(crate) pid: u64,
            pub(crate) parked: Option<ParkRecord>,
            pub(crate) proof_failures: u32,
            pub(crate) room: Option<ReclaimRoom>,
        }

        pub(crate) mod scheduler {
            pub(crate) struct RetirementSnapshot;
        }

        pub(crate) enum UnparkReason {
            Epoch,
        }

        /// A park whose end the sweep's snapshot has, or has not, reached.
        pub(crate) struct ParkRecord {
            pub(crate) ended: bool,
        }

        impl ParkRecord {
            fn unpark_reason(&self, _snapshot: &scheduler::RetirementSnapshot, _row_epoch: u64) -> Option<UnparkReason> {
                self.ended.then_some(UnparkReason::Epoch)
            }
        }

        fn record_unpark(_reason: UnparkReason) {}

        pub(crate) static PENDING_PROCESS_RECLAIMS: crate::irq_safe_mutex::IrqSafeMutex<
            alloc::vec::Vec<PendingProcessReclaim>,
        > = crate::irq_safe_mutex::IrqSafeMutex::new(alloc::vec::Vec::new());
        pub(crate) static PARKED_PROCESS_RECLAIMS: crate::irq_safe_mutex::IrqSafeMutex<
            alloc::vec::Vec<PendingProcessReclaim>,
        > = crate::irq_safe_mutex::IrqSafeMutex::new(alloc::vec::Vec::new());

        fn abandon_unqueued_reclaim(reclaim: PendingProcessReclaim) {
            crate::ABANDONED.fetch_add(1, Ordering::AcqRel);
            drop(reclaim);
        }

        fn settle_abandoned_retirement(_pid: u64) {}
        fn wake_idle_reclaim_daemon() {}

        pub(crate) fn held_rooms() -> usize {
            reclaim_queue::RECLAIM_ROOM_RESERVED.load(Ordering::Acquire)
        }

        static RECLAIM_QUEUED_TOTAL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
        static RECLAIM_FIRST_QUEUED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

        #[path = "@@ROOT@@/kernel/src/task/reclaim_queue.rs"]
        mod reclaim_queue;
        pub use reclaim_queue::{reserve_process_reclaim, ReclaimRoom};
        pub(crate) use reclaim_queue::{enqueue_process_reclaim, release_reclaim_spare};
        use reclaim_queue::{push_pending_or_abandon, taken_from_queue, unpark_sweep_with_snapshot};

        /// The drain's removal from the queue (`reclaim_drain.rs`), in the queue's hold.
        pub(crate) fn take_from(pending: &mut alloc::vec::Vec<PendingProcessReclaim>) -> PendingProcessReclaim {
            taken_from_queue(pending.swap_remove(0))
        }

        /// A drain's requeue of a receipt whose proof is still blocked.
        pub(crate) fn requeue(receipt: PendingProcessReclaim) -> bool {
            push_pending_or_abandon(receipt, None)
        }

        pub(crate) fn sweep(snapshot: scheduler::RetirementSnapshot, row_epoch: u64) {
            unpark_sweep_with_snapshot(snapshot, row_epoch);
        }
    }
}

use task::process_task::{self, PendingProcessReclaim, ReclaimRoom};

/// A published row: the room its creation reserved before it was published.
struct Row {
    pid: u64,
    exit_reclaim_room: Option<ReclaimRoom>,
}

/// Create a row as fork, clone, spawn and create_process do: the room is
/// reserved outside PROCESS_MANAGER, before the row is published, and kept on
/// the row.
fn create(pid: u64) -> Row {
    let room = process_task::reserve_process_reclaim().expect("creation's room");
    Row { pid, exit_reclaim_room: Some(room) }
}

/// The exit: its receipt takes the row's room (`defer_process_resources`) and
/// is queued once PROCESS_MANAGER is released, with every allocation refused.
fn exit(row: &mut Row) -> bool {
    let receipt = PendingProcessReclaim { pid: row.pid, parked: None, proof_failures: 0, room: row.exit_reclaim_room.take() };
    refusing(|| process_task::enqueue_process_reclaim(receipt))
}

/// The drain takes the receipt at the head of the queue.
fn take() -> PendingProcessReclaim {
    let mut pending = process_task::PENDING_PROCESS_RECLAIMS.lock();
    process_task::take_from(&mut pending)
}

/// A receipt the drain took and could not reclaim yet goes back.
fn requeue(receipt: PendingProcessReclaim) -> bool {
    refusing(|| process_task::requeue(receipt))
}

fn refused() -> usize {
    REFUSED.with(Cell::get)
}

#[test]
fn an_exit_under_a_refusing_allocator_queues_its_receipt() {
    const ROWS: u64 = 8;
    let mut first: Vec<Row> = (1..=ROWS).map(create).collect();
    for row in first.iter_mut() {
        assert!(exit(row), "pid {}'s exit did not queue its receipt", row.pid);
    }
    // The drain takes every receipt; their proofs are still blocked.
    let mut taken: Vec<PendingProcessReclaim> = (0..ROWS).map(|_| take()).collect();
    // Rows created while those receipts are out of the queue.
    let mut second: Vec<Row> = (ROWS + 1..=2 * ROWS).map(create).collect();
    // A release of the queue's spare room leaves what the rows and the taken receipts are owed.
    drop((100..200).map(create).collect::<Vec<Row>>());
    assert!(process_task::release_reclaim_spare());
    assert_eq!(process_task::PENDING_PROCESS_RECLAIMS.lock().capacity() as u64, 2 * ROWS);
    for row in second.iter_mut() {
        assert!(exit(row), "pid {}'s exit did not queue its receipt", row.pid);
    }
    for receipt in taken.drain(..) {
        let pid = receipt.pid;
        assert!(requeue(receipt), "pid {pid}'s receipt was not queued again");
    }
    assert_eq!(ABANDONED.load(Ordering::Acquire), 0, "receipts abandoned");
    assert_eq!(refused(), 0, "the exits and requeues asked the allocator for queue room");

    // A creation refused for memory holds no room, and one refused after its
    // room was reserved gives the room back with its unpublished row.
    let before = process_task::held_rooms();
    assert!(refusing(process_task::reserve_process_reclaim).is_err(), "a reservation that must grow the queue succeeded");
    assert_eq!(process_task::held_rooms(), before, "a refused reservation left a room held");
    drop(create(100));
    assert_eq!(process_task::held_rooms(), before, "an unpublished row's room was not given back");

    // Every receipt reclaimed, every row gone: no room is left held.
    let queued: Vec<PendingProcessReclaim> = core::mem::take(&mut *process_task::PENDING_PROCESS_RECLAIMS.lock());
    assert_eq!(queued.len() as u64, 2 * ROWS);
    drop(queued);
    drop(first);
    drop(second);
    assert_eq!(process_task::held_rooms(), 0, "rooms left held after every receipt and row ended");
}

/// A parked receipt whose park has ended goes back to the pending queue with
/// the heap refusing: its room already holds the entry it takes, so the sweep
/// must not need a fresh allocation to move it (#3385 review).
#[test]
fn unpark_under_a_refusing_allocator_queues_each_ended_park() {
    const ROWS: u64 = 4;
    let abandoned = ABANDONED.load(Ordering::Acquire);
    let mut rows: Vec<Row> = (201..201 + ROWS).map(create).collect();
    for row in rows.iter_mut() {
        assert!(exit(row), "pid {}'s exit did not queue its receipt", row.pid);
    }
    // The drain takes every receipt and parks it; the first park has not ended.
    for n in 0..ROWS {
        let mut receipt = take();
        receipt.parked = Some(process_task::ParkRecord { ended: n != 0 });
        process_task::PARKED_PROCESS_RECLAIMS.lock().push(receipt);
    }
    let refused_before = refused();
    refusing(|| process_task::sweep(process_task::scheduler::RetirementSnapshot, 0));
    let parked: Vec<PendingProcessReclaim> = core::mem::take(&mut *process_task::PARKED_PROCESS_RECLAIMS.lock());
    let still: Vec<u64> = parked.iter().map(|receipt| receipt.pid).collect();
    assert_eq!(still.len(), 1, "receipts whose park ended stayed parked: {still:?}");
    assert!(parked[0].parked.as_ref().is_some_and(|record| !record.ended), "the unended park left the parked queue");
    let queued: Vec<PendingProcessReclaim> = core::mem::take(&mut *process_task::PENDING_PROCESS_RECLAIMS.lock());
    assert_eq!(queued.len() as u64, ROWS - 1, "the ended parks were not queued");
    assert!(queued.iter().all(|receipt| receipt.parked.is_none()), "a queued receipt still carries its park");
    assert_eq!(refused() - refused_before, 0, "the sweep asked the allocator for room");
    assert_eq!(ABANDONED.load(Ordering::Acquire), abandoned, "the sweep abandoned receipts");

    drop(parked);
    drop(queued);
    drop(rows);
    assert_eq!(process_task::held_rooms(), 0, "rooms left held after every receipt and row ended");
}
'''

harness = harness.replace("@@ROOT@@", str(ROOT))

with tempfile.TemporaryDirectory(prefix="breenix-reclaim-room-") as tmp:
    test = Path(tmp) / "reclaim_room.rs"
    test.write_text(harness)
    binary = Path(tmp) / "reclaim_room"
    env = dict(os.environ, CARGO_BUILD_JOBS="4")
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, env=env, check=True)
    subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]], check=True)
