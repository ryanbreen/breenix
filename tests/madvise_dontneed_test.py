"""MADV_DONTNEED gives back the pages of a range, and reads little more than those.

`dontneed_pass` and `discard_anonymous` are the kernel's own text over an
address space of plain maps. Each range is compared with the rule applied to
one page after the other, as madvise(2) says it. Between two holds of the
mapping lock another thread may write to a page that was already given back.
"""

import subprocess
import tempfile
import unittest
from pathlib import Path

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]

HARNESS = r"""
use std::cell::{Cell, RefCell, RefMut};
use std::collections::BTreeMap;
use std::sync::Arc;

const PAGE_SIZE: u64 = 4096;
const ENOMEM: i32 = 12;
const EINVAL: i32 = 22;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageTableFlags(u32);
impl PageTableFlags {
    const WRITABLE: Self = Self(2);
    const USER_ACCESSIBLE: Self = Self(4);
    fn contains(self, other: Self) -> bool { self.0 & other.0 == other.0 }
}
const COW: u32 = 16;
#[derive(Clone, Copy)]
struct MmapFlags(u32);
impl MmapFlags {
    const PRIVATE: Self = Self(2);
    const ANONYMOUS: Self = Self(32);
    fn contains(self, other: Self) -> bool { self.0 & other.0 == other.0 }
}
#[derive(Clone, Copy)]
pub struct VirtAddr(u64);
impl VirtAddr { fn new(at: u64) -> Self { Self(at) } fn as_u64(self) -> u64 { self.0 } }
pub struct Size4KiB;
pub struct Page<S>(u64, std::marker::PhantomData<S>);
impl<S> Clone for Page<S> { fn clone(&self) -> Self { *self } }
impl<S> Copy for Page<S> {}
impl Page<Size4KiB> {
    fn containing_address(at: VirtAddr) -> Self { Self(at.0, std::marker::PhantomData) }
    fn start_address(self) -> VirtAddr { VirtAddr(self.0) }
}

/// A page's bytes, at its "physical" address.
type Frame = Box<[u8; 4096]>;
pub struct Number(u64);
impl Number { fn start_address(&self) -> VirtAddr { VirtAddr(self.0) } }

mod memory {
    pub fn physical_memory_offset() -> super::VirtAddr { super::VirtAddr(0) }
    pub mod swap {
        pub fn release(entry: u64) { crate::RELEASED.with(|count| count.set(count.get() + entry)); }
        #[derive(Default)]
        pub struct Shadow(pub super::super::BTreeMap<u64, u64>);
        impl Shadow {
            pub fn next(&self, from: u64, end: u64) -> Option<(u64, u64)> {
                (from < end).then(|| self.0.range(from..end).next().map(|(&at, &entry)| (at, entry)))?
            }
            pub fn remove(&mut self, at: u64) -> Option<u64> { self.0.remove(&at) }
        }
    }
    pub mod address_space { pub fn current_pid() -> u64 { 1 } }
    pub mod process_memory {
        use super::super::*;
        pub fn is_cow_page(flags: PageTableFlags) -> bool { flags.0 & COW != 0 }
        #[derive(Default)]
        pub struct LeafBatch(usize);
        impl LeafBatch {
            pub fn new() -> Self { Self(0) }
            pub fn push(&mut self, _: Frame) { self.0 += 1; assert!(self.0 <= 64, "too much for one hold of the lock"); }
            pub fn finish(&mut self) { self.0 = 0; }
        }
        #[derive(Default)]
        pub struct ProcessPageTable { pub pages: BTreeMap<u64, (Frame, PageTableFlags)>, pub swapped: swap::Shadow }
        use super::swap;
        impl ProcessPageTable {
            pub fn leaf_under_mapping_lock(&self, page: Page<Size4KiB>) -> Option<(Number, PageTableFlags)> {
                READ.with(|count| count.set(count.get() + 1));
                self.pages.get(&page.0).map(|(frame, flags)| (Number(frame.as_ptr() as u64), *flags))
            }
            /// A page-table page covers 512 pages: an absent one is one step.
            pub fn next_mapped_page_in_steps(&self, start: u64, end: u64, steps: &mut usize) -> Result<Page<Size4KiB>, u64> {
                let mut at = start;
                while at < end && *steps != 0 {
                    *steps -= 1;
                    READ.with(|count| count.set(count.get() + 1));
                    let table = at >> 21 << 21;
                    if self.pages.range(table..table + (1 << 21)).next().is_none() { at = table + (1 << 21); continue; }
                    if self.pages.contains_key(&at) { return Ok(Page::containing_address(VirtAddr(at))); }
                    at += PAGE_SIZE;
                }
                Err(at)
            }
            pub fn unmap_page_deferred(&mut self, page: Page<Size4KiB>) -> Result<Frame, ()> {
                self.pages.remove(&page.0).map(|(frame, _)| frame).ok_or(())
            }
            pub fn resolve_cow_write(&mut self, at: u64, _: u64) -> bool {
                self.pages.get_mut(&at).unwrap().1 = PageTableFlags(7);
                true
            }
        }
    }
}
use memory::process_memory::ProcessPageTable;

struct Vma { start: VirtAddr, end: VirtAddr, flags: MmapFlags }
#[derive(Default)]
struct Locks(Vec<(u64, u64)>);
impl Locks { fn overlaps(&self, start: u64, end: u64) -> bool { self.0.iter().any(|&(a, b)| a < end && start < b) } }
#[derive(Default)]
struct Mapping(Vec<Vma>);
impl Mapping { fn vma_at(&self, at: u64) -> Option<&Vma> { self.0.iter().find(|v| v.start.0 <= at && at < v.end.0) } }
#[derive(Default)]
struct Tables { table: Option<Box<ProcessPageTable>>, memory_locks: Locks }
#[derive(Default)]
struct SpaceMut { mapping: Mapping, tables: Tables }
struct Space(RefCell<SpaceMut>);
impl Space { fn change_current(&self) -> RefMut<'_, SpaceMut> { self.0.borrow_mut() } }
thread_local! {
    static SPACE: RefCell<Option<Arc<Space>>> = const { RefCell::new(None) };
    static RELEASED: Cell<u64> = const { Cell::new(0) };
    static READ: Cell<usize> = const { Cell::new(0) };
    static OTHERS: RefCell<Option<Box<dyn FnMut(&mut SpaceMut)>>> = const { RefCell::new(None) };
}
/// Each hold of the mapping lock starts here, so what other threads did before it does too.
fn current_space() -> Result<Arc<Space>, u64> {
    let space = SPACE.with(|space| space.borrow().clone().unwrap());
    OTHERS.with(|others| if let Some(others) = others.borrow_mut().as_mut() { others(&mut space.change_current()) });
    Ok(space)
}

@PASS@
const DISCARD_PAGES: usize = @PAGES@;
const DISCARD_STEPS: usize = @STEPS@;
@ANONYMOUS@
@DONTNEED@

fn dontneed(start: u64, end: u64) -> Result<(), u64> {
    dontneed_pass(start, end, Pass::Check)?;
    dontneed_pass(start, end, Pass::Discard)
}

/// What a page of the process is: its first byte and flags, or its place in swap.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Is { Absent, There(u8, u32), Swapped }
fn state(space: &SpaceMut, at: u64) -> Is {
    let table = space.tables.table.as_ref().unwrap();
    match table.pages.get(&at) {
        Some((frame, flags)) => Is::There(frame[4095], flags.0),
        None if table.swapped.0.contains_key(&at) => Is::Swapped,
        None => Is::Absent,
    }
}

/// The rule for one page: what it is afterward, or why the call is refused.
fn rule(space: &SpaceMut, at: u64) -> Result<Is, u64> {
    let is = state(space, at);
    let vma = space.mapping.vma_at(at);
    if vma.is_none() && !matches!(is, Is::There(_, flags) if flags & 4 != 0) { return Err(ENOMEM as u64); }
    if space.tables.memory_locks.overlaps(at, at + PAGE_SIZE) { return Err(EINVAL as u64); }
    Ok(match (vma, is) {
        (Some(vma), _) if vma.flags.0 == 34 => Is::Absent,
        (Some(_), is) => is,
        (None, Is::There(_, flags)) if flags & COW != 0 => Is::There(0, 7),
        (None, Is::There(_, flags)) if flags & 2 != 0 => Is::There(0, flags),
        (None, is) => is,
    })
}

struct Random(u64);
impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % limit
    }
}

/// Give back a mapping whose pages are as `pages` says, while another thread
/// writes to each page as soon as it is gone. Each page goes once: what the
/// other thread wrote stays. Returns how many it wrote.
fn beside_a_writer(pages: &[Is]) -> usize {
    let base = 0x1ff_0000;
    let end = base + pages.len() as u64 * PAGE_SIZE;
    let mut space = SpaceMut::default();
    let mut table = ProcessPageTable::default();
    space.mapping.0.push(Vma { start: VirtAddr(base), end: VirtAddr(end), flags: MmapFlags(34) });
    let mut held = Vec::new();
    for (at, page) in (base..end).step_by(4096).zip(pages) {
        match *page {
            Is::There(byte, flags) => { table.pages.insert(at, (Box::new([byte; 4096]), PageTableFlags(flags))); }
            Is::Swapped => { table.swapped.0.insert(at, 1); }
            Is::Absent => continue,
        }
        held.push(at);
    }
    space.tables.table = Some(Box::new(table));
    let space = Arc::new(Space(RefCell::new(space)));
    SPACE.with(|current| *current.borrow_mut() = Some(space.clone()));
    let written = std::rc::Rc::new(RefCell::new(Vec::new()));
    let (log, mut left) = (written.clone(), held.clone());
    OTHERS.with(|others| *others.borrow_mut() = Some(Box::new(move |space| {
        left.retain(|&at| {
            if state(space, at) != Is::Absent { return true; }
            space.tables.table.as_mut().unwrap().pages.insert(at, (Box::new([5; 4096]), PageTableFlags(7)));
            log.borrow_mut().push(at);
            false
        });
    })));
    dontneed(base, end).unwrap();
    OTHERS.with(|others| *others.borrow_mut() = None);
    let written = written.borrow();
    for at in held {
        let after = if written.contains(&at) { Is::There(5, 7) } else { Is::Absent };
        assert_eq!(state(&space.0.borrow(), at), after, "page {} beside a writer", (at - base) / PAGE_SIZE);
    }
    written.len()
}

fn main() {
    let mut random = Random(7);
    // As many pages in swap as one hold of the lock gives back, and one after them.
    let mut pages = vec![Is::Swapped; 64];
    pages.push(Is::There(9, 7));
    beside_a_writer(&pages);
    let mut written = 0;
    for _ in 0..300 {
        let share = 1 + random.below(8);
        let pages: Vec<_> = (0..1 + random.below(400)).map(|_| match random.below(8) {
            7 => Is::Absent,
            kind if kind < share => Is::Swapped,
            _ => Is::There(9, 7),
        }).collect();
        written += beside_a_writer(&pages);
    }
    assert!(written > 10_000, "{written}");
    let mut results = [0; 3];
    for _ in 0..3000 {
        // A few mappings and unnamed parts, with a hole now and then.
        let mut space = SpaceMut::default();
        let mut table = ProcessPageTable::default();
        let base = 0x1ff_0000 + random.below(32) * PAGE_SIZE;
        let mut at = base;
        for _ in 0..1 + random.below(4) {
            let most = if random.below(4) == 0 { 700 } else { 90 };
            let pages = 1 + random.below(most);
            let kind = random.below(20);
            let end = at + pages * PAGE_SIZE;
            if kind < 14 {
                let flags = MmapFlags(if kind < 10 { 34 } else { 33 });
                space.mapping.0.push(Vma { start: VirtAddr(at), end: VirtAddr(end), flags });
            }
            let share = 1 + random.below(4);
            while at < end && kind != 19 {
                let named = kind < 14;
                if !named || random.below(share) == 0 {
                    let flags = [7, 5, 5 | COW][random.below(3) as usize];
                    table.pages.insert(at, (Box::new([9; 4096]), PageTableFlags(flags)));
                } else if named && random.below(5) == 0 {
                    table.swapped.0.insert(at, 1);
                }
                at += PAGE_SIZE;
            }
            at = end;
        }
        let pages = (at - base) / PAGE_SIZE;
        if random.below(8) == 0 {
            let lock = base + random.below(pages) * PAGE_SIZE;
            space.tables.memory_locks.0.push((lock, lock + PAGE_SIZE));
        }
        space.tables.table = Some(Box::new(table));
        let first = random.below(pages);
        let (start, end) = (base + first * PAGE_SIZE, base + (first + 1 + random.below(pages - first)) * PAGE_SIZE);

        let every = |f: &mut dyn FnMut(u64)| (0..pages).for_each(|page| f(base + page * PAGE_SIZE));
        let mut before = Vec::new();
        every(&mut |at| before.push(state(&space, at)));
        let asked = (start..end).step_by(4096).map(|at| rule(&space, at)).collect::<Result<Vec<_>, _>>();
        let swapped = (start..end).step_by(4096)
            .filter(|&at| state(&space, at) == Is::Swapped && space.mapping.vma_at(at).unwrap().flags.0 == 34).count();

        let space = Arc::new(Space(RefCell::new(space)));
        SPACE.with(|current| *current.borrow_mut() = Some(space.clone()));
        RELEASED.with(|count| count.set(0));
        let result = dontneed(start, end);
        assert_eq!(result, asked.as_ref().map(|_| ()).map_err(|&errno| errno));
        results[match result { Ok(()) => 0, Err(12) => 1, Err(_) => 2 }] += 1;
        let space = space.0.borrow();
        let mut index = 0;
        every(&mut |at| {
            let now = state(&space, at);
            match &asked {
                Ok(after) if start <= at && at < end => assert_eq!(now, after[((at - start) / PAGE_SIZE) as usize]),
                // A refusal discards nothing. A shared page may have its copy.
                Err(_) => match (before[index], now) {
                    (Is::There(a, _), Is::There(b, _)) => assert_eq!(a, b),
                    (a, b) => assert_eq!(a, b),
                },
                _ => assert_eq!(now, before[index], "a page outside the range"),
            }
            index += 1;
        });
        if result.is_ok() { assert_eq!(RELEASED.with(Cell::get), swapped as u64, "each place in swap, once"); }
    }
    assert!(results.iter().all(|&count| count > 100), "{results:?}");

    // A thread's stack of 8 MiB, of which it used three pages at the top.
    let mut space = SpaceMut::default();
    let mut table = ProcessPageTable::default();
    let end = 0x1000_0000;
    space.mapping.0.push(Vma { start: VirtAddr(end - (8 << 20)), end: VirtAddr(end), flags: MmapFlags(34) });
    for page in 1..4 { table.pages.insert(end - page * PAGE_SIZE, (Box::new([1; 4096]), PageTableFlags(7))); }
    space.tables.table = Some(Box::new(table));
    SPACE.with(|current| *current.borrow_mut() = Some(Arc::new(Space(RefCell::new(space)))));
    READ.with(|count| count.set(0));
    dontneed(end - (8 << 20), end).unwrap();
    let read = READ.with(Cell::get);
    assert!(read < 600, "{read} entries read for three pages");
}
"""


def value(source, name):
    line = next(line for line in source.splitlines() if line.startswith(f"const {name}: "))
    return line.split("= ")[1].rstrip(";")


class MadviseDontneed(unittest.TestCase):
    def test_each_page_of_a_range_is_as_the_manual_says(self):
        source = (ROOT / "kernel/src/syscall/memory_advice.rs").read_text()
        program = HARNESS.replace("@PASS@", "#[derive(Clone, Copy, PartialEq, Eq)]\n" + item(source, "enum Pass {"))
        program = program.replace("@PAGES@", value(source, "DISCARD_PAGES")).replace("@STEPS@", value(source, "DISCARD_STEPS"))
        program = program.replace("@ANONYMOUS@", item(source, "fn discard_anonymous("))
        program = program.replace("@DONTNEED@", item(source, "fn dontneed_pass("))
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "dontneed.rs"
            path.write_text(program)
            subprocess.run(["rustc", "--edition=2021", "-O", "-C", "debug-assertions", "-A", "warnings",
                            "-o", folder + "/dontneed", path], check=True)
            run = subprocess.run([folder + "/dontneed"], capture_output=True, text=True)
        self.assertEqual(run.returncode, 0, run.stderr)


if __name__ == "__main__":
    unittest.main()
