"""A memory reading counts what a suite retained, not what a kernel cache keeps by design.

The console suite's getty and chvt cases read new binaries from the ext2 root.
The system block cache keeps their 512-byte sectors as slab objects, by design
and within its bound (RAM/32), so the free count fell 610-635 pages although
nothing leaked (DEV-139). Each reading must first have the kernel give back
its clean, unpinned block-cache entries, as it already releases the runner's
own allocation cache. Memory the cache cannot give back (pinned, dirty or
leaked) must still count, so a leak above the allowance still fails.

A reading counts only after a complete release. If the before reading kept
pages a later release frees (a busy slab lock, an entry in use or dirty), the
after reading's release frees them and they offset a leak: 20 surviving pages
let a 49-page leak read 29 short and pass the 48-page allowance. So an
incomplete or refused release, on either side, is no reading.

The production reader and settle loop run here with a virtual clock and
fixture proc files; no guest is involved.
"""
from pathlib import Path
import unittest

from suite_collection_test import run_rust
from suite_memory_span_slack_test import ARENAS, score, serial

ROOT = Path(__file__).resolve().parents[1]


def cache_records(verdict, shortfall, before, after):
    records = serial(ARENAS, ARENAS, verdict, other=(10, 10 + shortfall))
    for when, (tables, table_owner, daemon, ahead, stack_owner) in (
        ('before', before), ('after', after),
    ):
        label = f'SUITE fixture MEMORY {when}'
        line = next(line for line in records.splitlines() if line.startswith(label))
        owners = f'page_tables={table_owner} kernel_stacks={stack_owner}'
        detail = (f'SUITE_MEMORY_DETAIL fixture {when} cache kva_tables={tables} '
                  f'pagedaemon={daemon} readahead={ahead}')
        records = records.replace(line, f'{line} {owners}\n{detail}', 1)
    return records


class CacheRelease(unittest.TestCase):
    def test_retained_kva_tables_and_cache_workers_leave_other_pages_charged(self):
        for uncredited, verdict in ((35, 'PASS'), (49, 'FAIL')):
            with self.subTest(uncredited=uncredited):
                records = cache_records(verdict, 22 + 32 + uncredited,
                                        (16, 27, 0, 0, 480), (38, 49, 32, 0, 512))
                ok, reason = score(records)
                self.assertEqual(ok, verdict == 'PASS', reason)
                if not ok:
                    self.assertIn('49 counted', reason)

    def test_scorer_limits_credit_to_owner_growth_in_whole_stacks(self):
        before = (16, 27, 0, 0, 480)
        for after, credit in (
            ((49, 49, 0, 0, 480), 22),
            ((16, 27, 32, 0, 511), 0),
            ((16, 27, 32, 32, 520), 32),
        ):
            with self.subTest(after=after):
                ok, reason = score(cache_records('FAIL', credit + 49, before, after))
                self.assertFalse(ok, reason)
                self.assertIn('49 counted', reason)

    def test_scorer_rejects_a_daemon_stamp_larger_than_one_stack(self):
        ok, reason = score(cache_records('PASS', 64, (16, 27, 0, 0, 480), (16, 27, 64, 0, 544)))
        self.assertFalse(ok, reason)
        self.assertIn('pagedaemon', reason)
        self.assertIn('one kernel stack', reason)

    def test_reading_releases_clean_cache_and_still_counts_a_leak(self):
        source = (ROOT / 'libs/libbreenix/src/suite_memory.rs').read_text()
        source = source.replace('std::fs::read_to_string', 'crate::fixture::read_to_string')
        source = source.replace('crate::test_control::release_caches',
                                'crate::fixture::release_caches')
        run_rust(self, r'''
mod time {
    pub struct Stamp(u64);
    impl Stamp { pub fn as_nanos(&self) -> u128 { self.0 as u128 * 1_000_000 } }
    pub fn now_monotonic() -> Result<Stamp, ()> { Ok(Stamp(crate::fixture::now())) }
    pub fn sleep_ms(ms: u64) -> Result<(), ()> { crate::fixture::advance(ms); Ok(()) }
}
mod fixture {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NOW: AtomicU64 = AtomicU64::new(0);
    /// Pages the block cache holds in clean, unpinned entries: given back on release.
    pub static CACHED: AtomicU64 = AtomicU64::new(0);
    /// Pages held where no release reaches them: a leak, or pinned entries.
    pub static HELD: AtomicU64 = AtomicU64::new(0);
    pub static CACHE_SETUP: AtomicU64 = AtomicU64::new(0);
    pub static RELEASES: AtomicU64 = AtomicU64::new(0);
    pub fn now() -> u64 { NOW.load(Ordering::Relaxed) }
    pub fn advance(ms: u64) { NOW.fetch_add(ms, Ordering::Relaxed); }
    /// Pages a release could not reach while a lock was busy or an entry in
    /// use: the first complete release gives them back.
    pub static STUCK: AtomicU64 = AtomicU64::new(0);
    /// Releases still to report incomplete (EAGAIN), as the kernel does when
    /// it skipped something a later release could free.
    pub static BUSY: AtomicU64 = AtomicU64::new(0);
    /// The kernel refuses the release, as a boot without test controls does.
    pub static REFUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    pub fn release_caches() -> Result<u64, String> {
        RELEASES.fetch_add(1, Ordering::Relaxed);
        if REFUSE.load(Ordering::Relaxed) {
            return Err(String::from("ENOSYS"));
        }
        let released = CACHED.swap(0, Ordering::Relaxed);
        if BUSY.load(Ordering::Relaxed) > 0 {
            BUSY.fetch_sub(1, Ordering::Relaxed);
            return Err(String::from("EAGAIN"));
        }
        Ok(released + STUCK.swap(0, Ordering::Relaxed))
    }
    /// A fresh kernel for the next scenario; the clock runs on.
    pub fn reset() {
        for count in [&CACHED, &HELD, &STUCK, &BUSY, &CACHE_SETUP] {
            count.store(0, Ordering::Relaxed);
        }
        REFUSE.store(false, Ordering::Relaxed);
    }
    pub fn read_to_string(path: &str) -> std::io::Result<String> {
        let (tables, table_growth, daemon, ahead, stack_growth) = match CACHE_SETUP.load(Ordering::Relaxed) {
            0 => (16, 0, 0, 0, 0),
            1 => (38, 22, 32, 0, 32),
            2 => (49, 22, 0, 0, 0),
            3 => (16, 0, 32, 0, 31),
            4 => (16, 0, 32, 32, 40),
            5 => (16, 0, 64, 0, 64),
            _ => unreachable!(),
        };
        let infrastructure = table_growth + stack_growth;
        let held = CACHED.load(Ordering::Relaxed) + HELD.load(Ordering::Relaxed) + STUCK.load(Ordering::Relaxed);
        let used = held + infrastructure;
        match path {
            "/proc/meminfo" => Ok(format!("MemFree: {} kB\nKernelHeapFree: 1024 kB\n", (1000 - used) * 4)),
            "/proc/breenix/frames" => Ok(format!(
                "owner other {}\nowner page_tables {}\nowner kernel_stacks {}\nreceipts pending=0 parked=0\nreclaim outstanding=0\nboot settled=1\n",
                held, 27 + table_growth, 480 + stack_growth)),
            // A kernel with no span blocks: one arena, no spans, as a complete release left it,
            // and the free count it recorded (nothing changes between a release and its read).
            "/proc/breenix/kmem" => Ok(format!(
                "span_release last=1 complete=1 free_pages={} kva_tables={tables} pagedaemon={daemon} readahead={ahead}\nspan_slack_shared epoch=1 spans=0 used_bytes=0 slack=0\n",
                1000 - used)),
            _ => panic!("unexpected path {path}"),
        }
    }
}
mod memory {
// The runner's other helpers (the failure detail's) have no caller here.
#![allow(dead_code)]
@SOURCE@
}
use std::sync::atomic::Ordering;

/// The scenarios share the fixture kernel, so they run in order on one thread.
#[test]
fn readings() {
    let scenarios: [(&str, fn()); 7] = [
        ("second reading", only_a_short_reading_is_taken_again),
        ("clean cache", clean_cache_is_released_and_a_leak_still_fails),
        ("incomplete baseline", an_incomplete_baseline_release_cannot_hide_a_leak),
        ("transient busy", a_reading_waits_for_a_complete_release),
        ("refused", a_refused_release_is_no_reading_on_either_side),
        ("bounded residency", cache_infrastructure_growth_leaves_other_pages_charged),
        ("owner growth", cache_credit_cannot_exceed_owner_growth),
    ];
    for (name, scenario) in scenarios {
        println!("scenario: {name}");
        fixture::reset();
        scenario();
    }
}

/// Memory that the suite's closing connections hold comes back while the runner
/// waits. A reading that failed meanwhile stays the suite's failure.
fn only_a_short_reading_is_taken_again() {
    let before = memory::settled().unwrap();
    let passes = |after: Result<memory::Sample, String>| memory::verdict("fixture", Some(&before), after.as_ref().ok()).1;
    let closing = memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1;
    let come_back = || { fixture::HELD.store(0, Ordering::Relaxed); fixture::BUSY.store(0, Ordering::Relaxed); true };

    fixture::HELD.store(closing, Ordering::Relaxed);
    assert!(passes(memory::settled_after(Some(&before), come_back)));
    assert!(passes(memory::settled_after(Some(&before), || panic!("nothing to wait for"))));
    fixture::HELD.store(closing, Ordering::Relaxed);
    assert!(!passes(memory::settled_after(Some(&before), || false)));

    // The release does not complete until the connections are gone.
    fixture::BUSY.store(u64::MAX, Ordering::Relaxed);
    let after = memory::settled_after(Some(&before), come_back);
    assert!(after.as_ref().err().is_some_and(|error| error.contains("EAGAIN")));
    assert!(!passes(after));
}

fn cache_credit_cannot_exceed_owner_growth() {
    let before = memory::settled().unwrap();
    for (setup, credit, other) in [(2, 22, 49), (3, 0, 18), (4, 32, 41)] {
        fixture::CACHE_SETUP.store(setup, Ordering::Relaxed);
        fixture::HELD.store(other, Ordering::Relaxed);
        let after = memory::settled().unwrap();
        let detail = memory::verdict_detail("fixture", &before, &after);
        assert!(detail.contains(&format!("cache_credit={credit} ")), "{detail}");
        assert_eq!(memory::counted_shortfall(&before, &after), 49, "{detail}");
        assert!(!memory::verdict("fixture", Some(&before), Some(&after)).1);
    }

    fixture::CACHE_SETUP.store(5, Ordering::Relaxed);
    fixture::HELD.store(0, Ordering::Relaxed);
    let after = memory::settled().unwrap();
    let detail = memory::verdict_detail("fixture", &before, &after);
    assert!(detail.contains("pagedaemon") && detail.contains("one kernel stack"), "{detail}");
    assert!(!memory::verdict("fixture", Some(&before), Some(&after)).1);
}

fn cache_infrastructure_growth_leaves_other_pages_charged() {
    let before = memory::settled().unwrap();
    fixture::CACHE_SETUP.store(1, Ordering::Relaxed);
    for (uncredited, expected) in [(35, true), (49, false)] {
        fixture::HELD.store(uncredited, Ordering::Relaxed);
        let after = memory::settled().unwrap();
        assert_eq!(before.free - after.free, 54 + uncredited);
        assert_eq!(memory::counted_shortfall(&before, &after), uncredited as i64);
        assert_eq!(memory::verdict("fixture", Some(&before), Some(&after)).1, expected);
    }
}

fn clean_cache_is_released_and_a_leak_still_fails() {
    // Referenced here so the fixture also builds against a runner that never
    // calls it, which is how this check fails on the old code.
    let _: fn() -> Result<u64, String> = fixture::release_caches;

    // Boot left 20 pages of clean sectors in the cache.
    fixture::CACHED.store(20, Ordering::Relaxed);
    let before = memory::settled().unwrap();
    assert!(fixture::RELEASES.load(Ordering::Relaxed) >= 1, "the reading did not ask the kernel to release its cache");
    assert_eq!(before.free, 1000, "the reading counted 20 pages of clean block cache");

    // The cases read new binaries: 600 pages of clean sectors, retained by design.
    fixture::CACHED.store(600, Ordering::Relaxed);
    let after = memory::settled().unwrap();
    println!("{}", after.record("fixture", "after"));
    assert_eq!(after.free, 1000, "the reading counted 600 pages of clean block cache");
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&after));
    assert!(reclaimed, "{line}");

    // The same cache growth beside a 49-page leak, one page above the allowance:
    // the release must not hide it.
    fixture::CACHED.store(600, Ordering::Relaxed);
    fixture::HELD.store(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let leaked = memory::settled().unwrap();
    assert_eq!(leaked.free, 1000 - memory::MEMORY_RECLAIM_ALLOWANCE_PAGES - 1);
    let (line, reclaimed) = memory::verdict("fixture", Some(&before), Some(&leaked));
    assert!(!reclaimed, "a leak one page above the allowance passed: {line}");
}

/// The review of #3421: 20 pages the before reading's release could not
/// reach, released before the after reading, must not offset a 49-page leak.
fn an_incomplete_baseline_release_cannot_hide_a_leak() {
    // Every release in the before reading's settle skips a busy lock.
    fixture::STUCK.store(20, Ordering::Relaxed);
    fixture::BUSY.store(u64::MAX, Ordering::Relaxed);
    let before = memory::settled();
    // The suite leaks 49 pages; the after reading's release is complete and
    // gives the 20 pages back.
    fixture::BUSY.store(0, Ordering::Relaxed);
    fixture::HELD.store(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let after = memory::settled().unwrap();
    let (line, reclaimed) = memory::verdict("fixture", before.as_ref().ok(), Some(&after));
    assert!(!reclaimed, "an incomplete baseline release hid a 49-page leak: {line}");
    let error = before.err().expect("a reading after an incomplete release was taken as the baseline");
    assert!(error.contains("EAGAIN"), "the error does not name the incomplete release: {error}");
}

/// A release that is busy for a few steps and then completes gives a reading
/// that counts the pages it first could not reach as given back.
fn a_reading_waits_for_a_complete_release() {
    fixture::STUCK.store(20, Ordering::Relaxed);
    fixture::BUSY.store(3, Ordering::Relaxed);
    let before = memory::settled().unwrap();
    assert_eq!(before.free, 1000, "the reading did not wait for a complete release");
    fixture::HELD.store(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let after = memory::settled().unwrap();
    assert!(!memory::verdict("fixture", Some(&before), Some(&after)).1);
}

/// A refused release is no reading on either side, so the refusal is named
/// and the suite fails, whichever side it falls on.
fn a_refused_release_is_no_reading_on_either_side() {
    fixture::CACHED.store(20, Ordering::Relaxed);
    fixture::REFUSE.store(true, Ordering::Relaxed);
    let before = memory::settled();
    fixture::REFUSE.store(false, Ordering::Relaxed);
    fixture::HELD.store(memory::MEMORY_RECLAIM_ALLOWANCE_PAGES + 1, Ordering::Relaxed);
    let after = memory::settled().unwrap();
    let (line, reclaimed) = memory::verdict("fixture", before.as_ref().ok(), Some(&after));
    assert!(!reclaimed, "a refused baseline release hid a 49-page leak: {line}");
    assert!(before.err().expect("a refused release was taken as the baseline").contains("ENOSYS"));

    fixture::HELD.store(0, Ordering::Relaxed);
    let before = memory::settled().unwrap();
    fixture::CACHED.store(600, Ordering::Relaxed);
    fixture::REFUSE.store(true, Ordering::Relaxed);
    let after = memory::settled();
    assert!(!memory::verdict("fixture", Some(&before), after.as_ref().ok()).1);
    assert!(after.err().expect("a refused release was taken as a reading").contains("ENOSYS"));
}
'''.replace('@SOURCE@', source))


if __name__ == '__main__':
    unittest.main()
