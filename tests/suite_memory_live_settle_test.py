"""A memory reading settles while live allocators work inside mapped spans (DEV-149(2)).

The boot gate's ARM64 console suite at ef485d47d ran 88 of 88 cases, but both
readings scored "the free count or the span arenas changed after the reading's
release after 5038 ms". The settle loop asked three releases in a row to stamp
every span arena alike, block bytes included. Kernel threads that keep running
through a suite (the console's render thread sleeps 20 ms between drawing passes and
rebuilds its panel model up to four times a second) allocate and free blocks
inside spans that are already mapped. That moves an arena's bytes and slack
between releases with no frame mapped or given back, so the stamps never
matched and the wait ended in an error.

A fixture kernel here has such an allocator: a block of 8360 bytes in arena 1's
mapped span, held at every other release. The production reader, settle loop
and verdict run against fixture proc files on a virtual clock. The readings
must settle, and the leaks the verdict exists for must still fail beside the
live allocator: 49 frames outside the spans, 49 pages of live blocks inside
another arena's mapped span, and 49 pages inside the live allocator's own arena
when its block is held at the before reading's closing release and not at the
after reading's (the review of dbb163603: counted 46 and passed). Two controls keep what the frame count can move in
the comparison: a span mapped at every other release with the free count held
still (512 frames outside the spans go back with it), and a free count one page
apart at every other release, still end the wait with an error.
"""
from pathlib import Path
import unittest

from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


class LiveSettle(unittest.TestCase):
    def test_readings_settle_beside_a_live_allocator(self):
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
/// arena's spans, 512 frames apiece. Each release is complete and stamps the
/// arenas' shape and the free count with its epoch, as the kernel's does;
/// kmem prints the stamp. Between releases a live allocator changes state:
/// the toggles below flip at every release, before it stamps.
mod fixture {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    static NOW: AtomicU64 = AtomicU64::new(0);
    static EPOCH: AtomicU64 = AtomicU64::new(0);
    pub static OTHER: AtomicU64 = AtomicU64::new(0);
    /// Arenas 0, 1, 2 and the shared one: (spans, used bytes), less the toggles.
    pub static ARENAS: Mutex<[(u64, u64); 4]> = Mutex::new([(0, 0); 4]);
    static STAMP: Mutex<[(u64, u64); 4]> = Mutex::new([(0, 0); 4]);
    static STAMP_FREE: AtomicU64 = AtomicU64::new(0);
    /// A live allocator's block in arena 1's mapped span, held at every
    /// other release: 8360 bytes, the size of a kmem read's buffer.
    pub static LIVE_BLOCK: AtomicBool = AtomicBool::new(false);
    pub const LIVE_BYTES: u64 = 8360;
    /// A second span in arena 2, mapped at every other release while 512
    /// frames outside the spans go back, so the free count holds still and
    /// only the arena's spans move.
    pub static SPAN_FLAP: AtomicBool = AtomicBool::new(false);
    /// One frame outside the spans, taken at every other release.
    pub static FRAME_FLAP: AtomicBool = AtomicBool::new(false);
    static PHASE: AtomicBool = AtomicBool::new(false);
    const TOTAL: u64 = 100_000;
    pub fn now() -> u64 { NOW.load(Ordering::Relaxed) }
    pub fn advance(ms: u64) { NOW.fetch_add(ms, Ordering::Relaxed); }
    pub fn set(arena: usize, spans: u64, used: u64) { ARENAS.lock().unwrap()[arena] = (spans, used); }
    pub fn reset() {
        OTHER.store(0, Ordering::Relaxed);
        *ARENAS.lock().unwrap() = [(1, 4096), (1, 3 * 4096), (1, 4096), (1, 8192)];
        for toggle in [&LIVE_BLOCK, &SPAN_FLAP, &FRAME_FLAP, &PHASE] {
            toggle.store(false, Ordering::Relaxed);
        }
    }
    /// The arenas and the frames outside them as they are now.
    fn live() -> ([(u64, u64); 4], u64) {
        let mut arenas = *ARENAS.lock().unwrap();
        let phase = PHASE.load(Ordering::Relaxed);
        let mut other = OTHER.load(Ordering::Relaxed);
        if phase && LIVE_BLOCK.load(Ordering::Relaxed) {
            arenas[1].1 += LIVE_BYTES;
        }
        if phase && SPAN_FLAP.load(Ordering::Relaxed) {
            arenas[2].0 += 1;
            arenas[2].1 += 6 << 10;
            other -= 512;
        }
        if phase && FRAME_FLAP.load(Ordering::Relaxed) {
            other += 1;
        }
        let spans: u64 = arenas.iter().map(|(spans, _)| spans).sum();
        (arenas, TOTAL - other - 512 * spans)
    }
    pub fn release_caches() -> Result<u64, String> {
        PHASE.fetch_xor(true, Ordering::Relaxed);
        EPOCH.fetch_add(1, Ordering::Relaxed);
        let (arenas, free) = live();
        *STAMP.lock().unwrap() = arenas;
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
                for (index, (spans, used)) in STAMP.lock().unwrap().iter().enumerate() {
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
    let scenarios: [(&str, fn()); 6] = [
        ("a live allocator alone", a_live_allocator_alone_settles_and_passes),
        ("49 frames beside it", a_leak_outside_the_spans_fails_beside_it),
        ("49 span pages beside it", a_leak_inside_another_mapped_span_fails_beside_it),
        ("49 span pages in its own arena", a_leak_inside_its_own_arena_fails_beside_it),
        ("a span mapped at every other release", a_flapping_span_still_ends_in_an_error),
        ("a frame taken at every other release", a_flapping_free_count_still_ends_in_an_error),
    ];
    for (name, scenario) in scenarios {
        println!("scenario: {name}");
        fixture::reset();
        scenario();
    }
}

/// A reading that held still, not one the wait's end let through.
fn reading() -> memory::Sample {
    let begun = fixture::now();
    let sample = memory::settled().expect("a live allocator inside a mapped span kept the reading from settling");
    assert!(fixture::now() - begun < memory::SETTLE_MS, "the reading took the whole wait");
    sample
}

fn a_live_allocator_alone_settles_and_passes() {
    fixture::LIVE_BLOCK.store(true, Ordering::Relaxed);
    let before = reading();
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(reclaimed, "a suite that left nothing behind failed beside a live allocator: {line}");
}

fn a_leak_outside_the_spans_fails_beside_it() {
    fixture::LIVE_BLOCK.store(true, Ordering::Relaxed);
    let before = reading();
    fixture::OTHER.fetch_add(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let after = reading();
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "a 49-frame leak passed beside a live allocator: {line}");
    assert!(memory::counted_shortfall(&before, &after) >= 49, "{line}");
}

fn a_leak_inside_another_mapped_span_fails_beside_it() {
    fixture::LIVE_BLOCK.store(true, Ordering::Relaxed);
    let before = reading();
    fixture::set(0, 1, PAGE + 49 * PAGE);
    let after = reading();
    assert_eq!(before.free, after.free, "the leak fills a mapped span without a frame mapped");
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "49 live pages in a mapped span passed beside a live allocator: {line}");
    assert!(memory::counted_shortfall(&before, &after) >= 49, "{line}");
}

/// The review of dbb163603: 49 pages of live blocks land in arena 1, the
/// live allocator's own arena. The allocator holds its block at the before
/// reading's closing release (releases 1 and 3 of 3) and not at the after
/// reading's (releases 4 and 6 of 6), so a verdict that compares those two
/// stamps counts 46 of the 49 pages and passes. A block present at some of a
/// reading's releases and absent at others is transient; the leak is not.
fn a_leak_inside_its_own_arena_fails_beside_it() {
    fixture::LIVE_BLOCK.store(true, Ordering::Relaxed);
    let before = reading();
    fixture::set(1, 1, 3 * PAGE + 49 * PAGE);
    let after = reading();
    assert_eq!(before.free, after.free, "the leak fills a mapped span without a frame mapped");
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(!reclaimed, "49 live pages in the live allocator's arena passed beside it: {line}");
    assert!(memory::counted_shortfall(&before, &after) >= 49, "{line}");
}

/// What the frame count moves stays compared: a span mapped at every other
/// release never holds still, and the wait ends in an error. The free count
/// holds still here, so only the spans' comparison can refuse it.
fn a_flapping_span_still_ends_in_an_error() {
    fixture::OTHER.store(1000, Ordering::Relaxed);
    fixture::SPAN_FLAP.store(true, Ordering::Relaxed);
    let begun = fixture::now();
    assert!(memory::settled().is_err(), "a reading settled while a span was mapped and given back");
    assert!(fixture::now() - begun <= memory::SETTLE_MS + 2 * memory::SETTLE_STEP_MS, "the wait did not end");
}

fn a_flapping_free_count_still_ends_in_an_error() {
    fixture::FRAME_FLAP.store(true, Ordering::Relaxed);
    let begun = fixture::now();
    assert!(memory::settled().is_err(), "a reading settled while the free count moved");
    assert!(fixture::now() - begun <= memory::SETTLE_MS + 2 * memory::SETTLE_STEP_MS, "the wait did not end");
}
'''.replace('@SOURCE@', source))


if __name__ == '__main__':
    unittest.main()
