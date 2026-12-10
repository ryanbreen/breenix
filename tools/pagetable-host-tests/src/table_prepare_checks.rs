//! `table_prepare`: the count `missing` gives is exactly what `build` makes,
//! so a caller that takes that many frames first has enough for the build.
use crate::table_prepare::{build, last_level, missing, BuildOps, Blocked, Child, LeafSpan};
use std::collections::BTreeMap;

const M2: u64 = 1 << 21;
const G1: u64 = 1 << 30;
const G512: u64 = 1 << 39;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Table(usize),
    Block,
    Foreign,
}

/// A tree of tables by id; the root is 0.
struct Tree {
    tables: BTreeMap<usize, BTreeMap<usize, Slot>>,
    installed: usize,
}

impl Tree {
    fn new() -> Self {
        Self { tables: BTreeMap::from([(0, BTreeMap::new())]), installed: 0 }
    }

    /// Link a table at each level above the last for `address`, as a mapped
    /// page there would have.
    fn map(&mut self, address: u64) {
        let mut table = 0;
        for level in (1..=3).rev() {
            let slot = ((address >> (12 + 9 * level)) & 511) as usize;
            table = match self.tables[&table].get(&slot) {
                Some(Slot::Table(child)) => *child,
                _ => self.link(table, slot),
            };
        }
    }

    fn link(&mut self, parent: usize, slot: usize) -> usize {
        let id = self.tables.len();
        self.tables.insert(id, BTreeMap::new());
        self.tables.get_mut(&parent).unwrap().insert(slot, Slot::Table(id));
        id
    }
}

impl BuildOps for Tree {
    type Table = usize;

    fn child(&self, table: usize, _level: u8, index: usize) -> Child<usize> {
        match self.tables[&table].get(&index) {
            None => Child::Absent,
            Some(Slot::Table(child)) => Child::Table(*child),
            Some(Slot::Block | Slot::Foreign) => Child::Blocked,
        }
    }

    fn install(&mut self, parent: usize, _level: u8, index: usize) -> usize {
        assert!(self.tables[&parent].get(&index).is_none(), "install over an entry");
        self.installed += 1;
        self.link(parent, index)
    }
}

/// `missing`, then `build`: the tables made match the count, and the range
/// then lacks no table.
fn prepare(tree: &mut Tree, range: std::ops::Range<u64>) -> usize {
    let needed = missing(&*tree, 0, range.clone()).unwrap();
    let before = tree.installed;
    build(tree, 0, range.clone());
    assert_eq!(tree.installed - before, needed);
    assert_eq!(missing(&*tree, 0, range), Ok(0));
    needed
}

#[test]
fn an_empty_tree_needs_one_table_per_level_and_span() {
    // Two 2 MiB spans under one 1 GiB entry: a level-2 table, a level-1
    // table and two last-level tables.
    assert_eq!(prepare(&mut Tree::new(), 0x4000_0000..0x4000_0000 + 2 * M2), 4);
    // Across a 1 GiB boundary: one level-2 table, two level-1 tables and a
    // last-level table on each side.
    let start = 2 * G1 - M2;
    assert_eq!(prepare(&mut Tree::new(), start..start + 2 * M2), 5);
    // Across a 512 GiB boundary each level above the root doubles.
    let start = G512 - 4096;
    assert_eq!(prepare(&mut Tree::new(), start..start + 8192), 6);
}

#[test]
fn existing_tables_are_used_and_not_counted() {
    let mut tree = Tree::new();
    tree.map(0x4000_0000);
    // The first span's tables exist; the second needs only its last level.
    assert_eq!(prepare(&mut tree, 0x4000_0000..0x4000_0000 + 2 * M2), 1);
    // A span already prepared needs no table.
    assert_eq!(prepare(&mut tree, 0x4000_1000..0x4000_2000), 0);
}

#[test]
fn a_block_or_foreign_entry_refuses_before_anything_is_made() {
    for slot in [Slot::Block, Slot::Foreign] {
        let mut tree = Tree::new();
        tree.map(0x4000_0000);
        let level1 = match tree.tables[&0][&0] {
            Slot::Table(level2) => match tree.tables[&level2][&1] {
                Slot::Table(level1) => level1,
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        // The second 2 MiB entry holds a block mapping, or a table the
        // address space may not change.
        tree.tables.get_mut(&level1).unwrap().insert(1, slot);
        assert_eq!(missing(&tree, 0, 0x4000_0000..0x4000_0000 + 4 * M2), Err(Blocked));
        assert_eq!(tree.installed, 0);
    }
}

/// `Tree`, counting the entries a walk reads.
struct Counted {
    tree: Tree,
    reads: std::cell::Cell<usize>,
}

impl BuildOps for Counted {
    type Table = usize;

    fn child(&self, table: usize, level: u8, index: usize) -> Child<usize> {
        self.reads.set(self.reads.get() + 1);
        self.tree.child(table, level, index)
    }

    fn install(&mut self, _parent: usize, _level: u8, _index: usize) -> usize {
        unreachable!("a lookup makes no table")
    }
}

#[test]
fn last_level_finds_the_table_a_mapped_page_uses_and_nothing_else() {
    let mut tree = Tree::new();
    tree.map(0x4000_0000);
    let level2 = match tree.tables[&0][&0] {
        Slot::Table(id) => id,
        _ => unreachable!(),
    };
    let Slot::Table(level1) = tree.tables[&level2][&1] else { unreachable!() };
    let Slot::Table(leaf) = tree.tables[&level1][&0] else { unreachable!() };
    assert_eq!(last_level(&tree, 0, 0x4000_0000), Some(leaf));
    assert_eq!(last_level(&tree, 0, 0x4000_0000 + M2 - 4096), Some(leaf));
    // The next 2 MiB entry is absent; a block or foreign entry is refused.
    assert_eq!(last_level(&tree, 0, 0x4000_0000 + M2), None);
    for slot in [Slot::Block, Slot::Foreign] {
        tree.tables.get_mut(&level1).unwrap().insert(1, slot);
        assert_eq!(last_level(&tree, 0, 0x4000_0000 + M2), None);
    }
    tree.tables.get_mut(&0).unwrap().insert(0, Slot::Foreign);
    assert_eq!(last_level(&tree, 0, 0x4000_0000), None);
}

/// A fork's copy maps the parent's pages in address order. Within one 2 MiB
/// span every page uses the same last-level table, so the walk is taken once
/// per span, not once per page, and each cached slot is the one a walk gives.
#[test]
fn a_leaf_span_walks_once_per_span_and_gives_the_walked_slot() {
    let mut tree = Tree::new();
    // Text and data straddling a 2 MiB boundary, then a stack far above.
    let pages: Vec<u64> = (0..40u64)
        .map(|n| 0x40_0000 + M2 - 20 * 4096 + n * 4096)
        .chain((0..30u64).map(|n| 0x7fff_f000_0000 + n * 4096))
        .collect();
    for &page in &pages {
        tree.map(page);
    }
    let ops = Counted { tree, reads: std::cell::Cell::new(0) };
    let mut span = LeafSpan::new();
    let mut walks = 0;
    for &page in &pages {
        let slot = match span.slot(page) {
            Some(slot) => slot,
            None => {
                walks += 1;
                let table = last_level(&ops, 0, page);
                span.remember(page, table);
                span.slot(page).expect("a walked span is cached")
            }
        };
        let reads = ops.reads.get();
        assert_eq!(slot, (last_level(&ops, 0, page).unwrap(), ((page >> 12) & 511) as usize));
        ops.reads.set(reads);
    }
    assert_eq!(walks, 3, "one walk for each of the three 2 MiB spans");
    assert_eq!(ops.reads.get(), 3 * 3, "three levels read per walk");
}

#[test]
fn a_leaf_span_misses_outside_its_span_and_after_a_failed_walk() {
    let mut span = LeafSpan::new();
    assert_eq!(span.slot(0x40_0000), None);
    span.remember(0x40_1000, Some(7usize));
    assert_eq!(span.slot(0x40_0000), Some((7, 0)));
    assert_eq!(span.slot(0x40_0000 + M2 - 4096), Some((7, 511)));
    assert_eq!(span.slot(0x40_0000 - 4096), None);
    assert_eq!(span.slot(0x40_0000 + M2), None);
    // The same index one 1 GiB entry over is another table.
    assert_eq!(span.slot(0x40_0000 + G1), None);
    // A walk that found no table forgets the span.
    span.remember(0x40_1000, None);
    assert_eq!(span.slot(0x40_1000), None);
}
