//! E1-13: the allocation-failure sweep over the preparation fork, clone,
//! spawn and exec share (E1 plan 7.4, E1-13 decisions).
//!
//! The kernel paths themselves do not build on the host. The allocations
//! they make before they publish go through `task::fallible` and the
//! scheduler's `DeadlineHeap` reservation, which do. This sweep drives those production
//! helpers in a clone's order through an allocator that refuses the Nth
//! allocation, for each N in turn, and checks that each refusal is an error
//! with the earlier allocations given back. An infallible allocation left in
//! a helper would abort the test process, which is a red result.
//! `e1_13_lifecycle.rs` checks that the kernel paths make these allocations
//! before their publication step.
#![feature(allocator_api)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[allow(dead_code)] // The sweep uses the helpers a clone's preparation uses.
#[path = "../../../kernel/src/task/fallible.rs"]
mod fallible;

#[allow(dead_code)] // The sweep reserves heap room only.
#[path = "../../../kernel/src/task/scheduler/deadline_heap.rs"]
mod deadline_heap;

extern crate alloc;

thread_local! {
    /// On the sweeping thread: allocations left before the refused one, or
    /// no count when no allocation is refused.
    static REFUSE_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    /// Bytes this thread holds while counting. Per thread, as counting is:
    /// the other test in this file counts on its own thread in parallel.
    static LIVE: Cell<isize> = const { Cell::new(0) };
}

struct Refusing;

unsafe impl GlobalAlloc for Refusing {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let counting = COUNTING.try_with(Cell::get).unwrap_or(false);
        if counting {
            let refuse = REFUSE_AFTER.with(|left| match left.get() {
                Some(0) => true,
                Some(n) => {
                    left.set(Some(n - 1));
                    false
                }
                None => false,
            });
            if refuse {
                return core::ptr::null_mut();
            }
        }
        let block = unsafe { System.alloc(layout) };
        if counting && !block.is_null() {
            let _ = LIVE.try_with(|live| live.set(live.get() + layout.size() as isize));
        }
        block
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            let _ = LIVE.try_with(|live| live.set(live.get() - layout.size() as isize));
        }
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Refusing = Refusing;

/// What a clone prepares before it publishes, built with the production
/// helpers in the order `sys_clone_thread` builds it.
struct Prepared {
    _thread_name: String,
    _signals: alloc::sync::Arc<[u64; 4]>,
    _process_name: String,
    _box: Box<[u64; 8]>,
    _argv: Vec<u8>,
    _slices: Vec<u32>,
    _heap: deadline_heap::DeadlineHeap,
}

fn prepare(tid: u64, parent: &str) -> Result<Prepared, fallible::NoMemory> {
    let thread_name = fallible::try_format(format_args!("clone-child-{}", tid))?;
    let signals = fallible::try_arc([0u64; 4])?;
    let process_name = fallible::try_string(parent)?;
    let boxed = fallible::try_box([0u64; 8])?;
    let argv = fallible::try_to_vec(parent.as_bytes())?;
    let slices = fallible::try_collect(0..4u32, 4)?;
    let mut heap = deadline_heap::DeadlineHeap::new();
    heap.reserve_total(16).map_err(|_| fallible::NoMemory)?;
    Ok(Prepared {
        _thread_name: thread_name,
        _signals: signals,
        _process_name: process_name,
        _box: boxed,
        _argv: argv,
        _slices: slices,
        _heap: heap,
    })
}

#[test]
fn each_refused_preparation_allocation_is_an_error_with_nothing_kept() {
    let mut refused = 0;
    for n in 0.. {
        LIVE.with(|live| live.set(0));
        REFUSE_AFTER.with(|left| left.set(Some(n)));
        COUNTING.with(|on| on.set(true));
        let result = prepare(4242, "bsh-with-a-long-name");
        let held = LIVE.with(Cell::get);
        let ok = result.is_ok();
        drop(result);
        let after_drop = LIVE.with(Cell::get);
        COUNTING.with(|on| on.set(false));
        REFUSE_AFTER.with(|left| left.set(None));
        if ok {
            assert!(held > 0, "a completed preparation holds its allocations");
            assert_eq!(after_drop, 0, "dropping a preparation gives back what it held");
            break;
        }
        refused += 1;
        assert_eq!(held, 0, "refusal {n} kept {held} bytes of the earlier allocations");
    }
    // Seven allocations, each refused once before the preparation completes.
    assert_eq!(refused, 7, "the sweep refused {refused} allocations");
}

#[test]
fn a_refused_format_reports_no_memory_rather_than_a_short_string() {
    COUNTING.with(|on| on.set(true));
    REFUSE_AFTER.with(|left| left.set(Some(0)));
    let refused = fallible::try_format(format_args!("ksoftirqd/{}", 3));
    REFUSE_AFTER.with(|left| left.set(None));
    let made = fallible::try_format(format_args!("ksoftirqd/{}", 3));
    COUNTING.with(|on| on.set(false));
    assert_eq!(refused, Err(fallible::NoMemory));
    assert_eq!(made.as_deref(), Ok("ksoftirqd/3"));
    assert_eq!(made.unwrap().capacity(), "ksoftirqd/3".len(), "the name is formatted into room sized for it");
}

/// #3371 second review, Major 1: the address-space handoff merges the
/// ending row's superseded roots into the room the heir's exec reserved
/// (`fallible::merge_reserved`), so the push that follows has its entry.
/// Neither list allocates to merge.
#[test]
fn a_handoff_keeps_the_room_an_exec_reserved_in_the_heir() {
    // The heir's exec reserved room for the leader's 2 roots and its own.
    let mut held: Vec<u32> = Vec::new();
    held.try_reserve_exact(3).unwrap();
    let held_at = held.as_ptr();
    let mut leader = Vec::with_capacity(2);
    leader.extend([1u32, 2]);
    COUNTING.with(|on| on.set(true));
    REFUSE_AFTER.with(|left| left.set(Some(0)));
    fallible::merge_reserved(&mut held, leader);
    REFUSE_AFTER.with(|left| left.set(None));
    COUNTING.with(|on| on.set(false));
    assert_eq!(held, [1, 2]);
    assert_eq!(held.as_ptr(), held_at, "the heir's reserved list was replaced");
    fallible::push_reserved(&mut held, 3);

    // A heir with no room of its own takes the ending row's list and room.
    let mut bare: Vec<u32> = Vec::new();
    let mut leader = Vec::with_capacity(3);
    leader.extend([1u32, 2]);
    fallible::merge_reserved(&mut bare, leader);
    assert_eq!(bare, [1, 2]);
    fallible::push_reserved(&mut bare, 3);
}
