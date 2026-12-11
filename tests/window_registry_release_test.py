#!/usr/bin/env python3
"""DEV-345(3)B: op 6 gives back the room a peak of windows left in the registry.

breengel's two-sided span census (the x86-last lane's diagnostic boot) names the
window registry's table among the blocks the suite leaves: a 31,232-byte table
after the suite where none was before. `window::REGISTRY` keeps its windows and
remnants in `gpu::rows::Rows`, sorted `Vec`s whose capacity follows the most
windows held at once. Op 6 now releases that room before both readings, as it
does for the GPU core's tables (DEV-144(2)(b)).

Two rules bind the release. The registry is taken with no allocation of frames
while it is held, so the smaller tables are allocated before it is taken and the
old storage is freed after. And a window's creation reserves a remnant row that
its holder's exit later inserts without allocating (`insert_reserved`), so the
remnants keep room for their rows plus one per live window.

This test compiles kernel/src/gpu/rows.rs unchanged with the registry's own
`spare_room`, `swap_rooms` and `release_spare` (extracted from
kernel/src/window/mod.rs) against a stand-in registry whose lock records any
allocation or free made while it is held, and checks:
- after a peak, `windows` keeps exactly its rows and `remnants` its rows plus one
  per live window, every row intact and in order;
- every live window's exit can still leave its remnant with allocation refused;
- nothing is allocated or freed while the registry is held;
- a refused allocation leaves the release incomplete with every row intact, and a
  later release completes.
A source check requires op 6 to call the registry's release and answer EAGAIN
when it is incomplete.

Run with the repository's toolchain (rust-toolchain.toml).
"""
from pathlib import Path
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
window_rs = (ROOT / "kernel/src/window/mod.rs").read_text()
control_rs = (ROOT / "kernel/src/test_control.rs").read_text()

problems = []
op6 = block(control_rs, "tc_op::RELEASE_CACHES =>")
if "crate::window::release_spare()" not in op6:
    problems.append("op 6 does not release the window registry's tables")
elif "!windows" not in op6:
    problems.append("op 6 does not answer EAGAIN when the registry's release is incomplete")

methods = []
for marker in ("fn spare_room(&self)", "fn swap_rooms("):
    if marker in window_rs:
        methods.append(block(window_rs, marker))
    else:
        problems.append(f"window/mod.rs has no `{marker}`")
RELEASE = "pub fn release_spare() -> bool"
release = block(window_rs, RELEASE) if RELEASE in window_rs else RELEASE + " { true }"
if RELEASE not in window_rs:
    problems.append("window/mod.rs has no release_spare entry for op 6")

HARNESS = r'''
#![allow(dead_code, unused_imports)]
extern crate alloc;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

/// While set, every allocation fails, as a heap under pressure can.
static FAIL: AtomicBool = AtomicBool::new(false);
/// Set while the stand-in registry lock is held.
static HELD: AtomicBool = AtomicBool::new(false);
/// Allocations and frees made while the registry was held.
static UNDER_LOCK: AtomicUsize = AtomicUsize::new(0);
struct Watching;
unsafe impl GlobalAlloc for Watching {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if HELD.load(SeqCst) { UNDER_LOCK.fetch_add(1, SeqCst); }
        if FAIL.load(SeqCst) { core::ptr::null_mut() } else { unsafe { System.alloc(layout) } }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if HELD.load(SeqCst) { UNDER_LOCK.fetch_add(1, SeqCst); }
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Watching = Watching;

mod rows {
@@ROWS@@
}
use rows::Rows;

#[derive(Debug, PartialEq)] pub struct Window(u64);
#[derive(Debug, PartialEq)] pub struct Remnant(u64);

pub struct Registry {
    pub windows: Rows<u64, Window>,
    pub remnants: Rows<u64, Remnant>,
}

impl Registry {
@@METHODS@@
}

/// The registry's lock, standing in for the kernel's IrqSafeMutex.
pub struct IrqSafeMutex<T>(std::sync::Mutex<T>);
pub struct Guard<'a, T>(std::sync::MutexGuard<'a, T>);
impl<T> IrqSafeMutex<T> {
    pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
    pub fn lock(&self) -> Guard<'_, T> {
        let guard = self.0.lock().unwrap();
        HELD.store(true, SeqCst);
        Guard(guard)
    }
}
impl<T> core::ops::Deref for Guard<'_, T> { type Target = T; fn deref(&self) -> &T { &self.0 } }
impl<T> core::ops::DerefMut for Guard<'_, T> { fn deref_mut(&mut self) -> &mut T { &mut self.0 } }
impl<T> Drop for Guard<'_, T> { fn drop(&mut self) { HELD.store(false, SeqCst); } }

pub static REGISTRY: IrqSafeMutex<Registry> =
    IrqSafeMutex::new(Registry { windows: Rows::new(), remnants: Rows::new() });

@@RELEASE@@

/// One test at a time owns the static registry.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The registry after `peak` windows each reserved its remnant row at creation (as
/// window/ops.rs does), with the windows in `keep` left and `remnants` remnants held.
fn after_peak(peak: u64, keep: &[u64], remnants: u64) {
    let mut reg = REGISTRY.0.lock().unwrap();
    reg.windows = Rows::new();
    reg.remnants = Rows::new();
    for r in 0..remnants {
        let room = reg.windows.len() + 1;
        reg.remnants.try_reserve(room).unwrap();
        reg.remnants.insert_reserved(10_000 + r, Remnant(r));
    }
    for id in 0..peak {
        let room = reg.windows.len() + 1;
        reg.windows.try_reserve(1).unwrap();
        reg.remnants.try_reserve(room).unwrap();
        reg.windows.insert_reserved(id, Window(id * 7));
    }
    for id in 0..peak {
        if !keep.contains(&id) { reg.windows.remove(&id); }
    }
}

fn intact(keep: &[u64], remnants: u64) {
    let reg = REGISTRY.0.lock().unwrap();
    assert!(reg.windows.keys().copied().eq(keep.iter().copied()), "the windows' rows changed");
    for &id in keep { assert_eq!(reg.windows.get(&id), Some(&Window(id * 7))); }
    assert!(reg.remnants.keys().copied().eq((0..remnants).map(|r| 10_000 + r)), "the remnants' rows changed");
}

fn capacities() -> (usize, usize) {
    let reg = REGISTRY.0.lock().unwrap();
    (reg.windows.capacity(), reg.remnants.capacity())
}

#[test]
fn a_peak_leaves_room_for_the_rows_and_the_promised_remnants() {
    let _serial = SERIAL.lock().unwrap();
    after_peak(64, &[5, 40], 3);
    UNDER_LOCK.store(0, SeqCst);
    assert!(release_spare(), "an ordinary release was incomplete");
    assert_eq!(UNDER_LOCK.load(SeqCst), 0, "the release allocated or freed while the registry was held");
    assert_eq!(capacities(), (2, 3 + 2), "the registry kept the room a 64-window peak left");
    intact(&[5, 40], 3);
    assert!(release_spare(), "a second release found spare room");
    assert_eq!(capacities(), (2, 5));
}

#[test]
fn every_live_window_can_still_leave_its_remnant() {
    let _serial = SERIAL.lock().unwrap();
    after_peak(32, &[1, 2, 3], 1);
    assert!(release_spare());
    FAIL.store(true, SeqCst);
    {
        let mut reg = REGISTRY.0.lock().unwrap();
        for id in [1, 2, 3] {
            let w = reg.windows.remove(&id).unwrap();
            reg.remnants.insert_reserved(id, Remnant(w.0));
        }
    }
    FAIL.store(false, SeqCst);
    assert_eq!(capacities().1, 4, "a remnant an exit inserts needed an allocation");
}

#[test]
fn an_empty_registry_gives_back_everything() {
    let _serial = SERIAL.lock().unwrap();
    after_peak(48, &[], 0);
    assert!(release_spare());
    assert_eq!(capacities(), (0, 0), "an empty registry kept a peak's room");
}

#[test]
fn a_refused_allocation_leaves_the_release_incomplete() {
    let _serial = SERIAL.lock().unwrap();
    after_peak(64, &[9], 2);
    FAIL.store(true, SeqCst);
    let first = release_spare();
    FAIL.store(false, SeqCst);
    assert!(!first, "a release that could not allocate reported complete");
    intact(&[9], 2);
    assert!(release_spare(), "a release with memory was incomplete");
    assert_eq!(capacities(), (1, 2 + 1));
    intact(&[9], 2);
}
'''

harness = (HARNESS.replace("@@ROWS@@", rows_rs)
           .replace("@@METHODS@@", "\n".join(methods))
           .replace("@@RELEASE@@", release))
behavior = 1
with tempfile.TemporaryDirectory(prefix="breenix-window-release-") as tmp:
    test = Path(tmp) / "window_release.rs"
    test.write_text(harness)
    binary = Path(tmp) / "window_release"
    built = subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT)
    if built.returncode == 0:
        behavior = subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode

for problem in problems:
    print("FAIL: " + problem)
sys.exit(1 if behavior or problems else 0)
