"""A fork on x86-64 walks its parent's own root slots and not the kernel's.

`share_user_leaves` is the kernel's own text over page tables of ordinary
memory. The kernel's image lies in a slot below the user half's end that every
address space inherits, and a fork went through each of its pages.
"""

import subprocess
import tempfile
import unittest
from pathlib import Path

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]

HARNESS = r"""
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq)]
struct PageTableFlags(u64);
impl PageTableFlags {
    const PRESENT: Self = Self(1);
    const WRITABLE: Self = Self(2);
    const USER: Self = Self(4);
    const HUGE_PAGE: Self = Self(128);
    fn contains(self, other: Self) -> bool { self.0 & other.0 == other.0 }
}
#[derive(Clone, Copy)]
struct VirtAddr(u64);
impl VirtAddr { fn new(at: u64) -> Self { Self(at) } fn as_u64(self) -> u64 { self.0 } }
#[derive(Clone, Copy)]
struct PhysAddr(u64);
impl PhysAddr { fn as_u64(self) -> u64 { self.0 } }
#[derive(Clone, Copy)]
struct Frame(u64);
impl Frame { fn start_address(self) -> PhysAddr { PhysAddr(self.0) } }

/// An entry: an address of 4 KiB alignment and its flags.
#[derive(Clone, Copy)]
struct Entry(u64);
impl Entry {
    fn addr(self) -> PhysAddr { PhysAddr(self.0 & !0xfff) }
    fn flags(self) -> PageTableFlags { PageTableFlags(self.0 & 0xfff) }
    fn set_addr(&mut self, at: PhysAddr, flags: PageTableFlags) { self.0 = at.0 | flags.0; }
}
fn descriptor_entry(raw: u64) -> Entry { Entry(raw) }
fn descriptor_value(entry: Entry) -> u64 { entry.0 }

#[repr(align(4096))]
struct Table([AtomicU64; 512]);
fn table() -> &'static Table { Box::leak(Box::new(Table([const { AtomicU64::new(0) }; 512]))) }
fn at(table: &'static Table) -> u64 { table as *const Table as u64 }
/// The harness has the tables at their "physical" addresses.
unsafe fn descriptors<'a>(phys: PhysAddr) -> &'a [AtomicU64; 512] { &(*(phys.0 as *const Table)).0 }

mod leaf_audit {
    @VACANT@
}
@PRESENT@

mod memory { pub mod tlb { pub fn flush_user_all(_: u64) { crate::FLUSHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed); } } }
static FLUSHES: AtomicU64 = AtomicU64::new(0);
#[macro_export]
macro_rules! trace_count { ($($any:tt)*) => {} }

const ROOT_SLOT_WORDS: usize = 8;
#[derive(Clone, Copy)]
@OWNERSHIP@
@OWNERSHIP_IMPL@
#[derive(PartialEq)]
@CUSTODY@

struct ProcessPageTable { level_4_frame: Frame, owned_root_slots: RootSlotOwnership }
impl ProcessPageTable {
    fn root_slot_custody(&self, at: u64) -> RootSlotCustody {
        if self.owned_root_slots.contains((at >> 39 & 511) as usize) { RootSlotCustody::Owned } else { RootSlotCustody::Inherited }
    }
    fn keep_huge<F>(_: &mut F, _: VirtAddr, _: PhysAddr, _: PageTableFlags) -> Result<(), &'static str> {
        Err("the kernel's large page")
    }
    @SHARE@
}

/// Map the page at `virt`, making the tables on the way.
fn map(root: &'static Table, virt: u64, flags: u64) -> &'static AtomicU64 {
    let mut table_at = root;
    for shift in [39, 30, 21] {
        let entry = &table_at.0[(virt >> shift & 511) as usize];
        if entry.load(Ordering::Relaxed) == 0 { entry.store(at(table()) | 7, Ordering::Relaxed); }
        table_at = unsafe { &*((entry.load(Ordering::Relaxed) & !0xfff) as *const Table) };
    }
    let entry = &table_at.0[(virt >> 12 & 511) as usize];
    entry.store(virt & 0xffff_f000 | flags, Ordering::Relaxed);
    entry
}

fn main() {
    let root = table();
    let mut owned_root_slots = RootSlotOwnership::new();
    for slot in [0, 5, 255] { owned_root_slots.insert(slot); }
    let own = [0x1000, 0x40_0000, 5 << 39 | 0x7000, 255 << 39 | 0xf000];
    let pages = own.map(|virt| map(root, virt, 7));
    // The kernel's image and a large page of the kernel's, in slots every
    // address space inherits.
    let image: Vec<_> = (0..1024).map(|page| map(root, 1 << 39 | page << 12, 3)).collect();
    let large = table();
    large.0[0].store(0x4000_0000 | 1 | 128, Ordering::Relaxed);
    root.0[2].store(at(large) | 3, Ordering::Relaxed);

    let space = ProcessPageTable { level_4_frame: Frame(at(root)), owned_root_slots };
    let mut seen = Vec::new();
    let result = space.share_user_leaves(|virt, _, flags| {
        seen.push(virt.as_u64());
        Ok(Some(PageTableFlags(flags.0 & !PageTableFlags::WRITABLE.0)))
    });
    assert_eq!(result, Ok(()));
    assert_eq!(seen, own, "each page of the process, and none of the kernel's");
    for page in pages { assert_eq!(page.load(Ordering::Relaxed) & 7, 5, "the parent keeps its page, without write"); }
    for page in image { assert_eq!(page.load(Ordering::Relaxed) & 7, 3, "a page of the kernel's changed"); }
    assert_eq!(FLUSHES.load(Ordering::Relaxed), 1, "the lowered pages' translations go, once");
}
"""


class ForkOwnedSlots(unittest.TestCase):
    def test_a_fork_shares_each_own_page_and_reads_no_page_of_the_kernel(self):
        source = (ROOT / "kernel/src/memory/process_memory.rs").read_text()
        audit = (ROOT / "kernel/src/memory/leaf_audit.rs").read_text()
        program = HARNESS
        for name, text, marker in (
            ("@VACANT@", audit, "pub(super) fn vacant_run<T>("),
            ("@PRESENT@", source, "fn present_entries("),
            ("@OWNERSHIP@", source, "struct RootSlotOwnership {"),
            ("@OWNERSHIP_IMPL@", source, "impl RootSlotOwnership {"),
            ("@CUSTODY@", source, "enum RootSlotCustody {"),
            ("@SHARE@", source, "pub(crate) fn share_user_leaves<F>("),
        ):
            program = program.replace(name, item(text, marker))
        # The rule is x86-64's, whatever processor compiles this.
        program = program.replace('target_arch = "x86_64"', "all()").replace('target_arch = "aarch64"', "any()")
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "slots.rs"
            path.write_text(program)
            subprocess.run(["rustc", "--edition=2021", "-A", "warnings", "-o", folder + "/slots", path], check=True)
            run = subprocess.run([folder + "/slots"], capture_output=True, text=True)
        self.assertEqual(run.returncode, 0, run.stderr)


if __name__ == "__main__":
    unittest.main()
