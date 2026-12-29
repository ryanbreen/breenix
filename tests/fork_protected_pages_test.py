"""fork gives the child each page of the parent, whatever its protection (#4485).

`setup_cow_pages_with_vmas` is the kernel's own text over a table that keeps a
flag word and a custody record per page, as the kernel's does.
"""

import subprocess
import tempfile
import unittest
from pathlib import Path

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]

HARNESS = r"""
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq)]
struct PageTableFlags(u32);
#[allow(dead_code)]
impl PageTableFlags {
    const PRESENT: Self = Self(1);
    const WRITABLE: Self = Self(2);
    const USER_ACCESSIBLE: Self = Self(4);
    const HUGE_PAGE: Self = Self(8);
    const COW: Self = Self(16);
    fn contains(self, other: Self) -> bool { self.0 & other.0 == other.0 }
}
fn make_cow_flags(flags: PageTableFlags) -> PageTableFlags {
    PageTableFlags(flags.0 & !PageTableFlags::WRITABLE.0 | PageTableFlags::COW.0)
}
#[derive(Clone, Copy)]
struct VirtAddr(u64);
impl VirtAddr { fn as_u64(self) -> u64 { self.0 } }
#[derive(Clone, Copy)]
struct Page<S>(u64, std::marker::PhantomData<S>);
struct Size4KiB;
impl Page<Size4KiB> { fn containing_address(at: VirtAddr) -> Self { Self(at.0, std::marker::PhantomData) } }
struct PhysFrame(u64);
impl PhysFrame { fn containing_address(at: u64) -> Self { Self(at) } }

/// The one shared mapping, by its range.
pub struct VmaIndex(std::ops::Range<u64>);
fn is_in_shared_vma(at: VirtAddr, vmas: &VmaIndex, _: &mut Option<()>) -> bool { vmas.0.contains(&at.0) }

mod crate_memory_swap { pub fn share() {} }
mod memory { pub mod swap { pub use crate::crate_memory_swap::share; } }

#[derive(Default)]
pub struct Swapped;
impl Swapped {
    fn is_empty(&self) -> bool { true }
    fn copy_from<S>(&mut self, _: &Self, _: impl Fn(u64) -> bool, _: S) -> Result<(), ()> { Ok(()) }
}

#[derive(Default)]
pub struct ProcessPageTable {
    entries: std::cell::RefCell<BTreeMap<u64, (u64, PageTableFlags)>>,
    records: BTreeSet<u64>,
    swapped: Swapped,
}
#[derive(Default)]
struct ForkCursor(usize);
impl ProcessPageTable {
    fn share_user_leaves(
        &self,
        mut f: impl FnMut(VirtAddr, u64, PageTableFlags) -> Result<Option<PageTableFlags>, &'static str>,
    ) -> Result<(), &'static str> {
        for (&at, entry) in self.entries.borrow_mut().iter_mut() {
            if let Some(flags) = f(VirtAddr(at), entry.0, entry.1)? { entry.1 = flags; }
        }
        Ok(())
    }
    #[allow(dead_code)]
    fn has_leaf_record(&self, at: u64) -> bool { self.records.contains(&at) }
    fn map_page(&mut self, page: Page<Size4KiB>, frame: PhysFrame, flags: PageTableFlags) -> Result<(), ()> {
        self.map_page_as(page, frame, flags, flags.contains(PageTableFlags::USER_ACCESSIBLE))
    }
    fn map_forked_page(
        &mut self, cursor: &mut ForkCursor, page: Page<Size4KiB>, frame: PhysFrame, flags: PageTableFlags,
    ) -> Result<(), ()> {
        cursor.0 += 1;
        self.map_page_as(page, frame, flags, true)
    }
    fn finish_forked_pages(&mut self, cursor: ForkCursor) {
        assert_eq!(cursor.0, self.records.len(), "pages the child has and never counts");
    }
    fn map_page_as(
        &mut self, page: Page<Size4KiB>, frame: PhysFrame, flags: PageTableFlags, user_mapping: bool,
    ) -> Result<(), ()> {
        if user_mapping { self.records.insert(page.0); }
        assert!(self.entries.borrow_mut().insert(page.0, (frame.0, flags)).is_none());
        Ok(())
    }
}

@FORK@

fn main() {
    use PageTableFlags as F;
    let (none, read) = (F::PRESENT, F(F::PRESENT.0 | F::USER_ACCESSIBLE.0));
    let write = F(read.0 | F::WRITABLE.0);
    let cow = F(read.0 | F::COW.0);
    let mut parent = ProcessPageTable::default();
    let mut map = |at: u64, flags, user| {
        parent.map_page_as(Page(at, std::marker::PhantomData), PhysFrame(at + 0x100_0000), flags, user).unwrap();
    };
    map(0x1000, write, true);
    map(0x2000, read, true);
    map(0x3000, none, true); // mprotect(2) with PROT_NONE
    map(0x4000, none, false); // a page of the kernel's
    map(0x8000, none, true); // PROT_NONE in a window mapping
    map(0x9000, none, true); // PROT_NONE in a shared mapping
    let mut child = ProcessPageTable::default();
    let count = setup_cow_pages_with_vmas(&parent, &mut child, &VmaIndex(0x9000..0xa000), &[(0x8000, 0x9000)]);
    let expected: BTreeMap<u64, (u64, F)> = [(0x1000, cow), (0x2000, read), (0x3000, none), (0x9000, none)]
        .map(|(at, flags)| (at, (at + 0x100_0000, flags))).into();
    assert_eq!(*child.entries.borrow(), expected, "the child's pages");
    assert_eq!(child.records, expected.keys().copied().collect(), "the pages whose frames it gives back at its end");
    assert_eq!(count, Ok(4));
}
"""


class ForkProtectedPages(unittest.TestCase):
    def test_the_child_gets_the_pages_without_access_too(self):
        source = (ROOT / "kernel/src/process/fork.rs").read_text()
        program = HARNESS.replace("@FORK@", item(source, "pub fn setup_cow_pages_with_vmas("))
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "fork.rs"
            path.write_text(program)
            subprocess.run(["rustc", "--edition=2021", "-A", "dead_code", "-o", folder + "/fork", path], check=True)
            run = subprocess.run([folder + "/fork"], capture_output=True, text=True)
        self.assertEqual(run.returncode, 0, run.stderr)


if __name__ == "__main__":
    unittest.main()
