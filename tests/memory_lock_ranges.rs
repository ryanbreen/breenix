//! Exercise the kernel's lock interval accounting independently of page tables.
extern crate alloc;
mod syscall {
    pub mod errno {
        pub const ENOMEM: i32 = 12;
    }
}
#[path = "../kernel/src/memory/locked.rs"]
mod locked;
use locked::MemoryLocks;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[test]
fn overlapping_locks_charge_each_page_once() {
    let mut locks = MemoryLocks::default();
    locks.insert(4096, 12288).unwrap();
    assert_eq!(locks.additional(8192, 16384), 4096);
    locks.insert(8192, 16384).unwrap();
    locks.insert(4096, 8192).unwrap();
    assert_eq!(locks.bytes(), 12288);
    assert!(locks.overlaps(8192, 12288));
    assert!(!locks.overlaps(16384, 20480));
}

#[test]
fn unlock_middle_preserves_both_sides_and_empty_ranges() {
    let mut locks = MemoryLocks::default();
    locks.insert(4096, 20480).unwrap();
    locks.reserve_split().unwrap();
    locks.remove(8192, 16384);
    assert_eq!(locks.ranges, [(4096, 8192, false), (16384, 20480, false)]);
    locks.remove(18000, 18000);
    assert_eq!(locks.bytes(), 8192);
    locks.insert(8192, 16384).unwrap();
    assert_eq!(locks.ranges, [(4096, 20480, false)]);
}

/// mmap(2), mlockall(2): MAP_LOCKED is present at once, whatever MCL_ONFAULT says.
#[test]
fn a_new_mapping_is_locked_as_it_asks_or_as_all_are() {
    let mut locks = MemoryLocks::default();
    assert_eq!([locks.of_new(false), locks.of_new(true)], [None, Some(false)]);
    (locks.future, locks.onfault) = (true, true);
    assert_eq!([locks.of_new(false), locks.of_new(true)], [Some(true), Some(false)]);
}

/// mremap(2): the locks go with the pages, and what a smaller size leaves out
/// loses its.
#[test]
fn a_move_takes_the_locks_of_its_range_along() {
    const PAGE: u64 = 4096;
    let before = [(PAGE, 5 * PAGE), (6 * PAGE, 7 * PAGE), (8 * PAGE, 12 * PAGE)];
    for (old, new, after) in [
        (4..9, 20..25, vec![(1, 4), (9, 12), (20, 21), (22, 23), (24, 25)]),
        (4..9, 20..22, vec![(1, 4), (9, 12), (20, 21)]),
        (2..3, 20..29, vec![(1, 2), (3, 5), (6, 7), (8, 12), (20, 21)]),
        (3..3, 20..29, vec![(1, 5), (6, 7), (8, 12)]),
        (5..6, 20..21, vec![(1, 5), (6, 7), (8, 12)]),
    ] {
        let mut locks = MemoryLocks::default();
        for (start, end) in before {
            locks.insert(start, end).unwrap();
        }
        let bytes = |pages: std::ops::Range<u64>| pages.start * PAGE..pages.end * PAGE;
        locks.reserve_relocation(bytes(old.clone())).unwrap();
        let room = locks.ranges.capacity();
        locks.relocate(bytes(old.clone()), bytes(new.clone()));
        assert_eq!(locks.ranges.capacity(), room, "{old:?} to {new:?} allocated");
        let ranges: Vec<_> = locks.ranges.iter().map(|&(start, end, _)| (start / PAGE, end / PAGE)).collect();
        assert_eq!(ranges, after, "{old:?} to {new:?}");
    }
}

/// Defect: a page that mlock(2) made present counts as locked on fault, since
/// mlockall(2) was once called so, and what its mapping gains stays absent.
#[test]
fn a_mapping_grows_locked_as_its_last_page_is() {
    let mut locks = MemoryLocks::default();
    // mlockall(MCL_CURRENT | MCL_ONFAULT) with one mapping, and mlock of another.
    locks.insert_as(4096, 16384, true).unwrap();
    locks.onfault = true;
    locks.insert(20480, 24576).unwrap();
    assert_eq!([8192, 16384, 20480].map(|last| locks.growth(last)), [Some(true), None, Some(false)]);
    // MCL_FUTURE decides where nothing else has, and for a new mapping.
    locks.future = true;
    locks.insert_future(24576, 28672).unwrap();
    assert_eq!([8192, 16384, 20480, 24576].map(|last| locks.growth(last)), [Some(true), Some(true), Some(false), Some(true)]);
    // The latest call decides for its pages alone.
    locks.insert(8192, 12288).unwrap();
    assert_eq!(
        locks.ranges,
        [(4096, 8192, true), (8192, 12288, false), (12288, 16384, true), (20480, 24576, false), (24576, 28672, true)]
    );
    assert_eq!(locks.bytes(), 5 * 4096);
    locks.insert(4096, 28672).unwrap();
    assert_eq!(locks.ranges, [(4096, 28672, false)]);
}

/// Each insertion and each move finds the room that was made for it, and a page
/// keeps the way in which it was locked.
#[test]
fn reserved_room_holds_every_split() {
    const PAGE: u64 = 4096;
    // The way that each of some pages is locked, or that it is not.
    let ways = [None, Some(false), Some(true)];
    let page = |locks: &MemoryLocks, page: u64| {
        locks.ranges.iter().find(|r| r.0 <= page * PAGE && page * PAGE < r.1).map(|r| r.2)
    };
    for code in 0..3_u64.pow(5) {
        let before: Vec<_> = (0..5).map(|page| ways[(code / 3_u64.pow(page) % 3) as usize]).collect();
        let build = || {
            let mut locks = MemoryLocks::default();
            for (page, way) in before.iter().enumerate() {
                if let Some(way) = way {
                    locks.insert_as(page as u64 * PAGE, (page as u64 + 1) * PAGE, *way).unwrap();
                }
            }
            locks.ranges.shrink_to_fit();
            locks
        };
        for (start, end) in (0..5).flat_map(|start| (start + 1..=5).map(move |end| (start, end))) {
            for way in [false, true] {
                let mut locks = build();
                locks.reserve_split().unwrap();
                let room = locks.ranges.capacity();
                locks.insert_reserved_as(start * PAGE, end * PAGE, way).unwrap();
                assert_eq!(locks.ranges.capacity(), room);
                for (at, old) in before.iter().enumerate() {
                    let expected = if (start..end).contains(&(at as u64)) { Some(way) } else { *old };
                    assert_eq!(page(&locks, at as u64), expected, "{before:?} {start}..{end} {way}");
                }
                assert!(locks.ranges.windows(2).all(|two| two[0].1 < two[1].0 || (two[0].1 == two[1].0 && two[0].2 != two[1].2)));

                // A fixed target cut out of a mapping, and a new part around it.
                let mut locks = build();
                locks.insert_as(20 * PAGE, 40 * PAGE, way).unwrap();
                let (old, new) = (start * PAGE..end * PAGE, 25 * PAGE..32 * PAGE);
                locks.ranges.shrink_to_fit();
                locks.reserve_relocation(old.clone()).unwrap();
                let room = locks.ranges.capacity();
                locks.remove(new.start, new.end);
                locks.insert_reserved_as(new.start, new.end, way).unwrap();
                locks.relocate(old, new);
                assert_eq!(locks.ranges.capacity(), room);
                for at in 0..5 {
                    let gone = (start..end).contains(&at);
                    assert_eq!(page(&locks, at), if gone { None } else { before[at as usize] });
                    if gone {
                        assert_eq!(page(&locks, at - start + 25), before[at as usize].or(Some(way)));
                    }
                }
            }
        }
    }
}

#[test]
fn unmapping_and_clearing_release_charges_and_future_policy() {
    let mut locks = MemoryLocks::default();
    locks.insert(4096, 8192).unwrap();
    locks.insert(16384, 24576).unwrap();
    locks.reserve_split().unwrap();
    locks.remove(0, 20480);
    assert_eq!(locks.ranges, [(20480, 24576, false)]);
    assert_eq!([16384, 20480, 20481, 24576].map(|at| locks.end_of(at)), [None, Some(24576), Some(24576), None]);
    locks.future = true;
    locks.onfault = true;
    locks.clear();
    assert_eq!(locks.bytes(), 0);
    assert!(!locks.future && !locks.onfault);
}

#[test]
fn stack_growth_uses_reserved_capacity_and_merges_without_allocating() {
    let mut locks = MemoryLocks::default();
    assert!(!locks.can_insert(4096, 8192));
    assert_eq!(locks.insert_reserved(4096, 8192), Err(12));
    locks.reserve_split().unwrap();
    let capacity = locks.ranges.capacity();
    locks.insert_reserved(12288, 16384).unwrap();
    locks.insert_reserved(8192, 12288).unwrap();
    locks.insert_reserved(4096, 8192).unwrap();
    assert_eq!(locks.ranges, [(4096, 16384, false)]);
    assert_eq!(locks.ranges.capacity(), capacity);
}

/// Refuses what this thread asks of the heap while `REFUSE` is set.
struct Heap;
thread_local!(static REFUSE: Cell<bool> = const { Cell::new(false) });

// SAFETY: every call goes to the system allocator, or is refused with null.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSE.get() { core::ptr::null_mut() } else { unsafe { System.alloc(layout) } }
    }
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        unsafe { System.dealloc(block, layout) }
    }
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if REFUSE.get() { core::ptr::null_mut() } else { unsafe { System.realloc(block, layout, size) } }
    }
}

#[global_allocator]
static HEAP: Heap = Heap;

/// A growth of the stack from `bottom` down to `to`, which gets no memory.
fn grow_stack(locks: &mut MemoryLocks, to: u64, bottom: u64) {
    REFUSE.set(true);
    let found = locks.can_insert(to, bottom);
    let grown = locks.insert_future(to, bottom);
    REFUSE.set(false);
    assert!(found && grown.is_ok(), "no room for the stack at {to:#x} in {:?}", locks.ranges);
}

/// Defect: with mlockall(MCL_FUTURE | MCL_ONFAULT), an mlock in the middle of a
/// mapping took the last room, and the next growth of the stack was a SIGSEGV.
#[test]
fn a_stack_grows_after_a_lock_splits_a_mapping() {
    const PAGE: u64 = 4096;
    let mut locks = MemoryLocks::default();
    // sys_mlockall
    locks.reserve_split().unwrap();
    (locks.future, locks.onfault) = (true, true);
    // Two mappings apart from each other, as mmap records them.
    for start in [PAGE, 9 * PAGE] {
        locks.reserve_split().unwrap();
        locks.insert_future(start, start + 5 * PAGE).unwrap();
    }
    locks.insert(3 * PAGE, 4 * PAGE).unwrap();
    assert_eq!(locks.ranges.len(), 4);
    grow_stack(&mut locks, 99 * PAGE, 100 * PAGE);
    grow_stack(&mut locks, 90 * PAGE, 99 * PAGE);
    assert_eq!(locks.ranges.len(), 5);
}

/// In any order of the calls that change locks, given memory or refused it, the
/// stack can grow after each one, and a refused call changes nothing.
#[test]
fn a_stack_grows_after_any_calls() {
    const PAGE: u64 = 4096;
    const ARENA: u64 = 24;
    const TOP: u64 = 64;
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |limit: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) % limit
    };
    // For a step that may not be refused, as the call has made its first change.
    let late = |_| 0;
    let mut refused = 0;
    for _ in 0..4_000 {
        let mut locks = MemoryLocks::default();
        locks.reserve_split().unwrap();
        (locks.future, locks.onfault) = (true, below(2) == 0);
        let mut pages = [None; TOP as usize];
        let mut bottom = TOP;
        for _ in 0..40 {
            let start = below(ARENA);
            let end = start + 1 + below((ARENA - start).min(6));
            let (first, last) = (start * PAGE, end * PAGE);
            let mut after = pages;
            let on_fault = locks.onfault;
            // The least room that the calls before can have left.
            if below(2) == 0 {
                locks.ranges.shrink_to(locks.ranges.len() + 1);
            }
            REFUSE.set(below(3) == 0);
            let done = match below(8) {
                // mlock, there or on the end of the stack
                0 => {
                    after[start as usize..end as usize].fill(Some(false));
                    locks.insert(first, last)
                }
                1 if bottom < TOP => {
                    after[bottom as usize] = Some(false);
                    locks.insert(bottom * PAGE, (bottom + 1) * PAGE)
                }
                // munlock and munmap, there or on the end of the stack
                2 => {
                    after[start as usize..end as usize].fill(None);
                    locks.reserve_split().map(|()| locks.remove(first, last))
                }
                3 if bottom < TOP => {
                    after[bottom as usize] = None;
                    locks.reserve_split().map(|()| locks.remove(bottom * PAGE, (bottom + 1) * PAGE))
                }
                // mlockall(MCL_FUTURE), which copies the records
                4 => {
                    let mut copy = MemoryLocks::default();
                    let copied = locks.ranges.iter().try_for_each(|&(a, b, way)| copy.insert_as(a, b, way));
                    copied.and_then(|()| copy.reserve_split()).map(|()| {
                        (copy.future, copy.onfault) = (true, !on_fault);
                        locks = copy;
                    })
                }
                // mmap(MAP_FIXED | MAP_LOCKED), which replaces what is there
                5 => {
                    after[start as usize..end as usize].fill(Some(false));
                    locks.reserve_split().and_then(|()| {
                        locks.remove(first, last);
                        locks.insert_future(first, last).map_err(late)?;
                        locks.insert_reserved(first, last).map_err(late)
                    })
                }
                // A mapping that is published and then taken back
                6 => {
                    after[start as usize..end as usize].fill(None);
                    locks.reserve_split().and_then(|()| {
                        locks.remove(first, last);
                        locks.insert_future(first, last).map_err(late)?;
                        locks.try_remove(first, last).map_err(late)
                    })
                }
                // mremap(MREMAP_FIXED) to a place that it does not overlap
                _ => {
                    let to = ARENA + below(TOP / 2 - ARENA - (end - start));
                    let new = to * PAGE..(to + end - start) * PAGE;
                    for page in start..end {
                        let way = after[page as usize].take();
                        after[(to + page - start) as usize] = way.or(Some(on_fault));
                    }
                    locks.reserve_relocation(first..last).and_then(|()| locks.reserve_split()).and_then(|()| {
                        locks.remove(new.start, new.end);
                        locks.insert_reserved_as(new.start, new.end, on_fault).map_err(late)?;
                        locks.relocate(first..last, new);
                        Ok(())
                    })
                }
            };
            REFUSE.set(false);
            match done {
                Ok(()) => {
                    pages = after;
                    assert!(locks.ranges.len() < locks.ranges.capacity(), "no room is left in {:?}", locks.ranges);
                }
                Err(errno) => {
                    assert_eq!(errno, 12, "refused after the first change, in {:?}", locks.ranges);
                    refused += 1;
                }
            }
            // The first growth can take the room, and those after it extend it.
            for _ in 0..below(3) {
                let to = bottom - below(3).min(bottom - TOP / 2);
                grow_stack(&mut locks, to * PAGE, bottom * PAGE);
                pages[to as usize..bottom as usize].fill(Some(locks.onfault));
                bottom = to;
            }
            for (page, way) in pages.iter().enumerate() {
                let at = page as u64 * PAGE;
                let found = locks.ranges.iter().find(|r| r.0 <= at && at < r.1).map(|r| r.2);
                assert_eq!(found, *way, "page {page} in {:?}", locks.ranges);
            }
        }
    }
    assert!(refused > 1_000, "only {refused} calls were refused");
}
