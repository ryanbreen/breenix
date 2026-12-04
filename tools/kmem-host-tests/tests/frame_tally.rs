//! The boot oracles' frame tally set (DEV-242(3a)), driven through the
//! kernel's own `frame_tally_core.rs`: a frame claimed and not returned stays
//! counted, a returned slot does not hide a later frame, and a full set fails
//! instead of undercounting.

use std::sync::Arc;
use std::thread;

#[path = "../../../kernel/src/memory/frame_tally_core.rs"]
mod frame_tally_core;

use frame_tally_core::TallySet;

#[test]
fn a_frame_claimed_and_not_returned_stays_live() {
    let set: TallySet<64> = TallySet::new();
    for pfn in 100..110 {
        set.insert(pfn, 3);
    }
    for pfn in 100..109 {
        assert_eq!(set.remove(pfn), Some(3));
    }
    let reading = set.reading();
    assert_eq!(reading.live(), 1);
    let mut kept = [(0, 0); 4];
    assert_eq!(set.live_frames(&mut kept), 1);
    assert_eq!(kept[0], (109, 3));
}

#[test]
fn a_frame_the_set_never_held_is_not_removed() {
    let set: TallySet<64> = TallySet::new();
    set.insert(7, 1);
    assert_eq!(set.remove(8), None);
    assert_eq!(set.remove(7), Some(1));
    assert_eq!(set.remove(7), None);
    set.note_foreign(5);
    let reading = set.reading();
    assert_eq!(
        (reading.live(), reading.foreign[5], reading.net()),
        (0, 1, -1)
    );
}

#[test]
fn returned_slots_keep_later_frames_reachable() {
    // A full set: frames placed past their home slot form probe chains through
    // other frames' slots. Returning the first must not cut a chain, and a
    // later claim reuses the returned slot.
    let set: TallySet<6> = TallySet::new();
    let frames: Vec<u64> = (0..6).collect();
    for &pfn in &frames {
        set.insert(pfn, 0);
    }
    assert_eq!(set.remove(frames[0]), Some(0));
    for &pfn in &frames[1..] {
        assert_eq!(
            set.remove(pfn),
            Some(0),
            "frame {pfn} unreachable after an earlier return"
        );
    }
    for round in 0..100u64 {
        set.insert(1000 + round, 2);
        assert_eq!(set.remove(1000 + round), Some(2));
    }
    let reading = set.reading();
    assert!(!reading.overflowed);
    assert_eq!(reading.live(), 0);
}

#[test]
fn a_full_set_reports_overflow() {
    let set: TallySet<4> = TallySet::new();
    for pfn in 0..5 {
        set.insert(pfn, 0);
    }
    assert!(set.reading().overflowed);
    set.clear();
    let reading = set.reading();
    assert!(!reading.overflowed);
    assert_eq!(reading.live(), 0);
}

#[test]
fn returns_from_other_threads_balance_the_owners_claims() {
    let set: Arc<TallySet<4096>> = Arc::new(TallySet::new());
    for pfn in 0..2000 {
        set.insert(pfn, (pfn % 8) as usize);
    }
    let workers: Vec<_> = (0..4u64)
        .map(|worker| {
            let set = Arc::clone(&set);
            thread::spawn(move || {
                for pfn in (worker..2000).step_by(4) {
                    if pfn != 1234 {
                        assert!(set.remove(pfn).is_some());
                    }
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    let reading = set.reading();
    assert_eq!(reading.live(), 1);
    assert_eq!(reading.kept(1234 % 8), 1);
}

#[test]
fn a_released_structure_page_that_is_not_returned_shows() {
    // Three window-structure pages claimed: one installed and kept, one
    // released and returned, one released and not returned (the leak).
    const STRUCTURE: usize = 8;
    let set: TallySet<64> = TallySet::new();
    for pfn in [10, 11, 12] {
        set.insert(pfn, STRUCTURE);
    }
    set.note_structure_release(11);
    assert_eq!(set.remove(11), Some(STRUCTURE));
    set.note_structure_release(12);
    // A page the window did not claim is not counted as its release.
    set.note_structure_release(99);
    let reading = set.reading();
    assert_eq!(reading.kept(STRUCTURE), 2);
    assert_eq!(reading.structure_released, 2);
    assert_eq!(
        reading.structure_released - reading.returned[STRUCTURE],
        1,
        "1 released page was not returned"
    );
}
