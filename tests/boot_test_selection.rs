//! A targeted boot-test run's selection (`BREENIX_BOOT_TESTS_ONLY`).
//!
//! A kernel built with the variable set runs only the registry tests it names
//! (ruling DEV-102). A name that matches no test on the architecture must fail
//! the run rather than drop out of it, or a misspelt selection boots fewer
//! cases than its run claims and can still report a pass (ruling DEV-104(3)).
//! The executor fails the run on `first_unmatched`'s answer; this checks that
//! answer.
//!
//! Run: scripts/run-structure-tests.sh boot_test_selection

#[path = "../kernel/src/test_framework/selection.rs"]
mod selection;

use selection::{first_unmatched, selects};

const REGISTRY: [&str; 3] = [
    "nofault_copy_that_would_wait_takes_its_fixup",
    "caught_signal_frame_fault_parks_and_completes_once",
    "fork_exit_defer_reclaim_pairing_test",
];

fn known(name: &str) -> bool {
    REGISTRY.contains(&name)
}

#[test]
fn every_selected_name_matching_a_test_leaves_nothing_unmatched() {
    assert_eq!(first_unmatched("fork_exit_defer_reclaim_pairing_test", known), None);
    assert_eq!(
        first_unmatched(
            "nofault_copy_that_would_wait_takes_its_fixup, caught_signal_frame_fault_parks_and_completes_once,fork_exit_defer_reclaim_pairing_test",
            known
        ),
        None
    );
}

#[test]
fn a_name_matching_no_test_is_reported() {
    assert_eq!(
        first_unmatched(
            "nofault_copy_that_would_wait_takes_its_fixup,fork_exit_defer_reclaim_pairing_tset",
            known
        ),
        Some("fork_exit_defer_reclaim_pairing_tset")
    );
    // An empty entry, such as a trailing comma's, names no test either.
    assert_eq!(first_unmatched("fork_exit_defer_reclaim_pairing_test,", known), Some(""));
}

#[test]
fn selection_matches_whole_trimmed_names_only() {
    let list = "nofault_copy_that_would_wait_takes_its_fixup, fork_exit_defer_reclaim_pairing_test";
    assert!(selects(list, "fork_exit_defer_reclaim_pairing_test"));
    assert!(selects(list, "nofault_copy_that_would_wait_takes_its_fixup"));
    assert!(!selects(list, "fork_exit_defer_reclaim_pairing"));
    assert!(!selects(list, "caught_signal_frame_fault_parks_and_completes_once"));
}
