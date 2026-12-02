//! A simulated machine for the buddy, zone and page-cache tests: RAM ranges
//! backed by host memory, the kernel's frame metadata built over them, two
//! zones behind counted locks, and per-CPU caches whose locks a test can
//! hold. Everything runs on one thread in a fixed order.
use std::alloc::{alloc_zeroed, Layout};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

use arm64_boot_contract::phys_memory::PhysRange;

use crate::boot_ranges::{self, RangeSet, RangeStorage};
use crate::buddy::Mobility;
use crate::frame_meta::{self, FrameMetaMap, ST_ALLOCATED, ST_FREE, ST_NEVER, BUDDY_HEAD, PCP_CACHED};
use crate::page_cache_cpu::{CacheSlots, PageCache};
use crate::zone::{Zone, ZoneLocks, DMA32, NORMAL, ZONES};

pub const PAGE: u64 = 4096;

/// Simulated physical memory, backed up front. Large ranges are mapped
/// lazily by the host, and only the pages the test touches are written.
pub struct Memory {
    ranges: Vec<(u64, u64, *mut u8)>,
}

impl Memory {
    pub fn new(ranges: &[(u64, u64)]) -> Self {
        let ranges = ranges
            .iter()
            .map(|&(start, end)| {
                let layout = Layout::from_size_align((end - start) as usize, PAGE as usize).unwrap();
                let base = unsafe { alloc_zeroed(layout) };
                assert!(!base.is_null(), "host memory for the simulated RAM");
                (start, end, base)
            })
            .collect();
        Self { ranges }
    }
}

unsafe impl RangeStorage for Memory {
    fn storage_page(&self, phys: u64) -> Option<NonNull<u8>> {
        let &(start, _, base) = self.ranges.iter().find(|&&(start, end, _)| (start..end).contains(&phys))?;
        NonNull::new(unsafe { base.add((phys - start) as usize) })
    }
}

/// Zones behind locks that count their holds and can be marked busy.
pub struct Zones {
    zones: [RefCell<Zone>; ZONES],
    exists: [Cell<bool>; ZONES],
    busy: [Cell<bool>; ZONES],
    pub holds: Cell<usize>,
}

impl Zones {
    pub fn zone(&self, id: usize) -> std::cell::RefMut<'_, Zone> {
        self.zones[id].borrow_mut()
    }

    pub fn set_exists(&self, id: usize, exists: bool) {
        self.exists[id].set(exists);
    }
}

impl ZoneLocks for Zones {
    fn exists(&self, id: usize) -> bool {
        self.exists[id].get()
    }

    fn with<R>(&self, id: usize, wait: bool, f: impl FnOnce(&mut Zone) -> R) -> Option<R> {
        assert!(!(self.busy[id].get() && wait), "a wait on a held zone lock would deadlock this fixed schedule");
        if self.busy[id].get() {
            return None;
        }
        self.holds.set(self.holds.get() + 1);
        Some(f(&mut self.zones[id].borrow_mut()))
    }
}

/// Per-CPU caches: a slot is published or not, and a test can hold a
/// CPU's lock to model that CPU in its fast path. `holds` counts the times
/// any CPU's list was run under its lock.
pub struct Caches {
    caches: Vec<RefCell<PageCache>>,
    published: Vec<Cell<bool>>,
    held: Vec<Cell<bool>>,
    pub holds: Cell<usize>,
}

impl Caches {
    pub fn new(cpus: usize, batch: [u32; ZONES]) -> Self {
        Self {
            caches: (0..cpus).map(|_| RefCell::new(PageCache::new(batch))).collect(),
            published: (0..cpus).map(|_| Cell::new(true)).collect(),
            held: (0..cpus).map(|_| Cell::new(false)).collect(),
            holds: Cell::new(0),
        }
    }

    pub fn cache(&self, cpu: usize) -> std::cell::Ref<'_, PageCache> {
        self.caches[cpu].borrow()
    }

    pub fn publish(&self, cpu: usize, published: bool) {
        self.published[cpu].set(published);
    }

    pub fn hold(&self, cpu: usize, held: bool) {
        self.held[cpu].set(held);
    }

    pub fn cached(&self) -> u64 {
        self.caches.iter().map(|cache| (0..ZONES).map(|zone| cache.borrow().zone_frames(zone)).sum::<u64>()).sum()
    }
}

impl CacheSlots for Caches {
    fn count(&self) -> usize {
        self.caches.len()
    }

    fn with<R>(&self, cpu: usize, wait: bool, f: impl FnOnce(&mut PageCache) -> R) -> Option<R> {
        if !self.published[cpu].get() {
            return None;
        }
        if self.held[cpu].get() {
            assert!(!wait, "a wait on a held per-CPU lock would deadlock this fixed schedule");
            return None;
        }
        self.holds.set(self.holds.get() + 1);
        Some(f(&mut self.caches[cpu].borrow_mut()))
    }
}

/// One simulated machine.
pub struct World {
    _memory: Memory,
    pub set: RangeSet,
    pub map: FrameMetaMap,
    pub zones: Zones,
    /// Frames a test leaked on purpose (a refused block return).
    pub leaked: Cell<u64>,
}

impl World {
    /// RAM `ranges`, with the frame metadata carved from them. No frame is
    /// seeded yet.
    pub fn new(ranges: &[(u64, u64)]) -> Self {
        let memory = Memory::new(ranges);
        let usable: Vec<_> = ranges.iter().map(|&(start, end)| PhysRange::new(start, end)).collect();
        let mut set = boot_ranges::from_x86(&memory, usable.into_iter()).unwrap();
        let map = frame_meta::build(&mut set, &memory).unwrap();
        let zones = Zones {
            zones: [RefCell::new(Zone::new(DMA32)), RefCell::new(Zone::new(NORMAL))],
            exists: [Cell::new(false), Cell::new(false)],
            busy: [Cell::new(false), Cell::new(false)],
            holds: Cell::new(0),
        };
        Self { _memory: memory, set, map, zones, leaked: Cell::new(0) }
    }

    /// Seed `[start, end)` (pfns) into `zone`, tagged `class`.
    pub fn seed(&self, zone: usize, start: u64, end: u64, class: Mobility) {
        self.zones.zone(zone).buddy.seed(&self.map, start, end, class);
        self.zones.set_exists(zone, true);
    }

    /// Seed each range left in the set into `zone`.
    pub fn seed_all(&self, zone: usize, class: Mobility) {
        let runs: Vec<_> = self.set.iter().map(|r| (r.start / PAGE, r.end / PAGE)).collect();
        for (start, end) in runs {
            self.seed(zone, start, end, class);
        }
    }

    /// Fix both zones' watermarks, with `DMA32`'s reserve from the formula
    /// over `normal_frames` (which a test may give for a `NORMAL` zone it
    /// does not simulate frame by frame).
    pub fn seal(&self, normal_frames: u64) {
        let dma = self.zones.zone(DMA32).buddy.present_frames();
        self.zones.zone(DMA32).seal(crate::zone::fallback_reserve(normal_frames, dma));
        self.zones.zone(NORMAL).seal(0);
    }

    /// Claim a frame the allocator handed out, as the kernel's glue does.
    pub fn claim(&self, pfn: u64) -> u32 {
        self.map.claim(pfn, 1, 0).expect("a free frame claims")
    }

    /// Return a claimed order-0 frame by its lease, then to the caches or
    /// the zone, as `return_lease` does.
    pub fn give(&self, caches: &Caches, cpu: Option<usize>, pfn: u64) {
        let generation = self.map.current_generation(pfn);
        assert_eq!(self.map.retire(pfn, generation), frame_meta::ReturnOutcome::Returned);
        crate::page_cache_cpu::free(&self.map, &self.zones, caches, cpu, pfn, true);
    }

    /// Check each invariant of plan 11 (E1-8) and return the free, cached
    /// and allocated frame counts:
    /// - each free block is naturally aligned, in one zone, and on exactly
    ///   one list;
    /// - no two blocks overlap;
    /// - free + cached + allocated = total;
    /// - no free head's buddy is a free head of the same order.
    pub fn check(&self, caches: &Caches) -> (u64, u64, u64) {
        let mut blocks: Vec<(u64, u64)> = Vec::new();
        let (mut free, mut present) = (0u64, 0u64);
        for zone in 0..ZONES {
            let z = self.zones.zone(zone);
            present += z.buddy.present_frames();
            let mut listed = 0;
            z.buddy.for_each_free(&self.map, |pfn, order, class| {
                let size = 1u64 << order;
                assert_eq!(pfn % size, 0, "free block {pfn:#x} of order {order} is not aligned");
                let meta = self.map.entry(pfn).unwrap();
                assert_eq!(meta.flags() & (BUDDY_HEAD | PCP_CACHED), BUDDY_HEAD, "free head {pfn:#x} flags");
                assert_eq!(meta.class(), class as u8, "free head {pfn:#x} is on another class's list");
                assert_eq!(meta.order(), order);
                for frame in pfn..pfn + size {
                    let entry = self.map.entry(frame).unwrap_or_else(|| panic!("free block covers untracked {frame:#x}"));
                    assert_eq!(entry.zone() as usize, zone, "free block {pfn:#x} spans zones");
                    assert!(matches!(entry.state(), ST_FREE | ST_NEVER), "free block holds a live frame {frame:#x}");
                    assert_eq!(entry.flags() & PCP_CACHED, 0, "free block {pfn:#x} holds a cached frame {frame:#x}");
                }
                blocks.push((pfn, pfn + size));
                let buddy = pfn ^ size;
                if order < crate::buddy::MAX_ORDER {
                    if let Some(other) = self.map.entry(buddy) {
                        let free_head = other.flags() & (BUDDY_HEAD | PCP_CACHED) == BUDDY_HEAD
                            && other.order() == order
                            && other.zone() as usize == zone;
                        assert!(!free_head, "free head {pfn:#x} and its buddy {buddy:#x} were not merged");
                    }
                }
                listed += size;
            });
            assert_eq!(listed, z.buddy.free_frames(), "zone {zone}'s free count");
            free += listed;
        }
        blocks.sort_unstable();
        for pair in blocks.windows(2) {
            assert!(pair[0].1 <= pair[1].0, "free blocks {:#x?} and {:#x?} overlap", pair[0], pair[1]);
        }
        let cached = caches.cached();
        let mut allocated = 0;
        let mut flagged_cached = 0;
        self.map.for_each(|_, meta| {
            if meta.flags() & PCP_CACHED != 0 {
                flagged_cached += 1;
                assert!(matches!(meta.state(), ST_FREE | ST_NEVER), "a cached frame is live");
            }
            if meta.state() == ST_ALLOCATED {
                allocated += 1;
            }
        });
        assert_eq!(flagged_cached, cached, "each cached frame is on one cache list");
        assert_eq!(free + cached + allocated + self.leaked.get(), present, "free + cached + allocated (+ leaked) = total");
        (free, cached, allocated)
    }
}

/// A fixed-seed xorshift generator, so each run makes the same choices.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.below(i as u64 + 1) as usize);
        }
    }
}
