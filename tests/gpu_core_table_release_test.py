#!/usr/bin/env python3
"""DEV-144(2)(b), A4: op 6 gives back the GPU core's table growth.

gui-apps' census across the suite (#3426's census2 boot) names the GPU core's
tables among the kernel heap's growth: the request backlog (40960 to 81920
bytes), the resources (59392 to 118784), the contexts (20480 to 40960), the
submissions (7168) and the processes (1408 to 2816). Each is a table whose
capacity followed the suite's peak and stayed there: `gpu::rows::Rows`, a
sorted `Vec`, and the backlog's `VecDeque`. The rows themselves went back.

A bounded cache held by design is released before both of a suite's memory
readings under #3421's rule (DEV-141(3)): op 6 releases it completely or
answers EAGAIN, and the runner takes no reading until a release is complete.
So op 6 asks the core to keep room for its rows and no more, and the backlog
for its rows and the retirement slots it promised (`retirement_slots`, which a
resource's or context's retirement later queues without reserving).

This test compiles kernel/src/gpu/rows.rs unchanged and the core's own
`release_spare` (extracted from kernel/src/gpu/mod.rs) against a stand-in core
with the same tables, and checks:
- after a peak, each table keeps exactly its rows, intact and in order, and the
  backlog its rows plus its retirement slots;
- two cores with the same rows hold the same capacity whatever their peaks
  were, which is what makes a suite's two readings comparable;
- the retirement slots still fit after the release, with no allocation;
- a smaller allocation that fails leaves the release incomplete (false, which
  op 6 answers with EAGAIN) with every row intact, and a later one completes.
A source check requires op 6 to call the core's release and answer EAGAIN when
it is incomplete.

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


rows_rs = (ROOT / "kernel/src/gpu/rows.rs").read_text()
gpu_rs = (ROOT / "kernel/src/gpu/mod.rs").read_text()
control_rs = (ROOT / "kernel/src/test_control.rs").read_text()

MARKER = "fn release_spare(&mut self) -> bool"
release = block(gpu_rs, MARKER) if MARKER in gpu_rs else MARKER + " { true }"

problems = []
op6 = block(control_rs, "tc_op::RELEASE_CACHES =>")
if "crate::gpu::release_table_spare()" not in op6:
    problems.append("op 6 does not release the GPU core's tables")
elif not re.search(r"!\s*gpu\b|!gpu_tables|gpu\s*==\s*false", op6):
    problems.append("op 6 does not answer EAGAIN when the GPU core's release is incomplete")
if "pub fn release_table_spare() -> bool" not in gpu_rs:
    problems.append("gpu has no release_table_spare entry for op 6")
elif "c.release_spare()" not in block(gpu_rs, "pub fn release_table_spare() -> bool"):
    problems.append("release_table_spare does not release the core's tables under the core lock")

HARNESS = r'''
#![allow(dead_code, unused_imports)]
extern crate alloc;
use alloc::collections::VecDeque;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// While set, every allocation fails, as a heap under pressure can.
static FAIL: AtomicBool = AtomicBool::new(false);
struct Failing;
unsafe impl GlobalAlloc for Failing {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if FAIL.load(SeqCst) { core::ptr::null_mut() } else { unsafe { System.alloc(layout) } }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) { unsafe { System.dealloc(ptr, layout) } }
}
#[global_allocator]
static ALLOCATOR: Failing = Failing;

mod rows {
@@ROWS@@
}
use rows::Rows;

// The core's row types, standing in with a value the checks can follow.
#[derive(Debug, PartialEq)] struct Proc(u64);
#[derive(Debug, PartialEq)] struct Ctx(u64);
#[derive(Debug, PartialEq)] struct Res(u64);
#[derive(Debug, PartialEq)] struct Sub(u64);
#[derive(Debug, PartialEq)] struct SyncReq(u64);
#[derive(Debug, PartialEq)] struct Done(u64);
#[derive(Debug, PartialEq)] struct Request(u64);

struct Core {
    procs: Rows<u64, Proc>,
    contexts: Rows<u32, Ctx>,
    resources: Rows<u32, Res>,
    subs: Rows<u64, Sub>,
    syncs: Rows<u64, SyncReq>,
    done: Rows<u64, Option<Done>>,
    backlog: VecDeque<(u64, Request)>,
    retirement_slots: usize,
}

impl Core {
@@RELEASE@@
}

/// A core after a peak of `peak` rows in each table, left with `keep` rows in each
/// (every `peak / keep`-th key), `queued` requests and `slots` retirement slots.
fn after_peak(peak: u32, keep: u32, queued: u64, slots: usize) -> Core {
    let mut c = Core {
        procs: Rows::new(), contexts: Rows::new(), resources: Rows::new(), subs: Rows::new(),
        syncs: Rows::new(), done: Rows::new(), backlog: VecDeque::new(), retirement_slots: 0,
    };
    for k in 0..peak {
        let v = u64::from(k) * 3;
        c.procs.try_insert(u64::from(k), Proc(v)).unwrap();
        c.contexts.try_insert(k, Ctx(v)).unwrap();
        c.resources.try_insert(k, Res(v)).unwrap();
        c.subs.try_insert(u64::from(k), Sub(v)).unwrap();
        c.syncs.try_insert(u64::from(k), SyncReq(v)).unwrap();
        c.done.try_insert(u64::from(k), Some(Done(v))).unwrap();
    }
    let stride = peak / keep;
    let gone = |k: &u32| k % stride != 0 || k / stride >= keep;
    for k in (0..peak).filter(gone) {
        c.procs.remove(&u64::from(k));
        c.contexts.remove(&k);
        c.resources.remove(&k);
        c.subs.remove(&u64::from(k));
        c.syncs.remove(&u64::from(k));
        c.done.remove(&u64::from(k));
    }
    // The backlog's peak, then what is still queued, with room promised for retirements.
    for n in 0..u64::from(peak) { c.backlog.push_back((0, Request(n))); }
    c.backlog.drain(..c.backlog.len() - queued as usize);
    c.backlog.try_reserve(slots).unwrap();
    c.retirement_slots = slots;
    c
}

fn capacities(c: &Core) -> [usize; 7] {
    [c.procs.capacity(), c.contexts.capacity(), c.resources.capacity(), c.subs.capacity(),
     c.syncs.capacity(), c.done.capacity(), c.backlog.capacity()]
}

fn rows_intact(c: &Core, keep: u32, stride: u32) {
    let keys: Vec<u32> = (0..keep).map(|i| i * stride).collect();
    assert!(c.resources.keys().copied().eq(keys.iter().copied()), "the resources' rows changed");
    assert!(c.contexts.keys().copied().eq(keys.iter().copied()), "the contexts' rows changed");
    assert!(c.procs.keys().copied().eq(keys.iter().map(|&k| u64::from(k))), "the processes' rows changed");
    for &k in &keys {
        let v = u64::from(k) * 3;
        assert_eq!(c.resources.get(&k), Some(&Res(v)));
        assert_eq!(c.syncs.get(&u64::from(k)), Some(&SyncReq(v)));
        assert_eq!(c.done.get(&u64::from(k)), Some(&Some(Done(v))));
        assert_eq!(c.subs.get(&u64::from(k)), Some(&Sub(v)));
    }
}

#[test]
fn a_peak_leaves_no_spare_capacity_after_the_release() {
    let mut c = after_peak(256, 4, 3, 9);
    assert!(c.release_spare(), "an ordinary release was incomplete");
    let held = capacities(&c);
    assert_eq!(held, [4, 4, 4, 4, 4, 4, 3 + 9],
        "the core kept capacity a 256-row peak left (tables then backlog)");
    rows_intact(&c, 4, 64);
    assert!(c.backlog.iter().map(|(_, r)| r.0).eq(253..256), "the queued requests or their order changed");
}

#[test]
fn equal_rows_hold_equal_capacity_whatever_the_peak() {
    let mut low = after_peak(16, 4, 2, 5);
    let mut high = after_peak(512, 4, 2, 5);
    assert!(low.release_spare() && high.release_spare());
    assert_eq!(capacities(&low), capacities(&high),
        "two readings of the same rows would count a different peak's capacity");
}

#[test]
fn retirement_slots_survive_the_release() {
    let mut c = after_peak(128, 2, 1, 6);
    assert!(c.release_spare());
    let room = c.backlog.capacity();
    // The 128-request peak's capacity holds six more without a release, so the slots are
    // tested only once the release has given that peak back: room for the queued request
    // and the six promised slots, and no more.
    assert_eq!(room, 1 + 6, "the release kept the backlog's peak capacity, or less than its promised slots");
    FAIL.store(true, SeqCst);
    // A retirement queues without reserving: it must fit in what is left.
    for n in 0..6 { c.backlog.push_back((0, Request(1000 + n))); }
    FAIL.store(false, SeqCst);
    assert_eq!(c.backlog.capacity(), room, "a promised retirement slot needed an allocation");
}

#[test]
fn a_failed_allocation_leaves_the_release_incomplete() {
    let mut c = after_peak(64, 4, 2, 3);
    FAIL.store(true, SeqCst);
    let first = c.release_spare();
    FAIL.store(false, SeqCst);
    assert!(!first, "a release that could not allocate reported complete");
    rows_intact(&c, 4, 16);
    assert!(c.release_spare(), "a release with memory was incomplete");
    assert_eq!(capacities(&c), [4, 4, 4, 4, 4, 4, 2 + 3]);
}
'''

rows_src = rows_rs
if "pub fn capacity(" not in rows_src:
    # The table had no capacity accessor: read it through a test-only extension.
    rows_src += "\nimpl<K: Ord, V> Rows<K, V> { pub fn capacity(&self) -> usize { self.0.capacity() } }\n"
harness = HARNESS.replace("@@ROWS@@", rows_src).replace("@@RELEASE@@", release)
with tempfile.TemporaryDirectory(prefix="breenix-gpu-core-release-") as tmp:
    test = Path(tmp) / "gpu_core_release.rs"
    test.write_text(harness)
    binary = Path(tmp) / "gpu_core_release"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    behavior = subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode

for problem in problems:
    print("FAIL: " + problem)
sys.exit(1 if behavior or problems else 0)
