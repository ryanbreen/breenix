//! Architecture-independent Copy-on-Write statistics
//!
//! This module provides tracking for CoW page fault handling across all
//! architectures. Both x86_64 and ARM64 use these counters.

use core::sync::atomic::{AtomicU64, Ordering};

/// Total CoW faults handled
pub static TOTAL_FAULTS: AtomicU64 = AtomicU64::new(0);
/// Faults handled via process manager (normal path)
pub static MANAGER_PATH: AtomicU64 = AtomicU64::new(0);
/// Faults handled via direct page table manipulation (lock-held path)
pub static DIRECT_PATH: AtomicU64 = AtomicU64::new(0);
/// Pages that were copied (frame was shared)
pub static PAGES_COPIED: AtomicU64 = AtomicU64::new(0);
/// Pages made writable without copy (sole owner optimization)
pub static SOLE_OWNER_OPT: AtomicU64 = AtomicU64::new(0);

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::PhysFrame;
#[cfg(target_arch = "x86_64")]
use x86_64::structures::paging::PhysFrame;

/// The frame a copy-on-write fault copies a shared page into, on both
/// architectures. `allocate_frame` records its caller as the frame's site, so
/// the frames census (`/proc/breenix/frames`) names each copy at this one line
/// whatever path took it, and a reader can tell the copies a process took
/// (each address space counts its own, `ProcessPageTable::cow_copies`) from the
/// other user pages.
pub(crate) fn allocate_copy() -> Option<PhysFrame> {
    crate::memory::frame_allocator::allocate_frame()
}

/// The profiling instrument's stopwatch over a copy-on-write fault's stages
/// (`profile::Lap`). Without the ARM64 `profile` feature it is an empty type
/// whose methods are inline and empty.
#[cfg(all(target_arch = "aarch64", feature = "profile"))]
pub(crate) use crate::profile::{note_cow_page, work_count, Lap};

#[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
pub(crate) struct Lap;

#[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
impl Lap {
    #[inline(always)]
    pub(crate) fn start() -> Self {
        Lap
    }
    #[inline(always)]
    pub(crate) fn lap(&mut self, _slot: usize) {}
    #[inline(always)]
    pub(crate) fn skip(&mut self) {}
}

#[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
#[inline(always)]
pub(crate) fn work_count(_slot: usize) {}

#[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
#[inline(always)]
pub(crate) fn note_cow_page(_root: u64, _page: u64) {}

/// The work counters' slots (`profile::WORK_*`), named here so callers on
/// both architectures compile without the feature.
pub(crate) mod work {
    /// The handler's own stages, laps only ARM64's handler takes.
    #[cfg(target_arch = "aarch64")]
    pub(crate) const COW_ENTER: usize = 0;
    pub(crate) const COW_LOOKUP: usize = 1;
    pub(crate) const COW_ALLOC: usize = 2;
    pub(crate) const COW_COPY: usize = 3;
    pub(crate) const COW_UNMAP: usize = 4;
    pub(crate) const COW_TLB: usize = 5;
    pub(crate) const COW_MAP: usize = 6;
    pub(crate) const COW_RELEASE: usize = 7;
    #[cfg(target_arch = "aarch64")]
    pub(crate) const COW_EXIT: usize = 8;
    pub(crate) const COW_SOLE: usize = 9;
    pub(crate) const FILE_WRITE_ABSENT: usize = 11;
    pub(crate) const FILE_AROUND_COW: usize = 12;
    pub(crate) const FILE_STORE_COPY: usize = 13;
}

#[cfg(all(target_arch = "aarch64", feature = "profile"))]
const _: () = {
    use crate::profile as p;
    assert!(work::COW_ENTER == p::WORK_COW_ENTER && work::COW_LOOKUP == p::WORK_COW_LOOKUP);
    assert!(work::COW_ALLOC == p::WORK_COW_ALLOC && work::COW_COPY == p::WORK_COW_COPY);
    assert!(work::COW_UNMAP == p::WORK_COW_UNMAP && work::COW_TLB == p::WORK_COW_TLB);
    assert!(work::COW_MAP == p::WORK_COW_MAP && work::COW_RELEASE == p::WORK_COW_RELEASE);
    assert!(work::COW_EXIT == p::WORK_COW_EXIT && work::COW_SOLE == p::WORK_COW_SOLE);
    assert!(work::FILE_WRITE_ABSENT == p::WORK_FILE_WRITE_ABSENT);
    assert!(work::FILE_AROUND_COW == p::WORK_FILE_AROUND_COW);
    assert!(work::FILE_STORE_COPY == p::WORK_FILE_STORE_COPY);
};

/// Get current CoW statistics
pub fn get_stats() -> CowStats {
    CowStats {
        total_faults: TOTAL_FAULTS.load(Ordering::Relaxed),
        manager_path: MANAGER_PATH.load(Ordering::Relaxed),
        direct_path: DIRECT_PATH.load(Ordering::Relaxed),
        pages_copied: PAGES_COPIED.load(Ordering::Relaxed),
        sole_owner_opt: SOLE_OWNER_OPT.load(Ordering::Relaxed),
    }
}

/// Reset all statistics (for testing)
#[allow(dead_code)]
pub fn reset_stats() {
    TOTAL_FAULTS.store(0, Ordering::Relaxed);
    MANAGER_PATH.store(0, Ordering::Relaxed);
    DIRECT_PATH.store(0, Ordering::Relaxed);
    PAGES_COPIED.store(0, Ordering::Relaxed);
    SOLE_OWNER_OPT.store(0, Ordering::Relaxed);
}

/// CoW statistics snapshot
#[derive(Debug, Clone, Copy)]
pub struct CowStats {
    pub total_faults: u64,
    pub manager_path: u64,
    pub direct_path: u64,
    pub pages_copied: u64,
    pub sole_owner_opt: u64,
}

#[allow(dead_code)]
impl CowStats {
    /// Print statistics to serial output
    pub fn print(&self) {
        crate::serial_println!(
            "[COW STATS] total={} manager={} direct={} copied={} sole_owner={}",
            self.total_faults,
            self.manager_path,
            self.direct_path,
            self.pages_copied,
            self.sole_owner_opt
        );
    }
}
