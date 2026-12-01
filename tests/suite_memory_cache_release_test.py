"""A memory reading counts what a suite retained, not what a kernel cache keeps by design.

The console suite's getty and chvt cases read new binaries from the ext2 root.
The system block cache keeps their 512-byte sectors as slab objects, by design
and within its bound (RAM/32), so the free count fell 610-635 pages although
nothing leaked (DEV-139). Each reading must first have the kernel give back
its clean, unpinned block-cache entries, as it already releases the runner's
own allocation cache. Memory the cache cannot give back (pinned, dirty or
leaked) must still count, so a leak above the allowance still fails.

The production reader and settle loop run here with a virtual clock and
fixture proc files; no guest is involved.
"""
from pathlib import Path
import unittest

from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


class CacheRelease(unittest.TestCase):
    def test_reading_releases_clean_cache_and_still_counts_a_leak(self):
        source = (ROOT / 'libs/libbreenix/src/suite_memory.rs').read_text()
        source = source.replace('std::fs::read_to_string', 'crate::fixture::read_to_string')
        source = source.replace('crate::test_control::release_block_cache',
                                'crate::fixture::release_block_cache')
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
    pub static RELEASES: AtomicU64 = AtomicU64::new(0);
    pub fn now() -> u64 { NOW.load(Ordering::Relaxed) }
    pub fn advance(ms: u64) { NOW.fetch_add(ms, Ordering::Relaxed); }
    /// The kernel refuses the release, as a boot without test controls does.
    pub static REFUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    pub fn release_block_cache() -> Result<u64, String> {
        RELEASES.fetch_add(1, Ordering::Relaxed);
        if REFUSE.load(Ordering::Relaxed) {
            return Err(String::from("ENOSYS"));
        }
        Ok(CACHED.swap(0, Ordering::Relaxed))
    }
    pub fn read_to_string(path: &str) -> std::io::Result<String> {
        let used = CACHED.load(Ordering::Relaxed) + HELD.load(Ordering::Relaxed);
        match path {
            "/proc/meminfo" => Ok(format!("MemFree: {} kB\nKernelHeapFree: 1024 kB\n", (1000 - used) * 4)),
            "/proc/breenix/frames" => Ok(format!(
                "owner other {used}\nreceipts pending=0 parked=0\nreclaim outstanding=0\nboot settled=1\n")),
            _ => panic!("unexpected path {path}"),
        }
    }
}
mod memory {
@SOURCE@
}
use std::sync::atomic::Ordering;

#[test]
fn clean_cache_is_released_and_a_leak_still_fails() {
    // Referenced here so the fixture also builds against a runner that never
    // calls it, which is how this check fails on the old code.
    let _: fn() -> Result<u64, String> = fixture::release_block_cache;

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
    assert_eq!(memory::cache_release_failure(), None);

    // A refused release leaves the cache counted, which can only fail the
    // suite, and the failure detail names the refusal.
    fixture::HELD.store(0, Ordering::Relaxed);
    fixture::CACHED.store(600, Ordering::Relaxed);
    fixture::REFUSE.store(true, Ordering::Relaxed);
    let refused = memory::settled().unwrap();
    assert_eq!(refused.free, 400, "a refused release must leave the cache counted");
    assert!(!memory::verdict("fixture", Some(&before), Some(&refused)).1);
    assert_eq!(memory::cache_release_failure().as_deref(), Some("ENOSYS"));
}
'''.replace('@SOURCE@', source))


if __name__ == '__main__':
    unittest.main()
