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
#[path = "../../../kernel/src/memory/swap/retry.rs"]
mod retry;
#[path = "../../../kernel/src/memory/swap/shadow.rs"]
mod shadow;
#[path = "../../../kernel/src/memory/swap/slots.rs"]
mod slots;

use areas::{Areas, Entry, Usage, MOST_AREAS};
use header::{last_page, request, Request, PAGE};
use shadow::{hold_page, NoMemory, Shadow, Spare};
use std::collections::BTreeMap;
use std::sync::Mutex;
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
    assert_eq!(request(0x8_0000), None);
    assert_eq!(request(1 << 31), None);
}

/// swapon(8), --discard: `once` is the whole area at swapon, `pages` is freed
/// pages alone, and without a policy it is both. The flags are what our swapon
/// sends for each.
#[test]
fn a_discard_policy_says_whether_the_whole_area_goes() {
    for (flags, priority, discard) in [
        (0x1_0000, None, true),
        (0x3_0000, None, true),
        (0x5_0000, None, false),
        (0x7_0000, None, true),
        (0x5_8005, Some(5), false),
        // A policy says how to discard, not to do it.
        (0x2_0000, None, false),
    ] {
        assert_eq!(request(flags), Some(Request { priority, discard }), "{flags:#x}");
    }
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
    assert_eq!((slots.used(), slots.cached()), (3, 0));
    assert_eq!(slots.take(73), None);
    assert_eq!(slots.written(first), 70);
    assert_eq!(slots.release(first), None);
    assert_eq!((slots.used(), slots.cached()), (2, 0));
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
    assert_eq!(slots.cached(), 0, "the device does not have the page");
    assert_eq!(slots.release(slot), Some(9));
    assert_eq!((slots.used(), slots.cached()), (0, 0));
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
    assert_eq!(held, (1 << 23) - 1);
    assert_eq!(slots.frame(slot), Some((1 << 40) - 1));
    for _ in 1..held {
        assert_eq!(slots.release(slot), None);
    }
    assert_eq!(slots.release(slot), Some((1 << 40) - 1));
}

/// swapoff(2) reads a page that several processes have once, and lends them the
/// one frame, or it could need as many frames as there are processes.
#[test]
fn a_slot_read_back_keeps_its_frame_for_the_others() {
    let mut slots = Slots::new(1).unwrap();
    let slot = slots.take(9).unwrap();
    slots.written(slot);
    assert_eq!((slots.frame(slot), slots.references(slot)), (None, 2));
    slots.refill(slot, 12);
    assert_eq!((slots.frame(slot), slots.cached()), (Some(12), 1));
    assert_eq!(slots.release(slot), None, "one is left");
    assert_eq!(slots.release(slot), Some(12), "the slot gives its frame up at the end");
    assert_eq!((slots.used(), slots.cached()), (0, 0));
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
    assert_eq!(areas.totals(), [12, 7, 0]);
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
    assert_eq!(areas.draining(), Some(index));
    areas.set_failed(index);
    areas.set_draining(index, false);
    assert!(areas.get(index).unwrap().closed());
    assert_eq!((areas.take(2), areas.room(), areas.draining()), (None, 0, None));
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

/// swapoff(2) puts a page it has read back in a frame, for the other processes
/// that have it. The last of them gives that frame up.
#[test]
fn a_page_several_processes_have_goes_through_one_frame() {
    let mut areas = Areas::new();
    let index = add(&mut areas, "disk", 4, None);
    let entry = areas.take(7).unwrap();
    assert!(areas.hold(entry), "a fork's child");
    assert_eq!(areas.written(entry), 7);
    assert_eq!(areas.release(entry), None, "the write's reference");
    assert_eq!((areas.frame(entry), areas.references(entry)), (None, 2));

    areas.set_draining(index, true);
    assert_eq!(areas.draining(), Some(index));
    areas.refill(entry, 9);
    assert_eq!((areas.frame(entry), areas.totals()), (Some(9), [4, 1, 1]));
    assert_eq!(areas.release(entry), None);
    assert_eq!(areas.release(entry), Some(9));
    assert_eq!(areas.totals(), [4, 0, 0]);
}

/// A swapoff(2) that fails takes those frames back, and no others: a page whose
/// write failed is in its frame alone.
#[test]
fn a_swapoff_that_fails_takes_back_the_frames_it_gave() {
    let mut areas = Areas::new();
    let index = add(&mut areas, "disk", 1000, None);
    let entries = entries(&mut areas, 1000);
    for at in [2, 700, 999] {
        areas.written(entries[at]);
        areas.refill(entries[at], 5000 + at as u64);
    }
    assert_eq!(areas.totals(), [1000, 1000, 3], "the pages the device has too");
    let (mut frames, mut from) = (Vec::new(), 0);
    loop {
        let (frame, more) = areas.unfill(index, &mut from);
        frames.extend(frame);
        if !more {
            break;
        }
    }
    assert_eq!(frames, [5002, 5700, 5999]);
    assert_eq!(areas.totals(), [1000, 1000, 0]);
    assert_eq!((areas.frame(entries[2]), areas.references(entries[2])), (None, 2));
    assert_eq!(areas.frame(entries[3]), Some(4));
}

#[test]
fn an_area_short_of_memory_gets_no_page_and_the_next_one_does() {
    let mut areas = Areas::new();
    let first = add(&mut areas, "first", 4, Some(9));
    let next = add(&mut areas, "next", 4, None);
    areas.set_short(1 << first);
    assert_eq!(areas.take(1).unwrap().area(), next);
    assert_eq!(areas.room(), 7, "it can have pages again later");
    areas.set_short(0);
    assert_eq!(areas.take(2).unwrap().area(), first);
}

const MIB: u64 = 1 << 20;

/// Memory set aside carries a page into a new part of the table.
#[test]
fn spare_memory_is_used_and_filled_again() {
    let mut areas = Areas::new();
    add(&mut areas, "disk", 2, None);
    let entries = entries(&mut areas, 2);
    let (mut shadow, mut spare) = (Shadow::new(), Spare::default());
    for (index, &entry) in entries.iter().enumerate() {
        spare.fill();
        shadow.insert((index as u64) << 40, entry, &mut spare).unwrap();
        assert_eq!(shadow.get((index as u64) << 40), Some(entry));
    }
}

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
        shadow.insert(place, entry, &mut Spare::default()).unwrap();
    }
    assert_eq!(shadow.pages(), 5);
    for (&place, &entry) in places.iter().zip(&entries) {
        assert_eq!(shadow.get(place + 0xfff), Some(entry), "any byte of the page");
        assert_eq!(shadow.get(place + 0x1000).is_some(), places.contains(&(place + 0x1000)));
    }
    assert_eq!(shadow.get(1 << 48), None);
    assert_eq!(shadow.next(1 << 48, u64::MAX), None);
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
        shadow.clear_some(&mut steps, |entry| {
            gone.push(entry);
            false
        });
    }
    assert_eq!(gone, [entries[4], entries[0]]);
}

/// A process that exits after failed writes gives a frame back with each entry.
/// A teardown step frees no more frames than its budget.
#[test]
fn a_teardown_step_stops_at_its_budget_of_frames() {
    let mut areas = Areas::new();
    add(&mut areas, "disk", 600, None);
    let mut shadow = Shadow::new();
    for (index, entry) in entries(&mut areas, 600).into_iter().enumerate() {
        shadow.insert(index as u64 * 4096, entry, &mut Spare::default()).unwrap();
    }
    let mut freed = 0;
    let mut steps = 0;
    while !shadow.is_empty() {
        let (mut budget, before) = (64, freed);
        while budget != 0 && !shadow.is_empty() {
            shadow.clear_some(&mut budget, |_| {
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

/// Pages far apart have a table each, which a teardown step pays for too.
#[test]
fn a_teardown_step_stops_at_its_budget_of_tables() {
    let mut areas = Areas::new();
    add(&mut areas, "disk", 100, None);
    let mut shadow = Shadow::new();
    for (index, entry) in entries(&mut areas, 100).into_iter().enumerate() {
        shadow.insert((index as u64) << 30, entry, &mut Spare::default()).unwrap();
    }
    let mut budget = 40;
    shadow.clear_some(&mut budget, |_| false);
    assert_eq!((budget, shadow.pages()), (0, 61));
}

/// The table has the pages a map of them would, whatever the order they come
/// and go in and however far apart they are.
#[test]
fn a_shadow_agrees_with_a_map() {
    let mut areas = Areas::new();
    add(&mut areas, "disk", 4096, None);
    let mut free = entries(&mut areas, 4096);
    let (mut shadow, mut map) = (Shadow::new(), BTreeMap::new());
    // xorshift64: the same steps each time.
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    };
    for step in 0..20_000 {
        // Near pages, and ones that differ at each level of the table.
        let far = [21, 30, 39][random(3) as usize];
        let address = random(4) << far | random(8) << 21 | random(512) << 12;
        match random(8) {
            0..5 => {
                if map.contains_key(&address) {
                    continue;
                }
                let Some(entry) = free.pop() else { continue };
                shadow.insert(address, entry, &mut Spare::default()).unwrap();
                map.insert(address, entry);
            }
            5 => {
                let entry = map.remove(&address);
                assert_eq!(shadow.remove(address), entry, "step {step}");
                free.extend(entry);
            }
            6 => {
                let next = map.range(address..).next().map(|(&address, &entry)| (address, entry));
                assert_eq!(shadow.next(address, u64::MAX), next, "step {step}");
            }
            _ => {
                let end = address + (1 << [13, 22, 31][random(3) as usize]);
                let there: Vec<u64> = map.range(address..end).map(|(&address, _)| address).collect();
                assert_eq!(shadow.pages_in(address, end), there.len() as u64, "step {step}");
                let gone: Vec<Entry> = there.iter().map(|address| map.remove(address).unwrap()).collect();
                let mut cleared = Vec::new();
                shadow.clear(address, end, |entry| cleared.push(entry));
                assert_eq!(cleared, gone, "step {step}");
                free.extend(gone);
            }
        }
        assert_eq!(shadow.pages(), map.len() as u64);
    }
    assert!(!map.is_empty(), "the steps left no page to compare");
    let mut rest = Vec::new();
    shadow.clear(0, u64::MAX, |entry| rest.push(entry));
    assert_eq!(rest, map.into_values().collect::<Vec<_>>());
}

/// mremap(2) moves a mapping whose pages are in swap, once it has the memory
/// for it: the entries keep their slots, and no more memory is asked for.
#[test]
fn a_moved_range_keeps_its_entries() {
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    let offsets = [0, 4096, 2 * MIB - 4096, 2 * MIB, 3 * MIB, GIB - 4096, GIB, 600 * GIB];
    let end = 601 * GIB;
    for (from, to) in [(0, 700 * GIB), (4096, 5000 * GIB + 7 * 4096), (5000 * GIB - 4096, 3 * MIB)] {
        let mut areas = Areas::new();
        add(&mut areas, "disk", 63, None);
        let entries: Vec<Entry> = offsets.iter().map(|_| areas.take(7).unwrap()).collect();
        let outside = areas.take(7).unwrap();
        let mut shadow = Shadow::new();
        for (&offset, &entry) in offsets.iter().zip(&entries) {
            shadow.insert(from + offset, entry, &mut Spare::default()).unwrap();
        }
        shadow.insert(from + end, outside, &mut Spare::default()).unwrap();
        let room = shadow.room_to_shift(from, from + end, to).ok().unwrap();
        shadow.shift(from, from + end, to, room);
        assert_eq!(shadow.pages(), offsets.len() as u64 + 1);
        for (&offset, &entry) in offsets.iter().zip(&entries) {
            assert_eq!(shadow.get(to + offset), Some(entry), "{from:#x} to {to:#x}, {offset:#x}");
            assert_eq!(shadow.get(from + offset), None);
        }
        assert_eq!(shadow.get(from + end), Some(outside));
        shadow.clear(0, u64::MAX, |_| ());
    }
}

/// mlock(2) or futex(2) looks for a page as another thread's fault brings it
/// back. The fault runs whole between the lookup and its reference if the lock
/// lets it, and would free the slot that the reference is about to be to.
#[test]
fn a_lookup_refers_to_the_slot_before_another_thread_can_free_it() {
    let mut areas = Areas::new();
    add(&mut areas, "disk", 1, None);
    let entry = areas.take(7).unwrap();
    areas.written(entry);
    assert_eq!(areas.release(entry), None, "the write's reference");
    let shadow = Mutex::new(Shadow::new());
    shadow.lock().unwrap().insert(4096, entry, &mut Spare::default()).unwrap();
    let fault = |areas: &mut Areas<&'static str>| {
        let Ok(mut shadow) = shadow.try_lock() else { return false };
        let _ = areas.release(shadow.remove(4096).unwrap());
        true
    };

    let held = hold_page(shadow.lock().unwrap(), |shadow| Some(&**shadow), 4096, |entry| {
        fault(&mut areas);
        areas.hold(entry)
    });
    assert_eq!(held, Some(true));
    assert!(fault(&mut areas), "the lookup kept the lock");
    assert_eq!(areas.references(entry), 1, "the lookup's own is left");
    assert_eq!(hold_page(shadow.lock().unwrap(), |shadow| Some(&**shadow), 4096, |_| ()), None);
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
        parent.insert(index as u64 * 4096, entry, &mut Spare::default()).unwrap();
    }
    let mut child = Shadow::new();
    let hold = |entry| if areas.hold(entry) { Ok(()) } else { Err(NoMemory) };
    child.copy_from(&parent, |address| address == 4096, hold).unwrap();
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
        source.insert(index as u64 * 4096, entry, &mut Spare::default()).unwrap();
    }
    let mut left = 1;
    let copied = half.copy_from(&source, |_| false, |_| {
        left -= 1;
        if left >= 0 { Ok(()) } else { Err(NoMemory) }
    });
    assert_eq!(copied, Err(NoMemory));
    assert_eq!(half.pages(), 1);
}

/// proc(5) shows the columns; their widths were observed on the reference
/// system: a name padded to 40, and tabs to the next column of 16.
#[test]
fn proc_swaps_has_the_reference_columns() {
    let mut text = String::new();
    report::heading(&mut text).unwrap();
    report::line(&mut text, "/dev/disk1p2", false, 262143, 3, -1).unwrap();
    report::line(&mut text, "/dev/loop0", false, 25_000_000, 2_500_000, 5).unwrap();
    report::line(&mut text, "/var/sw", true, 16383, 0, -2).unwrap();
    assert_eq!(
        text,
        "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n\
         /dev/disk1p2                            partition\t1048572\t\t12\t\t-1\n\
         /dev/loop0                              partition\t100000000\t10000000\t5\n\
         /var/sw                                 file\t\t65532\t\t0\t\t-2\n"
    );
}

/// With memory full and pages that could go to swap, an open of
/// /proc/self/status got ENOMEM, as only a fault waited for `swapd`.
#[test]
fn an_open_of_a_proc_file_that_finds_no_memory_is_made_again() {
    const MOST: u32 = 4;
    // The pass after which there is memory, and what the open then gives.
    for (enough_after, opened) in [(0, true), (1, true), (MOST, true), (MOST + 1, false)] {
        let (mut waits, mut opens) = (0, 0);
        let free = std::cell::Cell::new(enough_after == 0);
        let result = retry::again(
            |result: &Result<u32, i32>| *result == Err(12),
            || {
                if waits == MOST {
                    return false;
                }
                waits += 1;
                free.set(waits == enough_after);
                true
            },
            || {
                opens += 1;
                if free.get() { Ok(3) } else { Err(12) }
            },
        );
        assert_eq!(result, if opened { Ok(3) } else { Err(12) }, "memory after {enough_after} passes");
        assert_eq!((waits, opens), (enough_after.min(MOST), enough_after.min(MOST) + 1));
    }
    // Another error is not made again.
    let result = retry::again(|result| *result == Err(12), || panic!("waited"), || Err::<u32, _>(2));
    assert_eq!(result, Err(2));

    // The kernel's open goes that way.
    let source = include_str!("../../../kernel/src/syscall/fs.rs");
    assert!(source.contains("crate::memory::swap::again(refused, || open_procfs(path, flags, through, opened))"));
    assert_eq!(source.matches("open_procfs(").count(), 2, "an open of a proc file goes round the wait");
}
