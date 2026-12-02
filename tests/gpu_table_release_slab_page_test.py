#!/usr/bin/env python3
"""DEV-153(3): op 6's GPU table release must not leave the slab holding a page.

breengel's windows/churn read, at 65d531d4a, "after 100 cycles MemFree changed by -4 kB;
frames gained by allocation site: 1 at memory/kmem.rs:164": one more slab page after the
second reading's test-control op 6 than after the first, with the live objects the same.

#3440's 638c707bb put `gpu::release_table_spare()` into op 6. The GPU core's release
(`Core::release_spare`, kernel/src/gpu/mod.rs) moves each table whose capacity grew past its
rows into a fresh exact allocation (`Rows::release_spare`, and the backlog's `VecDeque`),
and below a page that allocation is a slab object. It comes from the CPU's magazine, whose
top round is the last object of that class freed on this CPU, or one the magazine's refill
just took from a page the slab layer grew for it, wherever its page is. Such a round can sit
in a slab page that holds no other live object: the slab release would have given that page
back, and the table now keeps it.

This test compiles the production slab layer (kernel/src/memory/slab_cache.rs and
magazine.rs), kernel/src/gpu/rows.rs and the core's own `release_spare` (extracted from
kernel/src/gpu/mod.rs) unchanged, against a stand-in core with the same tables whose exact
copies share a size class. A global allocator routes the test thread's small allocations to
that slab layer, on one registered CPU, over a page layer that counts its pages. Op 6 is
replayed in the order kernel/src/test_control.rs gives its RELEASE_CACHES arm: each
`release_slab_caches()` is `Kmem::release_cached`, and `release_table_spare(..)` is the
core's release, given `Kmem::release_cached` where op 6 passes `release_slab_caches`.

For a family of churns (objects of the exact tables' class sharing their pages, transient
objects of that class, both free orders, one or several cycles), each cycle growing every
table by a row and removing it again, and with the reading's first op 6 either complete or
finding its first slab release incomplete (every depot lock held for that release only, as
another CPU would hold one, so the op answers EAGAIN and the runner asks again), it checks:
- after a complete op 6 the slab holds no more pages than after the complete op 6 before
  the churn, whose rows were the same;
- the release still gives every table's spare capacity back, with its rows intact.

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
gpu_rs = (ROOT / "kernel/src/gpu/mod.rs").read_text()
op6 = block(control_rs, "tc_op::RELEASE_CACHES =>")
release = block(gpu_rs, "fn release_spare(&mut self")
takes_callback = release.index(")") > release.index("&mut self") + len("&mut self")
problems = []
lines = []
# A slab release's result bound to a name, and a GPU step guarded by such a name
# (`name && crate::gpu::release_table_spare()`), are replayed with Rust's own short circuit.
released = set()
STEP = (r"(?:let\s+(\w+)\s*=\s*)?(?:(\w+)\s*&&\s*)?"
        r"(crate::gpu::release_table_spare\(([^)]*)\)|crate::memory::kmem::release_slab_caches\(\))")
for step in re.finditer(STEP, op6):
    name, guard, call, argument = step.groups()
    if call.startswith("crate::memory"):
        if guard:
            problems.append(f"op 6 guards a slab release with {guard!r}, which this test does not model")
        elif name:
            released.add(name)
            lines.append(f"    let op_{name} = slab_release(k);\n    complete &= op_{name};")
        else:
            lines.append("    complete &= slab_release(k);")
        continue
    if guard and guard not in released:
        problems.append(f"op 6 guards the GPU table release with {guard!r}, not a slab release's result")
        continue
    prefix = f"op_{guard} && " if guard else ""
    argument = argument.strip()
    if not takes_callback:
        lines.append(f"    complete &= {prefix}routed(|| core.release_spare());")
    elif argument == "crate::memory::kmem::release_slab_caches":
        lines.append(f"    complete &= {prefix}routed(|| core.release_spare(&mut || slab_release(k)));")
    else:
        problems.append(f"op 6 passes the core's release an argument this test does not model: {argument!r}")
if not any("release_spare" in line for line in lines):
    problems.append("op 6 does not release the GPU core's tables")
if not any("slab_release" in line for line in lines):
    problems.append("op 6 does not release the slab caches")
if takes_callback:
    entry = block(gpu_rs, "pub fn release_table_spare(")
    if "c.release_spare(" not in entry:
        problems.append("release_table_spare does not run the core's release")
replay = "\n".join(lines)
HARNESS = r'''
#![allow(dead_code, unused_imports)]
extern crate alloc;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::VecDeque;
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
// The core's tables, with rows of 64 bytes: three rows make a 192-byte table, the six a
// cycle's growth leaves room for a 400-byte one, so every exact copy shares one class.
type Row32 = [u8; 60];
type Row64 = [u8; 56];

struct Core {
    procs: Rows<u64, Row64>,
    contexts: Rows<u32, Row32>,
    resources: Rows<u32, Row32>,
    subs: Rows<u64, Row64>,
    syncs: Rows<u64, Row64>,
    done: Rows<u64, Option<[u8; 48]>>,
    backlog: VecDeque<(u64, Row64)>,
    retirement_slots: usize,
}

impl Core {
@@RELEASE@@
}

thread_local! {
    /// The next slab release finds every depot's lock held, as another CPU inside the
    /// depots would hold them, and only that release.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

fn slab_release(k: &Kmem<SimPages>) -> bool {
    if BUSY.with(|b| b.replace(false)) {
        let held: Vec<_> = (0..slab_cache::CLASS_COUNT).map(|class| k.hold_depot(class)).collect();
        let complete = k.release_cached().1;
        drop(held);
        return complete;
    }
    k.release_cached().1
}

/// Op 6 in kernel/src/test_control.rs's order.
fn op6(k: &Kmem<SimPages>, core: &mut Core) -> bool {
    let mut complete = true;
@@REPLAY@@
    complete
}

const ROWS: u64 = 3;

fn grow(core: &mut Core, key: u64) {
    let k32 = key as u32;
    core.procs.try_insert(key, [key as u8; 56]).unwrap();
    core.contexts.try_insert(k32, [key as u8; 60]).unwrap();
    core.resources.try_insert(k32, [key as u8; 60]).unwrap();
    core.subs.try_insert(key, [key as u8; 56]).unwrap();
    core.syncs.try_insert(key, [key as u8; 56]).unwrap();
    core.done.try_insert(key, Some([key as u8; 48])).unwrap();
    core.backlog.try_reserve(1).unwrap();
    core.backlog.push_back((key, [key as u8; 56]));
}

fn shrink(core: &mut Core, key: u64) {
    let k32 = key as u32;
    assert!(core.procs.remove(&key).is_some() && core.contexts.remove(&k32).is_some());
    assert!(core.resources.remove(&k32).is_some() && core.subs.remove(&key).is_some());
    assert!(core.syncs.remove(&key).is_some() && core.done.remove(&key).is_some());
    assert_eq!(core.backlog.pop_back().map(|(k, _)| k), Some(key));
}

fn capacities(c: &Core) -> [usize; 7] {
    [c.procs.capacity(), c.contexts.capacity(), c.resources.capacity(), c.subs.capacity(),
     c.syncs.capacity(), c.done.capacity(), c.backlog.capacity()]
}

fn intact(c: &Core) {
    let keys = || 0..ROWS;
    assert!(c.procs.iter().map(|(&k, v)| (k, *v)).eq(keys().map(|k| (k, [k as u8; 56]))), "the processes changed");
    assert!(c.contexts.iter().map(|(&k, v)| (u64::from(k), *v)).eq(keys().map(|k| (k, [k as u8; 60]))), "the contexts changed");
    assert!(c.resources.iter().map(|(&k, v)| (u64::from(k), *v)).eq(keys().map(|k| (k, [k as u8; 60]))), "the resources changed");
    assert!(c.done.iter().map(|(&k, v)| (k, *v)).eq(keys().map(|k| (k, Some([k as u8; 48])))), "the answers changed");
    assert!(c.backlog.iter().map(|(k, _)| *k).eq(keys()), "the backlog changed");
}

struct Churn {
    neighbors: usize,
    transients: usize,
    reverse: bool,
    cycles: usize,
    busy_first: bool,
}

/// Pages after the reading before the churn and after the reading after it.
fn readings(c: &Churn) -> (usize, usize) {
    let k = world_new();
    // Live through both readings: the core's three rows in each table, and objects of the
    // exact tables' class that share their slab pages.
    let (mut core, neighbors): (Core, Vec<Box<[u8; 192]>>) = routed(|| {
        let mut core = Core {
            procs: Rows::new(), contexts: Rows::new(), resources: Rows::new(), subs: Rows::new(),
            syncs: Rows::new(), done: Rows::new(), backlog: VecDeque::new(), retirement_slots: 0,
        };
        let mut held = Vec::with_capacity(c.neighbors);
        for key in 0..ROWS {
            grow(&mut core, key);
        }
        for _ in 0..c.neighbors {
            held.push(Box::new([7u8; 192]));
        }
        (core, held)
    });
    assert!(op6(k, &mut core), "the first op 6 was incomplete");
    assert_eq!(capacities(&core), [ROWS as usize; 7], "the release kept spare capacity");
    let before = k.backing().held();
    let mut transients: Vec<Box<[u8; 192]>> = routed(|| Vec::with_capacity(c.transients));
    for cycle in 0..c.cycles {
        routed(|| {
            // A window's rows: each table grows past its exact size, so its exact block is freed.
            let key = 100 + cycle as u64;
            grow(&mut core, key);
            for _ in 0..c.transients {
                transients.push(Box::new([1u8; 192]));
            }
            if c.reverse {
                while transients.pop().is_some() {}
            } else {
                transients.drain(..).for_each(drop);
            }
            shrink(&mut core, key);
        });
    }
    routed(|| drop(transients));
    if c.busy_first {
        // The reading's op 6 finds its first slab release incomplete and answers EAGAIN;
        // the runner takes no reading and asks again.
        BUSY.with(|b| b.set(true));
        assert!(!op6(k, &mut core), "an op 6 whose first slab release was incomplete reported complete");
    }
    assert!(op6(k, &mut core), "the second op 6 was incomplete");
    assert_eq!(capacities(&core), [ROWS as usize; 7], "the release kept the churn's spare capacity");
    intact(&core);
    let after = k.backing().held();
    routed(|| drop((core, neighbors)));
    (before, after)
}

#[test]
fn a_release_with_the_same_rows_holds_no_more_slab_pages() {
    let mut gained = Vec::new();
    let mut cases = 0;
    for neighbors in [1, 5, 13, 19] {
        for transients in [0, 1, 4, 16, 20, 40] {
            for reverse in [false, true] {
                for cycles in [1, 3] {
                    for busy_first in [false, true] {
                        let churn = Churn { neighbors, transients, reverse, cycles, busy_first };
                        let (before, after) = readings(&churn);
                        cases += 1;
                        if after > before {
                            gained.push(format!(
                                "neighbors={neighbors} transients={transients} reverse={reverse} cycles={cycles} busy_first={busy_first}: {before} -> {after} pages"));
                        }
                    }
                }
            }
        }
    }
    assert!(gained.is_empty(), "{} of {cases} churns left the slab holding more pages after op 6:\n{}",
        gained.len(), gained.join("\n"));
}
'''

harness = (HARNESS.replace("@@ROOT@@", str(ROOT)).replace("@@REPLAY@@", replay)
           .replace("@@RELEASE@@", release))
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
