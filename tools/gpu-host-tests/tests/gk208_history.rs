//! #3703: the display evidence's transition history grew one doubling at a
//! time inside the R240 suites that drew to the console. `History` reserves
//! its limit once; after that, pushes and the upload's drain run with the
//! allocator refusing.
extern crate alloc;

#[path = "../../../kernel/src/gpu/gk208/history.rs"]
mod history;

use history::History;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! { static REFUSE: Cell<bool> = const { Cell::new(false) }; }

struct RefusingAllocator;

unsafe impl GlobalAlloc for RefusingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSE.try_with(Cell::get).unwrap_or(false) {
            std::ptr::null_mut()
        } else {
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: RefusingAllocator = RefusingAllocator;

/// A record the size of a display transition.
struct Record([u64; 28]);

fn record(n: u64) -> Record {
    Record([n; 28])
}

#[test]
fn a_reserved_history_keeps_and_drains_its_records_without_allocating() {
    const LIMIT: usize = 2048;
    let mut history = History::new(LIMIT);
    assert!(history.reserve());
    let mut upload = Vec::new();
    upload.reserve_exact(LIMIT);

    // Counted, not asserted, while refused: a panic message needs the heap.
    REFUSE.set(true);
    let refused = (0..3 * LIMIT as u64).filter(|&n| !history.push(record(n))).count();
    let dropped = history.dropped();
    history.drain_into(&mut upload);
    let queued_after_drain = history.queued();
    // The upload drains the history; the next suite's flips refill it in the same room.
    let refused_after_drain = (0..LIMIT as u64).filter(|&n| !history.push(record(n))).count();
    REFUSE.set(false);

    assert_eq!(refused, 0, "pushes needed the heap after the reservation");
    assert_eq!(dropped, 2 * LIMIT as u64);
    assert_eq!(queued_after_drain, 0, "the drain left records behind");
    assert_eq!(refused_after_drain, 0, "pushes after the drain needed the heap");
    assert_eq!(history.queued(), LIMIT);
    assert_eq!(upload.len(), LIMIT);
    assert!(upload.iter().zip(2 * LIMIT as u64..).all(|(r, n)| r.0[0] == n), "drained oldest first");
    assert_eq!(history.dropped(), 2 * LIMIT as u64);
}

#[test]
fn an_unreserved_history_drops_records_it_has_no_room_for() {
    let mut history = History::new(4);
    REFUSE.set(true);
    assert!(!history.push(record(1)));
    REFUSE.set(false);
    assert_eq!(history.dropped(), 1);
    assert!(history.push(record(2)));
    let mut upload = Vec::with_capacity(1);
    history.drain_into(&mut upload);
    assert_eq!(upload.len(), 1);
}

/// The console's bring-up reserves the history before it can record a
/// transition: `retain` reserves ahead of `logical_console`, the first
/// handoff that records one.
#[test]
fn console_bring_up_reserves_the_transition_history_first() {
    let process = include_str!("../../../kernel/src/gpu/gk208/ce/process.rs");
    let retain = &process[process.find("pub(crate) fn retain(").expect("retain")..];
    let reserve = retain.find("display_evidence::reserve();").expect("retain reserves the history");
    let first = retain.find("logical_console(").expect("retain brings up the logical console");
    assert!(reserve < first, "the history is reserved after the console can record a transition");
    let evidence = include_str!("../../../kernel/src/gpu/gk208/display_evidence.rs");
    assert!(evidence.contains("transitions: History::new(TRANSITIONS)"));
    assert!(evidence.contains("state.transitions.drain_into(&mut transitions);"));
}
