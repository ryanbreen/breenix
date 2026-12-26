//! The buddy's arithmetic, for every number. The lists are not here: a plain
//! test runs every short sequence of operations on them
//! (`tools/kmem-host-tests/tests/buddy_zones.rs`).
use super::*;

/// `seed` and `free_range` cut a range into blocks that are aligned to their
/// size, stay inside it, and could not be larger.
#[kani::proof]
fn a_block_cut_from_a_range_is_aligned_and_inside() {
    let (pfn, end): (u64, u64) = (kani::any(), kani::any());
    kani::assume(pfn < end);
    let order = largest_block(pfn, end);
    assert!(order <= MAX_ORDER);
    assert!(pfn % (1 << order) == 0 && end - pfn >= 1 << order);
    if order < MAX_ORDER {
        assert!(pfn % (2 << order) != 0 || end - pfn < 2 << order);
    }
}

/// `take_run` asks for the smallest block that holds the run.
#[kani::proof]
fn the_order_of_a_run_is_the_smallest_that_holds_it() {
    let count: u64 = kani::any();
    kani::assume(count != 0 && count <= 1 << 63);
    let order = ceil_log2(count);
    assert!(1u64 << order >= count);
    assert!(order == 0 || 1u64 << (order - 1) < count);
}
