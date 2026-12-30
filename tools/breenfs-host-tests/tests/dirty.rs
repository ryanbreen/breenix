//! Small writes keep the existing dirty-page index (#3040).
#![feature(allocator_api)]

extern crate alloc;

#[path = "../../../kernel/src/fs/breenfs/preempt.rs"]
pub mod preempt;

#[path = "../../../kernel/src/fs/errno.rs"]
pub mod errno;
pub mod fs {
    pub use crate::errno;
}
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
pub mod syscall {
    pub use crate::syscall_errno as errno;
}
#[path = "../../../kernel/src/fs/breenfs/dirty.rs"]
pub mod dirty;
#[path = "support/gen_frame.rs"]
pub mod memory;
#[path = "../../../kernel/src/fs/breenfs/ordered.rs"]
pub mod ordered;
pub mod format {
    pub use breenfs_host_tests::format::{filled_into, RunFill, BLOCK_SIZE};
}

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static COUNT: Cell<Option<usize>> = const { Cell::new(None) };
}
struct Heap;
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|count| {
            if let Some(n) = count.get() { count.set(Some(n + 1)); }
        });
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}
#[global_allocator]
static HEAP: Heap = Heap;

#[test]
fn a_small_append_does_not_rebuild_the_existing_dirty_index() {
    const PAGE: usize = format::BLOCK_SIZE;
    let mut pages = dirty::DirtyPages::default();
    pages.write(0, &vec![0x5a; 1024 * PAGE], |_, _| unreachable!()).unwrap();
    COUNT.with(|count| count.set(Some(0)));
    let result = pages.write((1024 * PAGE) as u64, &[0xa5; PAGE], |_, _| unreachable!());
    let allocations = COUNT.with(|count| count.replace(None).unwrap());
    result.unwrap();
    // One data page and a small number of index nodes fit this bound. Rebuilding
    // the 1024-page index allocates in proportion to its existing entries.
    assert!(allocations <= 16, "single-page append made {allocations} allocations");
    assert_eq!(pages.bytes(), (1025 * PAGE) as u64);
    for index in 0..1024 { assert_eq!(pages.get(index), Some(&[0x5a; PAGE][..])); }
    assert_eq!(pages.get(1024), Some(&[0xa5; PAGE][..]));
    assert_eq!(pages.reservation_runs((1025 * PAGE) as u64, PAGE), (1, 1026, 5));

    // Preparing a partial write can fail after one page was prepared. Neither
    // that page nor its successor may enter the dirty map on this error.
    let before = pages.bytes();
    let mut reads = 0;
    let failed = pages.write((1026 * PAGE + 1) as u64, &[0xcc; PAGE], |_, _| {
        reads += 1;
        if reads == 2 { Err(errno::Errno(syscall_errno::EIO)) } else { Ok(()) }
    });
    assert_eq!(failed, Err(errno::Errno(syscall_errno::EIO)));
    assert_eq!(pages.bytes(), before);
    assert_eq!(pages.get(1026), None);
    assert_eq!(pages.get(1027), None);
}

#[test]
fn contiguous_reservation_projection_does_not_walk_the_dirty_pages() {
    const PAGE: usize = format::BLOCK_SIZE;
    let mut pages = dirty::DirtyPages::default();
    pages.write(0, &vec![0x5a; 1024 * PAGE], |_, _| unreachable!()).unwrap();
    dirty::measurement::take_visits();
    assert_eq!(pages.reservation_runs((1024 * PAGE) as u64, PAGE), (1, 1025, 5));
    let visits = dirty::measurement::take_visits();
    assert!(visits <= 2, "sequential projection visited {visits} page indexes");

    // Compare projections with the page/run partition that write_runs uses,
    // including holes, overlaps, adjacent ranges and the 256-page boundary.
    for existing in [vec![], vec![(17, 300)], vec![(0, 4), (9, 260)]] {
        let mut pages = dirty::DirtyPages::default();
        for &(start, count) in &existing {
            pages.write(start * PAGE as u64, &vec![0x63; count * PAGE], |_, _| unreachable!()).unwrap();
        }
        for (offset, length) in [(0, 0), (0, 1), (16 * PAGE, PAGE), (17 * PAGE + 1, 3 * PAGE),
            (256 * PAGE, 257 * PAGE), (317 * PAGE, PAGE), (500 * PAGE + 1, PAGE)]
        {
            let mut indexes: std::collections::BTreeSet<_> = pages.indexes().collect();
            let old = indexes.len() as u64;
            if length != 0 {
                indexes.extend(offset as u64 / PAGE as u64..((offset + length) as u64).div_ceil(PAGE as u64));
            }
            let total = indexes.len() as u64;
            let mut previous = None;
            let mut in_run = 0;
            let mut runs = 0;
            for index in indexes {
                if previous != Some(index) || in_run == 256 { runs += 1; in_run = 0; }
                in_run += 1;
                previous = Some(index + 1);
            }
            assert_eq!(pages.reservation_runs(offset as u64, length), (total - old, total, runs),
                "existing={existing:?} offset={offset} length={length}");
        }
    }
}

// Defect caught: each write at a random place of a file with 51,200 dirty
// pages walked all of them, so that 200 MB written again took four minutes.
#[test]
fn a_projection_beside_scattered_pages_visits_only_its_neighbors() {
    const PAGE: usize = format::BLOCK_SIZE;
    let model = |indexes: &std::collections::BTreeSet<u64>| {
        let (mut runs, mut in_run, mut previous) = (0, 0, None);
        for &index in indexes {
            if previous != Some(index) || in_run == 256 { runs += 1; in_run = 0; }
            in_run += 1;
            previous = Some(index + 1);
        }
        runs
    };
    let mut pages = dirty::DirtyPages::default();
    let mut indexes = std::collections::BTreeSet::new();
    let mut seed = 1u64;
    let mut next = |below: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % below
    };
    for step in 0..4000 {
        let (first, count) = (next(3000), if step % 16 == 0 { 1 + next(300) } else { 1 });
        let total: std::collections::BTreeSet<u64> = indexes.iter().copied().chain(first..first + count).collect();
        dirty::measurement::take_visits();
        let projected = pages.reservation_runs(first * PAGE as u64, count as usize * PAGE);
        let visits = dirty::measurement::take_visits();
        assert!(visits <= 4 + count, "{visits} visits for {count} pages");
        assert_eq!(projected, ((total.len() - indexes.len()) as u64, total.len() as u64, model(&total)), "step {step}");
        pages.write(first * PAGE as u64, &vec![1; count as usize * PAGE], |_, _| unreachable!()).unwrap();
        indexes = total;
        if step % 500 == 499 {
            let kept = next(3000);
            pages.truncate(kept * PAGE as u64);
            indexes.retain(|&index| index < kept);
        }
        assert_eq!(pages.reservation_runs(0, 0), (0, indexes.len() as u64, model(&indexes)), "after step {step}");
    }
}

// Defect caught: a staging fill that leaves bytes unwritten exposing
// whatever the run's memory held (#3639's review Minor).
#[test]
fn a_run_fill_cannot_expose_bytes_nobody_wrote() {
    let mut memory = [core::mem::MaybeUninit::new(0xaau8); 12];
    let elsewhere: &'static mut [u8] = Box::leak(Box::new([7u8; 4]));
    let mut run = format::RunFill::new(&mut memory);
    assert_eq!(run.put_with(4, |chunk| {
        for byte in chunk.iter_mut() { byte.write(1); }
        // SAFETY: the loop above initialized the chunk.
        unsafe { &mut *(chunk as *mut [core::mem::MaybeUninit<u8>] as *mut [u8]) }
    }), 4);
    // Other memory handed back is not taken as the next bytes.
    assert_eq!(run.put_with(4, |_| elsewhere), 0);
    assert_eq!(run.finish(), &[1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0]);

    // The drain's fill, cut at EOF, stages each page's bytes.
    let mut pages = dirty::DirtyPages::default();
    pages.write(0, &[0x5a; 2 * format::BLOCK_SIZE], |_, _| unreachable!()).unwrap();
    let size = (format::BLOCK_SIZE + 100) as u64;
    let mut staged = Vec::new();
    pages.stage_runs_shared(size, |offset, length, fill| {
        assert_eq!((offset, length), (0, size as usize));
        format::filled_into(&mut staged, length, fill).unwrap();
        Ok(())
    }).unwrap();
    assert_eq!(staged, vec![0x5a; size as usize]);
}
