//! The process table under an allocator that refuses (kernel/src/process/rows.rs).
#![feature(allocator_api)]

extern crate alloc;

#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;

#[allow(dead_code)] // The table uses only the error.
#[path = "../../../kernel/src/task/fallible.rs"]
mod fallible;
mod task {
    pub(crate) use crate::fallible;
}

#[path = "../../../kernel/src/process/rows.rs"]
mod rows;

use fallible::NoMemory;
use rows::Rows;
use std::collections::BTreeMap;

/// Whether `run` finishes without asking for memory.
fn allocates_nothing(run: impl FnOnce()) -> bool {
    !fail_alloc::fail_nth(0, run).1
}

#[test]
fn a_row_that_finds_no_memory_is_refused_before_the_table_changes() {
    let mut rows = Rows::new();
    let mut refused = 0;
    for pid in 0..100u64 {
        for n in 0.. {
            match fail_alloc::fail_nth(n, || rows.reserve()) {
                (Ok(room), false) => {
                    assert!(allocates_nothing(|| rows.insert(room, pid, [pid; 8])));
                    break;
                }
                (room, true) => assert_eq!(room.err(), Some(NoMemory)),
                (Err(_), false) => panic!("refused with memory to give"),
            }
            assert_eq!(rows.len(), pid as usize);
            refused += 1;
        }
    }
    // One for each row, and more for the times the table itself grew.
    assert!(refused > 100);

    // The room past the rows goes back, or stays when the smaller table is refused.
    rows.reserve_place().unwrap();
    assert_eq!(fail_alloc::fail_nth(0, || rows.release_spare()), (false, true));
    assert!(rows.release_spare() && rows.len() == 100);
    assert!(allocates_nothing(|| assert!(rows.release_spare())));

    // A queue keeps its order.
    let mut queue: std::collections::VecDeque<u64> = (0..100).collect();
    queue.rotate_left(60);
    queue.truncate(50);
    assert!(fallible::keep_queue_room(&mut queue, 52) && queue.capacity() == 52);
    assert!(queue.iter().copied().eq((60..100).chain(0..10)));

    // Exec, which can no longer fail, gives a thread's row its leader's number.
    assert_eq!(rows.remove(&3), Some([3; 8]));
    assert!(allocates_nothing(|| {
        let row = rows.take(&99).unwrap();
        rows.put(3, row);
    }));
    assert_eq!((rows.get(&3), rows.get(&99)), (Some(&[99; 8]), None));
}

#[test]
fn rows_are_found_and_walked_as_a_map_does() {
    let (mut rows, mut model) = (Rows::new(), BTreeMap::new());
    for step in 0..500u64 {
        let pid = step * 37 % 101;
        if step % 3 == 2 {
            assert_eq!(rows.remove(&pid), model.remove(&pid));
        } else {
            let room = rows.reserve().unwrap();
            rows.insert(room, pid, step);
            model.insert(pid, step);
        }
        assert!(rows.iter().eq(model.iter()) && rows.values().eq(model.values()));
        assert!(rows.range(pid..).eq(model.range(pid..)));
        assert!(rows.range((std::ops::Bound::Excluded(pid), std::ops::Bound::Unbounded)).eq(model.range(pid + 1..)));
        assert_eq!(rows.last_key_value(), model.last_key_value());
        assert_eq!(rows.get(&pid), model.get(&pid));
    }
    rows.values_mut().for_each(|row| *row += 1);
    rows.iter_mut().for_each(|(pid, row)| *row += *pid);
    let (&pid, _) = model.first_key_value().unwrap();
    *rows.get_mut(&pid).unwrap() += 1;
    model.iter_mut().for_each(|(pid, row)| *row += *pid + 1);
    *model.get_mut(&pid).unwrap() += 1;
    assert!(rows.iter().eq(model.iter()));
}
