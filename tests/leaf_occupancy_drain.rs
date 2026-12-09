// Exercise the custody tree's occupancy seek without booting a kernel, driven
// by a copy of the node teardown loop in kernel/src/memory/process_memory.rs.
#[path = "../kernel/src/memory/leaf_occupancy.rs"]
mod leaf_occupancy;

use leaf_occupancy::{Occupancy, SLOTS};

/// A node of the custody tree whose children are chunks charging one unit
/// each, drained as `LeafNode::drain_bounded` drains one.
struct Node {
    slots: Vec<bool>,
    occupied: Occupancy,
    next: usize,
    freed: Vec<usize>,
}

impl Node {
    fn new(children: &[usize]) -> Self {
        let mut node = Self { slots: vec![false; SLOTS], occupied: Occupancy::new(), next: 0, freed: Vec::new() };
        for &index in children {
            node.slots[index] = true;
            node.occupied.set(index);
        }
        node
    }

    fn drain_bounded(&mut self, budget: &mut u32) -> bool {
        loop {
            let Some(index) = self.occupied.seek(&mut self.next, budget) else {
                return self.next == SLOTS;
            };
            if self.slots[index] {
                // The chunk's own unit.
                if *budget == 0 {
                    return false;
                }
                *budget -= 1;
                self.slots[index] = false;
                self.freed.push(index);
            }
            self.occupied.clear(index);
            if *budget == 0 {
                return false;
            }
            self.next = index + 1;
            *budget -= 1;
        }
    }
}

/// A deterministic sparse set of slots, as a forked child's few spans.
fn children(seed: u64, count: usize) -> Vec<usize> {
    let mut state = seed;
    let mut set = std::collections::BTreeSet::new();
    while set.len() < count {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        set.insert((state >> 33) as usize % SLOTS);
    }
    set.into_iter().collect()
}

#[test]
fn drain_frees_each_child_once_in_order_across_budgets() {
    let mut cases: Vec<Vec<usize>> = vec![vec![], vec![0], vec![511], vec![63, 64], vec![0, 255, 511]];
    cases.extend((1..=4).map(|seed| children(seed, seed as usize * 5)));
    cases.push((0..SLOTS).collect());
    for children in &cases {
        for budget in [1u32, 2, 3, 7, 64, 513, 4096] {
            let mut node = Node::new(children);
            let mut passes = 0;
            loop {
                passes += 1;
                assert!(passes <= 4 * SLOTS, "drain did not finish: {children:?} at budget {budget}");
                let mut units = budget;
                let done = node.drain_bounded(&mut units);
                assert!(units <= budget);
                if done {
                    break;
                }
                assert_eq!(units, 0, "an unfinished pass leaves budget unused: {children:?} at {budget}");
            }
            assert_eq!(&node.freed, children, "budget {budget}");
            assert_eq!(node.next, SLOTS);
        }
    }
}

#[test]
fn seek_charges_one_unit_per_empty_word_passed() {
    let mut occupied = Occupancy::new();
    occupied.set(200);
    let mut next = 0;
    let mut budget = 10;
    // Slots 0..192 are three empty words; slot 200 is in the fourth.
    assert_eq!(occupied.seek(&mut next, &mut budget), Some(200));
    assert_eq!(budget, 7);
    occupied.clear(200);
    next = 201;
    assert_eq!(occupied.seek(&mut next, &mut budget), None);
    assert_eq!(next, SLOTS);
    // The rest of the fourth word and the last four words.
    assert_eq!(budget, 2);
    let mut empty = 0;
    let mut next = 0;
    assert_eq!(occupied.seek(&mut next, &mut empty), None);
    assert_eq!(next, 0, "no budget leaves the cursor where it was");
}
