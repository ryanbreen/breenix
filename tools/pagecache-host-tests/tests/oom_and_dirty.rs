//! E3-1: the process that ends when memory runs out (plan section 13), and the
//! dirty charge (11.5).
use pagecache_host_tests::dirty_limit::{DirtyCount, MountCharge, Throttle};
use pagecache_host_tests::oom_score::{choose, points, shown, Row};

/// The pages of memory and swap of the Linux machine whose numbers these are.
const TOTAL: u64 = (8_122_268 + 1_048_572) / 4;

/// What Linux 7.0 showed for `sleep` with each adjustment, for a program with
/// memory of its own, and for a process that has ended.
#[test]
fn a_score_is_the_number_that_linux_shows() {
    let sleep = 200;
    for (adj, score) in [
        (0, 666), (1, 667), (100, 733), (500, 999), (999, 1332), (1000, 1332),
        (-500, 334), (-999, 1), (-1000, 0),
    ] {
        assert_eq!(shown(points(sleep, adj, TOTAL), TOTAL), score, "oom_score_adj {adj}");
    }
    for (mib, score) in [(400, 696), (800, 726)] {
        assert_eq!(shown(points(sleep + mib * 256, 0, TOTAL), TOTAL), score, "{mib} MiB");
    }
    assert_eq!(shown(None, TOTAL), 0);
}

/// A row of its own process and memory.
fn row(id: u64, pages: u64, adj: i16) -> Row<u64> {
    Row { id, process: id, space: id, points: points(pages, adj, TOTAL) }
}

fn chosen(rows: &[Row<u64>]) -> Option<u64> {
    choose(|from| rows.iter().find(|row| row.id >= from).cloned()).map(|row| row.id)
}

/// As seen in a container with too little memory: the largest went first,
/// whoever asked, one with -1000 never, and one with 500 before a larger one.
#[test]
fn victims_are_chosen_by_size_and_adjustment() {
    let mut rows = vec![
        Row { points: None, ..row(1, 9000, 0) },
        row(10, 200, 0),
        row(20, 50, 0),
        row(30, 200, 0),
        row(50, 199, 0),
    ];
    // 10 and 30 tie, and the newer goes.
    assert_eq!(chosen(&rows), Some(30));
    // One that was chosen before and has not ended is passed over.
    rows[3].points = None;
    assert_eq!(chosen(&rows), Some(10));
    rows[2] = row(20, 50, 500);
    assert_eq!(chosen(&rows), Some(20));
    rows[2] = row(20, 50, -1000);
    rows[1] = row(10, 200, -1);
    assert_eq!(chosen(&rows), Some(50));
    // Only the first process and exempt ones are left.
    assert_eq!(chosen(&rows[..1]), None);
    assert_eq!(chosen(&[]), None);
}

/// Memory comes free when the last process that has it ends.
#[test]
fn memory_that_an_exempt_process_shares_is_left_alone() {
    let rows = [
        row(10, 100, 0),
        Row { space: 30, ..row(20, 900, 0) },
        row(30, 900, -1000),
        Row { process: 10, space: 10, ..row(40, 100, 0) },
    ];
    // A thread's row stands for its process.
    let found = choose(|from| rows.iter().find(|row| row.id >= from).cloned()).unwrap();
    assert_eq!((found.id, found.process), (40, 10));
}

#[test]
fn a_charge_never_passes_the_limit_except_a_mount_with_nothing_charged() {
    // limit 100 with 30 frozen frames charged on the writers' mount; four
    // writers of 40 pages.
    let count = DirtyCount::new();
    let mount = MountCharge::new();
    count.charge_unchecked(&mount, 30);
    assert_eq!(count.try_charge(&mount, 40, 100), Ok(()));
    for _ in 0..3 {
        assert_eq!(count.try_charge(&mount, 40, 100), Err(Throttle { charged: 70, limit: 100 }));
    }
    assert_eq!((count.charged(), mount.charged()), (70, 70));
    // Writeback cleans 40: one waiting writer now fits, and the next does not.
    assert_eq!(count.release(&mount, 40), 30);
    assert_eq!(count.try_charge(&mount, 40, 100), Ok(()));
    assert_eq!(count.try_charge(&mount, 40, 100), Err(Throttle { charged: 70, limit: 100 }));

    // A part on a mount that holds no charge is admitted alone past the limit.
    let empty = MountCharge::new();
    assert_eq!(count.try_charge(&empty, 40, 100), Ok(()));
    assert_eq!((count.charged(), empty.charged()), (110, 40));
    // After that, a mount that holds dirty pages waits.
    assert!(count.try_charge(&empty, 1, 100).is_err());
    assert_eq!(empty.charged(), 40);
}

#[test]
fn two_writers_on_one_empty_mount_take_the_lone_part_exception_once() {
    // limit 120, with 100 charged by another mount; this mount's charge is 0.
    let count = DirtyCount::new();
    count.charge_unchecked(&MountCharge::new(), 100);
    // Two writers to different files on the mount overlap (their io locks
    // are per file). The charge reads and claims the mount's count itself,
    // so the second writer meets the first's claim.
    let mount = MountCharge::new();
    assert_eq!(count.try_charge(&mount, 40, 120), Ok(()));
    assert_eq!(
        count.try_charge(&mount, 40, 120),
        Err(Throttle { charged: 140, limit: 120 })
    );
    assert_eq!(count.charged(), 140);
}
