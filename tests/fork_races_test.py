"""What another thread meets while a process forks, one order of steps at a time.

Compiled on the host from the tree:
- `MapState::revoke` and `live_space` (file_map.rs) with `memory::fork_copy`, whole: a truncated
  file's pages are taken from a fork's child too when the child is published right after the
  revocation looked for it;
- `fault_raced_mapping` and `el0_leaf_allows` (aarch64/exception.rs), and `copy_fault_raced_mapping`
  (interrupts.rs), with `retried` (fault.rs): the user-copy routine's write to a page whose copy
  another thread broke first runs again, as a program's own does.
"""
from pathlib import Path
import unittest

from arm64_lean_return_test import item
from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


def read(rel):
    return (ROOT / rel).read_text(encoding='utf-8')


def fill(harness, parts):
    code = harness.replace('@ROOT@', str(ROOT))
    for name, part in parts.items():
        assert part, name
        code = code.replace(f'@{name}@', part)
    return code


REVOKE = r'''
#![allow(dead_code)]
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use memory::file_map;

const PAGE_SIZE: u64 = 4096;
const REVOKE_WINDOW: u64 = 64;
const PARENT: u64 = 0x1000;
const CHILD: u64 = 0x2000;

mod memory {
    #[path = "@ROOT@/kernel/src/memory/fork_copy.rs"]
    pub mod fork_copy;
    pub mod address_space { pub use crate::AddressSpace; }
    pub mod process_memory {
        #[derive(Default)]
        pub struct LeafBatch;
        impl LeafBatch { pub fn new() -> Self { Self } }
    }
    pub mod file_map {
    use crate::{Page, Process, Table, PAGE_SIZE, REVOKE_WINDOW};
    use std::sync::{Arc, Mutex, MutexGuard};
    type ProcessId = u64;
    pub struct Rec { pub id: u64, pub pid: u64, pub space: u64, pub pgoff: u64, pub pages: u64 }
    impl Rec {
        fn writable_shared(&self) -> bool { true }
        fn page(&self, index: u64) -> Page { Page(index * PAGE_SIZE) }
        fn index(&self, address: u64) -> u64 { address / PAGE_SIZE }
    }
    pub struct CachePage { frame: u64 }
    impl CachePage { fn dirty(&self) -> bool { false } }
    /// The cache has given its pages up.
    pub struct Pages;
    impl Pages { fn get(&self, _: u64) -> Option<&CachePage> { None } }
    pub struct Inner { pub bindings: Vec<Rec>, pub pages: Pages }
    pub struct Lock(pub Mutex<Inner>);
    impl Lock { fn lock(&self) -> MutexGuard<'_, Inner> { self.0.lock().unwrap() } }
    pub struct State { pub inner: Lock }
    pub struct MapState { pub state: State }
    fn revoke_entry(pt: &mut Table, page: Page, _: &mut super::process_memory::LeafBatch) -> bool {
        pt.mapped.retain(|mapped| mapped * PAGE_SIZE != page.0);
        true
    }
    impl MapState {
        pub fn truncate(&self) { self.revoke(1, 2, Entries::All); }
@REVOKE@
    }
@ENTRIES@
@SPACE_STATE@
@LIVE_SPACE@
    }
}
#[path = "@ROOT@/tools/test-support/progress.rs"]
mod progress;
mod sync { pub use crate::progress::Progress; }
mod task {
    pub mod scheduler { pub const MAX_CPUS: usize = 1; pub fn current_cpu() -> usize { 0 } }
}

/// The process table, and what happens as soon as somebody lets go of it.
static ROWS: Mutex<BTreeMap<u64, Process>> = Mutex::new(BTreeMap::new());
static NEXT: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

pub struct Process { address_space: Option<Arc<AddressSpace>> }
impl Process { fn is_tombstone(&self) -> bool { false } }
mod process {
    pub struct Manager<'a>(std::sync::MutexGuard<'a, std::collections::BTreeMap<u64, crate::Process>>);
    impl Manager<'_> {
        pub fn get_process(&self, pid: u64) -> Option<&crate::Process> { self.0.get(&pid) }
        pub fn iter_processes(&self) -> impl Iterator<Item = (&u64, &crate::Process)> { self.0.iter() }
    }
    pub fn with_process_manager<R>(f: impl FnOnce(&mut Manager<'_>) -> R) -> Option<R> {
        let mut manager = Manager(crate::ROWS.lock().unwrap());
        let result = f(&mut manager);
        drop(manager);
        let next = crate::NEXT.lock().unwrap().take();
        if let Some(next) = next { next() }
        Some(result)
    }
}

/// An address space whose table maps file pages at their addresses.
pub struct AddressSpace { id: u64, tables: Mutex<Tables> }
struct Tables { table: Option<Box<Table>> }
pub struct Table { space: u64, mapped: Vec<u64> }
impl AddressSpace {
    fn new(id: u64) -> Arc<Self> {
        Arc::new(Self { id, tables: Mutex::new(Tables { table: Some(Box::new(Table { space: id, mapped: vec![0, 1] })) }) })
    }
    fn id(&self) -> u64 { self.id }
    fn tables(&self) -> MutexGuard<'_, Tables> { self.tables.lock().unwrap() }
    fn mapped(&self) -> Vec<u64> { self.tables().table.as_ref().unwrap().mapped.clone() }
}
#[derive(Clone, Copy)]
pub struct Page(u64);
impl Page { fn start_address(self) -> Self { self } fn as_u64(self) -> u64 { self.0 } }
impl Table {
    fn address_space(&self) -> u64 { self.space }
    fn next_mapped_page(&self, from: u64, end: u64) -> Option<Page> {
        self.mapped.iter().map(|page| page * PAGE_SIZE).filter(|&at| at >= from && at < end).min().map(Page)
    }
    fn get_page_info(&self, page: Page) -> Option<(u64, ())> { Some((page.0, ())) }
}

#[test]
fn a_child_published_after_the_look_for_it_keeps_no_page_past_the_end() {
    let (parent, child) = (AddressSpace::new(PARENT), AddressSpace::new(CHILD));
    ROWS.lock().unwrap().insert(1, Process { address_space: Some(parent.clone()) });
    let rec = |id, pid, space| file_map::Rec { id, pid, space, pgoff: 0, pages: 2 };
    let file = file_map::MapState { state: file_map::State { inner: file_map::Lock(Mutex::new(file_map::Inner {
        bindings: vec![rec(1, 1, PARENT), rec(2, 2, CHILD)], pages: file_map::Pages })) } };
    // The fork has copied both pages. It publishes the child, and stops forming it, in one
    // hold of the process table, as soon as the revocation has looked for the child there.
    let mut claim = memory::fork_copy::CopyClaim::take(PARENT, CHILD);
    claim.end_copy();
    let publish = child.clone();
    *NEXT.lock().unwrap() = Some(Box::new(move || {
        // The parent's binding came first. The next look is for the child.
        *NEXT.lock().unwrap() = Some(Box::new(move || {
            let mut rows = ROWS.lock().unwrap();
            rows.insert(2, Process { address_space: Some(publish) });
            drop(claim);
        }));
    }));
    file.truncate();
    assert_eq!(parent.mapped(), [0]);
    assert_eq!(child.mapped(), [0], "the child keeps a page that the file has lost");
}
'''

FAULTS = r'''
#![allow(dead_code)]
use std::cell::Cell;

const COPY: u64 = 0x100;
const BUFFER: u64 = 0x40_0000;

/// The page of the buffer, as the tables have it when the fault looks.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Page { Absent, ReadOnly, Marked, Writable }

thread_local! {
    static PAGE: Cell<Page> = const { Cell::new(Page::Writable) };
    static OUT_OF_MEMORY: Cell<bool> = const { Cell::new(false) };
}

pub struct Space;
impl Space { fn tables(&self) {} }
mod syscall { pub mod userptr {
    pub fn uaccess_fixup(pc: u64, _: u64) -> Option<u64> { (pc == crate::COPY).then_some(pc + 4) }
    pub fn uaccess_nofault() -> bool { false }
} }
mod memory {
    pub mod address_space {
        #[derive(PartialEq)]
        pub enum Lookup { Resolved, Unhandled }
    }
    pub mod fault {
        #[derive(Clone, Copy, PartialEq)]
        pub enum Resolution { Unhandled, Resolved, Signal(u32), OutOfMemory, Busy, Held, Killed }
        pub struct Regime;
        /// A step after one that got no memory ends the same way (`Regime::step`).
        pub fn resolve(_: &Regime, _: &crate::Space, _: bool, mut lookup: impl FnMut(&()) -> super::address_space::Lookup) -> Resolution {
            if crate::OUT_OF_MEMORY.get() { return Resolution::OutOfMemory }
            if lookup(&()) == super::address_space::Lookup::Resolved { Resolution::Resolved } else { Resolution::Unhandled }
        }
        fn busy_refaults() -> bool { !crate::syscall::userptr::uaccess_nofault() }
@RETRIED@
    }
}
use memory::address_space::Lookup;
use memory::fault::Regime;

mod paging { pub const DESC_SW_COW: u64 = 1 << 55; }
mod arm {
    use super::*;
    const ACCESSED: u64 = 1 << 10;
    const USER: u64 = 1 << 6;
    const READ_ONLY: u64 = 1 << 7;
    fn fault_space() -> Option<&'static Space> { Some(&Space) }
    fn el0_entry_allows(_: u64, write: bool) -> bool {
        let entry = 0b11 | match PAGE.get() {
            Page::Absent => return false,
            Page::ReadOnly => ACCESSED | USER | READ_ONLY,
            Page::Marked => ACCESSED | USER | READ_ONLY | paging::DESC_SW_COW,
            Page::Writable => ACCESSED | USER,
        };
        el0_leaf_allows(entry, write)
    }
@ARM@
@LEAF@
    /// A permission fault at the last level, on a write if `write`.
    pub fn runs_again(pc: u64, user: bool, write: bool) -> bool {
        fault_raced_mapping(pc, user, BUFFER, 0x0F | (write as u32) << 6, &Regime)
    }
}
mod x86 {
    use super::*;
    #[derive(Clone, Copy)]
    pub struct VirtAddr(u64);
    pub struct PageFaultErrorCode(u64);
    impl PageFaultErrorCode {
        const CAUSED_BY_WRITE: u64 = 2;
        fn contains(&self, bit: u64) -> bool { self.0 & bit != 0 }
    }
    mod x86_64 { pub mod structures { pub mod paging {
        #[derive(Clone, Copy)]
        pub struct PageTableFlags(pub u64);
        impl PageTableFlags {
            pub const PRESENT: Self = Self(1);
            pub const WRITABLE: Self = Self(2);
            pub const USER_ACCESSIBLE: Self = Self(4);
        }
        impl std::ops::BitOr for PageTableFlags { type Output = Self; fn bitor(self, b: Self) -> Self { Self(self.0 | b.0) } }
        impl std::ops::BitOrAssign for PageTableFlags { fn bitor_assign(&mut self, b: Self) { self.0 |= b.0 } }
    } } }
    fn fault_space(_: u64) -> Option<&'static Space> { Some(&Space) }
    fn resolve_stale_translation(_: u64, _: VirtAddr, needed: x86_64::structures::paging::PageTableFlags, copies: bool) -> bool {
        match PAGE.get() {
            Page::Absent => false,
            Page::ReadOnly => needed.0 & 2 == 0,
            Page::Marked => needed.0 & 2 == 0 || copies,
            Page::Writable => true,
        }
    }
@X86@
    pub fn runs_again(write: bool) -> bool {
        copy_fault_raced_mapping(VirtAddr(BUFFER), PageFaultErrorCode(1 | (write as u64) << 1), 0, &Regime)
    }
}

/// The system call's write faulted on a mark. Before its fault looked, another thread broke the
/// copy, and in the second case a fork marked the page again.
#[test]
fn a_system_calls_buffer_whose_copy_another_thread_broke_is_written() {
    for page in [Page::Writable, Page::Marked] {
        PAGE.set(page);
        assert!(arm::runs_again(COPY, false, true), "ARM64: EFAULT for a page that is {page:?}");
        assert!(x86::runs_again(true), "x86-64: EFAULT for a page that is {page:?}");
        assert!(arm::runs_again(0, true, true), "the same for a program's own write");
    }
}

#[test]
fn a_bad_buffer_is_still_refused() {
    for (page, write) in [(Page::Absent, true), (Page::Absent, false), (Page::ReadOnly, true)] {
        PAGE.set(page);
        assert!(!arm::runs_again(COPY, false, write) && !x86::runs_again(write), "{page:?} {write}");
    }
    // The page still has its mark because there was no memory for the copy: this ends.
    PAGE.set(Page::Marked);
    OUT_OF_MEMORY.set(true);
    assert!(!arm::runs_again(COPY, false, true) && !x86::runs_again(true));
    OUT_OF_MEMORY.set(false);
    // The kernel's own access, not the user-copy routine's, is a defect to report.
    PAGE.set(Page::Writable);
    assert!(!arm::runs_again(0, false, true));
}
'''


class ForkRaces(unittest.TestCase):
    def test_revocation_finds_a_child_at_every_moment(self):
        source = read('kernel/src/memory/file_map.rs')
        run_rust(self, fill(REVOKE, {
            'REVOKE': item(source, '    fn revoke('),
            'ENTRIES': '#[derive(Clone, Copy, PartialEq, Eq)]\n' + item(source, 'enum Entries {'),
            'SPACE_STATE': item(source, 'enum SpaceState {'),
            'LIVE_SPACE': item(source, 'fn live_space('),
        }))

    def test_a_copy_to_a_program_runs_again(self):
        arm = read('kernel/src/arch_impl/aarch64/exception.rs')
        x86 = read('kernel/src/interrupts.rs')
        # Both handlers ask before the copy takes its fault exit.
        self.assertRegex(arm, r'if fault_raced_mapping\(frame_ref\.elr, from_el0, far, iss, &regime\)')
        self.assertRegex(x86, r'\|\| copy_fault_raced_mapping\(addr, error_code, cr3, &regime\);\s*drop\(regime\);\s*if !resolved')
        run_rust(self, fill(FAULTS, {
            'RETRIED': item(read('kernel/src/memory/fault.rs'), 'pub(crate) fn retried('),
            'ARM': item(arm, 'fn fault_raced_mapping('),
            'LEAF': item(arm, 'fn el0_leaf_allows('),
            'X86': item(x86, 'fn copy_fault_raced_mapping('),
        }))


if __name__ == '__main__':
    unittest.main()
