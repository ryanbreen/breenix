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
    assert_eq!(locks.ranges, [(4096, 8192), (16384, 20480)]);
    locks.remove(18000, 18000);
    assert_eq!(locks.bytes(), 8192);
    locks.insert(8192, 16384).unwrap();
    assert_eq!(locks.ranges, [(4096, 20480)]);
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
        let ranges: Vec<_> = locks.ranges.iter().map(|&(start, end)| (start / PAGE, end / PAGE)).collect();
        assert_eq!(ranges, after, "{old:?} to {new:?}");
    }
}

#[test]
fn unmapping_and_clearing_release_charges_and_future_policy() {
    let mut locks = MemoryLocks::default();
    locks.insert(4096, 8192).unwrap();
    locks.insert(16384, 24576).unwrap();
    locks.reserve_split().unwrap();
    locks.remove(0, 20480);
    assert_eq!(locks.ranges, [(20480, 24576)]);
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
    assert_eq!(locks.ranges, [(4096, 16384)]);
    assert_eq!(locks.ranges.capacity(), capacity);
}
