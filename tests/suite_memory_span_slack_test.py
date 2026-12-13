"""A memory reading counts span blocks by their bytes, not by the spans mapped (DEV-144(2)).

Kernel heap blocks above a page live in 2 MiB spans (E1-9, 4f91621ad), each mapped
with all 512 of its frames. A suite whose long-lived blocks land on a CPU whose
arena held no span at the before reading maps one, so the free count falls 512
pages for 6 KiB live. DEV-144(2)(a) has each arena report its slack at the
reading, after op 6's complete release: mapped span pages minus
ceil(used_bytes / 4096). The verdict takes the growth in total slack off the
shortfall, so live bytes count page for page, and fails the reading, naming the
arena, when one arena's slack grows by more than one span (512 pages).

The production reader, settle loop and verdict run here against fixture proc
files (the Rust half), and the production scorer against the serial the runner
prints (the Python half). No guest is involved.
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


class RunnerVerdict(unittest.TestCase):
    def test_span_blocks_count_by_bytes(self):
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
/// A kernel whose memory is `OTHER` pages outside the span arenas plus each
/// arena's spans, 512 frames apiece. A release gives back no empty span of
/// the arenas (each scenario sets the state op 6 leaves), only a worker's
/// transient one, and stamps each arena's shape and the free count with the
/// release's epoch, as the kernel's complete release does: kmem prints the
/// stamp, not the arenas' live shape.
mod fixture {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    static NOW: AtomicU64 = AtomicU64::new(0);
    static EPOCH: AtomicU64 = AtomicU64::new(0);
    pub static OTHER: AtomicU64 = AtomicU64::new(0);
    /// Arenas 0, 1, 2 and the shared one: (spans, used bytes).
    pub static ARENAS: Mutex<[(u64, u64); 4]> = Mutex::new([(0, 0); 4]);
    /// The arenas as the last release stamped them.
    static STAMP: Mutex<[(u64, u64); 4]> = Mutex::new([(0, 0); 4]);
    /// The free pages the last release recorded with its stamp.
    static STAMP_FREE: AtomicU64 = AtomicU64::new(0);
    /// A worker's span, mapped for a large kernel block and kept empty after
    /// its free: op 6 gives it back.
    static TRANSIENT: AtomicU64 = AtomicU64::new(0);
    /// The worker maps its span again as each MemFree read starts.
    static TRANSIENT_AT_READ: AtomicBool = AtomicBool::new(false);
    /// Another thread's step, run as the given free-count read (counting
    /// from 1) starts, after the release before it has stamped the arenas.
    static AT_FREE_READ: Mutex<Option<(u32, fn())>> = Mutex::new(None);
    const TOTAL: u64 = 100_000;
    pub fn now() -> u64 { NOW.load(Ordering::Relaxed) }
    pub fn advance(ms: u64) { NOW.fetch_add(ms, Ordering::Relaxed); }
    pub fn set(arena: usize, spans: u64, used: u64) { ARENAS.lock().unwrap()[arena] = (spans, used); }
    pub fn at_free_read(read: u32, step: fn()) { *AT_FREE_READ.lock().unwrap() = Some((read, step)); }
    pub fn transient_span_at_each_read(on: bool) { TRANSIENT_AT_READ.store(on, Ordering::Relaxed); }
    pub fn reset() {
        OTHER.store(0, Ordering::Relaxed);
        TRANSIENT.store(0, Ordering::Relaxed);
        TRANSIENT_AT_READ.store(false, Ordering::Relaxed);
        *ARENAS.lock().unwrap() = [(0, 0); 4];
        *AT_FREE_READ.lock().unwrap() = None;
    }
    fn free_now() -> u64 {
        let spans: u64 = ARENAS.lock().unwrap().iter().map(|(spans, _)| spans).sum::<u64>()
            + TRANSIENT.load(Ordering::Relaxed);
        TOTAL - OTHER.load(Ordering::Relaxed) - 512 * spans
    }
    pub fn release_caches() -> Result<u64, String> {
        TRANSIENT.store(0, Ordering::Relaxed);
        EPOCH.fetch_add(1, Ordering::Relaxed);
        *STAMP.lock().unwrap() = *ARENAS.lock().unwrap();
        STAMP_FREE.store(free_now(), Ordering::Relaxed);
        Ok(0)
    }
    pub fn read_to_string(path: &str) -> std::io::Result<String> {
        if path == "/proc/meminfo" && TRANSIENT_AT_READ.load(Ordering::Relaxed) {
            TRANSIENT.store(1, Ordering::Relaxed);
        }
        if path == "/proc/meminfo" {
            let mut hook = AT_FREE_READ.lock().unwrap();
            let fire = match hook.as_mut() {
                Some((1, step)) => Some(*step),
                Some((read, _)) => { *read -= 1; None }
                None => None,
            };
            if let Some(step) = fire {
                *hook = None;
                drop(hook);
                step();
            }
        }
        let arenas = *STAMP.lock().unwrap();
        let free = free_now();
        let epoch = EPOCH.load(Ordering::Relaxed);
        match path {
            "/proc/meminfo" => Ok(format!("MemFree: {} kB\nKernelHeapFree: 1024 kB\n", free * 4)),
            "/proc/breenix/frames" => Ok(format!(
                "owner other {}\nreceipts pending=0 parked=0\nreclaim outstanding=0\nboot settled=1\n",
                TOTAL - free)),
            "/proc/breenix/kmem" => {
                let mut text = format!("heap_live_bytes 0\nspan_release last={epoch} complete={epoch} free_pages={}\n",
                    STAMP_FREE.load(Ordering::Relaxed));
                for (index, (spans, used)) in arenas.iter().enumerate() {
                    let name = if index == 3 { String::from("shared") } else { index.to_string() };
                    let slack = spans * 512 - used.div_ceil(4096);
                    text.push_str(&format!("span_slack_{name} epoch={epoch} spans={spans} used_bytes={used} slack={slack}\n"));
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

const PAGE: u64 = 4096;

/// The scenarios share the fixture kernel, so they run in order on one thread.
#[test]
fn readings() {
    let scenarios: [(&str, fn()); 11] = [
        ("49-page live leak", a_live_leak_one_page_over_fails),
        ("6 KiB in a fresh span", six_kib_in_a_span_mapped_after_the_before_reading_passes),
        ("510 pages in a kept span", the_reviews_leak_in_a_kept_span_fails),
        ("two spans of slack", slack_growth_above_one_span_in_one_arena_fails),
        ("49 pages between the stamp and the free count", an_allocation_between_the_stamp_and_the_free_count_counts),
        ("a free inside a mapped span", a_free_inside_a_mapped_span_offsets_no_leak_elsewhere),
        ("a span mapped between releases", a_span_mapped_between_releases_hides_no_leak),
        ("blocks moved between arenas", blocks_moved_between_arenas_count_no_pages),
        ("the simulator's 100-page leak", the_simulators_leak_beside_frees_in_a_mapped_span_fails),
        ("a span exchanged between arenas", a_span_exchanged_between_arenas_hides_no_leak),
        ("a block leaving a span given back", a_block_leaving_a_span_given_back_counts_its_growth),
    ];
    for (name, scenario) in scenarios {
        println!("scenario: {name}");
        fixture::reset();
        scenario();
    }
}

fn reading() -> memory::Sample {
    memory::settled().expect("a complete release gives a reading")
}

fn a_live_leak_one_page_over_fails() {
    fixture::set(1, 1, 3 * PAGE);
    let before = reading();
    fixture::OTHER.fetch_add(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "a 49-page live leak passed: {line}");
}

/// processes at f071b36f4: CPU 2's arena held no span at the before reading,
/// and the suite's first long-lived blocks on CPU 2 mapped one.
fn six_kib_in_a_span_mapped_after_the_before_reading_passes() {
    let before = reading();
    fixture::set(2, 1, 6 << 10);
    let after = reading();
    assert_eq!(before.free - after.free, 512, "the fixture maps a whole span");
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(reclaimed, "6 KiB live in a new span failed the reading: {line}");
    let record = after.record("fixture", "after");
    assert!(record.contains(" span_slack=510 "), "the after record does not carry the arenas' slack: {record}");
}

/// The review of #3426: 510 pages of live blocks fill a span the before
/// reading saw empty, with scratch mapped in a second span and given back.
/// Op 6 now leaves no empty span at a reading, but the count must not lean
/// on that: here the span is kept through the before reading, and in the
/// second step op 6 has given it back and the leak maps a new one.
fn the_reviews_leak_in_a_kept_span_fails() {
    fixture::set(3, 1, 0);
    let before = reading();
    fixture::set(3, 1, 510 * PAGE);
    let after = reading();
    assert_eq!(before.free, after.free, "the leak fills the kept span without a frame mapped");
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "510 live pages in a kept span passed: {line}");

    fixture::set(3, 0, 0);
    let before = reading();
    fixture::set(3, 1, 510 * PAGE);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "510 live pages in a new span passed: {line}");
}

/// Two more spans on one CPU, each nearly empty: 6 pages live, but the
/// arena's slack grows by 1,019 pages, more than one span.
fn slack_growth_above_one_span_in_one_arena_fails() {
    fixture::set(0, 1, PAGE);
    let before = reading();
    fixture::set(0, 3, 6 * PAGE);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "an arena's slack grew by two spans and the reading passed: {line}");
}

/// The review of e2542277f: a fresh span holds 6 KiB at both of the after
/// reading's stamps, and a worker allocates 49 more pages from it after the
/// second stamp, as that reading reads MemFree. The free count cannot see it
/// (the span is mapped) and the stamps are equal, so a reading that pairs
/// that free count with those stamps reads 2 short. Coherent, it is 51: the
/// closing release stamps the new bytes, and the reading waits for them.
fn an_allocation_between_the_stamp_and_the_free_count_counts() {
    let before = reading();
    fixture::set(2, 1, 6 << 10);
    fixture::at_free_read(2, || fixture::set(2, 1, (6 << 10) + 49 * PAGE));
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "49 pages allocated between a stamp and its free count passed: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 51, "{line}");
}

/// The review of e2542277f: a span stays mapped on both sides, the suite
/// frees one page of its pre-existing blocks, and 49 frames leak outside
/// the spans. The free inside the span gives no frame back, so it offsets
/// no frame the free count saw: the reading is 49 short and fails, as the
/// free count alone failed it.
fn a_free_inside_a_mapped_span_offsets_no_leak_elsewhere() {
    fixture::set(0, 1, 3 * PAGE);
    let before = reading();
    fixture::set(0, 1, 2 * PAGE);
    fixture::OTHER.fetch_add(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "a page freed inside a mapped span offset a 49-page leak: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{line}");
}

/// The review of 03982e437: through the before reading a worker maps a span
/// for a large kernel block after each release and frees it, and the next
/// release gives the kept empty span back. Every release stamps the arenas
/// alike, but every MemFree read after one is 512 pages low. 49 frames then
/// leak outside the spans: the reading is 49 short and fails.
fn a_span_mapped_between_releases_hides_no_leak() {
    fixture::set(1, 1, 3 * PAGE);
    fixture::transient_span_at_each_read(true);
    let before = reading();
    fixture::transient_span_at_each_read(false);
    fixture::OTHER.fetch_add(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "a span mapped between the before reading's releases hid a 49-page leak: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{line}");
}

/// R240 boot 20261211T225032Z-metal, signals and time after toolchain: a
/// suite frees 100 pages of blocks in one arena and allocates 100 in
/// another, each inside a span that stays mapped. No frame moves and the
/// live bytes are the same, but a per-arena credit counted the other arena's
/// slack fall page for page (signals 123, time 141 counted). The span layer
/// is credited as one, as the slab classes are. The frees still offset no
/// frame kept outside the spans: 49 more leaked there count 49.
fn blocks_moved_between_arenas_count_no_pages() {
    fixture::set(0, 1, 300 * PAGE);
    fixture::set(1, 1, 300 * PAGE);
    let before = reading();
    fixture::set(0, 1, 200 * PAGE);
    fixture::set(1, 1, 400 * PAGE);
    let after = reading();
    assert_eq!(before.free, after.free, "the move maps no frame");
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(reclaimed, "blocks moved between arenas failed the reading: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 0, "{line}");
    fixture::OTHER.fetch_add(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "blocks moved between arenas hid a 49-page leak: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 49, "{line}");
}

/// DEV-357(4)(b), the review of 663a8f790: the allocator simulator's figures
/// (tools/kmem-host-tests/tests/span_vmap.rs,
/// `a_leak_beside_frees_in_a_mapped_span_counts_in_full`). Thirty 40 KiB
/// blocks in arena 0's one span; ten are freed and the span stays mapped,
/// and 100 frames are kept outside the spans. The summed span credit is the
/// slack growth (100 pages) up to the span pages newly mapped (0), so the
/// reading is 100 short and fails.
fn the_simulators_leak_beside_frees_in_a_mapped_span_fails() {
    fixture::set(0, 1, 1_229_040);
    let before = reading();
    fixture::set(0, 1, 819_360);
    fixture::OTHER.fetch_add(100, Ordering::Relaxed);
    let after = reading();
    assert_eq!(before.free - after.free, 100, "the free count falls by the frames kept");
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "100 frames kept beside blocks freed in a mapped span passed: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 100, "{line}");
}

/// The review of a3160cb0c: arena 2 gives its span back, arena 1 maps one
/// for 10 pages, and arena 0 frees 120 pages inside a span that stays
/// mapped, so the span pages mapped stay flat. 100 frames are kept outside
/// the spans. A span one arena gives back funds no credit for slack in
/// another: only its 2 live pages, whose frames came back with it, come
/// off, and the reading is 98 short and fails. Without arena 1's span the
/// count is the same.
fn a_span_exchanged_between_arenas_hides_no_leak() {
    for maps_one in [true, false] {
        fixture::reset();
        fixture::set(0, 1, 300 * PAGE);
        fixture::set(2, 1, 2 * PAGE);
        let before = reading();
        fixture::set(0, 1, 180 * PAGE);
        if maps_one { fixture::set(1, 1, 10 * PAGE); }
        fixture::set(2, 0, 0);
        fixture::OTHER.fetch_add(100, Ordering::Relaxed);
        let after = reading();
        let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
        assert!(!reclaimed, "a span exchanged between arenas hid 100 frames (maps_one={maps_one}): {line}");
        assert_eq!(memory::counted_shortfall(&before, &after), 98, "maps_one={maps_one}: {line}");
    }
}

/// R240 boot 20261213T002557Z-metal, d1: arena 3's one span held a
/// 2,095,416-byte block at the before reading, and at the after reading the
/// block had left and the span was given back, while the kernel heap's free
/// bytes moved 45 KB: the block was reallocated outside the spans. Its span's
/// 512 frames came back, so its live pages count against the frames the
/// block took elsewhere: 552 frames kept outside the spans count 40.
fn a_block_leaving_a_span_given_back_counts_its_growth() {
    fixture::set(3, 1, 2_095_416);
    let before = reading();
    fixture::set(3, 0, 0);
    fixture::OTHER.fetch_add(552, Ordering::Relaxed);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(reclaimed, "a block that left a span given back counted its old span: {line}");
    assert_eq!(memory::counted_shortfall(&before, &after), 40, "{line}");
}
'''.replace('@SOURCE@', source))


def serial(before, after, reclaimed, *, other=(10, 10)):
    """The runner's records for one reading pair. `before` and `after` map an
    arena name to (spans, used bytes)."""
    def side(when, arenas, free, others):
        slack = {name: spans * SPAN_PAGES - -(-used // 4096) for name, (spans, used) in arenas.items()}
        lines = [f'SUITE fixture MEMORY {when} free={free} heap_free_kb=500 other={others} '
                 f'span_slack={sum(slack.values())} receipts=0 settle_ms=100']
        lines += [f'SUITE_MEMORY_DETAIL fixture {when} slack arena={name} spans={spans} used_bytes={used} slack={slack[name]}'
                  for name, (spans, used) in arenas.items()]
        return lines

    def free(arenas, others):
        return 100_000 - others - SPAN_PAGES * sum(spans for spans, _ in arenas.values())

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


ARENAS = {'0': (1, 4096), '1': (0, 0), '2': (0, 0), 'shared': (1, 8192)}


class ScorerVerdict(unittest.TestCase):
    def test_a_live_leak_one_page_over_fails(self):
        ok, why = score(serial(ARENAS, ARENAS, 'FAIL', other=(10, 59)))
        self.assertFalse(ok, why)
        self.assertIn('memory not reclaimed', why)

    def test_six_kib_in_a_span_mapped_after_the_before_reading_passes(self):
        ok, why = score(serial(ARENAS, {**ARENAS, '2': (1, 6 << 10)}, 'PASS'))
        self.assertTrue(ok, why)

    def test_the_reviews_leak_in_a_kept_span_fails(self):
        for start in ((1, 0), (0, 0)):
            with self.subTest(start=start):
                ok, why = score(serial({**ARENAS, '2': start}, {**ARENAS, '2': (1, 510 * 4096)}, 'FAIL'))
                self.assertFalse(ok, why)
                self.assertIn('memory not reclaimed', why)
                # A runner that passed it is contradicted by its own figures.
                ok, why = score(serial({**ARENAS, '2': start}, {**ARENAS, '2': (1, 510 * 4096)}, 'PASS'))
                self.assertFalse(ok, why)

    def test_slack_growth_above_one_span_in_one_arena_fails_naming_it(self):
        after = {**ARENAS, '0': (3, 6 * 4096)}
        for runner in ('FAIL', 'PASS'):
            with self.subTest(runner=runner):
                ok, why = score(serial(ARENAS, after, runner))
                self.assertFalse(ok, why)
                self.assertIn('span arena 0', why)

    def test_a_free_inside_a_mapped_span_offsets_no_leak_elsewhere(self):
        # One page of arena 0's blocks freed, its span still mapped; 49 frames leak outside the spans.
        after = {**ARENAS, '0': (1, 0)}
        ok, why = score(serial(ARENAS, after, 'FAIL', other=(10, 59)))
        self.assertFalse(ok, why)
        self.assertIn('memory not reclaimed', why)
        self.assertIn('49 counted', why)
        ok, why = score(serial(ARENAS, after, 'PASS', other=(10, 59)))
        self.assertFalse(ok, why)

    def test_blocks_moved_between_arenas_count_no_pages(self):
        # 100 pages of blocks leave arena 0's mapped span and fill arena 1's: no frame moves.
        before = {**ARENAS, '0': (1, 300 * 4096), '1': (1, 300 * 4096)}
        after = {**before, '0': (1, 200 * 4096), '1': (1, 400 * 4096)}
        ok, why = score(serial(before, after, 'PASS'))
        self.assertTrue(ok, why)
        # The frees offset no frame kept outside the spans.
        ok, why = score(serial(before, after, 'FAIL', other=(10, 59)))
        self.assertFalse(ok, why)
        self.assertIn('49 counted', why)

    def test_a_span_exchanged_between_arenas_hides_no_leak(self):
        # The review of a3160cb0c: arena 2 gives its span back, arena 1 maps one, and
        # arena 0 frees 120 pages in its kept span; 100 frames are kept outside the spans.
        before = {**ARENAS, '0': (1, 300 * 4096), '2': (1, 2 * 4096), 'shared': (0, 0)}
        after = {**before, '0': (1, 180 * 4096), '2': (0, 0)}
        for name, end in (('exchanged', {**after, '1': (1, 10 * 4096)}), ('given back', after)):
            for runner in ('PASS', 'FAIL'):
                with self.subTest(span=name, runner=runner):
                    ok, why = score(serial(before, end, runner, other=(10, 110)))
                    self.assertFalse(ok, why)
                    if runner == 'FAIL':
                        self.assertIn('98 counted', why)

    def test_a_block_leaving_a_span_given_back_counts_its_growth(self):
        # R240 boot 20261213T002557Z-metal, d1: a block that filled arena 3's span left it,
        # the span was given back, and the block took 552 frames outside the spans.
        before = {**ARENAS, '3': (1, 2_095_416)}
        after = {**ARENAS, '3': (0, 0)}
        ok, why = score(serial(before, after, 'PASS', other=(10, 562)))
        self.assertTrue(ok, why)
        ok, why = score(serial(before, after, 'FAIL', other=(10, 571)))
        self.assertFalse(ok, why)
        self.assertIn('49 counted', why)

    def test_live_bytes_inside_a_mapped_span_count_at_the_allowance(self):
        # The allowance's edge inside a span: arena 0's mapped span gains 49 pages of live
        # blocks (no free page moves), which fails; 48 passes.
        for pages, runner, ok_expected in ((49, 'FAIL', False), (49, 'PASS', False), (48, 'PASS', True)):
            with self.subTest(pages=pages, runner=runner):
                ok, why = score(serial(ARENAS, {**ARENAS, '0': (1, (1 + pages) * 4096)}, runner))
                self.assertEqual(ok, ok_expected, why)
                if runner == 'FAIL':
                    self.assertIn('memory not reclaimed', why)
                    self.assertIn('49 counted', why)

    def test_slack_rows_must_match_the_reading(self):
        # A raw-pass control: the readings are equal, so the free counts alone pass it and
        # only the rows can fail it (the review of e2542277f).
        text = serial(ARENAS, ARENAS, 'PASS')
        ok, why = score(text)
        self.assertTrue(ok, why)
        # An arena row whose slack is not its spans' pages less its used pages.
        ok, why = score(text.replace('after slack arena=0 spans=1 used_bytes=4096 slack=511',
                                     'after slack arena=0 spans=1 used_bytes=4096 slack=510'))
        self.assertFalse(ok, why)
        self.assertIn("span arena 0's after slack 510 is not its spans' pages less its used pages", why)
        # A side without its arena rows.
        ok, why = score('\n'.join(line for line in text.splitlines()
                                  if not line.startswith('SUITE_MEMORY_DETAIL fixture after ')) + '\n')
        self.assertFalse(ok, why)
        self.assertIn('the after reading has no span slack rows', why)


if __name__ == '__main__':
    unittest.main()
