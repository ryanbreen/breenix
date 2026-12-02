"""A memory reading counts the slab layer by each size class's live bytes (DEV-158(2)).

Kernel heap objects up to a page live in one-page slabs, one size class per slab
(c89b1dfee, b75200e4c). The free count sees a slab whole: a page holding one live
object reads as a page, whichever page the magazines handed that object out from. On
nearly identical trees breengel's span live bytes moved by +61,688 bytes, give or take 8,
in three boots while its slab pages moved by +19, +30 and +40, so its reading read 44,
47 and 63 against 48 (ledger line 594, churnslab/r2/compare.txt).

DEV-158(2)(a): each reading release stamps every class's slabs, live objects (objects
in use: handed out by the slabs and in no magazine) and empty slabs, and its slack,
slabs less ceil(live / (4096 / size)): each object takes its share of a slab, the slab's
unused tail included. The verdict takes off the shortfall each class's slack growth, but
no more than the slab pages it newly took; a class whose slack grows past
`SLAB_SLACK_GROWTH_LIMIT_PAGES` fails the reading and is named. Live objects count page
for page: each class's credit is exact and only the sum is rounded, down (the review of
e0ba6976a: a 400-byte class's tails, and half a page rounded away in each of two classes,
each passed a 49-page leak at 48).

The production reader, settle loop and verdict run here against fixture proc files
(the Rust half), and the production scorer against the serial the runner prints (the
Python half). No guest is involved. On the verdict before DEV-158 the partial-slab
leak, the fragmentation beside 40 counted pages and the records' per-class rows each
answer differently.

DEV-162(3)(a), after the round 2 review of #3443: the slab credit is one aggregate,
never a sum of per-class positives. S is the classes' net change in slabs and L their
net change in live objects as pages (an object gained takes its share of a slab, one
freed gives back its bytes, so L is rounded against the credit). The credit is
S - max(L, 0), capped at the classes' bounds summed, and only the credit is rounded,
down. Slack past the cap counts as pages; no class's slack fails the reading on its own.
So for any reading the counted shortfall is at least the non-slab pages kept plus
max(L, 0): a non-slab leak counts in full whenever the slab layer's net pages do not
grow, and a live slab leak counts page for page. Each of these answers differently at
ea9c328fd:
  - Major 2: a leak-free redistribution of one class from 16 slabs (62 live 1024-byte
    objects) to 46 (61 live), slack growth 30.25 against a per-class bound of 30, failed
    with 0 pages counted; it passes;
  - Major 3's second witness: 49 non-slab frames, a one-slab fragment with no live
    growth in one class and a full slab given back by another, passed at 48; it fails
    at 49;
  - a 49-page non-slab leak beside two slabs given back passed at 47; it fails at 49;
  - slack 48 pages past the cap passed nowhere (the class bound failed it); it passes,
    and 49 past fails, counted.
Major 3's first witness (49 live pages leaked in one class while 1 live page is freed in
another) is by design under DEV-162(2): it nets 48 live pages, and passes at 48 under
both verdicts.
"""
import json
from pathlib import Path
import runpy
import tempfile
import unittest

from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]
SCORER = runpy.run_path(str(ROOT / 'scripts/suite-verdict.py'))
MANIFEST = json.loads((ROOT / 'tests/fixtures/suite-verdict/manifest.json').read_text())
SPAN_PAGES = 512
# The bound this test expects the runner and the scorer to read (DEV-158(2)(a)).
SLAB_BOUND = 30


class RunnerVerdict(unittest.TestCase):
    def test_slab_objects_count_by_live_bytes(self):
        source = (ROOT / 'libs/libbreenix/src/suite_memory.rs').read_text()
        source = source.replace('std::fs::read_to_string', 'crate::fixture::read_to_string')
        source = source.replace('crate::test_control::release_caches', 'crate::fixture::release_caches')
        run_rust(self, r'''
mod time {
    pub struct Stamp(u64);
    impl Stamp { pub fn as_nanos(&self) -> u128 { self.0 as u128 * 1_000_000 } }
    pub fn now_monotonic() -> Result<Stamp, ()> { Ok(Stamp(crate::fixture::now())) }
    pub fn sleep_ms(ms: u64) -> Result<(), ()> { crate::fixture::advance(ms); Ok(()) }
}
/// A kernel whose memory is `OTHER` pages outside the heap, one span arena with one
/// span, and the slab pages of four size classes. Each release is complete and stamps
/// the arena, every class's slabs, live objects and empty slabs, and the free count
/// with its epoch, as the kernel's does; kmem prints the stamp.
mod fixture {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    static NOW: AtomicU64 = AtomicU64::new(0);
    static EPOCH: AtomicU64 = AtomicU64::new(0);
    pub static OTHER: AtomicU64 = AtomicU64::new(0);
    pub const SIZES: [u64; 6] = [64, 128, 400, 512, 1024, 2048];
    /// Per class: (slabs, live objects).
    pub static CLASSES: Mutex<[(u64, u64); 6]> = Mutex::new([(0, 0); 6]);
    static STAMP: Mutex<[(u64, u64); 6]> = Mutex::new([(0, 0); 6]);
    static STAMP_FREE: AtomicU64 = AtomicU64::new(0);
    /// A live allocator's 32 objects of the 128-byte class, in a slab with room for
    /// them, held at every other release: no slab page moves.
    pub static TOGGLE: AtomicBool = AtomicBool::new(false);
    static PHASE: AtomicBool = AtomicBool::new(false);
    const TOTAL: u64 = 100_000;
    pub fn now() -> u64 { NOW.load(Ordering::Relaxed) }
    pub fn advance(ms: u64) { NOW.fetch_add(ms, Ordering::Relaxed); }
    pub fn set(size: u64, slabs: u64, live: u64) {
        let index = SIZES.iter().position(|&s| s == size).unwrap();
        CLASSES.lock().unwrap()[index] = (slabs, live);
    }
    pub fn reset() {
        OTHER.store(0, Ordering::Relaxed);
        *CLASSES.lock().unwrap() = [(4, 200), (4, 100), (10, 60), (10, 60), (10, 40), (10, 20)];
        TOGGLE.store(false, Ordering::Relaxed);
        PHASE.store(false, Ordering::Relaxed);
    }
    fn live() -> ([(u64, u64); 6], u64) {
        let mut classes = *CLASSES.lock().unwrap();
        if TOGGLE.load(Ordering::Relaxed) && PHASE.load(Ordering::Relaxed) {
            classes[1].1 += 32;
        }
        let slabs: u64 = classes.iter().map(|(slabs, _)| slabs).sum();
        (classes, TOTAL - OTHER.load(Ordering::Relaxed) - 512 - slabs)
    }
    pub fn release_caches() -> Result<u64, String> {
        PHASE.fetch_xor(true, Ordering::Relaxed);
        EPOCH.fetch_add(1, Ordering::Relaxed);
        let (classes, free) = live();
        *STAMP.lock().unwrap() = classes;
        STAMP_FREE.store(free, Ordering::Relaxed);
        Ok(0)
    }
    pub fn read_to_string(path: &str) -> std::io::Result<String> {
        let (_, free) = live();
        let epoch = EPOCH.load(Ordering::Relaxed);
        match path {
            "/proc/meminfo" => Ok(format!("MemFree: {} kB\nKernelHeapFree: 1024 kB\n", free * 4)),
            "/proc/breenix/frames" => Ok(format!(
                "owner other {}\nreceipts pending=0 parked=0\nreclaim outstanding=0\nboot settled=1\n",
                TOTAL - free)),
            "/proc/breenix/kmem" => {
                let mut text = format!("span_release last={epoch} complete={epoch} free_pages={}\n",
                    STAMP_FREE.load(Ordering::Relaxed));
                text.push_str(&format!("span_slack_0 epoch={epoch} spans=1 used_bytes=4096 slack=511\n"));
                for (size, (slabs, live)) in SIZES.iter().zip(STAMP.lock().unwrap().iter()) {
                    // As kmem.rs writes it: each object takes 1 / (4096 / size) of a slab.
                    let slack = slabs - live.div_ceil(4096 / size);
                    text.push_str(&format!("slab_stamp_{size} epoch={epoch} slabs={slabs} live={live} empty=0 slack={slack}\n"));
                }
                Ok(text)
            }
            _ => panic!("unexpected path {path}"),
        }
    }
}
mod memory {
#![allow(dead_code)]
@SOURCE@
}
use std::sync::atomic::Ordering;

const SLAB_BOUND: u64 = @BOUND@;

/// The scenarios share the fixture kernel, so they run in order on one thread.
#[test]
fn readings() {
    let scenarios: [(&str, fn()); 13] = [
        ("49 live pages in new slabs", a_live_leak_in_new_slabs_fails),
        ("49 full 400-byte slabs", a_leak_that_fills_slabs_with_a_tail_fails),
        ("49 live pages across two classes", a_leak_split_across_two_classes_fails),
        ("49 live pages in slabs already held", a_live_leak_in_partly_filled_slabs_fails),
        ("20 slab pages of fragmentation", fragmentation_with_no_live_growth_passes),
        ("slack past the cap", slack_past_the_cap_counts_as_pages),
        ("a free inside a slab that stays", a_free_inside_a_held_slab_offsets_no_leak_elsewhere),
        ("a live allocator at the before reading", a_live_allocators_objects_at_the_before_reading_offset_no_leak),
        ("the records' class rows", the_records_print_each_class),
        ("Major 2: a leak-free redistribution", a_leak_free_redistribution_past_one_class_bound_passes),
        ("Major 3: a fragment beside a returned slab", a_fragment_beside_a_returned_slab_hides_no_frames),
        ("Major 3: a live leak beside a live free", a_live_leak_beside_a_live_free_nets_by_design),
        ("a non-slab leak beside slabs given back", a_non_slab_leak_beside_slabs_given_back_counts_in_full),
    ];
    // Each scenario runs whatever the one before it answered, so a red run names each.
    let mut failed = Vec::new();
    for (name, scenario) in scenarios {
        println!("scenario: {name}");
        fixture::reset();
        if std::panic::catch_unwind(scenario).is_err() {
            failed.push(name);
        }
    }
    assert!(failed.is_empty(), "scenarios failed: {failed:?}");
}

fn reading() -> memory::Sample {
    memory::settled().expect("a complete release gives a reading")
}

/// 392 live 512-byte objects in 49 new slabs: 49 pages of live bytes, each slab full.
fn a_live_leak_in_new_slabs_fails() {
    let before = reading();
    fixture::set(512, 10 + 49, 60 + 49 * 8);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "49 pages of live slab objects in new slabs passed: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{line}");
}

/// The review of e0ba6976a: 490 live 400-byte objects fill 49 new slabs, 10 to a slab.
/// A 400-byte slab's last 96 bytes hold no object, so counting 400 bytes an object read
/// 48 live pages and credited the 49th slab as slack. Each object takes a tenth of its slab.
fn a_leak_that_fills_slabs_with_a_tail_fails() {
    let before = reading();
    fixture::set(400, 10 + 49, 60 + 49 * 10);
    let after = reading();
    assert_eq!(before.free - after.free, 49);
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "49 full 400-byte slabs of live objects passed: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{line}");
}

/// The review of e0ba6976a: 98 live 1024-byte objects and 49 live 2048-byte objects, 49
/// pages of live bytes, half of a page of each landing in a slab already held. The free
/// count falls 48. Rounded to pages at each class's ends, each class read half a page
/// short, so the pair read 48 and passed.
fn a_leak_split_across_two_classes_fails() {
    fixture::set(1024, 1, 1);
    fixture::set(2048, 1, 1);
    let before = reading();
    fixture::set(1024, 25, 1 + 98);
    fixture::set(2048, 25, 1 + 49);
    let after = reading();
    assert_eq!(before.free - after.free, 48);
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "49 pages of live objects across two classes passed: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{line}");
}

/// 49 pages of live 64-byte objects fill slabs the class already held, so no frame
/// moves. Counted by whole slab pages it reads 0 short; by live bytes it is 49.
fn a_live_leak_in_partly_filled_slabs_fails() {
    fixture::set(64, 60, 64);
    let before = reading();
    fixture::set(64, 60, 64 + 49 * 64);
    let after = reading();
    assert_eq!(before.free, after.free, "the leak fills slabs already held");
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "49 pages of live slab objects in partly filled slabs passed: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{line}");
}

/// The 1024-byte class's 40 live objects spread from 10 slabs over 30: 20 slab pages
/// with no live growth. Alone, and beside 40 pages retained elsewhere, which whole slab
/// pages would read as 60 and fail.
fn fragmentation_with_no_live_growth_passes() {
    let before = reading();
    fixture::set(1024, 30, 40);
    let after = reading();
    assert_eq!(before.free - after.free, 20);
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(reclaimed, "20 slab pages of fragmentation with no live growth failed: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 0, "{line}");

    fixture::reset();
    let before = reading();
    fixture::set(1024, 30, 40);
    fixture::OTHER.fetch_add(40, Ordering::Relaxed);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(reclaimed, "40 counted pages beside 20 pages of fragmentation failed: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 40, "{line}");
}

/// DEV-162(3)(a): the credit is capped at the classes' bounds summed (6 classes here),
/// and slack past the cap counts as pages rather than failing the reading outright. One
/// class's slack grows by the cap and 48 pages with no live growth: 48 counted, PASS
/// (the per-class bound failed it at ea9c328fd). By the cap and 49: 49 counted, FAIL.
fn slack_past_the_cap_counts_as_pages() {
    let cap = 6 * SLAB_BOUND;
    for (past, passes) in [(48, true), (49, false)] {
        fixture::reset();
        let before = reading();
        fixture::set(1024, 10 + cap + past, 40);
        let after = reading();
        let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
        let detail = memory::verdict_detail("fixture", &before, &after);
        assert_eq!(memory::counted_shortfall(&before, &after), past as i64, "{line} {detail}");
        assert_eq!(reclaimed, passes, "slack {past} pages past the cap: {line} {detail}");
    }
}

/// The round 2 review of #3443, Major 2: one class goes from 16 slabs holding 62 live
/// 1024-byte objects to 46 slabs holding 61, all of them able to be nonempty. Its slack
/// grows 30.25 pages, past one class's bound of 30, with no live growth and no other
/// change: 30 pages short, 30 credited, 0 counted.
fn a_leak_free_redistribution_past_one_class_bound_passes() {
    fixture::set(1024, 16, 62);
    let before = reading();
    fixture::set(1024, 46, 61);
    let after = reading();
    assert_eq!(before.free - after.free, 30);
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    let detail = memory::verdict_detail("fixture", &before, &after);
    assert!(reclaimed, "a leak-free redistribution failed: {line} {detail}");
    assert_eq!(memory::counted_shortfall(&before, &after), 0, "{detail}");
}

/// The round 2 review of #3443, Major 3's second witness: 49 frames leak outside the
/// heap, the 512-byte class gains one slab with no live growth (a fragment), and the
/// 2048-byte class gives back one full slab with its two objects. The slab layer's net
/// pages do not grow, so nothing is credited and the leak counts in full: 49. Credited per
/// class from positive changes only, the fragment's page offset a leak page: 48, PASS.
fn a_fragment_beside_a_returned_slab_hides_no_frames() {
    let before = reading();
    fixture::OTHER.fetch_add(49, Ordering::Relaxed);
    fixture::set(512, 11, 60);
    fixture::set(2048, 9, 18);
    let after = reading();
    assert_eq!(before.free - after.free, 49);
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    let detail = memory::verdict_detail("fixture", &before, &after);
    assert!(!reclaimed, "49 non-slab frames passed beside a fragment and a returned slab: {line} {detail}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{detail}");
}

/// The round 2 review of #3443, Major 3's first witness, by design (DEV-162(2)): 196 live
/// 1024-byte objects (49 pages) leak into 50 new slabs while the 2048-byte class frees a
/// full slab's two objects (1 live page) and gives the slab back. The free count falls 49;
/// the live bytes grow 48 pages net, and the one slab of slack is credited: 48, PASS, as
/// main's free count and ea9c328fd's verdict both read it.
fn a_live_leak_beside_a_live_free_nets_by_design() {
    let before = reading();
    fixture::set(1024, 60, 40 + 196);
    fixture::set(2048, 9, 18);
    let after = reading();
    assert_eq!(before.free - after.free, 49);
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    let detail = memory::verdict_detail("fixture", &before, &after);
    assert!(reclaimed, "the netted leak's expected answer is PASS at 48: {line} {detail}");
    assert_eq!(memory::counted_shortfall(&before, &after), 48, "{detail}");
}

/// DEV-162(3)(a)'s invariant: a non-slab leak counts in full whenever the slab layer's
/// net pages do not grow. 49 frames leak outside the heap while the 2048-byte class frees
/// four objects and gives back their two slabs: the free count falls 47, and the slabs
/// given back offset nothing, so 49 are counted.
fn a_non_slab_leak_beside_slabs_given_back_counts_in_full() {
    let before = reading();
    fixture::OTHER.fetch_add(49, Ordering::Relaxed);
    fixture::set(2048, 8, 16);
    let after = reading();
    assert_eq!(before.free - after.free, 47);
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    let detail = memory::verdict_detail("fixture", &before, &after);
    assert!(!reclaimed, "a 49-page non-slab leak passed beside two slabs given back: {line} {detail}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{detail}");
}

/// The 512-byte class frees 30 of its 60 objects inside slabs that stay held, and 49
/// frames leak outside the heap. A free inside a slab gives back no frame,
/// so it earns no credit: 49 short.
fn a_free_inside_a_held_slab_offsets_no_leak_elsewhere() {
    let before = reading();
    fixture::set(512, 10, 30);
    fixture::OTHER.fetch_add(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "objects freed inside held slabs offset a 49-page leak: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{line}");
}

/// A live allocator holds 32 objects of the 128-byte class (one page of bytes) at every
/// other release through the before reading, inside a slab with room. Then 49 pages of
/// live 128-byte objects fill slabs already held. Counted at a before release that held
/// the allocator's objects, the leak reads 48; the before reading counts each class at
/// its fewest live objects among the releases it held still across.
fn a_live_allocators_objects_at_the_before_reading_offset_no_leak() {
    fixture::set(128, 60, 64);
    fixture::TOGGLE.store(true, Ordering::Relaxed);
    let before = reading();
    fixture::TOGGLE.store(false, Ordering::Relaxed);
    fixture::set(128, 60, 64 + 49 * 32);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "a live allocator's objects at the before reading offset a 49-page leak: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{line}");
}

/// Both readings print a row per class: slabs, live objects, empty slabs and slack; the
/// MEMORY line carries the classes' total slack.
fn the_records_print_each_class() {
    let before = reading();
    fixture::set(1024, 30, 40);
    let after = reading();
    let rows = after.slack_records("fixture", "after");
    assert!(rows.iter().any(|row| row == "SUITE_MEMORY_DETAIL fixture after slab class=1024 slabs=30 live=40 empty=0 slack=20"),
        "the after reading has no row for the 1024-byte class: {rows:?}");
    let rows = before.slack_records("fixture", "before");
    assert_eq!(rows.iter().filter(|row| row.contains(" slab class=")).count(), 6, "{rows:?}");
    let record = after.record("fixture", "after");
    assert!(record.contains(" slab_slack="), "the after record does not carry the classes' slack: {record}");
}
'''.replace('@SOURCE@', source).replace('@BOUND@', str(SLAB_BOUND)))


def serial(before, after, reclaimed, *, other=(10, 10)):
    """The runner's records for one reading pair. `before` and `after` map a class size to
    (slabs, live objects); one span arena holds one span on both sides."""
    def side(when, classes, free, others):
        slack = {size: slabs - -(-live // (4096 // size)) for size, (slabs, live) in classes.items()}
        lines = [f'SUITE fixture MEMORY {when} free={free} heap_free_kb=500 other={others} '
                 f'span_slack=511 slab_slack={sum(slack.values())} receipts=0 settle_ms=100',
                 f'SUITE_MEMORY_DETAIL fixture {when} slack arena=0 spans=1 used_bytes=4096 slack=511']
        lines += [f'SUITE_MEMORY_DETAIL fixture {when} slab class={size} slabs={slabs} live={live} empty=0 slack={slack[size]}'
                  for size, (slabs, live) in classes.items()]
        return lines

    def free(classes, others):
        return 100_000 - others - SPAN_PAGES - sum(slabs for slabs, _ in classes.values())

    free_before, free_after = free(before, other[0]), free(after, other[1])
    return '\n'.join([
        'SUITE fixture START cases=3',
        *side('before', before, free_before, other[0]),
        'SUITE fixture CASE first/one PASS ms=1',
        'SUITE fixture CASE first/two PASS ms=1',
        'SUITE fixture CASE second/three PASS ms=1',
        'SUITE fixture DONE passed=3 failed=0 skipped=0 total=3',
        *side('after', after, free_after, other[1]),
        f'SUITE fixture MEMORY reclaimed={reclaimed} free_before={free_before} free_after={free_after} allowance=48',
    ]) + '\n'


def score(text):
    with tempfile.TemporaryDirectory() as directory:
        log = Path(directory) / 'serial.txt'
        log.write_text(text)
        return SCORER['verdict'](MANIFEST, log, [log], arch='aarch64')


CLASSES = {64: (4, 200), 128: (4, 100), 400: (10, 60), 512: (10, 60), 1024: (10, 40), 2048: (10, 20)}


class ScorerVerdict(unittest.TestCase):
    def test_the_scorer_reads_the_runners_bound(self):
        self.assertEqual(SCORER['slab_slack_growth_limit_pages'](), SLAB_BOUND)

    def test_a_live_leak_in_partly_filled_slabs_fails(self):
        before = {**CLASSES, 64: (60, 64)}
        after = {**CLASSES, 64: (60, 64 + 49 * 64)}
        ok, why = score(serial(before, after, 'FAIL'))
        self.assertFalse(ok, why)
        self.assertIn('memory not reclaimed', why)
        self.assertIn('49 counted', why)
        # A runner that passed it is contradicted by its own figures.
        ok, why = score(serial(before, after, 'PASS'))
        self.assertFalse(ok, why)

    def test_a_leak_that_fills_slabs_with_a_tail_fails(self):
        # The review of e0ba6976a: 490 live 400-byte objects in 49 new, full slabs.
        after = {**CLASSES, 400: (10 + 49, 60 + 49 * 10)}
        ok, why = score(serial(CLASSES, after, 'FAIL'))
        self.assertFalse(ok, why)
        self.assertIn('49 counted', why)

    def test_a_leak_split_across_two_classes_fails(self):
        # The review of e0ba6976a: 49 pages of live 1024- and 2048-byte objects, the
        # free count 48 short.
        before = {**CLASSES, 1024: (1, 1), 2048: (1, 1)}
        after = {**CLASSES, 1024: (25, 1 + 98), 2048: (25, 1 + 49)}
        ok, why = score(serial(before, after, 'FAIL'))
        self.assertFalse(ok, why)
        self.assertIn('49 counted', why)

    def test_fragmentation_with_no_live_growth_passes(self):
        after = {**CLASSES, 1024: (30, 40)}
        ok, why = score(serial(CLASSES, after, 'PASS'))
        self.assertTrue(ok, why)
        ok, why = score(serial(CLASSES, after, 'PASS', other=(10, 50)))
        self.assertTrue(ok, why)

    def test_slack_past_the_cap_counts_as_pages(self):
        # DEV-162(3)(a): the credit is capped at the classes' bounds summed; slack past it
        # counts as pages and fails no reading on its own.
        cap = len(CLASSES) * SLAB_BOUND
        ok, why = score(serial(CLASSES, {**CLASSES, 1024: (10 + cap + 48, 40)}, 'PASS'))
        self.assertTrue(ok, why)
        ok, why = score(serial(CLASSES, {**CLASSES, 1024: (10 + cap + 49, 40)}, 'FAIL'))
        self.assertFalse(ok, why)
        self.assertIn('49 counted', why)

    def test_a_leak_free_redistribution_past_one_class_bound_passes(self):
        # The round 2 review of #3443, Major 2: 16 slabs with 62 live 1024-byte objects to
        # 46 slabs with 61; slack grows 30.25 pages with no live growth.
        before = {**CLASSES, 1024: (16, 62)}
        after = {**CLASSES, 1024: (46, 61)}
        ok, why = score(serial(before, after, 'PASS'))
        self.assertTrue(ok, why)
        ok, why = score(serial(before, after, 'FAIL'))
        self.assertFalse(ok, why)
        self.assertIn('contradicts its own figures', why)

    def test_a_fragment_beside_a_returned_slab_hides_no_frames(self):
        # Major 3's second witness: 49 non-slab frames, a 512-byte fragment with no live
        # growth, and a full 2048-byte slab given back with its two objects.
        after = {**CLASSES, 512: (11, 60), 2048: (9, 18)}
        ok, why = score(serial(CLASSES, after, 'FAIL', other=(10, 59)))
        self.assertFalse(ok, why)
        self.assertIn('49 counted', why)
        ok, why = score(serial(CLASSES, after, 'PASS', other=(10, 59)))
        self.assertFalse(ok, why)

    def test_a_live_leak_beside_a_live_free_nets_by_design(self):
        # Major 3's first witness, by design (DEV-162(2)): 49 live pages leaked while 1
        # live page is freed and its slab given back reads 48, PASS.
        after = {**CLASSES, 1024: (60, 40 + 196), 2048: (9, 18)}
        ok, why = score(serial(CLASSES, after, 'PASS'))
        self.assertTrue(ok, why)
        ok, why = score(serial(CLASSES, after, 'FAIL'))
        self.assertFalse(ok, why)

    def test_a_non_slab_leak_beside_slabs_given_back_counts_in_full(self):
        after = {**CLASSES, 2048: (8, 16)}
        ok, why = score(serial(CLASSES, after, 'FAIL', other=(10, 59)))
        self.assertFalse(ok, why)
        self.assertIn('49 counted', why)

    def test_the_count_is_at_least_the_non_slab_pages_and_the_live_growth(self):
        # DEV-162(3)(a)'s invariant over a grid of readings: whatever the classes do, the
        # counted shortfall is at least the non-slab pages kept plus the live growth in
        # pages (max(L, 0)), so a non-slab leak counts in full whenever the slab layer's
        # net pages do not grow and a live slab leak counts page for page; and a reading
        # with no live growth and slack within the cap counts exactly the non-slab pages.
        from fractions import Fraction
        changes = [(-2, -4), (-1, 0), (0, 0), (0, 8), (1, 0), (3, 1), (5, -3), (20, 0), (2, 30)]
        for kept in (0, 30, 49):
            for d512 in changes:
                for d2048 in changes[:5]:
                    before = dict(CLASSES)
                    after = {**CLASSES, 512: (10 + d512[0], 60 + d512[1]), 2048: (10 + d2048[0], 20 + d2048[1])}
                    if any(live > slabs * (4096 // size) for size, (slabs, live) in after.items()):
                        continue
                    live = sum(Fraction(after[size][1] - before[size][1], 4096 // size) for size in (512, 2048))
                    floor = kept + max(live, 0)
                    free_short = kept + d512[0] + d2048[0]
                    with self.subTest(kept=kept, d512=d512, d2048=d2048):
                        text = serial(before, after, 'PASS' if floor <= 48 else 'FAIL', other=(10, 10 + kept))
                        ok, why = score(text)
                        records = [line for line in text.splitlines() if line.startswith('SUITE fixture MEMORY ')]
                        credit, slab_credit, problem = SCORER['memory_credit'](
                            'fixture', ' ' + records[0], ' ' + records[1],
                            [line for line in text.splitlines() if line.startswith('SUITE_MEMORY_DETAIL fixture ')])
                        self.assertIsNone(problem)
                        counted = free_short - credit - slab_credit
                        self.assertGreaterEqual(counted, floor, why)
                        if live <= 0:
                            self.assertEqual(counted, kept, why)

    def test_slab_rows_must_match_the_reading(self):
        text = serial(CLASSES, CLASSES, 'PASS')
        ok, why = score(text)
        self.assertTrue(ok, why)
        # A class row whose slack is not its slabs less its live pages.
        ok, why = score(text.replace('after slab class=1024 slabs=10 live=40 empty=0 slack=0',
                                     'after slab class=1024 slabs=10 live=40 empty=0 slack=1'))
        self.assertFalse(ok, why)
        self.assertIn("slab class 1024's after slack 1 is not its slabs less its live pages", why)
        # A side without its class rows.
        ok, why = score('\n'.join(line for line in text.splitlines()
                                  if not line.startswith('SUITE_MEMORY_DETAIL fixture after slab ')) + '\n')
        self.assertFalse(ok, why)
        self.assertIn('the after reading has no slab class rows', why)


if __name__ == '__main__':
    unittest.main()
