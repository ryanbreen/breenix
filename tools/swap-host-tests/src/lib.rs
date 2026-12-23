//! Host tests for swap (K41): the parts of `kernel/src/memory/swap` that need
//! no hardware, compiled unchanged.
#![cfg(test)]
#![feature(allocator_api)]

extern crate alloc;

#[path = "../../../kernel/src/memory/swap/areas.rs"]
mod areas;
#[path = "../../../kernel/src/memory/swap/header.rs"]
mod header;
#[path = "../../../kernel/src/memory/swap/report.rs"]
mod report;
#[path = "../../../kernel/src/memory/swap/shadow.rs"]
mod shadow;
#[path = "../../../kernel/src/memory/swap/slots.rs"]
mod slots;

use areas::{Areas, Entry, Usage, MOST_AREAS};
use header::{last_page, request, Request, PAGE};
use shadow::Shadow;
use slots::Slots;

fn page(version: u32, last: u32, bad: u32, signature: &[u8; 10]) -> [u8; PAGE] {
    let mut page = [0; PAGE];
    for (index, word) in [version, last, bad].into_iter().enumerate() {
        page[1024 + 4 * index..][..4].copy_from_slice(&word.to_le_bytes());
    }
    page[PAGE - 10..].copy_from_slice(signature);
    page
}

/// swapon(2): EINVAL for a path without a valid swap signature.
#[test]
fn only_a_whole_swap_header_turns_on() {
    let bytes = 16 * PAGE as u64;
    let good = b"SWAPSPACE2";
    assert_eq!(last_page(&page(1, 15, 0, good), bytes), Some(15));
    assert_eq!(last_page(&page(1, 9, 0, good), bytes), Some(9), "an area smaller than its device");
    for (what, refused) in [
        ("zeros", [0; PAGE]),
        ("the old signature", page(1, 15, 0, b"SWAP-SPACE")),
        ("another version", page(2, 15, 0, good)),
        ("the other byte order", page(1u32.swap_bytes(), 15u32.swap_bytes(), 0, good)),
        ("no pages", page(1, 0, 0, good)),
        ("a page past the device", page(1, 16, 0, good)),
        ("the largest page number", page(1, u32::MAX, 0, good)),
        ("bad pages", page(1, 15, 1, good)),
    ] {
        assert_eq!(last_page(&refused, bytes), None, "{what}");
    }
}

#[test]
fn flags_give_a_priority_or_leave_it_to_the_kernel() {
    assert_eq!(request(0), Some(Request { priority: None, discard: false }));
    // Without SWAP_FLAG_PREFER the priority bits are ignored.
    assert_eq!(request(5), Some(Request { priority: None, discard: false }));
    assert_eq!(request(0x8000), Some(Request { priority: Some(0), discard: false }));
    assert_eq!(request(0xffff), Some(Request { priority: Some(32767), discard: false }));
    assert_eq!(request(0x1_8005), Some(Request { priority: Some(5), discard: true }));
    assert_eq!(request(0x2_0000), None);
    assert_eq!(request(1 << 31), None);
}

#[test]
fn a_slot_is_given_out_again_only_after_its_last_reference() {
    let mut slots = Slots::new(3).unwrap();
    assert_eq!(slots.total(), 3);
    let first = slots.take(70).unwrap();
    assert_ne!(first, 0, "slot 0 is the header");
    let others = [slots.take(71).unwrap(), slots.take(72).unwrap()];
    assert_eq!(slots.take(73), None, "the area is full");
    // The process gives the page up while its write is still going out, so the
    // slot stays: a new page there could be overwritten by the old one.
    assert_eq!(slots.release(first), None);
    assert_eq!((slots.used(), slots.framed()), (3, 3));
    assert_eq!(slots.take(73), None);
    assert_eq!(slots.written(first), 70);
    assert_eq!(slots.release(first), None);
    assert_eq!((slots.used(), slots.framed()), (2, 2));
    assert_eq!(slots.take(74), Some(first));
    // A read in progress keeps a written slot too.
    let slot = others[0];
    slots.written(slot);
    let _ = slots.release(slot);
    assert!(slots.hold(slot));
    assert_eq!(slots.frame(slot), None);
    assert_eq!(slots.release(slot), None);
    assert_eq!(slots.take(75), None);
    assert_eq!(slots.release(slot), None);
    assert_eq!(slots.take(75), Some(slot));
}

/// A failed write must lose no page: the frame backs the slot until the page
/// comes back, and is then the caller's to free.
#[test]
fn a_failed_write_leaves_the_page_in_its_frame() {
    let mut slots = Slots::new(1).unwrap();
    let slot = slots.take(9).unwrap();
    assert_eq!(slots.release(slot), None, "the write ended without `written`");
    assert_eq!(slots.frame(slot), Some(9));
    assert_eq!(slots.release(slot), Some(9));
    assert_eq!((slots.used(), slots.framed()), (0, 0));
}

#[test]
fn references_and_frames_stop_at_what_a_word_holds() {
    let mut slots = Slots::new(1).unwrap();
    assert_eq!(slots.take(1 << 40), None);
    assert_eq!(slots.take(0), None);
    let slot = slots.take((1 << 40) - 1).unwrap();
    assert_eq!(slots.frame(slot), Some((1 << 40) - 1));
    let mut held = 2;
    while slots.hold(slot) {
        held += 1;
    }
    assert_eq!(held, (1 << 24) - 1);
    assert_eq!(slots.frame(slot), Some((1 << 40) - 1));
    for _ in 1..held {
        assert_eq!(slots.release(slot), None);
    }
    assert_eq!(slots.release(slot), Some((1 << 40) - 1));
}

fn add(areas: &mut Areas<&'static str>, name: &'static str, last: u32, priority: Option<i32>) -> usize {
    areas.add(name, Slots::new(last).unwrap(), priority).ok().unwrap()
}

/// swapon(2): the highest priority first, the same priority in turn, and a
/// default lower than the priorities already there.
#[test]
fn pages_go_to_the_highest_priority_and_take_equal_ones_in_turn() {
    let mut areas = Areas::new();
    let low = add(&mut areas, "low", 4, None);
    let lower = add(&mut areas, "lower", 4, None);
    let left = add(&mut areas, "left", 2, Some(5));
    let right = add(&mut areas, "right", 2, Some(5));
    let priorities: Vec<i32> = areas.iter().map(|(_, area)| area.priority).collect();
    assert_eq!(priorities, [-1, -2, 5, 5]);
    let mut taken = [0; 4];
    let order: Vec<usize> = (1..=6).map(|frame| areas.take(frame).unwrap().area()).collect();
    for &area in &order {
        taken[area] += 1;
    }
    assert_eq!((taken[left], taken[right], taken[low], taken[lower]), (2, 2, 2, 0), "{order:?}");
    assert_ne!(order[0], order[1], "equal priorities take turns");
    areas.set_draining(low, true);
    assert!(areas.get(low).unwrap().closed() && !areas.get(lower).unwrap().closed());
    assert_eq!(areas.take(7).unwrap().area(), lower, "a closed area takes no page");
    assert_eq!(areas.room(), 3);
    assert_eq!(areas.totals(), [12, 7, 7]);
}

/// A swapoff that fails leaves the area on as before, and an area whose device
/// refused a write must not take pages again because of it.
#[test]
fn a_failed_swapoff_does_not_reopen_an_area_that_lost_a_write() {
    let mut areas = Areas::new();
    let index = add(&mut areas, "disk", 4, None);
    areas.set_draining(index, true);
    areas.set_draining(index, false);
    assert!(areas.take(1).is_some());
    areas.set_draining(index, true);
    areas.set_failed(index);
    areas.set_draining(index, false);
    assert!(areas.get(index).unwrap().closed());
    assert_eq!((areas.take(2), areas.room()), (None, 0));
}

#[test]
fn an_area_goes_only_when_it_is_empty_and_thirty_two_fit() {
    let mut areas = Areas::new();
    let index = add(&mut areas, "only", 4, None);
    let entry = areas.take(3).unwrap();
    assert_eq!(areas.get(index).unwrap().usage(), Usage { total: 4, used: 1, priority: -1 });
    assert!(areas.remove(index).is_none());
    areas.written(entry);
    assert_eq!(areas.release(entry), None);
    assert!(areas.remove(index).is_none());
    assert_eq!(areas.release(entry), None);
    assert_eq!(areas.remove(index).unwrap().device, "only");
    assert_eq!(areas.totals(), [0; 3]);
    for _ in 0..MOST_AREAS {
        add(&mut areas, "one", 1, None);
    }
    let refused = areas.add("one more", Slots::new(1).unwrap(), None);
    assert_eq!(refused.err().unwrap().0, "one more");
}

fn entries(areas: &mut Areas<&'static str>, count: u64) -> Vec<Entry> {
    (1..=count).map(|frame| areas.take(frame).unwrap()).collect()
}

const MIB: u64 = 1 << 20;

#[test]
fn a_shadow_finds_its_pages_in_order_and_ends_empty() {
    let mut areas = Areas::new();
    add(&mut areas, "disk", 64, None);
    let entries = entries(&mut areas, 5);
    // Either side of a 2 MiB edge, far apart, and out of order.
    let places = [0x7000_0000_0000, 2 * MIB - 4096, 2 * MIB, 40 * MIB + 0x3000, 40 * MIB + 0x5000];
    let mut shadow = Shadow::new();
    assert!(shadow.is_empty() && shadow.get(0).is_none() && shadow.next(0, u64::MAX).is_none());
    for (&place, &entry) in places.iter().zip(&entries) {
        shadow.insert(place, entry, &mut None).unwrap();
    }
    assert_eq!(shadow.pages(), 5);
    for (&place, &entry) in places.iter().zip(&entries) {
        assert_eq!(shadow.get(place + 0xfff), Some(entry), "any byte of the page");
        assert_eq!(shadow.get(place + 0x1000).is_some(), places.contains(&(place + 0x1000)));
    }
    let mut seen = Vec::new();
    let mut from = 0;
    while let Some((address, entry)) = shadow.next(from, u64::MAX) {
        seen.push((address, entry));
        from = address + 4096;
    }
    let mut sorted: Vec<_> = places.into_iter().zip(entries.iter().copied()).collect();
    sorted.sort_by_key(|&(place, _)| place);
    assert_eq!(seen, sorted);
    assert_eq!(shadow.next(2 * MIB + 4096, 40 * MIB), None, "nothing before the end");
    assert_eq!(shadow.pages_in(2 * MIB, 40 * MIB + 0x5000), 2);
    assert_eq!(shadow.pages_in(0, u64::MAX), 5);
    assert_eq!(areas.frame(entries[0]), Some(1), "a page is in its frame until it is written");
    assert_eq!(entries[4].page(), 5, "slot 0 is the header");

    let mut gone = Vec::new();
    shadow.clear(2 * MIB, 40 * MIB + 0x5000, |entry| gone.push(entry));
    assert_eq!(gone, [entries[2], entries[3]]);
    assert_eq!(shadow.remove(2 * MIB - 4096), Some(entries[1]));
    assert_eq!(shadow.remove(2 * MIB - 4096), None);
    assert_eq!(shadow.pages(), 2);
    gone.clear();
    let mut steps = u32::MAX;
    while !shadow.is_empty() {
        shadow.clear_last(&mut steps, |entry| {
            gone.push(entry);
            false
        });
    }
    assert_eq!(gone, [entries[0], entries[4]]);
}

/// A process that exits after failed writes gives a frame back with each entry.
/// A teardown step frees no more frames than its budget.
#[test]
fn a_teardown_step_stops_at_its_budget_of_frames() {
    let mut areas = Areas::new();
    add(&mut areas, "disk", 600, None);
    let mut shadow = Shadow::new();
    for (index, entry) in entries(&mut areas, 600).into_iter().enumerate() {
        shadow.insert(index as u64 * 4096, entry, &mut None).unwrap();
    }
    let mut freed = 0;
    let mut steps = 0;
    while !shadow.is_empty() {
        let (mut budget, before) = (64, freed);
        while budget != 0 && !shadow.is_empty() {
            shadow.clear_last(&mut budget, |_| {
                freed += 1;
                true
            });
        }
        assert!(freed - before <= 64, "{} frames in one step", freed - before);
        steps += 1;
    }
    assert_eq!((freed, shadow.pages()), (600, 0));
    assert!(steps <= 11, "{steps} steps");
}

/// Fork: the child refers to the slots its parent does, except in the ranges
/// it does not inherit, and each side's pages outlive the other's.
#[test]
fn a_fork_shares_slots_and_either_side_can_leave_first() {
    let mut areas = Areas::new();
    let area = add(&mut areas, "disk", 8, None);
    let mut parent = Shadow::new();
    for (index, entry) in entries(&mut areas, 3).into_iter().enumerate() {
        areas.written(entry);
        let _ = areas.release(entry);
        parent.insert(index as u64 * 4096, entry, &mut None).unwrap();
    }
    let mut child = Shadow::new();
    child.copy_from(&parent, |address| address == 4096, |entry| areas.hold(entry)).unwrap();
    assert_eq!((child.pages(), child.get(4096)), (2, None));
    assert_eq!(child.get(8192), parent.get(8192));
    parent.clear(0, u64::MAX, |entry| assert_eq!(areas.release(entry), None));
    assert_eq!(areas.totals()[1], 2, "the child still has its pages");
    child.clear(0, u64::MAX, |entry| assert_eq!(areas.release(entry), None));
    assert!(areas.remove(area).is_some());

    // A reference that cannot be taken leaves no entry that would give it up.
    let mut half = Shadow::new();
    let mut source = Shadow::new();
    add(&mut areas, "disk", 8, None);
    for (index, entry) in entries(&mut areas, 2).into_iter().enumerate() {
        source.insert(index as u64 * 4096, entry, &mut None).unwrap();
    }
    let mut left = 1;
    let copied = half.copy_from(&source, |_| false, |_| {
        left -= 1;
        left >= 0
    });
    assert!(copied.is_err());
    assert_eq!(half.pages(), 1);
}

/// proc(5) shows the columns; their widths were observed on the reference
/// system: a name padded to 40, and tabs to the next column of 16.
#[test]
fn proc_swaps_has_the_reference_columns() {
    let mut text = String::new();
    report::heading(&mut text).unwrap();
    report::line(&mut text, "/dev/disk1p2", 262143, 3, -1).unwrap();
    report::line(&mut text, "/dev/loop0", 25_000_000, 2_500_000, 5).unwrap();
    assert_eq!(
        text,
        "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n\
         /dev/disk1p2                            partition\t1048572\t\t12\t\t-1\n\
         /dev/loop0                              partition\t100000000\t10000000\t5\n"
    );
}
