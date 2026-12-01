#!/usr/bin/env python3
"""DEV-153(3): op 6's GPU table release must not leave the slab holding a page.

breengel's windows/churn read, at 65d531d4a, "after 100 cycles MemFree changed by -4 kB;
frames gained by allocation site: 1 at memory/kmem.rs:164": one more slab page after the
second reading's test-control op 6 than after the first, with the live objects the same.

#3440's 638c707bb put `gpu::release_table_spare()` into op 6. `Rows::release_spare`
moves a table whose capacity grew past its rows into a fresh exact allocation, and below
a page that allocation is a slab object. When op 6 runs the table release before
`kmem::release_slab_caches()`, the allocation pops the CPU's magazine, whose top round
is the last object of that class freed on this CPU, wherever its page is. A churn's
transient objects can leave that round in a slab page that holds no other live object:
the release would have given that page back, and the table now keeps it.

This test compiles the production slab layer (kernel/src/memory/slab_cache.rs and
magazine.rs) and kernel/src/gpu/rows.rs unchanged. A global allocator routes the test
thread's small allocations to that slab layer, on one registered CPU, over a page layer
that counts its pages. Op 6 is replayed in the order kernel/src/test_control.rs gives its
RELEASE_CACHES arm: each `release_table_spare()` is the table's `release_spare` and each
`release_slab_caches()` is `Kmem::release_cached`.

For a family of churns (neighbors sharing the table's page, transient objects of the
table's exact class, both free orders, one or several cycles), each cycle growing the
table by a row and removing it again, it checks:
- after a complete op 6 the slab holds no more pages than after the complete op 6
  before the churn, whose rows were the same;
- the release still gives the table's spare capacity back, with its rows intact.

Run with the repository's toolchain (rust-toolchain.toml).
"""
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


control_rs = (ROOT / "kernel/src/test_control.rs").read_text()
op6 = block(control_rs, "tc_op::RELEASE_CACHES =>")
steps = re.findall(r"crate::gpu::release_table_spare\(\)|crate::memory::kmem::release_slab_caches\(\)", op6)
problems = []
if not any("gpu" in step for step in steps):
    problems.append("op 6 does not release the GPU core's tables")
if not any("kmem" in step for step in steps):
    problems.append("op 6 does not release the slab caches")
replay = "\n".join(
    "    complete &= table_release(table);" if "gpu" in step else "    complete &= slab_release(k);"
    for step in steps
)

HARNESS = r'''
#![allow(dead_code, unused_imports)]
extern crate alloc;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicPtr, Ordering::SeqCst};

#[path = "@@ROOT@@/kernel/src/memory/slab_cache.rs"]
mod slab_cache;
#[path = "@@ROOT@@/kernel/src/memory/magazine.rs"]
mod magazine;
#[path = "@@ROOT@@/kernel/src/gpu/rows.rs"]
mod rows;

use magazine::{CpuCaches, Kmem};
use rows::Rows;
use slab_cache::{class_of, Backing, Short, Slab, PAGE};

const PAGES: usize = 1024;

/// The page layer: a fixed region of host pages, the lowest free one first, and the
/// per-page slab record `FrameMeta` holds in the kernel. It allocates nothing itself.
struct SimPages {
    base: usize,
    used: Box<[Cell<bool>]>,
    slabs: Box<[Cell<usize>]>,
}

impl SimPages {
    fn new() -> Self {
        let layout = Layout::from_size_align(PAGES * PAGE, PAGE).unwrap();
        let base = unsafe { System.alloc_zeroed(layout) } as usize;
        assert!(base != 0);
        Self {
            base,
            used: (0..PAGES).map(|_| Cell::new(false)).collect(),
            slabs: (0..PAGES).map(|_| Cell::new(0)).collect(),
        }
    }
    fn index(&self, address: usize) -> Option<usize> {
        address.checked_sub(self.base).map(|o| o / PAGE).filter(|&i| i < PAGES)
    }
    fn held(&self) -> usize {
        self.used.iter().filter(|u| u.get()).count()
    }
}

impl Backing for SimPages {
    fn take_page(&self, _wait: bool) -> Result<NonNull<u8>, Short> {
        let i = (0..PAGES).find(|&i| !self.used[i].get()).ok_or(Short::NoPage)?;
        self.used[i].set(true);
        Ok(NonNull::new((self.base + i * PAGE) as *mut u8).unwrap())
    }
    fn give_page(&self, page: NonNull<u8>) {
        let i = self.index(page.as_ptr() as usize).expect("a page from elsewhere");
        assert!(self.used[i].get(), "a page given back twice");
        assert_eq!(self.slabs[i].get(), 0, "a page given back with its slab record set");
        self.used[i].set(false);
    }
    fn set_slab(&self, page: NonNull<u8>, slab: *mut Slab) {
        let i = self.index(page.as_ptr() as usize).unwrap();
        self.slabs[i].set(slab as usize);
    }
    fn slab(&self, page: NonNull<u8>) -> *mut Slab {
        self.index(page.as_ptr() as usize).map_or(std::ptr::null_mut(), |i| self.slabs[i].get() as *mut Slab)
    }
    fn now_ms(&self) -> u64 {
        0
    }
}

/// The world whose slab layer serves the routed thread's small allocations.
static WORLD: AtomicPtr<Kmem<SimPages>> = AtomicPtr::new(std::ptr::null_mut());
thread_local! {
    static ROUTED: Cell<bool> = const { Cell::new(false) };
}

fn world() -> Option<&'static Kmem<SimPages>> {
    let k = WORLD.load(SeqCst);
    (!k.is_null()).then(|| unsafe { &*k })
}

fn slab_object(ptr: *mut u8) -> Option<&'static Kmem<SimPages>> {
    world().filter(|k| k.backing().index(ptr as usize).is_some())
}

/// The kernel's front as far as these objects go: up to a page from the slab layer on
/// CPU 0, a slab object resized within its class in place, and otherwise a new block,
/// the bytes copied, and the old block freed (kmem_core.rs `Front::reallocate`).
struct Router;
unsafe impl GlobalAlloc for Router {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ROUTED.with(Cell::get) {
            if let (Some(k), Some(class)) = (world(), class_of(layout.size(), layout.align())) {
                return k.alloc(class, Some(0), true).map_or(std::ptr::null_mut(), |p| p.as_ptr());
            }
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        match slab_object(ptr) {
            Some(k) => k.free(NonNull::new(ptr).unwrap(), class_of(layout.size(), layout.align()).unwrap(), Some(0)),
            None => unsafe { System.dealloc(ptr, layout) },
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let class = class_of(layout.size(), layout.align());
        if slab_object(ptr).is_some() && class.is_some() && class == class_of(new_size, layout.align()) {
            return ptr;
        }
        let new = Layout::from_size_align(new_size, layout.align()).unwrap();
        let block = unsafe { self.alloc(new) };
        if !block.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(ptr, block, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
        }
        block
    }
}
#[global_allocator]
static ALLOCATOR: Router = Router;

fn world_new() -> &'static Kmem<SimPages> {
    let k: &'static Kmem<SimPages> = Box::leak(Box::new(Kmem::new(SimPages::new())));
    let slots: Vec<std::sync::atomic::AtomicPtr<CpuCaches>> = vec![AtomicPtr::new(std::ptr::null_mut())];
    assert!(k.install_slots(Box::leak(slots.into_boxed_slice())));
    assert!(k.register(0, Box::leak(Box::new(CpuCaches::new()))));
    WORLD.store(k as *const _ as *mut _, SeqCst);
    k
}

fn routed<R>(f: impl FnOnce() -> R) -> R {
    ROUTED.with(|r| r.set(true));
    let out = f();
    ROUTED.with(|r| r.set(false));
    out
}

/// A row of 64 bytes: three rows are a 192-byte table, the peak's six a 400-byte one.
type Row = [u8; 60];
type Table = Rows<u32, Row>;

fn row(key: u32) -> Row {
    [key as u8; 60]
}

fn slab_release(k: &Kmem<SimPages>) -> bool {
    k.release_cached().1
}

fn table_release(table: &mut Table) -> bool {
    routed(|| table.release_spare())
}

/// Op 6 in kernel/src/test_control.rs's order.
fn op6(k: &Kmem<SimPages>, table: &mut Table) -> bool {
    let mut complete = true;
@@REPLAY@@
    complete
}

struct Churn {
    neighbors: usize,
    transients: usize,
    reverse: bool,
    cycles: usize,
}

/// Pages after the reading before the churn and after the reading after it.
fn readings(c: &Churn) -> (usize, usize) {
    let k = world_new();
    let mut table: Table = Rows::new();
    // Live through both readings: the table's three rows, and objects of the exact
    // table's class that share its slab page.
    let neighbors: Vec<Box<[u8; 192]>> = routed(|| {
        let mut held = Vec::with_capacity(c.neighbors);
        for key in 0..3 {
            table.try_insert(key, row(key)).unwrap();
        }
        for _ in 0..c.neighbors {
            held.push(Box::new([7u8; 192]));
        }
        held
    });
    assert!(op6(k, &mut table), "the first op 6 was incomplete");
    assert_eq!(table.capacity(), 3, "the release kept spare capacity");
    let before = k.backing().held();
    let mut transients: Vec<Box<[u8; 192]>> = routed(|| Vec::with_capacity(c.transients));
    for cycle in 0..c.cycles {
        routed(|| {
            // A window's rows: the table grows past its exact size, so its exact block is freed.
            table.try_insert(100 + cycle as u32, row(9)).unwrap();
            for _ in 0..c.transients {
                transients.push(Box::new([1u8; 192]));
            }
            if c.reverse {
                while transients.pop().is_some() {}
            } else {
                transients.drain(..).for_each(drop);
            }
            assert_eq!(table.remove(&(100 + cycle as u32)), Some(row(9)));
        });
    }
    routed(|| drop(transients));
    assert!(op6(k, &mut table), "the second op 6 was incomplete");
    assert_eq!(table.capacity(), 3, "the release kept the churn's spare capacity");
    assert!(table.iter().map(|(&key, value)| (key, *value)).eq((0..3).map(|key| (key, row(key)))), "the rows changed");
    let after = k.backing().held();
    routed(|| drop(neighbors));
    (before, after)
}

#[test]
fn a_release_with_the_same_rows_holds_no_more_slab_pages() {
    let mut gained = Vec::new();
    let mut cases = 0;
    for neighbors in [1, 5, 19] {
        for transients in [0, 1, 4, 16, 20, 40] {
            for reverse in [false, true] {
                for cycles in [1, 3] {
                    let churn = Churn { neighbors, transients, reverse, cycles };
                    let (before, after) = readings(&churn);
                    cases += 1;
                    if after > before {
                        gained.push(format!(
                            "neighbors={neighbors} transients={transients} reverse={reverse} cycles={cycles}: {before} -> {after} pages"));
                    }
                }
            }
        }
    }
    assert!(gained.is_empty(), "{} of {cases} churns left the slab holding more pages after op 6:\n{}",
        gained.len(), gained.join("\n"));
}
'''

harness = HARNESS.replace("@@ROOT@@", str(ROOT)).replace("@@REPLAY@@", replay)
behavior = 1
if not problems:
    with tempfile.TemporaryDirectory(prefix="breenix-gpu-table-slab-") as tmp:
        test = Path(tmp) / "gpu_table_slab.rs"
        test.write_text(harness)
        binary = Path(tmp) / "gpu_table_slab"
        subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
        behavior = subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode

for problem in problems:
    print("FAIL: " + problem)
sys.exit(1 if behavior or problems else 0)
