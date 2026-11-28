//! E1-8 check-first cases for contiguous runs (E1 plan 5.1 and 5.6): what the
//! frame allocator can hand a device once the boot frontier has passed.
#![allow(dead_code)]

#[path = "../../../kernel/src/memory/contiguous.rs"]
mod contiguous;

use std::sync::atomic::AtomicUsize;

const MIB: u64 = 1 << 20;
const PAGE: u64 = 4096;

/// A fixed-seed xorshift generator, so each run makes the same choices.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, (self.next() % (i as u64 + 1)) as usize);
        }
    }
}

/// The frame allocator a device's run comes from.
trait Frames {
    /// One frame, or `None` when none is left.
    fn one(&mut self) -> Option<u64>;
    /// Return one frame.
    fn free(&mut self, pfn: u64);
    /// `count` physically contiguous frames; the first pfn.
    fn run(&mut self, count: usize) -> Option<u64>;
}

/// The allocator as it is at f52fd83c: a sequential frontier over the usable
/// frames, a LIFO list of returned frames, and `contiguous::allocate`, which
/// takes a run only at the frontier.
struct Frontier {
    base: u64,
    frames: usize,
    frontier: AtomicUsize,
    free_list: Vec<u64>,
}

impl Frames for Frontier {
    fn one(&mut self) -> Option<u64> {
        if let Some(pfn) = self.free_list.pop() {
            return Some(pfn);
        }
        let n = self.frontier.load(std::sync::atomic::Ordering::SeqCst);
        (n < self.frames).then(|| {
            self.frontier.store(n + 1, std::sync::atomic::Ordering::SeqCst);
            self.base + n as u64
        })
    }

    fn free(&mut self, pfn: u64) {
        self.free_list.push(pfn);
    }

    fn run(&mut self, count: usize) -> Option<u64> {
        let mut out = vec![None; count];
        let (base, frames) = (self.base, self.frames);
        let mut released = Vec::new();
        let first = contiguous::allocate(
            count,
            &mut out,
            &self.frontier,
            |n| (n < frames).then(|| (base + n as u64) * PAGE),
            |frame| frame,
            |_, _| true,
            |_| true,
            |frame| released.push(frame / PAGE),
        );
        self.free_list.extend(released);
        first.map(|frame| frame / PAGE)
    }
}

/// The allocator under test, over `frames` usable frames from pfn `base`.
fn subject(base: u64, frames: usize) -> impl Frames {
    Frontier { base, frames, frontier: AtomicUsize::new(0), free_list: Vec::new() }
}

/// Plan 11 (E1-8), check first: once the frontier has reached the end of a
/// 64 MiB map, a 2 MiB run must still come back when 512 naturally aligned
/// frames are returned in a random order. The frontier allocator cannot:
/// its only source of runs is the frontier, which is at the end. The case
/// runs below the zone layer, with no watermark (the zone case is in
/// `buddy_zones.rs`).
#[test]
fn a_2mib_run_returns_after_the_frontier_passes_seed_e1080001() {
    let base = 1 << 18; // 1 GiB, as on the ARM64 rig
    let frames = (64 * MIB / PAGE) as usize;
    let mut allocator = subject(base, frames);
    let taken: Vec<u64> = (0..frames).map(|_| allocator.one().expect("the map has a frame")).collect();
    assert!(allocator.one().is_none(), "the whole map is allocated");

    let run_start = base + 7 * 512;
    let mut back: Vec<u64> = taken.iter().copied().filter(|&pfn| (run_start..run_start + 512).contains(&pfn)).collect();
    assert_eq!(back.len(), 512);
    Rng(0xe108_0001).shuffle(&mut back);
    for pfn in back {
        allocator.free(pfn);
    }

    assert_eq!(allocator.run(512), Some(run_start), "the 512 returned frames are one aligned 2 MiB run");
}
