//! The profiling instrument's image records (`kernel/src/profile/images.rs`).
//!
//! Review of #3397: a mapping recorded again kept one record at its latest
//! time, merged with any earlier record of the same mapping. For mappings
//! A, then B, then A again at one address, the first A's record moved past
//! B's, so a sample from the first A resolved to B. A record now merges only
//! into the latest record of its process at that address.
//!
//! Run: scripts/run-structure-tests.sh profile_images
#[path = "../kernel/src/profile/images.rs"]
// The kernel uses the rest of the module (`KEPT`).
#[allow(dead_code)]
mod images;

use images::{merge_slot, Image, ENDED};

const TEXT: (u64, u64) = (0x10000, 0x12000);

fn image(ts: u64, pid: u32, (start, end): (u64, u64), ino: u64) -> Image {
    Image { ts, begin: ts, pid, prot: 5, start, end, pgoff: 0, mount: 1, ino }
}

#[test]
fn a_record_merges_into_the_same_mapping_recorded_last() {
    let a = image(1, 7, TEXT, 42);
    assert_eq!(merge_slot(&[a], &image(3, 7, TEXT, 42)), Some(0));
    // Another mapping of the process elsewhere, or a mapping of another
    // process at this address, is no reuse of the address.
    let elsewhere = image(2, 7, (0x30000, 0x31000), 50);
    assert_eq!(merge_slot(&[a, elsewhere], &image(3, 7, TEXT, 42)), Some(0));
    let other_process = image(2, 8, TEXT, 50);
    assert_eq!(merge_slot(&[a, other_process], &image(3, 7, TEXT, 42)), Some(0));
}

#[test]
fn a_mapping_back_at_a_reused_address_is_a_new_record() {
    // A, then B, then A again at the same address in one process.
    let records = [image(1, 7, TEXT, 42), image(2, 7, TEXT, 50)];
    assert_eq!(merge_slot(&records, &image(3, 7, TEXT, 42)), None);
    // B covering only part of A's range still separates A's two lifetimes.
    let records = [image(1, 7, TEXT, 42), image(2, 7, (0x11000, 0x13000), 50)];
    assert_eq!(merge_slot(&records, &image(3, 7, TEXT, 42)), None);
}

#[test]
fn an_in_place_record_never_merges_into_a_change() {
    // A change's record says the mapping was gone by its end; the mapping in
    // place again afterwards is a new record, not the change's.
    let mut changed = image(2, 7, TEXT, 42);
    changed.begin = 1;
    changed.prot |= ENDED;
    assert_eq!(merge_slot(&[changed], &image(3, 7, TEXT, 42)), None);
}
