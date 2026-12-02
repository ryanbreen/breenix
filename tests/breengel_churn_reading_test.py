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

DEV-158(2)(c), class T: the slab page source (kmem.rs, `KernelPages::take_page`) is
no longer checked frame for frame. Which slab page a live object lands on follows the
magazines' free order (c89b1dfee, b75200e4c), so one page holding one object read
-4 kB in 2 of 3 boots on the same tree. Its pages are judged instead by the size
classes' live objects from the kernel's reading stamp (`slab_stamp_<size>` rows of
/proc/breenix/kmem, taken at op 6's complete release): after the cycles no class may
hold 50 or more live objects beyond its baseline (an object every second cycle; one
per cycle is 100), and every slab page gained must be a size class's new slab. Every
other site stays exact, and MemFree may fall only by the slab pages so judged. The
reports are read before `free_before`'s releases and after `free_after`'s, outside the
measured interval. So the retained frames below are at a page-table site, and:
  - a slab page holding no new live object (a fragment): PASS;
  - one live 192-byte object per cycle, 5 slab pages: FAIL, naming the class;
  - a slab page with no size class's new slab behind it (a named cache's or the
    magazines' own page): FAIL.

The review of e0ba6976a added four, each a leak the case passed, and a control:
  - one live object per cycle spread over the 128-, 192- and 256-byte classes (33, 34
    and 33), each under a per-class bound: FAIL;
  - a named cache's page while one class gains two slabs and another gives one back:
    FAIL;
  - a frame op 6's caches hold at the baseline frames report, given back by the next
    op 6, at the site where the cycles keep a frame while another owner frees a page:
    FAIL;
  - the same with a frame its owner holds until just before the baseline's last sample:
    FAIL;
  - the cached frame alone, with nothing kept: PASS.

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
names += [n for n in ["settled_free_kb", "settled_free_kb_then", "slab_rows", "moved_slabs", "slab_stamps",
                      "class_changes", "slab_site"]
          if "fn " + n + "(" in windows_rs]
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
    /// The 128-, 192- and 256-byte classes' slabs and live objects beyond their baselines
    /// (`BASE`), and slab pages outside the size classes (a named cache's), as they are now.
    static SLABS: Cell<[i64; 3]> = const { Cell::new([0; 3]) };
    static LIVE: Cell<[i64; 3]> = const { Cell::new([0; 3]) };
    static OUTSIDE_PAGES: Cell<i64> = const { Cell::new(0) };
    /// The size classes as the last complete op 6 stamped them: (epoch, slabs and live
    /// objects of the three classes beyond their baselines).
    static STAMP: Cell<(u32, [i64; 3], [i64; 3])> = const { Cell::new((0, [0; 3], [0; 3])) };
    /// A frame at the page-table site held for a while around the baseline, by op 6's
    /// caches (`transient_cache`) or by its owner (`transient_owner`).
    static TRANSIENT: Cell<i64> = const { Cell::new(0) };
}

/// The classes whose stamps move, their baselines (slabs, live objects; the 192-byte
/// class's 7 slabs hold its 140 full, the 256-byte class's 7 have room for 16 more), and
/// the objects a slab of each holds.
const SIZES: [i64; 3] = [128, 192, 256];
const BASE: [(i64, i64); 3] = [(5, 160), (7, 140), (7, 96)];
const PER_SLAB: [i64; 3] = [32, 21, 16];

/// One more live object of class `index`, in a new slab when its slabs are full.
fn leak_one(index: usize) {
    let mut live = LIVE.with(|c| c.get());
    live[index] += 1;
    LIVE.with(|c| c.set(live));
    let needed = (BASE[index].1 + live[index] + PER_SLAB[index] - 1) / PER_SLAB[index] - BASE[index].0;
    let mut slabs = SLABS.with(|c| c.get());
    let grown = (needed - slabs[index]).max(0);
    slabs[index] += grown;
    SLABS.with(|c| c.set(slabs));
    FREE.with(|f| f.set(f.get() - 4 * grown));
}

/// `retained_frames` are taken at a page-table site; `slab_fragment` adds a 192-byte slab
/// page holding no new live object; `leak_per_cycle` keeps one live 192-byte object per
/// measured cycle; `outside_page` adds a slab page outside the size classes.
/// `split_leak` keeps one live object per measured cycle, the 128-, 192- and 256-byte
/// classes in turn (33, 34 and 33). `offset_classes` gives the 128-byte class two slabs
/// with no live object and takes one empty slab from the 256-byte class. A transient
/// frame at the page-table site is taken just after the warm-up's last op 6 (the third
/// call) and given back by the next op 6 (`transient_cache`), or by its owner just
/// before the sample after the sixth op 6 (`transient_owner`).
#[derive(Clone, Copy)]
struct Scenario {
    magazines: bool, retained_frames: i64, report_bytes: usize, eagain_calls: u32, freed_elsewhere: i64,
    slab_fragment: bool, leak_per_cycle: bool, outside_page: bool,
    split_leak: bool, offset_classes: bool, transient_cache: bool, transient_owner: bool,
}
impl Scenario {
    const CLEAN: Scenario = Scenario {
        magazines: false, retained_frames: 0, report_bytes: 100, eagain_calls: 0, freed_elsewhere: 0,
        slab_fragment: false, leak_per_cycle: false, outside_page: false,
        split_leak: false, offset_classes: false, transient_cache: false, transient_owner: false,
    };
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
            let scenario = super::super::SCENARIO.with(|s| s.get());
            if call < scenario.eagain_calls {
                return Err(String::from("EAGAIN"));
            }
            let kept = super::super::MAGAZINES.with(|m| m.replace(0));
            super::super::FREE.with(|f| f.set(f.get() + kept));
            if scenario.transient_cache && super::super::TRANSIENT.with(|t| t.replace(0)) == 1 {
                super::super::FREE.with(|f| f.set(f.get() + 4));
            }
            let slabs = super::super::SLABS.with(|c| c.get());
            let live = super::super::LIVE.with(|c| c.get());
            super::super::STAMP.with(|s| s.set((call + 1, slabs, live)));
            if (scenario.transient_cache || scenario.transient_owner) && call == 2 {
                super::super::TRANSIENT.with(|t| t.set(1));
                super::super::FREE.with(|f| f.set(f.get() - 4));
            }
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
fn mem_free_kb() -> Result<u64, String> {
    // The owner of a `transient_owner` frame gives it back just before the sample that
    // follows the sixth op 6.
    if SCENARIO.with(|s| s.get()).transient_owner && RELEASES.with(|c| c.get()) == 6
        && TRANSIENT.with(|t| t.replace(0)) == 1
    {
        FREE.with(|f| f.set(f.get() + 4));
    }
    Ok(FREE.with(|f| f.get()) as u64)
}

/// The frames report, `report_bytes` long, written into `buf` as the read would.
fn frames_into(buf: &mut [u8]) -> Result<usize, String> {
    let s = SCENARIO.with(|s| s.get());
    let kmem = 10 + MAGAZINES.with(|m| m.get()) / 4 + SLABS.with(|c| c.get()).iter().sum::<i64>() + OUTSIDE_PAGES.with(|c| c.get());
    let anon = 20 - FREED_ELSEWHERE.with(|f| f.get());
    let tables = 30 + RETAINED.with(|r| r.get()) + TRANSIENT.with(|t| t.get());
    let mut text = format!("site {kmem} 0 0 memory/kmem.rs:164\nsite {anon} {anon} 0 memory/anon_map.rs:165\n\
                            site {tables} 0 0 memory/paging.rs:77\n").into_bytes();
    text.resize(s.report_bytes.max(text.len()), b' ');
    if text.len() > buf.len() { return Err(String::from("report larger than its buffer")); }
    buf[..text.len()].copy_from_slice(&text);
    touch(buf.as_ptr() as usize, text.len());
    Ok(text.len())
}

/// `/proc/breenix/kmem` as the kernel writes it (memory/kmem.rs write_stats, large.rs): the
/// CPU rows, the overhead pages, the classes as they are now, the reading release's row, and
/// the classes as the last complete op 6 stamped them. The magazines' pages are rounds of
/// the 64-byte class, which op 6 gives back before it stamps.
fn kmem_into(buf: &mut [u8]) -> Result<usize, String> {
    let rounds = MAGAZINES.with(|m| m.get()) / 4 * 64;
    let (slabs, live) = (SLABS.with(|c| c.get()), LIVE.with(|c| c.get()));
    let (epoch, stamp_slabs, stamp_live) = STAMP.with(|s| s.get());
    let mut text = format!(
        "heap_live_bytes 1000\nslab_cpu_slots 4\nslab_cpus_registered 4\nslab_overhead_pages 3\n\
         slab_64 slabs={} objects={} empty=0 cpu_rounds={rounds} depot_rounds=0 magazine=32\n",
        10 + rounds / 64, 600 + rounds);
    for i in 0..3 {
        text.push_str(&format!("slab_{} slabs={} objects={} empty=0 cpu_rounds=0 depot_rounds=0 magazine=16\n",
            SIZES[i], BASE[i].0 + slabs[i], BASE[i].1 + live[i]));
    }
    text.push_str(&format!("span_release last={epoch} complete={epoch} free_pages=1000\n\
                            slab_stamp_64 epoch={epoch} slabs=10 live=600 empty=0 slack=0\n"));
    for i in 0..3 {
        let (s, l) = (BASE[i].0 + stamp_slabs[i], BASE[i].1 + stamp_live[i]);
        let slack = s - (l + PER_SLAB[i] - 1) / PER_SLAB[i];
        text.push_str(&format!("slab_stamp_{} epoch={epoch} slabs={s} live={l} empty=0 slack={slack}\n", SIZES[i]));
    }
    let text = text.into_bytes();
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
            if s.slab_fragment {
                SLABS.with(|c| { let mut v = c.get(); v[1] += 1; c.set(v) });
                FREE.with(|f| f.set(f.get() - 4));
            }
            if s.outside_page {
                OUTSIDE_PAGES.with(|c| c.set(c.get() + 1));
                FREE.with(|f| f.set(f.get() - 4));
            }
            if s.offset_classes {
                SLABS.with(|c| { let mut v = c.get(); v[0] += 2; v[2] -= 1; c.set(v) });
                FREE.with(|f| f.set(f.get() - 4 * 2 + 4));
            }
        }
        // One live 192-byte object kept per measured cycle; 21 fit a slab, and the baseline's
        // 7 slabs hold its 140 full.
        if s.leak_per_cycle && n > 10 {
            leak_one(1);
        }
        // One live object per measured cycle, the three classes in turn.
        if s.split_leak && n > 10 {
            leak_one(((n - 10) % 3) as usize);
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
    SLABS.with(|c| c.set([0; 3]));
    LIVE.with(|c| c.set([0; 3]));
    OUTSIDE_PAGES.with(|c| c.set(0));
    STAMP.with(|s| s.set((0, [0; 3], [0; 3])));
    TRANSIENT.with(|t| t.set(0));
    LAZY.with(|z| z.borrow_mut().clear());
    TRACKING.with(|t| t.set(true));
    let result = windows_churn();
    TRACKING.with(|t| t.set(false));
    result
}

#[test]
fn magazine_pages_and_the_report_buffer_are_not_retained_memory() {
    let s = Scenario { magazines: true, report_bytes: 14_000, freed_elsewhere: 1, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("100 cycles that retain nothing failed: {e:?}");
    }
}

#[test]
fn one_retained_frame_fails_the_case() {
    let s = Scenario { retained_frames: 1, ..Scenario::CLEAN };
    assert!(run(s).is_err(), "100 cycles that retained one 4 KiB frame passed the case");
}

#[test]
fn one_retained_frame_fails_beside_magazine_pages() {
    let s = Scenario { magazines: true, retained_frames: 1, report_bytes: 14_000, ..Scenario::CLEAN };
    assert!(run(s).is_err(), "100 cycles that retained one 4 KiB frame passed beside magazine pages");
}

#[test]
fn an_incomplete_cache_release_fails_the_case() {
    let s = Scenario { eagain_calls: u32::MAX, ..Scenario::CLEAN };
    let result = run(s);
    assert!(result.is_err(), "the case passed though RELEASE_CACHES answered EAGAIN");
}

#[test]
fn one_retained_frame_fails_though_another_owner_frees_a_page() {
    let s = Scenario { retained_frames: 1, freed_elsewhere: 1, ..Scenario::CLEAN };
    assert!(run(s).is_err(), "100 cycles that retained one 4 KiB frame passed because another owner freed a page");
}

#[test]
fn an_incomplete_warm_up_release_fails_the_case() {
    let s = Scenario { eagain_calls: 1, ..Scenario::CLEAN };
    assert!(run(s).is_err(), "the case passed though the warm-up's RELEASE_CACHES answered EAGAIN");
}

/// DEV-158(2)(e): one slab page more after the cycles, holding no new live object, as the
/// third pass and boot1 read it (-4 kB, 1 at memory/kmem.rs:164). The frame-exact check
/// failed it.
#[test]
fn a_slab_page_fragment_with_no_live_growth_passes() {
    let s = Scenario { magazines: true, report_bytes: 14_000, slab_fragment: true, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("one slab page holding no new live object failed the case: {e:?}");
    }
}

/// DEV-158(2)(e): one live 192-byte object kept per cycle, 100 objects in 5 slab pages.
#[test]
fn a_one_object_per_cycle_leak_fails_naming_its_class() {
    let s = Scenario { magazines: true, report_bytes: 14_000, leak_per_cycle: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else { panic!("100 cycles that kept one live object each passed the case") };
    assert!(msg.contains("slab_192 7/140/0 -> 12/240/0"), "the failure report does not name the leaking class: {msg}");
    assert!(!msg.contains("slab_64 "), "the failure report names a class that did not move: {msg}");
}

/// A slab page gained with no size class's new slab behind it: a named cache's page, or
/// the magazines' or descriptors' own, which the per-class check cannot see.
#[test]
fn a_slab_page_outside_the_size_classes_fails() {
    let s = Scenario { outside_page: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else { panic!("a slab page outside the size classes passed the case") };
    assert!(msg.contains("1 at memory/kmem.rs:164"), "the frames report's site is missing: {msg}");
}

/// The review of e0ba6976a: one live object per cycle spread over three classes, 33, 34
/// and 33, each under a per-class bound of 50. One per cycle is 100 objects, whatever
/// their classes.
#[test]
fn a_one_object_per_cycle_leak_split_across_classes_fails() {
    let s = Scenario { magazines: true, report_bytes: 14_000, split_leak: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else { panic!("100 cycles that kept one live object each, across three classes, passed the case") };
    for class in ["slab_128 +33", "slab_192 +34", "slab_256 +33"] {
        assert!(msg.contains(class), "the failure report does not name {class}: {msg}");
    }
}

/// The review of e0ba6976a: the 128-byte class gains two slabs and the 256-byte class
/// gives one back, while a named cache keeps a page. The slab site gains 2 pages and the
/// classes 1 slab net; counted by the classes' gains alone (2), the named cache's page and
/// MemFree's full 8 kB fall were excused.
#[test]
fn a_named_cache_page_beside_offsetting_classes_fails() {
    let s = Scenario { offset_classes: true, outside_page: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else { panic!("a named cache's page beside offsetting classes passed the case") };
    assert!(msg.contains("2 at memory/kmem.rs:164"), "the frames report's site is missing: {msg}");
}

/// The review of e0ba6976a: a frame op 6's caches hold at the baseline frames report and
/// give back at the next op 6, at the page-table site where the cycles then keep a frame,
/// while another owner frees a page. Read before the baseline's releases, the report counted
/// the cached frame, so the kept one moved the site by 0, and MemFree's change was 0.
#[test]
fn a_cached_frame_in_the_baseline_report_hides_no_leak() {
    let s = Scenario { retained_frames: 1, freed_elsewhere: 1, transient_cache: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else { panic!("a frame cached at the baseline report hid a kept frame at its site") };
    assert!(msg.contains("1 at memory/paging.rs:77"), "the kept frame's site is missing: {msg}");
}

/// The same with a frame its owner holds from just after the warm-up until just before the
/// baseline's last sample: whenever the baseline report is read, it counts that frame,
/// which no MemFree sample does. The frames the reports say were given back must then
/// show in MemFree, and the anonymous site's page does not.
#[test]
fn an_owned_frame_in_the_baseline_report_hides_no_leak() {
    let s = Scenario { retained_frames: 1, freed_elsewhere: 1, transient_owner: true, ..Scenario::CLEAN };
    assert!(run(s).is_err(), "a frame held at the baseline report and given back before its sample hid a kept frame at its site");
}

/// Neither transient frame, with nothing kept: the case passes.
#[test]
fn a_transient_baseline_frame_alone_passes() {
    for s in [
        Scenario { transient_cache: true, ..Scenario::CLEAN },
        Scenario { freed_elsewhere: 1, transient_cache: true, ..Scenario::CLEAN },
    ] {
        if let Err(e) = run(s) {
            panic!("100 cycles that retain nothing failed beside a cached baseline frame: {e:?}");
        }
    }
}
'''

with tempfile.TemporaryDirectory(prefix="breenix-churn-reading-") as tmp:
    test = Path(tmp) / "churn_reading.rs"
    test.write_text(harness.replace("@@CASE@@", case))
    binary = Path(tmp) / "churn_reading"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
