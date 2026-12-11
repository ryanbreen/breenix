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

DEV-162(3)(b) and (c), after the round 2 review of #3443: churn takes the same samples at
a warm-up, a baseline, a midpoint after 50 cycles and the end after 50 more, and judges a
per-cycle leak on the second half alone. The stand-in kernel prints a `slab_pages_<kind>`
row for each kind of slab page outside the size classes (two named caches, the
descriptors and the magazines). Each witness of the review, red at ea9c328fd where the new
case answers differently:
  - Major 4's second: one live object per cycle beside 63 baseline objects freed once in
    the first half: FAIL (passed: +37 against the baseline, under 50);
  - Major 5, once and on each cycle: a named cache keeps a page while another gives one
    back, beside a fragment: FAIL (passed: the shared slab page source nets them);
  - Major 6's passed leak: another owner takes a page-table frame after the first frames
    report and gives it back during the cycles, and the cycles keep one at that site:
    FAIL (passed: the baseline report and MemFree both held the owner's frame);
  - Major 6's clean run: another owner gives a frame back just after the baseline's frames
    report and before its MemFree sample: PASS (failed: the reports showed a frame given
    back that no MemFree sample saw);
  - Major 4's first, by design under DEV-162(2): one object kept once: PASS, as before.

The review of f6fb77e57 (#3454), Major 4's first witness, red at f6fb77e57: the same 63
baseline objects freed once at cycle 75 of the measured interval, in the second half,
beside one live object kept per cycle. The second half reads 50 - 63 = -13, the whole
interval +37: PASS. The first half reads +50, so judging each half fails it.

The same review's Major 6, two clean runs, each red at f6fb77e57:
  - an empty 192-byte slab the class held at the baseline's op 6 stamp is given back
    after the baseline's kmem read and before its frames report. The baseline's slab
    page source then reads one page under its kmem rows, and the end shows `rest +1`
    with no change in the reports or MemFree: FAIL;
  - at the end, while the frames census walks, another owner frees an anonymous frame
    the census counts and the slab layer takes a page the census does not. MemFree reads
    the same on both sides of the census, so the census was taken, and its frames net
    one fewer than MemFree: FAIL.

And its Major 7, red at f6fb77e57: a kmem report that 257 span arenas take past 16 KiB.
x86 sizes the arena table from the raw MADT count, and each arena prints two rows, at
least 24,195 bytes for those rows alone. Churn's fixed 16 KiB kmem buffer refused the
read, failing a clean run.

DEV-166(3), the tie rule, for the same review's Major 5: another owner takes a page-table
frame after the warm-up's frames report and holds it to the end, nothing kept. The
stand-in records every op 6 answer, MemFree sample and report the case reads; the clean
run reads exactly what the round 2 Major 6 leak schedules (40, 40) and (80, 80) read, and
the warm-up minimum fails all three.

The review of e4a8b6b46, Major 2, red at e4a8b6b46: other processes' teardowns move the
frames report's mapped counts and owner rows between any two reads while every site's
frames, MemFree and the slab pages agree. A point compared its two frames reports byte for
byte, so no try held still and a clean run failed.

Its Major 3, red at e4a8b6b46: a 512-byte class, empty at the baseline, holds 25 live
objects at the midpoint and none at the end. The first half's bound of 24 failed it, though
an object leaked in the first half is still live at the end, and the end holds none.

Its Major 1, red at e4a8b6b46: 50 live 256-byte objects kept after the end's op 6 stamped
the classes and before its reports. The reports show the class's 3 new slabs; the case
judged the classes by the earlier stamp and passed.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import re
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
                      "class_changes", "slab_site", "sample_point", "slab_kinds", "release_stamp_counts",
                      "same_slab_pages", "slab_page_words", "slab_class_pages", "report_bytes",
                      "same_frame_sites", "site_frame_words", "cow_site", "status_cow_copies", "status_row",
                      "measurer_copies", "moved_note", "note_moved", "reclaim_settled", "span_site",
                      "kept_span_frames"]
          if "fn " + n + "(" in windows_rs]
case = "\n\n".join(block(windows_rs, "fn " + n + "(") for n in names)
# The most VALUE and WAIT records a case process prints; the rest are dropped.
suite_rs = (ROOT / "libs/libbreenix/src/suite.rs").read_text()
records_per_case = re.search(r"pub const RECORDS_PER_CASE: u32 = (\d+);", suite_rs).group(1)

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
    static SLABS: Cell<[i64; 4]> = const { Cell::new([0; 4]) };
    static LIVE: Cell<[i64; 4]> = const { Cell::new([0; 4]) };
    static OUTSIDE_PAGES: Cell<i64> = const { Cell::new(0) };
    /// The size classes as the last complete op 6 stamped them: (epoch, slabs and live
    /// objects of the three classes beyond their baselines).
    static STAMP: Cell<(u32, [i64; 4], [i64; 4])> = const { Cell::new((0, [0; 4], [0; 4])) };
    /// A frame at the page-table site held for a while around the baseline, by op 6's
    /// caches (`transient_cache`) or by its owner (`transient_owner`).
    static TRANSIENT: Cell<i64> = const { Cell::new(0) };
    /// A second named cache's pages beyond its baseline of 100 (`slab_pages_named_b`);
    /// `OUTSIDE_PAGES` are the first's (`slab_pages_named_a`, baseline 3).
    static NAMED_B: Cell<i64> = const { Cell::new(0) };
    /// Frames reports read so far.
    static FRAMES_READS: Cell<u32> = const { Cell::new(0) };
    /// A frame at the page-table site that another owner holds (the round 2 review's
    /// Major 6), and whether it was taken yet.
    static OWNED: Cell<i64> = const { Cell::new(0) };
    static OWNED_TAKEN: Cell<bool> = const { Cell::new(false) };
    /// Whether the `slab_return_before_report` slab went back, and whether the
    /// `census_cancel` pair happened.
    static RETURNED: Cell<bool> = const { Cell::new(false) };
    static CANCELLED: Cell<bool> = const { Cell::new(false) };
    /// Whether the `leak_after_stamp` objects were kept.
    static LATE_LEAKED: Cell<bool> = const { Cell::new(false) };
    /// Frames at the copy-on-write copy site past its 3, and the copies the case process
    /// and its runner counted (`CowCopies:`).
    static COW_KEPT: Cell<i64> = const { Cell::new(0) };
    static COPIES: Cell<i64> = const { Cell::new(0) };
    /// `reclaiming`: the retirement receipts still outstanding (one until the drain ends),
    /// and the CoW copies the exited process's drain has freed so far.
    static RECLAIM_LEFT: Cell<u32> = const { Cell::new(0) };
    static TORN_COPIES: Cell<i64> = const { Cell::new(0) };
    /// Everything the case read of memory, in order: each op 6 answer, MemFree sample and
    /// report, as the case received it (DEV-166(3): a clean run and its leak twin compared).
    static OBSERVED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// The VALUE records the case made, by name, in order.
    static VALUES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// kB of VmSize past the case's own mappings: libc arenas the scenario maps, and window
    /// memory the cycles keep charged.
    static VM_EXTRA: Cell<u64> = const { Cell::new(0) };
    /// Spans at the span site (memory/large.rs:294) past its baseline: kept empty, and
    /// holding a block the cycles kept.
    static KEPT_SPAN: Cell<(i64, i64)> = const { Cell::new((0, 0)) };
}

/// Record one thing the case read of memory.
fn observe(what: String) {
    let tracking = TRACKING.with(|t| t.replace(false));
    OBSERVED.with(|o| o.borrow_mut().push(what));
    TRACKING.with(|t| t.set(tracking));
}

/// The classes whose stamps move, their baselines (slabs, live objects; the 192-byte
/// class's 7 slabs hold its 140 full, the 256-byte class's 7 have room for 16 more, the
/// 512-byte class holds none), and the objects a slab of each holds.
const SIZES: [i64; 4] = [128, 192, 256, 512];
const BASE: [(i64, i64); 4] = [(5, 160), (7, 140), (7, 96), (0, 0)];
const PER_SLAB: [i64; 4] = [32, 21, 16, 8];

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

/// One live object of the 512-byte class freed, and its slab given back once empty (the
/// class holds no object at its baseline, so its objects pack its slabs in order).
fn free_one_512() {
    let mut live = LIVE.with(|c| c.get());
    live[3] -= 1;
    LIVE.with(|c| c.set(live));
    let needed = (live[3] + PER_SLAB[3] - 1) / PER_SLAB[3];
    let mut slabs = SLABS.with(|c| c.get());
    let shrunk = (slabs[3] - needed).max(0);
    slabs[3] -= shrunk;
    SLABS.with(|c| c.set(slabs));
    FREE.with(|f| f.set(f.get() + 4 * shrunk));
}

/// `retained_frames` are taken at a page-table site; `slab_fragment` adds a 192-byte slab
/// page holding no new live object; `leak_per_cycle` keeps one live 192-byte object per
/// measured cycle; `outside_page` adds a slab page outside the size classes.
/// `split_leak` keeps one live object per measured cycle, the 128-, 192- and 256-byte
/// classes in turn (33, 34 and 33). `offset_classes` gives the 128-byte class two slabs
/// with no live object and takes one empty slab from the 256-byte class. A transient
/// frame at the page-table site is taken just after the warm-up's last op 6 (the third
/// call) and given back by the next op 6 (`transient_cache`), or by its owner just
/// before the sample after the baseline's three releases, the seventh op 6
/// (`transient_owner`). Each point makes 4 op 6 calls when each is complete: 3 before its
/// reports and 1 after them.
///
/// The round 2 review of #3443 added these, cycle numbers counting the 10 warm-up cycles
/// (the 100 measured cycles are 11 to 110; the first half ends after cycle 60):
/// `leak_once` keeps one live 192-byte object at cycle 60, in a new slab (Major 4's first
/// witness). `free_baseline` frees 63 of the 192-byte class's baseline objects at cycle
/// 60 and gives back their three full slabs (Major 4's second, with `leak_per_cycle`).
/// `named_swap_once` has the first named cache keep a page and the second give one back
/// at cycle 60, and `named_swap_per_cycle` has them do so on each measured cycle (Major
/// 5, with `slab_fragment`). `owned_until_report` has another owner hold a page-table
/// frame from the start and give it back just after the second frames report is read
/// (Major 6's clean run). `owned_after_report` has another owner take a page-table frame
/// at the first op 6 after the first frames report is read, give it back at cycle
/// `owned_free_at` and the cycles keep one at that site at cycle `owned_leak_at`
/// (Major 6's passed leak).
///
/// The review of f6fb77e57 added `free_baseline_late`: `free_baseline`'s frees at cycle
/// 85, cycle 75 of the measured interval, in the second half (its Major 4).
/// `slab_return_before_report` has the 192-byte class hold one empty slab from the start
/// and give it back at the first MemFree read after the sixth op 6, after the baseline's
/// kmem read. `census_cancel` has the first frames report after the twelfth op 6, the
/// end's, count an anonymous frame another owner frees during it and miss a slab page the
/// 128-byte class takes during it (its Major 6). `arena_rows` adds that many span arenas'
/// two rows each to the kmem report (its Major 7).
///
/// The review of e4a8b6b46 added `teardowns`: other processes' teardowns complete between
/// any two frames reports, so each report's page-table site reads a different `mapped=`
/// count and owner row while its frames, MemFree and the slab pages stay the same (its
/// Major 2). `reclaimed_first_half` has the 512-byte class, empty at the baseline, take
/// one live object on each of cycles 36 to 60, 25 at the midpoint, and free one on each
/// of cycles 61 to 85, none at the end (its Major 3). `leak_after_stamp` keeps 50 live
/// 256-byte objects in 3 new slabs at the first MemFree read after the 110 cycles, after
/// the end's op 6 stamped the classes and before its reports (its Major 1).
#[derive(Clone, Copy)]
struct Scenario {
    magazines: bool, retained_frames: i64, report_bytes: usize, eagain_calls: u32, eagain_once_at: u32,
    freed_elsewhere: i64, slab_fragment: bool, leak_per_cycle: bool, outside_page: bool,
    split_leak: bool, offset_classes: bool, transient_cache: bool, transient_owner: bool,
    leak_once: bool, free_baseline: bool, named_swap_once: bool, named_swap_per_cycle: bool,
    owned_until_report: bool, owned_after_report: bool, owned_free_at: u64, owned_leak_at: u64,
    free_baseline_late: bool, slab_return_before_report: bool, census_cancel: bool, arena_rows: usize,
    teardowns: bool, reclaimed_first_half: bool, leak_after_stamp: bool,
    copies_kept: i64, copies_counted: i64, copy_at_release: u32, reclaiming: u32,
    arena_at_first_release: bool, arena_at_first_value: bool, vm_kept_by_cycles: bool,
    kept_at: [bool; 4], kept_filled_at_end: bool,
}
impl Scenario {
    const CLEAN: Scenario = Scenario {
        magazines: false, retained_frames: 0, report_bytes: 100, eagain_calls: 0, eagain_once_at: u32::MAX,
        freed_elsewhere: 0, slab_fragment: false, leak_per_cycle: false, outside_page: false,
        split_leak: false, offset_classes: false, transient_cache: false, transient_owner: false,
        leak_once: false, free_baseline: false, named_swap_once: false, named_swap_per_cycle: false,
        owned_until_report: false, owned_after_report: false, owned_free_at: 0, owned_leak_at: 0,
        free_baseline_late: false, slab_return_before_report: false, census_cancel: false, arena_rows: 0,
        teardowns: false, reclaimed_first_half: false, leak_after_stamp: false,
        copies_kept: 0, copies_counted: 0, copy_at_release: u32::MAX, reclaiming: 0,
        arena_at_first_release: false, arena_at_first_value: false, vm_kept_by_cycles: false,
        kept_at: [false; 4], kept_filled_at_end: false,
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
/// A VALUE record, as libbreenix::suite::value records it: its name, kept in order.
fn value(name: &str, _v: i64, _unit: &str, _range: Option<(i64, i64)>) {
    let tracking = TRACKING.with(|t| t.replace(false));
    // `arena_at_first_value`: the first record's formatting finds its size class with no
    // free slot, and libc maps an arena it then keeps as the class's empty one.
    if SCENARIO.with(|s| s.get()).arena_at_first_value && VALUES.with(|v| v.borrow().is_empty()) {
        VM_EXTRA.with(|v| v.set(v.get() + 256));
    }
    VALUES.with(|v| v.borrow_mut().push(name.to_string()));
    TRACKING.with(|t| t.set(tracking));
}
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
            // `arena_at_first_release`: the case's first op 6, its first sample point's,
            // allocates from a size class with no free slot, and libc maps an arena it keeps.
            if scenario.arena_at_first_release && call == 0 {
                super::super::VM_EXTRA.with(|v| v.set(v.get() + 256));
            }
            if call < scenario.eagain_calls || call == scenario.eagain_once_at {
                super::super::observe(String::from("op 6 EAGAIN"));
                return Err(String::from("EAGAIN"));
            }
            let kept = super::super::MAGAZINES.with(|m| m.replace(0));
            super::super::FREE.with(|f| f.set(f.get() + kept));
            // `kept_at`: the reads after this point's releases keep an empty span, by sample
            // point (the warm-up and the baseline after 10 cycles, told apart by whether a
            // frames report has been read; the midpoint after 60; the end after 110).
            // `kept_filled_at_end`: at the end the cycles have kept a block in a span.
            let cycles = super::super::CYCLES.with(|c| c.get());
            let point = match cycles {
                0..=10 if super::super::FRAMES_READS.with(|c| c.get()) == 0 => 0,
                0..=10 => 1,
                11..=60 => 2,
                _ => 3,
            };
            let spans = (i64::from(scenario.kept_at[point]), i64::from(scenario.kept_filled_at_end && point == 3));
            let before = super::super::KEPT_SPAN.with(|k| k.replace(spans));
            super::super::FREE.with(|f| f.set(f.get() - 2048 * ((spans.0 + spans.1) - (before.0 + before.1))));
            // The runner copies a page, and counts it, while the case waits on this op 6.
            if call == scenario.copy_at_release {
                super::super::COW_KEPT.with(|c| c.set(c.get() + 1));
                super::super::COPIES.with(|c| c.set(c.get() + 1));
                super::super::FREE.with(|f| f.set(f.get() - 4));
            }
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
            // Another owner's page-table frame, taken at the first op 6 after the first
            // frames report.
            if scenario.owned_after_report && super::super::FRAMES_READS.with(|c| c.get()) >= 1
                && !super::super::OWNED_TAKEN.with(|t| t.replace(true))
            {
                super::super::OWNED.with(|o| o.set(1));
                super::super::FREE.with(|f| f.set(f.get() - 4));
            }
            super::super::observe(String::from("op 6 Ok"));
            Ok(0)
        }
    }
}
fn list() -> Result<Vec<u64>, String> { Ok(Vec::new()) }
fn counter(name: &str) -> Result<u64, String> {
    assert_eq!(name, "window_buffer_allocs");
    Ok(BUFFER_ALLOCS.with(|c| c.get()))
}
/// VmSize, VmHeap and VmStack in kB, as `vm_parts` reads them from the case's status.
fn vm_parts() -> Result<[u64; 3], String> {
    Ok([(1 << 20) + VM_EXTRA.with(|v| v.get()), 1024, 132])
}
/// A file of the stand-in's procfs at `path`, read into `buf`: the case process's own
/// status (`/proc/self/status`, 5 copies of its own) and its runner's
/// (`/proc/<parent pid>/status`, 2 plus the scenario's counted copies), each with its
/// `CowCopies:` row. Another path is an error.
fn proc_into(path: &str, buf: &mut [u8]) -> Result<usize, String> {
    if path == "/proc/breenix/reclaim" {
        let left = RECLAIM_LEFT.with(|c| { let n = c.get(); c.set(n.saturating_sub(1)); n });
        let text = format!("outstanding {}\n", u32::from(left > 0)).into_bytes();
        if text.len() > buf.len() { return Err(format!("{path} is larger than its buffer")); }
        buf[..text.len()].copy_from_slice(&text);
        return Ok(text.len());
    }
    let copies = if path == "/proc/self/status" {
        5
    } else if path == format!("/proc/{}/status", std::os::unix::process::parent_id()) {
        2 + COPIES.with(|c| c.get())
    } else {
        return Err(format!("open {path}: no such file"));
    };
    let text = format!("Name:\tsuite-breengel\nVmRSS:\t120 kB\nCowCopies:\t{copies}\n").into_bytes();
    if text.len() > buf.len() { return Err(format!("{path} is larger than its buffer")); }
    buf[..text.len()].copy_from_slice(&text);
    Ok(text.len())
}
fn mem_free_kb() -> Result<u64, String> {
    // The `leak_after_stamp` objects are kept at the first read after the cycles: 96 + 50
    // live in the 256-byte class need 10 slabs, 3 past its baseline's 7.
    if SCENARIO.with(|s| s.get()).leak_after_stamp && CYCLES.with(|c| c.get()) >= 110
        && !LATE_LEAKED.with(|l| l.replace(true))
    {
        for _ in 0..50 {
            leak_one(2);
        }
    }
    // The `slab_return_before_report` slab goes back at the first read after the sixth op 6.
    if SCENARIO.with(|s| s.get()).slab_return_before_report && RELEASES.with(|c| c.get()) >= 6
        && !RETURNED.with(|r| r.replace(true))
    {
        SLABS.with(|c| { let mut v = c.get(); v[1] -= 1; c.set(v) });
        FREE.with(|f| f.set(f.get() + 4));
    }
    // The owner of a `transient_owner` frame gives it back just before the sample that
    // follows the baseline's three releases, the fifth to seventh op 6.
    if SCENARIO.with(|s| s.get()).transient_owner && RELEASES.with(|c| c.get()) == 7
        && TRANSIENT.with(|t| t.replace(0)) == 1
    {
        FREE.with(|f| f.set(f.get() + 4));
    }
    // The owner of an `owned_until_report` frame gives it back just after the second
    // frames report is read, before the next MemFree sample.
    if SCENARIO.with(|s| s.get()).owned_until_report && FRAMES_READS.with(|c| c.get()) >= 2
        && OWNED.with(|o| o.replace(0)) == 1
    {
        FREE.with(|f| f.set(f.get() + 4));
    }
    observe(format!("MemFree {}", FREE.with(|f| f.get())));
    Ok(FREE.with(|f| f.get()) as u64)
}

/// The frames report, `report_bytes` long, written into `buf` as the read would.
fn frames_into(buf: &mut [u8]) -> Result<usize, String> {
    let s = SCENARIO.with(|s| s.get());
    FRAMES_READS.with(|c| c.set(c.get() + 1));
    // The `census_cancel` pair: an anonymous frame freed, counted, and a slab page taken,
    // not counted; MemFree nets them to 0.
    let missed = s.census_cancel && RELEASES.with(|c| c.get()) >= 12 && !CANCELLED.with(|c| c.replace(true));
    if missed {
        FREED_ELSEWHERE.with(|f| f.set(f.get() + 1));
        SLABS.with(|c| { let mut v = c.get(); v[0] += 1; c.set(v) });
    }
    let kmem = -i64::from(missed) + 10 + MAGAZINES.with(|m| m.get()) / 4 + SLABS.with(|c| c.get()).iter().sum::<i64>() + OUTSIDE_PAGES.with(|c| c.get())
        + NAMED_B.with(|c| c.get());
    let anon = 20 - FREED_ELSEWHERE.with(|f| f.get());
    let tables = 30 + RETAINED.with(|r| r.get()) + TRANSIENT.with(|t| t.get()) + OWNED.with(|o| o.get());
    // `teardowns`: the page-table site's mapped frames and the process owner's count move
    // between any two reports; the site's frames do not.
    let torn = if s.teardowns { FRAMES_READS.with(|c| c.get()) } else { 0 };
    if RECLAIM_LEFT.with(|c| c.get()) > 0 {
        TORN_COPIES.with(|c| c.set(c.get() + 1));
        FREE.with(|f| f.set(f.get() + 4));
    }
    let draining = if s.reclaiming > 0 { 40 - TORN_COPIES.with(|c| c.get()).min(40) } else { 0 };
    let cow = 3 + draining + COW_KEPT.with(|c| c.get());
    let (kept_spans, filled_spans) = KEPT_SPAN.with(|k| k.get());
    let span = 100 + 512 * (kept_spans + filled_spans);
    let mut text = format!("owner process {}\nkept_span_frames {}\nsite {kmem} 0 0 memory/kmem.rs:164\n\
                            site {anon} {anon} 0 memory/anon_map.rs:165\nsite {tables} {torn} 0 memory/paging.rs:77\n\
                            site {cow} {cow} 0 memory/cow_stats.rs:30\nsite {span} 0 0 memory/large.rs:294\n",
                           50 + torn, 512 * kept_spans).into_bytes();
    text.resize(s.report_bytes.max(text.len()), b' ');
    observe(format!("frames {}", String::from_utf8_lossy(&text)));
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
         slab_pages_descriptors 2\nslab_pages_magazines 1\nslab_pages_named_a {}\nslab_pages_named_b {}\n\
         slab_64 slabs={} objects={} empty=0 cpu_rounds={rounds} depot_rounds=0 magazine=32\n",
        3 + OUTSIDE_PAGES.with(|c| c.get()), 100 + NAMED_B.with(|c| c.get()), 10 + rounds / 64, 600 + rounds);
    for i in 0..4 {
        text.push_str(&format!("slab_{} slabs={} objects={} empty=0 cpu_rounds=0 depot_rounds=0 magazine=16\n",
            SIZES[i], BASE[i].0 + slabs[i], BASE[i].1 + live[i]));
    }
    // Each span arena's two rows, as large.rs writes them, for `arena_rows` arenas.
    for arena in 0..SCENARIO.with(|s| s.get()).arena_rows {
        text.push_str(&format!("span_arena_{arena} spans=1 kept=0 used_bytes=4096\n\
                                span_slack_{arena} epoch=0 spans=1 used_bytes=4096 slack=511\n"));
    }
    text.push_str(&format!("span_release last={epoch} complete={epoch} free_pages=1000 slab_stamp_retries=0 slab_stamp_failed=0 slab_settle_spins=0 slab_settle_spins_max=0\n\
                            slab_stamp_64 epoch={epoch} slabs=10 live=600 empty=0 slack=0\n"));
    for i in 0..4 {
        let (s, l) = (BASE[i].0 + stamp_slabs[i], BASE[i].1 + stamp_live[i]);
        let slack = s - (l + PER_SLAB[i] - 1) / PER_SLAB[i];
        text.push_str(&format!("slab_stamp_{} epoch={epoch} slabs={s} live={l} empty=0 slack={slack}\n", SIZES[i]));
    }
    let text = text.into_bytes();
    observe(format!("kmem {}", String::from_utf8_lossy(&text)));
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
            RETAINED.with(|r| r.set(r.get() + s.retained_frames));
            FREED_ELSEWHERE.with(|f| f.set(f.get() + s.freed_elsewhere));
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
        // Pages copied on a write after the fork, held by a live process that maps them; the
        // case process and its runner count `copies_counted` of them.
        if n == 60 {
            COW_KEPT.with(|c| c.set(c.get() + s.copies_kept));
            COPIES.with(|c| c.set(c.get() + s.copies_counted));
            FREE.with(|f| f.set(f.get() - 4 * s.copies_kept));
        }
        if n == 60 && s.leak_once {
            leak_one(1);
        }
        // `vm_kept_by_cycles`: one measured cycle's window memory stays charged.
        if n == 60 && s.vm_kept_by_cycles {
            VM_EXTRA.with(|v| v.set(v.get() + 64));
        }
        // 63 of the 192-byte class's baseline objects freed, three full slabs given back.
        if (n == 60 && s.free_baseline) || (n == 85 && s.free_baseline_late) {
            LIVE.with(|c| { let mut v = c.get(); v[1] -= 63; c.set(v) });
            SLABS.with(|c| { let mut v = c.get(); v[1] -= 3; c.set(v) });
            FREE.with(|f| f.set(f.get() + 12));
        }
        // One named cache keeps a page and another gives one back.
        if (n == 60 && s.named_swap_once) || (n > 10 && s.named_swap_per_cycle) {
            OUTSIDE_PAGES.with(|c| c.set(c.get() + 1));
            NAMED_B.with(|c| c.set(c.get() - 1));
        }
        if s.owned_after_report && n == s.owned_free_at && OWNED.with(|o| o.replace(0)) == 1 {
            FREE.with(|f| f.set(f.get() + 4));
        }
        if s.owned_after_report && n == s.owned_leak_at {
            RETAINED.with(|r| r.set(r.get() + 1));
            FREE.with(|f| f.set(f.get() - 4));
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
        // 25 live 512-byte objects taken in the first half and freed in the second.
        if s.reclaimed_first_half && (36..=60).contains(&n) {
            leak_one(3);
        }
        if s.reclaimed_first_half && (61..=85).contains(&n) {
            free_one_512();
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
    SLABS.with(|c| c.set([0; 4]));
    LIVE.with(|c| c.set([0; 4]));
    OUTSIDE_PAGES.with(|c| c.set(0));
    STAMP.with(|s| s.set((0, [0; 4], [0; 4])));
    TRANSIENT.with(|t| t.set(0));
    NAMED_B.with(|c| c.set(0));
    FRAMES_READS.with(|c| c.set(0));
    OWNED_TAKEN.with(|t| t.set(false));
    RETURNED.with(|r| r.set(false));
    CANCELLED.with(|c| c.set(false));
    LATE_LEAKED.with(|c| c.set(false));
    COW_KEPT.with(|c| c.set(0));
    COPIES.with(|c| c.set(0));
    RECLAIM_LEFT.with(|c| c.set(s.reclaiming));
    TORN_COPIES.with(|c| c.set(0));
    OBSERVED.with(|o| o.borrow_mut().clear());
    VALUES.with(|v| v.borrow_mut().clear());
    VM_EXTRA.with(|v| v.set(0));
    KEPT_SPAN.with(|k| k.set((0, 0)));
    // A `slab_return_before_report` slab is held from the start.
    if s.slab_return_before_report {
        SLABS.with(|c| c.set([0, 1, 0, 0]));
        FREE.with(|f| f.set(f.get() - 4));
    }
    // An `owned_until_report` frame is held from the start.
    OWNED.with(|o| o.set(i64::from(s.owned_until_report)));
    FREE.with(|f| f.set(f.get() - 4 * i64::from(s.owned_until_report)));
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

/// The review of 450cfad8f: the warm-up's release may not discard EAGAIN. A warm-up whose
/// releases stay incomplete far past any wait (10,000 calls) fails the case.
#[test]
fn a_warm_up_release_that_never_completes_fails_the_case() {
    let s = Scenario { eagain_calls: 10_000, ..Scenario::CLEAN };
    assert!(run(s).is_err(), "the case passed though the warm-up's RELEASE_CACHES answered EAGAIN 10,000 times");
}

/// Op 6 answers EAGAIN for a state that passes (a busy lock, a page operation in flight,
/// the GPU table copy skipped while a magazine stayed with a CPU), and a later release
/// gives back what it kept; the suite readings wait for a complete one (DEV-139). The
/// slab slope acceptance boot's churn failed on one such EAGAIN at its first point
/// (7279987c2, 128 ms). A point samples only after three complete releases in a row, so
/// one incomplete release before them, at the warm-up's first call, inside a point's
/// three (call 1) or at the end's (call 13), leaves a clean run passing. Each point's 4th
/// release, after its reports, waits out EAGAIN alike (call 3, the warm-up's, and call 15,
/// the end's). A clean run's points take calls 0-3, 4-7, 8-11 and 12-15.
#[test]
fn an_incomplete_release_followed_by_complete_ones_passes() {
    for (eagain_calls, eagain_once_at) in [(1, u32::MAX), (3, u32::MAX), (0, 1), (0, 13), (0, 3), (0, 15)] {
        let s = Scenario { eagain_calls, eagain_once_at, ..Scenario::CLEAN };
        if let Err(e) = run(s) {
            panic!("a clean run failed on an incomplete release (first {eagain_calls} calls, or call {eagain_once_at}): {e:?}");
        }
    }
}

/// An incomplete release inside a point restarts its three: a magazine page kept by the
/// incomplete call is given back by a later complete one before the sample, and a frame
/// the cycles keep still fails.
#[test]
fn a_retained_frame_fails_whatever_releases_were_incomplete() {
    for eagain_once_at in [1, 9, 13] {
        let s = Scenario { magazines: true, retained_frames: 1, report_bytes: 14_000, eagain_once_at, ..Scenario::CLEAN };
        assert!(run(s).is_err(), "a retained frame passed beside an incomplete release at call {eagain_once_at}");
    }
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

/// The round 2 review of #3443, Major 4's first witness, by design (DEV-162(2)): one live
/// 192-byte object kept once, in a new slab. The slab site, the class and the reports each
/// gain one, and MemFree falls 4 kB. A bound a per-cycle leak cannot meet is not zero.
#[test]
fn one_object_kept_once_passes_by_design() {
    let s = Scenario { magazines: true, report_bytes: 14_000, leak_once: true, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("the expected answer for one object kept once is PASS: {e:?}");
    }
}

/// Major 4's second witness: one live 192-byte object kept on each cycle while 63 of the
/// class's baseline objects are freed once, in the first half, and their three full slabs
/// given back. Against the baseline the class reads +37 live objects and +2 slabs; the
/// second half alone reads +50.
#[test]
fn a_per_cycle_leak_beside_one_time_baseline_frees_fails() {
    let s = Scenario { magazines: true, report_bytes: 14_000, leak_per_cycle: true, free_baseline: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else {
        panic!("one object kept per cycle passed beside 63 baseline objects freed once")
    };
    assert!(msg.contains("slab_192 +50"), "the failure report does not name the second half's growth: {msg}");
}

/// The review of f6fb77e57, Major 4's first witness: the same 63 frees at cycle 85, in the
/// second half. The second half reads -13 for the class and the whole interval +37; the
/// first half reads +50.
#[test]
fn a_per_cycle_leak_beside_second_half_baseline_frees_fails() {
    let s = Scenario { magazines: true, report_bytes: 14_000, leak_per_cycle: true, free_baseline_late: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else {
        panic!("one object kept per cycle passed beside 63 baseline objects freed once in the second half")
    };
    assert!(msg.contains("slab_192 +50"), "the failure report does not name the first half's growth: {msg}");
}

/// Major 5's witness on each cycle: one named cache keeps a page and another gives one
/// back on every measured cycle, beside a size class's fragment. The shared slab page
/// source nets the fragment's page alone; each named cache's own pages do not.
#[test]
fn a_named_cache_leak_offset_by_another_named_cache_fails() {
    let s = Scenario { slab_fragment: true, named_swap_per_cycle: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else {
        panic!("a named cache keeping a page per cycle passed beside another giving one back")
    };
    assert!(msg.contains("named_a +100"), "the failure report does not name the named cache: {msg}");
}

/// Major 5's witness as the review gave it: one named cache keeps one page, once, while
/// another gives one back, beside a fragment.
#[test]
fn a_named_cache_page_offset_by_another_named_cache_fails() {
    let s = Scenario { slab_fragment: true, named_swap_once: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else {
        panic!("a named cache keeping a page passed beside another giving one back")
    };
    assert!(msg.contains("named_a +1"), "the failure report does not name the named cache: {msg}");
}

/// Major 6's clean run: another owner holds a page-table frame from the start and gives
/// it back just after the baseline's frames report is read, before its MemFree sample.
/// Nothing is kept; the case passes.
#[test]
fn a_frame_given_back_between_a_report_and_its_memfree_sample_passes() {
    let s = Scenario { owned_until_report: true, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("100 cycles that retain nothing failed: {e:?}");
    }
}

/// Major 6's passed leak: another owner takes a page-table frame after the first frames
/// report, holds it through the baseline's samples and report, and gives it back during
/// the cycles; the cycles keep a frame at that site. The baseline and the end read the
/// same frames at the site and the same MemFree. The site never read below its baseline
/// before the other owner took its frame, nor between that frame's return and the leak.
#[test]
fn a_leak_replacing_another_owners_frame_fails() {
    for (free_at, leak_at) in [(40, 80), (40, 40), (80, 80)] {
        let s = Scenario { owned_after_report: true, owned_free_at: free_at, owned_leak_at: leak_at, ..Scenario::CLEAN };
        let Err(CaseError::Fail(msg)) = run(s) else {
            panic!("a frame kept at cycle {leak_at} passed beside another owner's frame given back at cycle {free_at}")
        };
        assert!(msg.contains("memory/paging.rs:77"), "the failure report does not name the site: {msg}");
    }
}

/// libbreenix::suite prints at most `RECORDS_PER_CASE` VALUE and WAIT records a case and
/// drops the rest. The DEV-166(5) acceptance boot at 71ce838ad printed 12 of churn's 13,
/// and `second-half-live-objects`, the last, was dropped. A clean run's records must all
/// print, and the slope's two halves among them.
#[test]
fn a_clean_runs_values_fit_the_records_a_case_prints() {
    if let Err(e) = run(Scenario::CLEAN) {
        panic!("100 cycles that retain nothing failed: {e:?}");
    }
    let names = VALUES.with(|v| v.borrow().clone());
    assert!(names.len() <= @@RECORDS_PER_CASE@@, "churn makes {} VALUE records, past the {} a case prints: {names:?}",
        names.len(), @@RECORDS_PER_CASE@@);
    for name in ["first-half-live-objects", "second-half-live-objects", "point-tries-end", "slab-settle-spins-max"] {
        assert!(names.iter().any(|n| n == name), "churn records no {name}: {names:?}");
    }
}

/// The review of f6fb77e57 (#3454), Major 5, under DEV-166(3)'s tie rule. Clean: another
/// owner takes a page-table frame at the first op 6 after the warm-up's frames report and
/// holds it through the baseline, the midpoint and the end; nothing is kept. Its leak
/// twins are the round 2 review's Major 6 schedules (40, 40) and (80, 80) above: the owner
/// gives its frame back at that cycle and the cycles keep one at the same site. The case
/// reads the same op 6 answers, MemFree samples and reports in each, so it answers the
/// same: the warm-up minimum fails all three, at the site, one frame above its warm-up.
#[test]
fn another_owners_frame_held_from_the_warm_up_ties_a_leak_and_fails() {
    let observed = |s: Scenario| {
        let result = run(s);
        (result, OBSERVED.with(|o| o.borrow().clone()))
    };
    let clean = Scenario { owned_after_report: true, ..Scenario::CLEAN };
    let (result, clean_reads) = observed(clean);
    assert!(OWNED.with(|o| o.get()) == 1, "the clean run's owner held its frame to the end");
    assert!(RETAINED.with(|r| r.get()) == 0, "the clean run kept nothing");
    let Err(CaseError::Fail(msg)) = result else { panic!("the clean run passed, so its leak twins passed too") };
    assert!(msg.contains("1 at memory/paging.rs:77 (fewest earlier 30)"), "the failure report does not name the site: {msg}");
    for (free_at, leak_at) in [(40, 40), (80, 80)] {
        let leak = Scenario { owned_free_at: free_at, owned_leak_at: leak_at, ..clean };
        let (result, leak_reads) = observed(leak);
        assert!(RETAINED.with(|r| r.get()) == 1, "the twin kept a frame");
        assert!(leak_reads == clean_reads, "the clean run and its leak twin ({free_at}, {leak_at}) read different memory");
        assert!(result.is_err(), "the leak twin ({free_at}, {leak_at}) passed");
    }
}

/// The review of f6fb77e57, Major 6: a class slab given back after the baseline's kmem
/// read and before its frames report. Nothing is kept; the case passes.
#[test]
fn a_slab_given_back_between_a_points_kmem_and_frames_reads_passes() {
    let s = Scenario { slab_return_before_report: true, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("100 cycles that retain nothing failed beside a slab given back between two reports: {e:?}");
    }
}

/// The review of f6fb77e57, Major 7: 257 span arenas' rows take the kmem report past 16
/// KiB. Nothing is kept; the case passes.
#[test]
fn a_kmem_report_of_257_span_arenas_is_read() {
    let s = Scenario { arena_rows: 257, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("100 cycles that retain nothing failed beside 257 span arenas' kmem rows: {e:?}");
    }
}

/// The review of f6fb77e57, Major 6: a census that counts one of a free and a take that
/// cancel in MemFree, and misses the other. Nothing is kept; the case passes.
#[test]
fn a_census_that_sees_one_of_a_cancelling_pair_passes() {
    let s = Scenario { census_cancel: true, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("100 cycles that retain nothing failed on a census that missed one of a cancelling pair: {e:?}");
    }
}

/// The review of e4a8b6b46, Major 2: other processes' teardowns move the frames report's
/// mapped counts and owner rows between any two reads, while every site's frames, MemFree
/// and the slab pages hold still. Nothing is kept; the case passes.
#[test]
fn teardowns_between_two_frames_reads_pass() {
    let s = Scenario { teardowns: true, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("100 cycles that retain nothing failed beside teardowns that moved only mapped counts: {e:?}");
    }
}

/// R240 boot 20261210T201140Z: the case before churn exited, and its receipt's drain was
/// still freeing that process's copy-on-write copies when the first point sampled. Each
/// frames report saw the copy site fall and MemFree rise, so no try held still. The case
/// waits for the outstanding receipts first, as the suite's memory reading does; nothing
/// is kept, so it passes. Red before `reclaim_settled`: 16 tries that never held still.
#[test]
fn a_draining_exit_receipt_is_waited_for() {
    let s = Scenario { reclaiming: 30, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("100 cycles that retain nothing failed while an earlier exit's receipt drained: {e:?}");
    }
    assert_eq!(RECLAIM_LEFT.with(|c| c.get()), 0, "the case sampled before the receipt settled");
}

/// The review of e4a8b6b46, Major 3: a class empty at the baseline holds 25 live objects
/// at the midpoint and none at the end. No object of it outlives the cycles, so none was
/// retained; the case passes.
#[test]
fn a_class_that_gains_in_the_first_half_and_ends_empty_passes() {
    let s = Scenario { reclaimed_first_half: true, ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("25 objects taken in the first half and all freed by the end failed the case: {e:?}");
    }
    assert!(LIVE.with(|c| c.get())[3] == 0 && SLABS.with(|c| c.get())[3] == 0, "the class ended empty");
}

/// The ARM64 regression run of 2026-12-10: the serial line keeps a failure message's first
/// 160 bytes (libbreenix suite MSG_MAX), and churn's ended before the sites it held. The
/// rules that failed now lead: a held site with its frames at the warm-up, baseline,
/// midpoint and end, and its frames mapped at the end (the stand-in's report has no
/// `mapped=` field, read as -1).
/// The same run's churn line: `held process_memory.rs:2332 4339/4339/4340/4340 map 4340`,
/// one page a copy-on-write fault copied in the first half, held to the end by a live
/// process that maps it. The case process and its runner share their pages after the fork
/// until one of them writes; a copy either took is theirs, not one the cycles kept. Each
/// copy now allocates at one site, `memory/cow_stats.rs` on both architectures, and each
/// address space counts its copies (`CowCopies:` in /proc/<pid>/status). Red on the case at
/// d977ae6ba, which failed any frame held at any site but the slab page source.
#[test]
fn a_copy_the_case_or_its_runner_took_passes() {
    let s = Scenario { copies_kept: 1, copies_counted: 1, ..Scenario::CLEAN };
    if let Err(CaseError::Fail(msg)) = run(s) {
        panic!("a page the case's runner copied after the fork failed the case: {msg}");
    }
}

/// The review of 509c76f69, Major 2: the runner's redraw copies a page while the case waits
/// on the end point's first op 6 (the 13th call: four per point), before the end's frames
/// census. Both of the end's census reads show the copy; a count read before the end's
/// releases missed it and failed this clean run.
#[test]
fn a_copy_the_runner_took_during_the_end_releases_passes() {
    let s = Scenario { copy_at_release: 12, ..Scenario::CLEAN };
    if let Err(CaseError::Fail(msg)) = run(s) {
        panic!("a copy the runner took during the end's releases failed the case: {msg}");
    }
    assert_eq!(COW_KEPT.with(|c| c.get()), 1, "the scenario took its copy");
}

/// The review of 519f1a4c1, Major: the runner copies a page while the case waits on the
/// midpoint's stamp op 6 (call 11), after the midpoint's census. A count read after that
/// op 6 held the copy the census did not, so this clean run failed (`copied 0`). Each count
/// is now read with its census.
#[test]
fn a_copy_the_runner_took_after_the_midpoint_census_passes() {
    let s = Scenario { copy_at_release: 11, ..Scenario::CLEAN };
    if let Err(CaseError::Fail(msg)) = run(s) {
        panic!("a copy the runner took after the midpoint's census failed the case: {msg}");
    }
}

/// The same review's second schedule: the cycles keep an uncounted copy, and the runner
/// takes a counted one on the end's stamp op 6 (call 15), after the end's census. Read
/// after that op 6, the count credited the kept frame with a copy no census held.
#[test]
fn a_copy_after_the_end_census_credits_no_kept_frame() {
    let s = Scenario { copies_kept: 1, copy_at_release: 15, ..Scenario::CLEAN };
    assert!(run(s).is_err(), "a copy the runner took after the end's census credited a frame the cycles kept");
}

/// A frame at the copy site that neither the case process nor its runner copied: another
/// process's copy kept by the cycles, or a frame the copy path lost. It fails, naming the
/// site and the copies counted.
#[test]
fn a_copy_no_measurer_took_fails() {
    let s = Scenario { copies_kept: 1, copies_counted: 0, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else { panic!("a copy no measurer took passed the case") };
    let head = &msg[..msg.len().min(160)];
    assert!(head.starts_with("held cow_stats.rs:30 3/3/4/4 map -1 copied 0; "), "the serial line does not name the copy site: {head}");
}

/// One copy the runner took beside one it did not: the site may exceed its fewest by the
/// counted copies only, so the second fails.
#[test]
fn copies_beyond_the_measurers_fail() {
    let s = Scenario { copies_kept: 2, copies_counted: 1, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else { panic!("two copies with one counted passed the case") };
    assert!(msg.contains("2 at memory/cow_stats.rs:30 (fewest earlier 3, copied by the case and its runner 1)"),
        "the failure report does not name the copy site: {msg}");
}

#[test]
fn the_failure_line_leads_with_the_held_site() {
    let s = Scenario { retained_frames: 1, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else {
        panic!("100 cycles that retained one 4 KiB frame passed the case")
    };
    let head = &msg[..msg.len().min(160)];
    assert!(head.starts_with("held paging.rs:77 30/30/31/31 map -1; "), "the serial line does not name the held site: {head}");
}

/// The review of e4a8b6b46, Major 1: 50 live 256-byte objects kept after the end's op 6
/// stamped the classes and before its reports. Its frames and kmem reports show the class's
/// 3 new slabs, which the stamp the case judged did not hold. The case fails, naming the
/// class.
#[test]
fn objects_kept_after_the_end_stamp_fail() {
    let s = Scenario { leak_after_stamp: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else {
        panic!("50 objects kept after the end's op 6 stamp, in 3 slabs its reports show, passed the case")
    };
    assert!(LIVE.with(|c| c.get())[2] == 50 && SLABS.with(|c| c.get())[2] == 3, "the class kept 50 objects in 3 slabs");
    assert!(msg.contains("slab_256 +50"), "the failure report does not name the class: {msg}");
}

/// #3709: VmSize moved once on ARM64 with no window left behind. The case's own reading
/// paths allocate, and libc maps an arena for a size class with no free slot and keeps
/// one empty arena per class (libs/libbreenix-libc alloc_cache `keep_or_retire`), so a
/// path first run between VmSize's two reads can grow VmSize by an arena. The first
/// sample point's op 6 and the first VALUE record each did, after the baseline. VmSize is
/// now read after the warm-up point and before any record, and both scenarios pass.
#[test]
fn an_arena_a_reading_path_maps_on_its_first_run_moves_no_vmsize() {
    for s in [Scenario { arena_at_first_release: true, ..Scenario::CLEAN },
              Scenario { arena_at_first_value: true, ..Scenario::CLEAN }] {
        if let Err(e) = run(s) {
            panic!("an arena the case's first reading or record mapped failed the case: {e:?}");
        }
        assert_eq!(VM_EXTRA.with(|v| v.get()), 256, "the scenario mapped no arena");
    }
}

/// The control: window memory one measured cycle keeps charged still fails the VmSize check.
#[test]
fn window_memory_the_cycles_keep_fails_vmsize() {
    let s = Scenario { vm_kept_by_cycles: true, ..Scenario::CLEAN };
    let Err(CaseError::Fail(msg)) = run(s) else { panic!("64 kB of window memory kept by the cycles passed the case") };
    assert!(msg.contains("VmSize differs"), "the failure does not name VmSize: {msg}");
}
'''

STATUS_TEST = r'''
/// The count comes from the status file's `CowCopies:` row; a kernel without the row is an
/// error, not zero copies.
#[test]
fn the_status_row_is_read() {
    assert_eq!(status_cow_copies(b"Name:\tsuite\nVmRSS:\t120 kB\nCowCopies:\t7\n"), Some(7));
    assert_eq!(status_cow_copies(b"Name:\tsuite\nVmRSS:\t120 kB\n"), None);
}
'''

# Sweep 1 at e4a4b4f10: churn failed "held large.rs:294 7114/7626/7114/7626", the span site
# 512 frames higher at the baseline and the end than at the warm-up and the midpoint, MemFree
# 8 kB lower. The reads after a point's releases map and keep an empty span when their own
# buffers were the first blocks of a span, on whichever CPU's arena they ran. The census now
# reports the frames of kept empty spans (`kept_span_frames`), and the case judges the span
# site less them. Red at e4a4b4f10: the first fails there. The second is the leak a kept span
# could hide (the review of #3426): a span kept empty at the warm-up, the baseline and the
# midpoint holds a block the cycles keep at the end.
KEPT_TEST = r'''
#[test]
fn an_empty_span_the_reads_keep_at_alternate_points_is_not_retained() {
    let s = Scenario { kept_at: [false, true, false, true], ..Scenario::CLEAN };
    if let Err(e) = run(s) {
        panic!("100 cycles that retain nothing failed beside an empty span the reads kept: {e:?}");
    }
}

#[test]
fn a_block_kept_in_a_kept_span_fails() {
    let s = Scenario { kept_at: [true, true, true, false], kept_filled_at_end: true, ..Scenario::CLEAN };
    assert!(run(s).is_err(), "100 cycles that kept a block in a span kept empty at every earlier point passed");
}
'''

with tempfile.TemporaryDirectory(prefix="breenix-churn-reading-") as tmp:
    test = Path(tmp) / "churn_reading.rs"
    # The status row's reader, for a case that reads it.
    if "fn status_cow_copies(" in windows_rs:
        harness += STATUS_TEST
    harness += KEPT_TEST
    test.write_text(harness.replace("@@CASE@@", case).replace("@@RECORDS_PER_CASE@@", records_per_case))
    binary = Path(tmp) / "churn_reading"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
