//! The retirement fence on the CPUs that bound a root
//! (kernel/src/task/retire_fence.rs): exit-time retirement frees a root's
//! frames only when `short_of` reports no CPU, so a CPU whose target the
//! fence does not hold must be reported short.

#[path = "../../../kernel/src/task/retire_fence.rs"]
mod retire_fence;

use retire_fence::short_of;

const ALL_ONLINE: u64 = 0b1111;

#[test]
fn only_the_bound_cpus_are_waited_for_and_each_until_its_target() {
    let targets = [10, 20, 30, 40];
    // CPU 1 is one entry short, CPU 3 is short by more, the others are past.
    let epochs = [12, 19, 30, 5];
    assert_eq!(short_of(&epochs, &targets, ALL_ONLINE, 0b0101), 0, "CPUs 0 and 2 reached");
    assert_eq!(short_of(&epochs, &targets, ALL_ONLINE, 0b0110), 0b0010);
    assert_eq!(short_of(&epochs, &targets, ALL_ONLINE, 0b1111), 0b1010);
    assert_eq!(short_of(&epochs, &targets, ALL_ONLINE, 0), 0, "no other CPU bound the root");
}

#[test]
fn a_counter_that_wrapped_past_its_target_has_reached_it() {
    let targets = [u64::MAX - 1, 1];
    assert_eq!(short_of(&[u64::MAX - 2, 0], &targets, 0b11, 0b11), 0b11);
    assert_eq!(short_of(&[0, 1], &targets, 0b11, 0b11), 0, "CPU 0 wrapped past u64::MAX - 1");
}

#[test]
fn a_bound_cpu_with_no_target_is_never_passed() {
    let targets = [0; 4];
    let epochs = [100; 4];
    // CPU 2 was offline when the receipt's fence was taken: no target.
    assert_eq!(short_of(&epochs, &targets, 0b1011, 0b0100), 0b0100);
    // A CPU beyond the tracked CPUs has no target either.
    assert_eq!(short_of(&epochs, &targets, ALL_ONLINE, 1 << 9), 1 << 9);
    assert_eq!(short_of(&epochs, &targets, ALL_ONLINE, 1 << 63 | 0b1), 1 << 63);
}
