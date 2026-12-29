//! A depth-first cursor over a dead address space. Tables stay allocated until
//! the audit finishes, so saved physical addresses remain valid between passes.

pub(super) struct LeafAudit {
    frames: [u64; 4],
    next: [usize; 4],
    prefix: [u64; 4],
    depth: usize,
    root_entries: usize,
    done: bool,
}

impl LeafAudit {
    pub(super) const fn new(root_entries: usize) -> Self {
        Self {
            frames: [0; 4],
            next: [0; 4],
            prefix: [0; 4],
            depth: 0,
            root_entries,
            done: false,
        }
    }

    /// Advance before returning an entry: even a yield at a table boundary
    /// cannot inspect that entry twice. Ascending reads no descriptors.
    pub(super) fn next_entry(&mut self, root: u64) -> Option<(u64, usize, u64, u32)> {
        self.frames[0] = root;
        while !self.done {
            let limit = if self.depth == 0 {
                self.root_entries
            } else {
                512
            };
            if self.next[self.depth] == limit {
                if self.depth == 0 {
                    self.done = true;
                } else {
                    self.depth -= 1;
                }
                continue;
            }
            let index = self.next[self.depth];
            self.next[self.depth] += 1;
            let shift = 39 - self.depth as u32 * 9;
            let address = self.prefix[self.depth] | ((index as u64) << shift);
            return Some((self.frames[self.depth], index, address, shift));
        }
        None
    }

    /// Pass over the empty entries of the current table, one unit of `budget`
    /// each, as `next_entry` followed by the caller's skip of an empty entry
    /// would. `vacant(table, range)` says how many entries from the start of
    /// `range` are empty. Stops at the first entry that is not vacant, at the
    /// table's end, or when `budget` runs out; the cursor then resumes exactly
    /// where that loop would have.
    pub(super) fn skip_vacant(
        &mut self,
        root: u64,
        budget: &mut u32,
        vacant: impl Fn(u64, core::ops::Range<usize>) -> usize,
    ) {
        self.frames[0] = root;
        if self.done {
            return;
        }
        let limit = if self.depth == 0 {
            self.root_entries
        } else {
            512
        };
        let index = self.next[self.depth];
        let end = limit.min(index.saturating_add(*budget as usize));
        if index < end {
            let passed = vacant(self.frames[self.depth], index..end).min(end - index);
            self.next[self.depth] = index + passed;
            *budget -= passed as u32;
        }
    }

    /// The last-level table the cursor is in, while it has entries left: its
    /// frame, the next entry, and the address its first entry maps.
    pub(super) fn leaf_table(&self) -> Option<(u64, usize, u64)> {
        (!self.done && self.depth == 3 && self.next[3] < 512)
            .then_some((self.frames[3], self.next[3], self.prefix[3]))
    }

    /// Go on at `index` of the table `leaf_table` gave.
    pub(super) fn go_on_at(&mut self, index: usize) {
        self.next[3] = index;
    }

    pub(super) fn finished(&mut self) -> bool {
        while !self.done {
            let limit = if self.depth == 0 {
                self.root_entries
            } else {
                512
            };
            if self.next[self.depth] != limit {
                break;
            }
            if self.depth == 0 {
                self.done = true;
            } else {
                self.depth -= 1;
            }
        }
        self.done
    }

    /// Called only for an intermediate table, immediately after next_entry.
    pub(super) fn descend(&mut self, frame: u64, address: u64) {
        self.depth += 1;
        self.frames[self.depth] = frame;
        self.next[self.depth] = 0;
        self.prefix[self.depth] = address;
    }
}

/// How many descriptors at the start of `entries` are empty: on both
/// architectures bit 0 marks a present one. Most of a table is empty, so it is
/// read eight descriptors to a test. `value` reads one: a dead table's as it
/// is, and one other CPUs may be walking (a fork's parent) as an atomic.
pub(super) fn vacant_run<T>(entries: &[T], value: impl Fn(&T) -> u64) -> usize {
    if entries.first().is_none_or(|entry| value(entry) & 1 != 0) {
        return 0;
    }
    let whole = entries
        .chunks_exact(8)
        .take_while(|run| run.iter().fold(0, |any, entry| any | value(entry)) & 1 == 0)
        .count()
        * 8;
    whole + entries[whole..].iter().take_while(|entry| value(entry) & 1 == 0).count()
}

#[cfg(test)]
mod tests {
    use super::{vacant_run, LeafAudit};

    /// A sparse tree: entry `index` of table `frame` is present when this says
    /// so; a present entry above the last level is a table whose frame is
    /// derived from its parent's.
    fn present(frame: u64, index: usize) -> bool {
        (frame.wrapping_mul(31).wrapping_add(index as u64 * 7)) % 97 == 0 || index == 511
    }

    /// One budgeted pass in the release loop's shape: each entry costs one
    /// unit, empty entries are passed over, present ones are reported and an
    /// intermediate one is descended into. With `skip`, runs of empty entries
    /// go through `skip_vacant` first.
    fn pass(cursor: &mut LeafAudit, budget: u32, skip: bool, seen: &mut Vec<(u64, usize)>) -> u32 {
        let mut budget = budget;
        while budget > 0 {
            if skip {
                cursor.skip_vacant(1, &mut budget, |frame, range| {
                    let entries: Vec<u64> = range.map(|index| present(frame, index).into()).collect();
                    vacant_run(&entries, |entry| *entry)
                });
                if budget == 0 {
                    break;
                }
            }
            let Some((frame, index, address, shift)) = cursor.next_entry(1) else {
                break;
            };
            budget -= 1;
            if !present(frame, index) {
                continue;
            }
            seen.push((frame, index));
            if shift > 12 {
                cursor.descend(frame * 1000 + index as u64 + 2, address);
            }
        }
        budget
    }

    /// A pass that takes each last-level table as a whole, as the release
    /// does, sees what stepping sees and stops where it stops.
    #[test]
    fn a_table_at_a_time_reports_and_charges_as_stepping_does() {
        for budget in [1, 2, 7, 511, 512, 513, 4096] {
            let (mut stepped, mut whole) = (LeafAudit::new(256), LeafAudit::new(256));
            let (mut by_step, mut by_table) = (Vec::new(), Vec::new());
            while !stepped.finished() {
                let left = pass(&mut stepped, budget, false, &mut by_step);
                let mut units = budget;
                while units > 0 {
                    if let Some((frame, index, _)) = whole.leaf_table() {
                        let end = 512.min(index + units as usize);
                        by_table.extend((index..end).filter(|&at| present(frame, at)).map(|at| (frame, at)));
                        units -= (end - index) as u32;
                        whole.go_on_at(end);
                        continue;
                    }
                    let Some((frame, index, address, shift)) = whole.next_entry(1) else {
                        break;
                    };
                    assert!(shift > 12, "a last-level entry left to the step");
                    units -= 1;
                    if present(frame, index) {
                        by_table.push((frame, index));
                        whole.descend(frame * 1000 + index as u64 + 2, address);
                    }
                }
                assert_eq!((units, by_table.len()), (left, by_step.len()));
                assert_eq!(whole.finished(), stepped.finished());
            }
            assert_eq!(by_table, by_step);
        }
    }

    /// A leaf the scan passed over would keep its frame for ever: each entry
    /// that is present ends the run, wherever it is, and nothing else does.
    #[test]
    fn a_run_of_vacant_entries_ends_at_the_first_present_one() {
        for length in [0, 1, 7, 8, 9, 63, 64, 512] {
            let mut entries = vec![0x7_0000_0000_0ffe_u64; length];
            assert_eq!(vacant_run(&entries, |entry| *entry), length);
            for at in 0..length {
                entries[at] |= 1;
                assert_eq!(vacant_run(&entries, |entry| *entry), at, "of {length}");
                entries[at] &= !1;
            }
        }
    }

    #[test]
    fn skipping_vacant_entries_charges_and_resumes_as_stepping_does() {
        for root_entries in [256, 512] {
            for budget in [1, 2, 7, 511, 512, 513, 4096] {
                let mut stepped = LeafAudit::new(root_entries);
                let mut skipped = LeafAudit::new(root_entries);
                let (mut by_step, mut by_skip) = (Vec::new(), Vec::new());
                let mut passes = 0;
                while !stepped.finished() {
                    let left = pass(&mut stepped, budget, false, &mut by_step);
                    assert_eq!(pass(&mut skipped, budget, true, &mut by_skip), left);
                    assert_eq!(by_skip, by_step, "pass {passes} reported different entries");
                    assert_eq!(skipped.finished(), stepped.finished());
                    passes += 1;
                }
                assert!(skipped.finished());
                assert!(by_step.iter().any(|&(frame, _)| frame != 1), "the tree has depth");
            }
        }
    }

    #[test]
    fn resumes_at_every_entry_without_revisiting_ancestors() {
        for root_entries in [256, 512] {
            let mut cursor = LeafAudit::new(root_entries);
            let mut seen = std::collections::BTreeSet::new();
            let mut leaves = Vec::new();
            // One call is one unit of a one-entry pass. Descend at the last
            // root slot and both ends of each intermediate table.
            while !cursor.finished() {
                let (frame, index, address, shift) = cursor.next_entry(1).expect("unfinished audit");
                assert!(seen.insert((frame, index)), "entry audited twice");
                if (shift == 39 && index == root_entries - 1)
                    || (shift > 12 && shift < 39 && (index == 0 || index == 511))
                {
                    cursor.descend(address + shift as u64 + 2, address);
                } else if shift == 12 {
                    leaves.push(address);
                }
            }
            assert_eq!(seen.len(), root_entries + 7 * 512);
            assert_eq!(leaves.len(), 4 * 512);
            assert!(leaves.windows(2).all(|pair| pair[0] < pair[1]));
            assert!(cursor.finished());
            assert!(cursor.next_entry(1).is_none());
        }
    }
}
