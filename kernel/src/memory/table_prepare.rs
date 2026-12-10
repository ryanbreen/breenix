//! The page tables a user range needs, counted before any is made.
//!
//! With 4 KiB pages and 512 entries per table, a table at level `L` (0 for
//! the last level, 3 for the root) has entries that each cover
//! `1 << (12 + 9 * L)` bytes. A user page needs a last-level table; each
//! table needs its parent. `missing` counts the tables a range lacks, so a
//! caller can take that many frames before it links any, and `build` then
//! links them with no step that can fail: either the tables are made or the
//! tree is as it was.

use core::ops::Range;

/// The root's level.
pub const ROOT_LEVEL: u8 = 3;

/// What an entry of a table above the last level holds.
pub enum Child<T> {
    /// An empty entry: a table can be made here.
    Absent,
    /// A table this range may use.
    Table(T),
    /// A block mapping, or a table this address space may not change.
    Blocked,
}

/// Descriptor operations on a stable tree, under the caller's exclusion.
pub trait BuildOps {
    /// A handle used to reach a table's entries.
    type Table: Copy;

    /// Entry `index` of `table`, a table at `level` (1 to 3).
    fn child(&self, table: Self::Table, level: u8, index: usize) -> Child<Self::Table>;

    /// Make an empty table at `level - 1` and link it at entry `index` of
    /// `parent`, from a frame the caller took before `build` started.
    fn install(&mut self, parent: Self::Table, level: u8, index: usize) -> Self::Table;
}

/// A range holds an entry the address space may not build under.
#[derive(Debug, PartialEq, Eq)]
pub struct Blocked;

fn span(level: u8) -> u64 {
    1 << (12 + 9 * u32::from(level))
}

fn index(address: u64, level: u8) -> usize {
    ((address >> (12 + 9 * u32::from(level))) & 511) as usize
}

/// The `(entry index, part of range)` pairs of a table at `level` covering
/// `range`.
fn entries(range: Range<u64>, level: u8) -> impl Iterator<Item = (usize, Range<u64>)> {
    let size = span(level);
    let mut at = range.start;
    core::iter::from_fn(move || {
        if at >= range.end {
            return None;
        }
        let end = ((at & !(size - 1)) + size).min(range.end);
        let item = (index(at, level), at..end);
        at = end;
        Some(item)
    })
}

/// The tables a new table at `level` needs for `range`: itself, and below it
/// a table for each entry the range touches, down to the last level.
fn absent(level: u8, range: Range<u64>) -> usize {
    if level == 0 {
        return 1;
    }
    1 + entries(range, level)
        .map(|(_, part)| absent(level - 1, part))
        .sum::<usize>()
}

fn count<O: BuildOps>(ops: &O, table: O::Table, level: u8, range: Range<u64>) -> Result<usize, Blocked> {
    let mut needed = 0;
    for (slot, part) in entries(range, level) {
        match ops.child(table, level, slot) {
            Child::Absent => needed += absent(level - 1, part),
            Child::Table(child) if level > 1 => needed += count(ops, child, level - 1, part)?,
            Child::Table(_) => {}
            Child::Blocked => return Err(Blocked),
        }
    }
    Ok(needed)
}

/// How many tables `range` (page-aligned, below the root's span) lacks under
/// `root`, or `Blocked` if it touches an entry it may not build under.
pub fn missing<O: BuildOps>(ops: &O, root: O::Table, range: Range<u64>) -> Result<usize, Blocked> {
    count(ops, root, ROOT_LEVEL, range)
}

fn make<O: BuildOps>(ops: &mut O, table: O::Table, level: u8, range: Range<u64>) {
    for (slot, part) in entries(range, level) {
        let child = match ops.child(table, level, slot) {
            Child::Absent => ops.install(table, level, slot),
            Child::Table(child) => child,
            // `missing` refused this range already.
            Child::Blocked => continue,
        };
        if level > 1 {
            make(ops, child, level - 1, part);
        }
    }
}

/// Make the tables `missing` counted, one `install` for each, after the
/// caller has taken that many frames. `missing` must have returned Ok for
/// this range with the tree unchanged since.
pub fn build<O: BuildOps>(ops: &mut O, root: O::Table, range: Range<u64>) {
    make(ops, root, ROOT_LEVEL, range);
}

/// The last-level table `address` maps through under `root`, or `None` if an
/// entry above it is absent or one the address space may not build under.
pub fn last_level<O: BuildOps>(ops: &O, root: O::Table, address: u64) -> Option<O::Table> {
    let mut table = root;
    for level in (1..=ROOT_LEVEL).rev() {
        table = match ops.child(table, level, index(address, level)) {
            Child::Table(child) => child,
            Child::Absent | Child::Blocked => return None,
        };
    }
    Some(table)
}

/// The last-level table of the last span a run of mappings walked to, so the
/// next mapping in that span (one last-level table's reach, 2 MiB) finds its
/// entry without a walk. A fork's copy maps its parent's pages in address
/// order, so most pages fall in the span before them.
pub struct LeafSpan<T> {
    cached: Option<(u64, T)>,
}

impl<T: Copy> LeafSpan<T> {
    pub const fn new() -> Self {
        Self { cached: None }
    }

    /// The table and entry index for `address`, if it lies in the span.
    pub fn slot(&self, address: u64) -> Option<(T, usize)> {
        match self.cached {
            Some((base, table)) if address & !(span(1) - 1) == base => Some((table, index(address, 0))),
            _ => None,
        }
    }

    /// Keep `table`, the walk's answer for `address`, for its span; a walk
    /// that found none forgets the span.
    pub fn remember(&mut self, address: u64, table: Option<T>) {
        self.cached = table.map(|table| (address & !(span(1) - 1), table));
    }
}
