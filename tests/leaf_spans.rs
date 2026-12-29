//! The kernel's leaf custody spans (`kernel/src/memory/leaf_spans.rs`) without
//! a kernel: what a page's record costs to find, and what freeing them costs.
#![feature(allocator_api)]
extern crate alloc;

// The kernel alone reads which pages own their frame.
#[allow(dead_code)]
#[path = "../kernel/src/memory/leaf_spans.rs"]
mod leaf_spans;

use leaf_spans::Spans;
use std::collections::BTreeSet;

const SPAN: u64 = 1 << 21;

/// Span addresses of three kinds: one mapping's, a forked child's few,
/// and ones that lie as far apart as their keys' low bits allow.
fn layouts() -> Vec<Vec<u64>> {
    let mapping = (0..2048).map(|n| 0x40_0000_0000 + n * SPAN).collect();
    let few = vec![0x4000_0000, 0x7fff_ffe0_0000, 0xffff_ff80_0000, 0x40_0000_0000];
    // Each shares all of its low key bits with the last one.
    let deep = (0..27).map(|n| (1u64 << n) - 1).map(|key| (key ^ (1 << 26)) * SPAN).collect();
    let shared_low = (0..512).map(|n| (n << 18) * SPAN).collect();
    vec![mapping, few, deep, shared_low]
}

#[test]
fn each_span_is_found_and_no_other() {
    for layout in layouts() {
        let mut spans = Spans::new();
        for (n, &at) in layout.iter().enumerate() {
            assert!(spans.get(at).is_none());
            assert_eq!(spans.try_make(at), Ok(true));
            assert_eq!(spans.try_make(at + SPAN - 4096), Ok(false), "a span has one node");
            spans.get_mut(at).unwrap().recorded[0] = n as u64;
        }
        let made: BTreeSet<u64> = layout.iter().copied().collect();
        for (n, &at) in layout.iter().enumerate() {
            assert_eq!(spans.get(at + 4096).unwrap().recorded[0], n as u64, "{at:#x} found another span's records");
            let beside = at ^ SPAN;
            assert_eq!(spans.get(beside).is_some(), made.contains(&beside));
        }
    }
    let mut spans = Spans::new();
    assert!(spans.try_make(1 << 48).is_err(), "an address past the user range got records");
    assert!(spans.get(1 << 48).is_none());
}

/// Whatever the budget of a pass, each pass uses all of it or finishes, and
/// together they take at most two steps for each node.
#[test]
fn a_budgeted_clear_ends_within_two_steps_a_node() {
    for layout in layouts() {
        for budget in [1u32, 2, 7, 64, 4096] {
            let mut spans = Spans::new();
            for &at in &layout {
                spans.try_make(at).unwrap();
            }
            let mut steps = 0;
            loop {
                let mut left = budget;
                let done = spans.clear_bounded(&mut left);
                steps += (budget - left) as usize;
                if done {
                    break;
                }
                assert_eq!(left, 0, "an unfinished pass left budget unused");
            }
            assert!(steps >= layout.len() && steps <= 2 * layout.len(), "{steps} steps for {} nodes", layout.len());
            assert!(spans.get(layout[0]).is_none());
        }
    }
}
