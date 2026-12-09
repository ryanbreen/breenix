//! `memory::fork_share::leave_for_fault`: a fork leaves out only the
//! entries the child's own fault maps back to the same frame.

use crate::fork_share::{leave_for_fault, FileView, LeafVma};

const PAGE: u64 = 4096;
const VA: u64 = 0x40_0000;
const OWNER: u64 = 0xffff_0000_1234_5000;
const FILE: FileView = FileView { owner: OWNER, va: VA, pgoff: 3 };
const TEXT: LeafVma = LeafVma { shared: false, writable: false, file: Some(FILE) };

/// The address of file page `index` in `TEXT`.
fn at(index: u64) -> u64 {
    VA + (index - FILE.pgoff) * PAGE
}

#[test]
fn a_cache_page_of_a_read_only_private_file_mapping_is_left_for_the_childs_fault() {
    assert!(leave_for_fault(Some(&TEXT), at(3), false, (OWNER, 3)));
    assert!(leave_for_fault(Some(&TEXT), at(40), false, (OWNER, 40)));
}

#[test]
fn every_page_the_childs_fault_would_not_map_back_keeps_its_entry() {
    // A private copy, whose frame metadata names no cache.
    assert!(!leave_for_fault(Some(&TEXT), at(5), false, (0, 0)));
    // Another file's page, or this file's page for another offset.
    assert!(!leave_for_fault(Some(&TEXT), at(5), false, (OWNER + PAGE, 5)));
    assert!(!leave_for_fault(Some(&TEXT), at(5), false, (OWNER, 6)));
    // A writable descriptor.
    assert!(!leave_for_fault(Some(&TEXT), at(5), true, (OWNER, 5)));
    // A mapping that is writable or shared, an anonymous mapping or one
    // whose binding parks private copies (no file view), and an address in
    // no VMA.
    let writable = LeafVma { writable: true, ..TEXT };
    let shared = LeafVma { shared: true, ..TEXT };
    let unbound = LeafVma { file: None, ..TEXT };
    for vma in [&writable, &shared, &unbound] {
        assert!(!leave_for_fault(Some(vma), at(5), false, (OWNER, 5)));
    }
    assert!(!leave_for_fault(None, at(5), false, (OWNER, 5)));
    // An address below the binding's first page has no file index.
    assert!(!leave_for_fault(Some(&TEXT), VA - PAGE, false, (OWNER, 2)));
}
