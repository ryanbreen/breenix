//! #3384 review (Major): the one charge allowed past `limit` (docs/plans/
//! e3-page-cache.md 11.5) is a lone part of a mount that holds no charge.
//! Granted per mount, each clean mount could take it at once and pass the shared limit
//! together with ordinary parts; the exception is one part pool-wide.
use pagecache_host_tests::dirty_limit::{DirtyCount, MountCharge};

const LIMIT: u64 = 100;

#[test]
fn clean_mounts_pass_the_limit_by_one_part_at_most() {
    let count = DirtyCount::new();
    let (busy, first, second) = (MountCharge::new(), MountCharge::new(), MountCharge::new());
    assert!(count.try_charge(&busy, 90, LIMIT).is_ok());
    // A lone part of a clean mount passes the limit: the progress rule.
    assert!(count.try_charge(&first, 40, LIMIT).is_ok());
    assert_eq!(count.charged(), 130);
    // A second clean mount waits until the count is back within the limit.
    assert!(count.try_charge(&second, 40, LIMIT).is_err(), "two clean mounts charged {} against {LIMIT}",
        count.charged());
    assert_eq!(count.charged(), 130);
    assert_eq!(second.charged(), 0, "the refused charge stayed on its mount");
    count.release(&first, 40);
    assert!(count.try_charge(&second, 40, LIMIT).is_ok(), "the exception did not return once within the limit");
}

#[test]
fn a_clean_mount_progresses_past_a_limit_smaller_than_its_part() {
    // `limit` fell after the part was sized: a mount alone in the pool, with
    // a charge of 0, is still admitted.
    let count = DirtyCount::new();
    let mount = MountCharge::new();
    assert!(count.try_charge(&mount, 51, 20).is_ok());
    assert_eq!(count.charged(), 51);
}
