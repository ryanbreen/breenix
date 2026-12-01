#!/usr/bin/env python3
"""DEV-141(2)(6): breengel windows/churn counts what 100 window cycles retain.

Phase 2's churn case read "after 100 cycles 36 kB fewer are free; frames gained
by allocation site: 4 at memory/anon_map.rs:165, 5 at memory/kmem.rs:164". The
baseline b31413d1c read 0 kB; #3426's census boots read 16 kB (4 anon pages).

Two observations changed under the case, neither of them the window path's:
  - 5 slab pages (kmem.rs:164, `KernelPages::take_page`): pages the slab layer
    (c89b1dfee, b75200e4c) keeps in its CPUs' magazines, which a release gives
    back. Test control op 6 RELEASE_CACHES (#3421) gives them back before a
    reading; EAGAIN says something was kept.
  - 4 anon pages (anon_map.rs:165, a user page's first touch): the case's own
    report buffer. `vec![0u8; 64 KiB]` is a calloc, and since e31394b91 libc's
    calloc returns a fresh mapping untouched instead of zeroing it with memset,
    so the buffer's pages arrive when `frames_into(&mut sites[0])` first writes
    them, between the two MemFree readings.

This test compiles the production case (`windows_churn` and the helpers it
defines in userspace/programs/src/suite_breengel/window_cases/windows.rs)
against a stand-in kernel: MemFree, magazines that fill during the cycles and
that op 6 empties, the window and GPU counters the case checks, and an
allocator that leaves a zeroed allocation's pages untouched until written, as
libc's calloc does. Then, by scenario:
  - magazine pages and the report buffer's first touch, nothing retained: PASS;
  - one 4 KiB frame retained by the cycles, with a one-page report: FAIL (a
    single retained frame fails the case);
  - one frame retained with magazine pages present: FAIL;
  - op 6 answering EAGAIN: FAIL.

The review of 450cfad8f added two:
  - one frame retained while another owner frees a page between the readings
    (the recorded run's MemFree rose 4 kB), so MemFree's change is zero: FAIL.
    The frames report names the retained frame at its allocation site, and a
    free elsewhere does not offset it;
  - op 6 answering EAGAIN to the warm-up's release only: FAIL.

DEV-156(3) added one: a retained slab page fails the case, and the failure report names
its size class beside the frames report's site, comparing each class's slabs, live
objects and empty slabs from /proc/breenix/kmem (the suite memory record's source)
before and after the 100 cycles. Diagnostic output only; the pass condition is unchanged.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    """The item that starts at `marker`, through its closing brace."""
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


windows_rs = (ROOT / "userspace/programs/src/suite_breengel/window_cases/windows.rs").read_text()
names = ["windows_churn", "frame_sites", "moved_sites"]
# A reading helper the case may define for its samples.
names += [n for n in ["settled_free_kb", "slab_rows", "moved_slabs"] if "fn " + n + "(" in windows_rs]
case = "\n\n".join(block(windows_rs, "fn " + n + "(") for n in names)

harness = r'''
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unexpected_cfgs)]
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

const PAGE: usize = 4096;

thread_local! {
    /// MemFree, in kB.
    static FREE: Cell<i64> = const { Cell::new(400_000) };
    /// kB the slab magazines hold.
    static MAGAZINES: Cell<i64> = const { Cell::new(0) };
    /// Window cycles since the scenario began.
    static CYCLES: Cell<u64> = const { Cell::new(0) };
    static BUFFER_ALLOCS: Cell<u64> = const { Cell::new(0) };
    static SCENARIO: Cell<Scenario> = const { Cell::new(Scenario::CLEAN) };
    /// Zeroed blocks of at least a page, by address: their pages not yet touched.
    static LAZY: RefCell<BTreeMap<usize, Vec<bool>>> = const { RefCell::new(BTreeMap::new()) };
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    /// Frames the cycles retained, and pages another owner freed, as the frames report
    /// counts them at their allocation sites.
    static RETAINED: Cell<i64> = const { Cell::new(0) };
    static FREED_ELSEWHERE: Cell<i64> = const { Cell::new(0) };
    /// Op 6 calls so far.
    static RELEASES: Cell<u32> = const { Cell::new(0) };
}

#[derive(Clone, Copy)]
struct Scenario { magazines: bool, retained_frames: i64, report_bytes: usize, eagain_calls: u32, freed_elsewhere: i64 }
impl Scenario {
    const CLEAN: Scenario = Scenario { magazines: false, retained_frames: 0, report_bytes: 100, eagain_calls: 0, freed_elsewhere: 0 };
}

/// A fresh anonymous mapping: a zeroed allocation's pages arrive on first write (calloc
/// since e31394b91); other allocations are written by whoever made them.
struct Lazy;
unsafe impl GlobalAlloc for Lazy {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 { System.alloc(l) }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(l);
        if l.size() >= PAGE && TRACKING.with(|t| t.get()) {
            TRACKING.with(|t| t.set(false));
            LAZY.with(|z| z.borrow_mut().insert(p as usize, vec![false; l.size().div_ceil(PAGE)]));
            TRACKING.with(|t| t.set(true));
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if TRACKING.with(|t| t.get()) {
            TRACKING.with(|t| t.set(false));
            LAZY.with(|z| z.borrow_mut().remove(&(p as usize)));
            TRACKING.with(|t| t.set(true));
        }
        System.dealloc(p, l)
    }
}
#[global_allocator]
static ALLOCATOR: Lazy = Lazy;

/// A write to `[at, at + len)`: an untouched page of a zeroed block takes a frame.
fn touch(at: usize, len: usize) {
    TRACKING.with(|t| t.set(false));
    LAZY.with(|z| {
        for (&base, pages) in z.borrow_mut().iter_mut() {
            for (i, page) in pages.iter_mut().enumerate() {
                let (lo, hi) = (base + i * PAGE, base + (i + 1) * PAGE);
                if !*page && at < hi && lo < at + len {
                    *page = true;
                    FREE.with(|f| f.set(f.get() - 4));
                }
            }
        }
    });
    TRACKING.with(|t| t.set(true));
}

#[derive(Debug)]
pub enum CaseError { Fail(String), Skip(String) }
type CaseResult = Result<(), CaseError>;
fn fail(msg: String) -> CaseResult { Err(CaseError::Fail(msg)) }
fn at(section: &str, msg: impl AsRef<str>) -> CaseResult { fail(format!("{} (section {section})", msg.as_ref())) }
fn ensure(cond: bool, section: &str, msg: impl AsRef<str>) -> CaseResult { if cond { Ok(()) } else { at(section, msg) } }
trait Cite<T> { fn cite(self, section: &str) -> Result<T, CaseError>; }
impl<T, E: std::fmt::Display> Cite<T> for Result<T, E> {
    fn cite(self, section: &str) -> Result<T, CaseError> { self.map_err(|e| CaseError::Fail(format!("{e} (section {section})"))) }
}
fn want_ok(ret: i64, section: &str, what: &str) -> Result<i64, CaseError> {
    if ret >= 0 { Ok(ret) } else { Err(CaseError::Fail(format!("{what} {ret} (section {section})"))) }
}
fn value(_name: &str, _v: i64, _unit: &str, _range: Option<(i64, i64)>) {}
fn interface() -> CaseResult { Ok(()) }
fn now_ms() -> u64 { 0 }
fn since(_start: u64) -> u64 { 0 }
mod time { pub fn sleep_ms(_ms: u64) -> Result<(), i64> { Ok(()) } }
mod gpu_checks {
    pub struct Counters { pub resources: u64, pub resource_bytes: u64 }
    pub fn counters() -> Result<Counters, String> { Ok(Counters { resources: 3, resource_bytes: 12288 }) }
}
mod libbreenix {
    pub mod test_control {
        /// Op 6: the magazines' pages go back; EAGAIN for the scenario's first calls.
        pub fn release_caches() -> Result<u64, String> {
            let call = super::super::RELEASES.with(|c| { let n = c.get(); c.set(n + 1); n });
            if call < super::super::SCENARIO.with(|s| s.get()).eagain_calls {
                return Err(String::from("EAGAIN"));
            }
            let kept = super::super::MAGAZINES.with(|m| m.replace(0));
            super::super::FREE.with(|f| f.set(f.get() + kept));
            Ok(0)
        }
    }
}
fn list() -> Result<Vec<u64>, String> { Ok(Vec::new()) }
fn counter(name: &str) -> Result<u64, String> {
    assert_eq!(name, "window_buffer_allocs");
    Ok(BUFFER_ALLOCS.with(|c| c.get()))
}
fn vm_size() -> Result<u64, String> { Ok(1 << 30) }
fn mem_free_kb() -> Result<u64, String> { Ok(FREE.with(|f| f.get()) as u64) }

/// The frames report, `report_bytes` long, written into `buf` as the read would.
fn frames_into(buf: &mut [u8]) -> Result<usize, String> {
    let s = SCENARIO.with(|s| s.get());
    let kmem = 10 + MAGAZINES.with(|m| m.get()) / 4 + RETAINED.with(|r| r.get());
    let anon = 20 - FREED_ELSEWHERE.with(|f| f.get());
    let mut text = format!("site {kmem} 0 0 memory/kmem.rs:164\nsite {anon} {anon} 0 memory/anon_map.rs:165\n").into_bytes();
    text.resize(s.report_bytes.max(text.len()), b' ');
    if text.len() > buf.len() { return Err(String::from("report larger than its buffer")); }
    buf[..text.len()].copy_from_slice(&text);
    touch(buf.as_ptr() as usize, text.len());
    Ok(text.len())
}

/// `/proc/breenix/kmem`'s slab rows as the kernel writes them (memory/kmem.rs write_stats):
/// the CPU rows, the overhead pages, and two classes. A retained frame is a slab page of the
/// 192-byte class holding one live object; the magazines' pages are rounds of the 64-byte class.
fn kmem_into(buf: &mut [u8]) -> Result<usize, String> {
    let retained = RETAINED.with(|r| r.get());
    let rounds = MAGAZINES.with(|m| m.get()) / 4 * 64;
    let text = format!(
        "heap_live_bytes 1000\nslab_cpu_slots 4\nslab_cpus_registered 4\nslab_overhead_pages 3\n\
         slab_64 slabs={} objects={} empty=0 cpu_rounds={rounds} depot_rounds=0 magazine=32\n\
         slab_192 slabs={} objects={} empty=0 cpu_rounds=0 depot_rounds=0 magazine=16\n",
        10 + rounds / 64, 600 + rounds, 7 + retained, 140 + retained).into_bytes();
    if text.len() > buf.len() { return Err(String::from("report larger than its buffer")); }
    buf[..text.len()].copy_from_slice(&text);
    Ok(text.len())
}

/// A window of the case: CREATE counts its buffers; the kernel work of each cycle leaves a
/// slab page in the magazines every 20 cycles past the warm-up, up to 5, and the
/// scenario's retained frames are taken half way through the measured cycles.
struct W { live: bool }
impl W {
    fn new(_w: u32, _h: u32, buffers: u32) -> Result<W, CaseError> {
        BUFFER_ALLOCS.with(|c| c.set(c.get() + buffers as u64));
        let n = CYCLES.with(|c| { c.set(c.get() + 1); c.get() });
        let s = SCENARIO.with(|s| s.get());
        if s.magazines && n > 10 && n % 20 == 0 && MAGAZINES.with(|m| m.get()) < 20 {
            MAGAZINES.with(|m| m.set(m.get() + 4));
            FREE.with(|f| f.set(f.get() - 4));
        }
        if n == 60 {
            FREE.with(|f| f.set(f.get() - 4 * s.retained_frames + 4 * s.freed_elsewhere));
            RETAINED.with(|r| r.set(s.retained_frames));
            FREED_ELSEWHERE.with(|f| f.set(s.freed_elsewhere));
        }
        Ok(W { live: true })
    }
    fn register(&self, _title: &[u8]) -> i64 { 0 }
    fn destroy(&mut self) -> i64 { self.live = false; 0 }
}

@@CASE@@

fn run(s: Scenario) -> CaseResult {
    SCENARIO.with(|c| c.set(s));
    FREE.with(|f| f.set(400_000));
    MAGAZINES.with(|m| m.set(0));
    CYCLES.with(|c| c.set(0));
    BUFFER_ALLOCS.with(|c| c.set(0));
    RETAINED.with(|r| r.set(0));
    FREED_ELSEWHERE.with(|f| f.set(0));
    RELEASES.with(|c| c.set(0));
    LAZY.with(|z| z.borrow_mut().clear());
    TRACKING.with(|t| t.set(true));
    let result = windows_churn();
    TRACKING.with(|t| t.set(false));
    result
}

#[test]
fn magazine_pages_and_the_report_buffer_are_not_retained_memory() {
    let s = Scenario { magazines: true, retained_frames: 0, report_bytes: 14_000, eagain_calls: 0, freed_elsewhere: 1 };
    if let Err(e) = run(s) {
        panic!("100 cycles that retain nothing failed: {e:?}");
    }
}

#[test]
fn one_retained_frame_fails_the_case() {
    let s = Scenario { magazines: false, retained_frames: 1, report_bytes: 100, eagain_calls: 0, freed_elsewhere: 0 };
    assert!(run(s).is_err(), "100 cycles that retained one 4 KiB frame passed the case");
}

#[test]
fn one_retained_frame_fails_beside_magazine_pages() {
    let s = Scenario { magazines: true, retained_frames: 1, report_bytes: 14_000, eagain_calls: 0, freed_elsewhere: 0 };
    assert!(run(s).is_err(), "100 cycles that retained one 4 KiB frame passed beside magazine pages");
}

#[test]
fn an_incomplete_cache_release_fails_the_case() {
    let s = Scenario { magazines: false, retained_frames: 0, report_bytes: 100, eagain_calls: u32::MAX, freed_elsewhere: 0 };
    let result = run(s);
    assert!(result.is_err(), "the case passed though RELEASE_CACHES answered EAGAIN");
}

#[test]
fn one_retained_frame_fails_though_another_owner_frees_a_page() {
    let s = Scenario { magazines: false, retained_frames: 1, report_bytes: 100, eagain_calls: 0, freed_elsewhere: 1 };
    assert!(run(s).is_err(), "100 cycles that retained one 4 KiB frame passed because another owner freed a page");
}

#[test]
fn a_retained_slab_page_names_its_class() {
    let s = Scenario { magazines: true, retained_frames: 1, report_bytes: 14_000, eagain_calls: 0, freed_elsewhere: 0 };
    let Err(CaseError::Fail(msg)) = run(s) else { panic!("100 cycles that retained a slab page passed the case") };
    assert!(msg.contains("1 at memory/kmem.rs:164"), "the frames report's site is missing: {msg}");
    assert!(msg.contains("slab_192 7/140/0 -> 8/141/0"), "the failure report does not name the retained slab class: {msg}");
    assert!(!msg.contains("slab_64 ") && !msg.contains("slab_overhead"), "the failure report names a class that did not move: {msg}");
}

#[test]
fn an_incomplete_warm_up_release_fails_the_case() {
    let s = Scenario { magazines: false, retained_frames: 0, report_bytes: 100, eagain_calls: 1, freed_elsewhere: 0 };
    assert!(run(s).is_err(), "the case passed though the warm-up's RELEASE_CACHES answered EAGAIN");
}
'''

with tempfile.TemporaryDirectory(prefix="breenix-churn-reading-") as tmp:
    test = Path(tmp) / "churn_reading.rs"
    test.write_text(harness.replace("@@CASE@@", case))
    binary = Path(tmp) / "churn_reading"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
