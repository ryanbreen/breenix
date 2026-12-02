"""A memory reading's releases each find the runner holding the same heap blocks.

The free count a reading release records is system-wide, so it includes the suite
runner's own resident pages. Before each release the runner gives back its allocation
cache (`__breenix_malloc_release_cached`), and the allocator then discards the pages
around its live slots (`alloc_cache::drain` and `discard_unused_pages` in
libs/libbreenix-libc/src/stdlib/alloc_cache.rs). So which pages stay resident follows
which slots the runner's live blocks occupy.

The settle loop carries the last sample (and, while it closes, the one before) across
each release. It built each new sample while the previous one was alive, so the blocks
it carried sat in different slots at consecutive releases. At 38f83bb17, after the
sample gained its per-class Vec (a 2048-byte-class block), processes' and breengel's
four readings saw the free count alternate by one page between releases and failed after
5 seconds: "the free count moved from 92537 to 92538" (churnslab/r4/boot1). gui-apps
settled in 205 and 507 ms.

The production settle loop runs here against a fixture kernel whose free count changes
at its second and third releases, so the loop runs several rounds before it settles, and
a second time with the free count changing at every release until the wait ends. A
tracking allocator records, at each release, the heap blocks `settled` allocated and
still holds. From the second release on, every release must find the same blocks. On the
loop before this check the blocks moved at every release.
"""
from pathlib import Path
import unittest

from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


class SettleHeap(unittest.TestCase):
    def test_each_release_finds_the_same_runner_blocks(self):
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

/// Records each live block allocated while `TRACK` is set, in a fixed table, so the
/// record itself allocates nothing.
mod tracking {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicBool, Ordering};
    pub static TRACK: AtomicBool = AtomicBool::new(false);
    static LOCK: AtomicBool = AtomicBool::new(false);
    const SLOTS: usize = 4096;
    static mut LIVE: [(usize, usize); SLOTS] = [(0, 0); SLOTS];
    fn locked<R>(work: impl FnOnce(&mut [(usize, usize); SLOTS]) -> R) -> R {
        while LOCK.swap(true, Ordering::Acquire) {}
        // SAFETY: LOCK serializes every access to LIVE.
        let result = work(unsafe { &mut *std::ptr::addr_of_mut!(LIVE) });
        LOCK.store(false, Ordering::Release);
        result
    }
    pub struct Tracking;
    unsafe impl GlobalAlloc for Tracking {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let block = unsafe { System.alloc(layout) };
            if !block.is_null() && TRACK.load(Ordering::Relaxed) {
                locked(|live| {
                    let slot = live.iter_mut().find(|(at, _)| *at == 0).expect("a free tracking slot");
                    *slot = (block as usize, layout.size());
                });
            }
            block
        }
        unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
            locked(|live| {
                if let Some(slot) = live.iter_mut().find(|(at, _)| *at == block as usize) {
                    *slot = (0, 0);
                }
            });
            unsafe { System.dealloc(block, layout) }
        }
    }
    /// The tracked blocks still live, sorted, copied into `into` (which the caller
    /// allocated while tracking was off).
    pub fn live_into(into: &mut Vec<(usize, usize)>) {
        into.clear();
        locked(|live| into.extend(live.iter().filter(|(at, _)| *at != 0).copied()));
        into.sort_unstable();
    }
    pub fn clear() {
        locked(|live| live.fill((0, 0)));
    }
}

#[global_allocator]
static ALLOCATOR: tracking::Tracking = tracking::Tracking;

/// A kernel with one span arena and two slab classes. Each release is complete; its
/// free count moves at the releases `MOVES` names (`u64::MAX`: at every release).
/// Each release records the blocks `settled` holds.
mod fixture {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NOW: AtomicU64 = AtomicU64::new(0);
    static EPOCH: AtomicU64 = AtomicU64::new(0);
    static FREE: AtomicU64 = AtomicU64::new(90_000);
    pub static MOVES: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    /// Per release: the blocks `settled` held at it.
    pub static HELD: Mutex<Vec<Vec<(usize, usize)>>> = Mutex::new(Vec::new());
    pub fn now() -> u64 { NOW.load(Ordering::Relaxed) }
    pub fn advance(ms: u64) { NOW.fetch_add(ms, Ordering::Relaxed); }
    pub fn reset(moves: Vec<u64>) {
        EPOCH.store(0, Ordering::Relaxed);
        *MOVES.lock().unwrap() = moves;
        HELD.lock().unwrap().clear();
    }
    pub fn release_caches() -> Result<u64, String> {
        let tracking = crate::tracking::TRACK.swap(false, Ordering::Relaxed);
        let mut held = Vec::with_capacity(4096);
        crate::tracking::live_into(&mut held);
        HELD.lock().unwrap().push(held);
        let epoch = EPOCH.fetch_add(1, Ordering::Relaxed) + 1;
        let moves = MOVES.lock().unwrap();
        if moves.contains(&u64::MAX) || moves.contains(&epoch) {
            FREE.fetch_add(1, Ordering::Relaxed);
        }
        drop(moves);
        crate::tracking::TRACK.store(tracking, Ordering::Relaxed);
        Ok(0)
    }
    pub fn read_to_string(path: &str) -> std::io::Result<String> {
        let epoch = EPOCH.load(Ordering::Relaxed);
        let free = FREE.load(Ordering::Relaxed);
        match path {
            "/proc/meminfo" => Ok(format!("MemFree: {} kB\nKernelHeapFree: 1024 kB\n", free * 4)),
            "/proc/breenix/frames" => Ok(format!(
                "owner user_pages 300\nowner other {}\nreceipts pending=0 parked=0\nreclaim outstanding=0\nboot settled=1\n",
                100_000 - free)),
            "/proc/breenix/kmem" => Ok(format!(
                "span_release last={epoch} complete={epoch} free_pages={free}\n\
                 span_slack_0 epoch={epoch} spans=1 used_bytes=4096 slack=511\n\
                 span_slack_1 epoch={epoch} spans=1 used_bytes=8192 slack=510\n\
                 slab_stamp_64 epoch={epoch} slabs=4 live=200 empty=0 slack=0\n\
                 slab_stamp_2048 epoch={epoch} slabs=10 live=12 empty=0 slack=4\n")),
            _ => panic!("unexpected path {path}"),
        }
    }
}
mod memory {
#![allow(dead_code)]
@SOURCE@
}
use std::sync::atomic::Ordering;

/// The scenarios share the fixture kernel and the tracking table, so they run in order
/// on one thread.
#[test]
fn releases() {
    let scenarios: [(&str, Vec<u64>, bool); 2] = [
        ("settles after the free count moves at releases 2 and 3", vec![2, 3], true),
        ("the free count moves at every release", vec![u64::MAX], false),
    ];
    for (name, moves, settles) in scenarios {
        println!("scenario: {name}");
        fixture::reset(moves);
        tracking::clear();
        tracking::TRACK.store(true, Ordering::Relaxed);
        let reading = memory::settled();
        tracking::TRACK.store(false, Ordering::Relaxed);
        assert_eq!(reading.is_ok(), settles, "{name}: {:?}", reading.as_ref().err());
        drop(reading);
        let held = fixture::HELD.lock().unwrap();
        assert!(held.len() >= 4, "{name}: only {} releases", held.len());
        for (index, blocks) in held.iter().enumerate().skip(2) {
            assert_eq!(blocks, &held[1],
                "{name}: release {} held blocks {:?}, release 2 held {:?}", index + 1, blocks, held[1]);
        }
        println!("{name}: {} releases, {} blocks held at each", held.len(), held[1].len());
    }
}
'''.replace('@SOURCE@', source))


if __name__ == '__main__':
    unittest.main()
