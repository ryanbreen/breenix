//! The slab window oracle's Drain verdict counts only a drain that ran on
//! the interrupt entry T injected (`kernel/src/task/slab_drain_entry.rs`;
//! review of #3537, fix-only round). The kernel oracle reads CPU A's IRQ
//! entry count before it injects and the drain hook reads it when it
//! acknowledges; this checks the decision on those two counts.

#[path = "../../../kernel/src/task/slab_drain_entry.rs"]
mod slab_drain_entry;

use slab_drain_entry::{drain_entry, DrainEntry};

/// T read entry count 41 with A masked, so its injected interrupt is entry
/// 42.
const BEFORE: u64 = 41;

#[test]
fn a_drain_on_the_injected_entry_counts() {
    assert_eq!(drain_entry(1, BEFORE, BEFORE + 1), DrainEntry::Injected);
}

/// The reviewer's case: a timer was pending with the drain SGI, the injected
/// entry (42) served the timer, and the SGI ran in entry 43 as an ordinary
/// IRQ after T's window went on. At a postcommit boundary the contents then
/// look as if the drain ran on the injected frame; at a precommit boundary
/// they look wrong. Neither may count.
#[test]
fn a_drain_in_a_later_entry_does_not_count_as_the_injected_one() {
    for later in [BEFORE + 2, BEFORE + 3, BEFORE + 1_000] {
        assert_eq!(drain_entry(1, BEFORE, later), DrainEntry::Later, "a drain acknowledged in entry {later}");
    }
}

#[test]
fn no_acknowledgement_two_or_one_before_the_injection_is_wrong() {
    assert_eq!(drain_entry(0, BEFORE, 0), DrainEntry::Wrong, "no acknowledgement");
    assert_eq!(drain_entry(2, BEFORE, BEFORE + 1), DrainEntry::Wrong, "two acknowledgements");
    assert_eq!(drain_entry(1, BEFORE, BEFORE), DrainEntry::Wrong, "an acknowledgement before the injection");
}

#[test]
fn the_entry_count_wraps() {
    assert_eq!(drain_entry(1, u64::MAX, 0), DrainEntry::Injected);
}
