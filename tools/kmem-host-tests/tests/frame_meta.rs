//! E1-3: frame metadata outside the heap, with the old ledger's lease rules.
use std::alloc::{alloc_zeroed, GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ptr::NonNull;

use arm64_boot_contract::phys_memory::PhysRange;
use boot_ranges::{RangeSet, RangeStorage};

// The tests use the range set and the x86 builder, not the ARM64 map readers.
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/memory/boot_ranges.rs"]
mod boot_ranges;
// The census accessors and the external marks are the kernel's, not the lease rules'.
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/frame_meta.rs"]
mod frame_meta;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/buddy.rs"]
mod buddy;
#[path = "frame_meta/old_ledger.rs"]
mod old_ledger;

use buddy::{Buddy, Mobility};
use frame_meta::{ClaimError, Decref, FrameMetaMap, ReturnOutcome};

const PAGE: u64 = 4096;

/// The system allocator, returning null while this thread's flag is set.
struct FailingAllocator;

thread_local! {
    static REFUSE: Cell<bool> = const { Cell::new(false) };
}

unsafe impl GlobalAlloc for FailingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSE.with(Cell::get) {
            return std::ptr::null_mut();
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: FailingAllocator = FailingAllocator;

fn without_heap<R>(f: impl FnOnce() -> R) -> R {
    REFUSE.with(|refuse| refuse.set(true));
    let result = f();
    REFUSE.with(|refuse| refuse.set(false));
    result
}

/// Simulated physical memory: the RAM ranges are backed up front, so the
/// build makes no host allocation.
struct Memory {
    ranges: Vec<(u64, u64, *mut u8)>,
}

impl Memory {
    fn new(ranges: &[(u64, u64)]) -> Self {
        let ranges = ranges
            .iter()
            .map(|&(start, end)| {
                let layout = Layout::from_size_align((end - start) as usize, PAGE as usize).unwrap();
                (start, end, unsafe { alloc_zeroed(layout) })
            })
            .collect();
        Self { ranges }
    }
}

unsafe impl RangeStorage for Memory {
    fn storage_page(&self, phys: u64) -> Option<NonNull<u8>> {
        let &(start, _, base) = self
            .ranges
            .iter()
            .find(|&&(start, end, _)| (start..end).contains(&phys))?;
        NonNull::new(unsafe { base.add((phys - start) as usize) })
    }
}

fn range_set(memory: &Memory) -> RangeSet {
    let usable = memory.ranges.iter().map(|&(start, end, _)| PhysRange::new(start, end));
    boot_ranges::from_x86(memory, usable.collect::<Vec<_>>().into_iter()).unwrap()
}

/// Outcomes common to both implementations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Outcome {
    Returned,
    LostContended,
    Double,
    Stale,
    Never,
    Untracked,
    LiveLeaf,
}

/// What a lease test needs from a frame allocator.
trait Subject {
    fn allocate(&mut self) -> Option<(u64, u32)>;
    /// An allocation made while this CPU holds the free list, as the old
    /// kernel's heap growth inside the capacity reservation did.
    fn allocate_nested(&mut self) -> Option<(u64, u32)>;
    fn ret(&mut self, frame: u64, generation: u32) -> Outcome;
    fn free_list_len(&self) -> usize;
    /// The free list's reserved capacity, where it has one.
    fn reserved_capacity(&self) -> Option<usize>;
    /// The generation a frame carries now (the lease `deallocate_frame` builds).
    fn generation(&self, frame: u64) -> u32;
    /// One mapping reference: `Ok(true)` for an external frame.
    fn acquire_leaf(&self, frame: u64) -> Result<bool, ()>;
    /// Drop one mapping reference; true when it was the last.
    fn decref(&self, frame: u64) -> bool;
    fn refcount(&self, frame: u64) -> u32;
}

/// The new metadata with E1-8's glue: frames from the buddy allocator
/// seeded with each usable range, and a candidate the metadata refuses is
/// skipped. `returned` counts the returned frames not yet handed out again,
/// what the old free list held.
struct NewMeta<'a> {
    set: &'a RangeSet,
    map: FrameMetaMap,
    buddy: Buddy,
    returned: usize,
}

impl NewMeta<'_> {
    /// A usable frame that no allocation has handed out yet, at or past
    /// the `n`th usable frame from the top, for a never-allocated return.
    fn never_allocated(&self, n: usize) -> Option<u64> {
        let frames: Vec<u64> = self.set.iter().flat_map(|range| range.start / PAGE..range.end / PAGE).collect();
        frames.iter().rev().skip(n).copied().find(|&pfn| self.map.entry(pfn).is_some_and(|meta| meta.state() == frame_meta::ST_NEVER)).map(|pfn| pfn * PAGE)
    }
}

impl Subject for NewMeta<'_> {
    fn allocate(&mut self) -> Option<(u64, u32)> {
        loop {
            let pfn = self.buddy.alloc(&self.map, 0, Mobility::Movable)?;
            let reused = self.map.entry(pfn).is_some_and(|meta| meta.state() == frame_meta::ST_FREE);
            match self.map.claim(pfn, 1, 0) {
                Ok(generation) => {
                    self.returned -= usize::from(reused);
                    return Some((pfn * PAGE, generation));
                }
                Err(ClaimError::Allocated | ClaimError::LiveLeaf | ClaimError::Untracked) => {}
            }
        }
    }

    /// The free list needs no reservation, so its hold makes no allocation
    /// and an allocation cannot nest inside it.
    fn allocate_nested(&mut self) -> Option<(u64, u32)> {
        self.allocate()
    }

    fn ret(&mut self, frame: u64, generation: u32) -> Outcome {
        let outcome = self.map.retire(frame / PAGE, generation);
        if outcome == ReturnOutcome::Returned {
            self.buddy.free(&self.map, frame / PAGE, 0);
            self.returned += 1;
        }
        match outcome {
            ReturnOutcome::Returned => Outcome::Returned,
            ReturnOutcome::RefusedDoubleRelease => Outcome::Double,
            ReturnOutcome::RefusedStale => Outcome::Stale,
            ReturnOutcome::RefusedNeverAllocated => Outcome::Never,
            ReturnOutcome::RefusedUntracked => Outcome::Untracked,
            ReturnOutcome::RefusedLiveLeaf => Outcome::LiveLeaf,
        }
    }

    fn free_list_len(&self) -> usize {
        self.returned
    }

    fn reserved_capacity(&self) -> Option<usize> {
        None
    }

    fn generation(&self, frame: u64) -> u32 {
        self.map.current_generation(frame / PAGE)
    }

    fn acquire_leaf(&self, frame: u64) -> Result<bool, ()> {
        self.map
            .acquire_leaf(frame / PAGE)
            .map(|class| class == frame_meta::LeafMappingClass::External)
            .map_err(|_| ())
    }

    fn decref(&self, frame: u64) -> bool {
        self.map.decref_leaf(frame / PAGE) == Decref::Last
    }

    fn refcount(&self, frame: u64) -> u32 {
        self.map.leaf_refs(frame / PAGE)
    }
}

fn new_meta<'a>(set: &'a RangeSet, map: FrameMetaMap) -> NewMeta<'a> {
    seeded(set, map)
}

/// The metadata with each usable range seeded into one buddy.
fn seeded<'a>(set: &'a RangeSet, map: FrameMetaMap) -> NewMeta<'a> {
    let mut buddy = Buddy::new(0);
    for range in set.iter() {
        buddy.seed(&map, range.start / PAGE, range.end / PAGE, Mobility::Movable);
    }
    NewMeta { set, map, buddy, returned: 0 }
}

impl Subject for old_ledger::OldLedger<'_> {
    fn allocate(&mut self) -> Option<(u64, u32)> {
        self.allocate_frame_leased().map(|lease| (lease.frame, lease.generation))
    }

    fn allocate_nested(&mut self) -> Option<(u64, u32)> {
        self.held = true;
        let lease = self.allocate();
        self.held = false;
        lease
    }

    fn ret(&mut self, frame: u64, generation: u32) -> Outcome {
        let mut lease = self.current_lease_for_frame(frame);
        lease.generation = generation;
        use old_ledger::ReturnOutcome as R;
        match self.return_lease(lease) {
            R::Returned => Outcome::Returned,
            R::LostContended => Outcome::LostContended,
            R::RefusedDoubleRelease => Outcome::Double,
            R::RefusedStale => Outcome::Stale,
            R::RefusedNeverAllocated => Outcome::Never,
            R::RefusedUntracked => Outcome::Untracked,
            R::RefusedLiveLeaf => Outcome::LiveLeaf,
        }
    }

    fn free_list_len(&self) -> usize {
        self.free_list_len()
    }

    fn reserved_capacity(&self) -> Option<usize> {
        Some(self.reserved_capacity())
    }

    fn generation(&self, frame: u64) -> u32 {
        self.current_lease_for_frame(frame).generation
    }

    fn acquire_leaf(&self, frame: u64) -> Result<bool, ()> {
        self.acquire_leaf_mapping(frame).map_err(|_| ())
    }

    fn decref(&self, frame: u64) -> bool {
        self.decref_leaf_mapping(frame)
    }

    fn refcount(&self, frame: u64) -> u32 {
        self.leaf_mapping_refcount(frame)
    }
}

/// The implementation the check-first tests judge.
fn subject<'a>(set: &'a mut RangeSet, memory: &Memory) -> Result<impl Subject + 'a, ()> {
    let map = frame_meta::build(set, memory).map_err(|_| ())?;
    Ok(seeded(set, map))
}

const SMALL: [(u64, u64); 2] = [(0x10_0000, 0x40_0000), (0x100_0000, 0x180_0000)];

/// Check first: a return that finds the free list's reserved capacity exactly
/// full was dropped as `LostContended` and the frame lost; each return must be
/// recorded.
#[test]
fn a_return_at_exact_free_list_capacity_is_recorded() {
    let memory = Memory::new(&SMALL);
    let mut set = range_set(&memory);
    let mut subject = subject(&mut set, &memory).expect("subject");
    let mut leases = vec![subject.allocate().expect("first frame")];
    let capacity = subject.reserved_capacity().unwrap_or(4);
    while leases.len() < capacity {
        leases.push(subject.allocate().expect("frame within capacity"));
    }
    leases.push(subject.allocate_nested().expect("frame past capacity"));
    let outcomes: Vec<_> = leases.iter().map(|&(frame, generation)| subject.ret(frame, generation)).collect();
    assert_eq!(outcomes, vec![Outcome::Returned; leases.len()]);
    assert_eq!(subject.free_list_len(), leases.len());
}

/// Check first: the old ledger's chunks came from the heap, so building it
/// with a failing allocator failed. The metadata comes from carved ranges.
#[test]
fn frame_metadata_builds_without_a_heap() {
    let memory = Memory::new(&SMALL);
    let mut set = range_set(&memory);
    let built = without_heap(|| subject(&mut set, &memory).map(|_| ()));
    assert_eq!(built, Ok(()));
}

/// xorshift64, so each sequence is fixed by its seed.
struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }
}

/// One fixed sequence of claims, returns, stale and double returns,
/// never-allocated and untracked returns, and leaf references, run against the
/// extracted old ledger and the new metadata with frames from the buddy
/// (E1-8), over the same usable frames. The buddy hands frames out in another
/// order than the old frontier, so each side keeps its own leases and each
/// step picks the same position in both. Returns, live-leaf and untracked
/// refusals must agree; a stale or double return and the count of returned
/// frames must match each side's own history; and a frame's generation must
/// only increase.
#[test]
fn lease_refusals_match_the_old_ledger_seed_5eede103() {
    let memory = Memory::new(&SMALL);
    let mut set = range_set(&memory);
    let map = frame_meta::build(&mut set, &memory).expect("frame metadata");
    let set = &set;
    let mut new = new_meta(set, map);
    let mut old = old_ledger::OldLedger::new(set);
    old.init_frame_ledger().expect("old ledger");

    let top = set.iter().last().unwrap().end;
    // A carved metadata page, a hole between the ranges, and the page above RAM.
    let untracked = [top, 0x80_0000, SMALL[1].1 - PAGE];
    assert!(set.iter().all(|range| !untracked.iter().any(|&frame| (range.start..range.end).contains(&frame))));

    let mut rng = Rng(0x5eed_e103);
    // Each entry is the old side's lease, then the new side's.
    let mut live: Vec<[(u64, u32); 2]> = Vec::new();
    let mut retired: Vec<[(u64, u32); 2]> = Vec::new();
    let mut newest = [std::collections::HashMap::<u64, u32>::new(), std::collections::HashMap::new()];
    let mut old_frontier = 0usize;
    let mut steps = [0usize; 8];
    for step in 0..6000 {
        let op = rng.below(8);
        let ran = match op {
            0 | 1 if live.len() < 48 => {
                let (a, b) = (old.allocate().expect("allocation"), new.allocate().expect("allocation"));
                for (side, (frame, generation)) in [a, b].into_iter().enumerate() {
                    let previous = newest[side].insert(frame, generation).unwrap_or(0);
                    assert!(generation > previous, "step {step}: generation went back");
                }
                old_frontier = old_frontier.max(old_ledger_frontier(set, a.0));
                live.push([a, b]);
                true
            }
            2 | 3 if !live.is_empty() => {
                let [a, b] = live.swap_remove(rng.below(live.len()));
                assert_eq!(old.ret(a.0, a.1), new.ret(b.0, b.1), "step {step}");
                retired.push([a, b]);
                true
            }
            4 if !retired.is_empty() => {
                // Stale once the frame was handed out again under a newer
                // generation, a double release while it is still free: each
                // side by its own history.
                let [a, b] = retired[rng.below(retired.len())];
                for (side, (frame, generation)) in [a, b].into_iter().enumerate() {
                    let expected = if newest[side][&frame] == generation { Outcome::Double } else { Outcome::Stale };
                    let outcome = if side == 0 { old.ret(frame, generation) } else { new.ret(frame, generation) };
                    assert_eq!(outcome, expected, "step {step}: side {side}");
                }
                true
            }
            5 => {
                let (a, b) = if rng.below(2) == 0 {
                    let frame = untracked[rng.below(untracked.len())];
                    (frame, frame)
                } else {
                    let ahead = 1 + rng.below(32);
                    (usable_frame(set, old_frontier + ahead).unwrap(), new.never_allocated(ahead).unwrap())
                };
                let generation = old.generation(a);
                assert_eq!(generation, new.generation(b), "step {step}");
                let outcome = old.ret(a, generation);
                assert!(matches!(outcome, Outcome::Untracked | Outcome::Never), "step {step}: {outcome:?}");
                assert_eq!(outcome, new.ret(b, generation), "step {step}");
                assert_eq!(old.acquire_leaf(a), new.acquire_leaf(b), "step {step}");
                assert_eq!(old.refcount(a), new.refcount(b), "step {step}");
                true
            }
            6 if !live.is_empty() => {
                let [a, b] = live[rng.below(live.len())];
                assert_eq!(old.acquire_leaf(a.0), Ok(false), "step {step}");
                assert_eq!(new.acquire_leaf(b.0), Ok(false), "step {step}");
                assert_eq!(old.refcount(a.0), new.refcount(b.0), "step {step}");
                let outcome = old.ret(a.0, a.1);
                assert_eq!(outcome, Outcome::LiveLeaf, "step {step}");
                assert_eq!(outcome, new.ret(b.0, b.1), "step {step}");
                assert_eq!(old.decref(a.0), new.decref(b.0), "step {step}");
                assert_eq!(old.decref(a.0), new.decref(b.0), "step {step}: decref past zero");
                true
            }
            7 if !retired.is_empty() => {
                // Free, or allocated again under a newer generation. The two
                // sides reuse frames in another order, so each side's own
                // state decides, and only a refused acquire must agree.
                let [a, b] = retired[rng.below(retired.len())];
                for (frame, side) in [(a.0, 0), (b.0, 1)] {
                    let acquired = if side == 0 { old.acquire_leaf(frame) } else { new.acquire_leaf(frame) };
                    let live_now = live.iter().any(|lease| lease[side].0 == frame);
                    assert_eq!(acquired.is_ok(), live_now, "step {step}: side {side}");
                    if acquired.is_ok() {
                        assert!(if side == 0 { old.decref(frame) } else { new.decref(frame) }, "step {step}");
                    }
                }
                true
            }
            _ => false,
        };
        steps[op] += usize::from(ran);
        // Each side records each return: its returned frames not handed out
        // again are those its own leases say are retired and not live.
        for side in 0..2 {
            let mut waiting: Vec<u64> = retired.iter().map(|lease| lease[side].0).filter(|frame| !live.iter().any(|l| l[side].0 == *frame)).collect();
            waiting.sort_unstable();
            waiting.dedup();
            let len = if side == 0 { old.free_list_len() } else { new.free_list_len() };
            assert_eq!(len, waiting.len(), "step {step}: side {side}'s returned frames");
        }
    }
    // Each of the 8 kinds of step ran more than 300 times, and frames were reused.
    assert!(steps.iter().all(|&count| count > 300), "{steps:?}");
    assert!(newest.iter().all(|side| side.values().any(|&generation| generation > 2)));
}

/// The `n`th usable frame in address order (`BootInfoFrameAllocator`'s
/// `get_usable_frame`, the old ledger's frontier order).
fn usable_frame(set: &RangeSet, n: usize) -> Option<u64> {
    set.iter().flat_map(|range| (range.start..range.end).step_by(PAGE as usize)).nth(n)
}

/// One past the old frontier's position of `frame`.
fn old_ledger_frontier(set: &RangeSet, frame: u64) -> usize {
    set.iter().flat_map(|range| (range.start..range.end).step_by(PAGE as usize)).position(|f| f == frame).unwrap() + 1
}

/// A usable frame resolves to exactly one entry, and a frame that is
/// not usable RAM (a one-page hole inside a metadata page, the space between
/// ranges, a carved metadata page, and above the top) has none.
/// claim-lint:ok: tools/kmem-host-tests/tests/frame_meta.rs checks 8 hole pfns and the carved pfns.
#[test]
fn each_usable_frame_has_one_entry_and_holes_have_none() {
    const MAP: [(u64, u64); 4] = [
        (0x10_0000, 0x30_0000),
        (0x30_1000, 0x50_0000),
        (0x820_0000, 0x8a0_0000),
        (0x11_8000_0000, 0x11_8020_0000),
    ];
    let memory = Memory::new(&MAP);
    let mut set = range_set(&memory);
    let before: Vec<u64> = set.iter().flat_map(|range| range.start / PAGE..range.end / PAGE).collect();
    let map = frame_meta::build(&mut set, &memory).expect("frame metadata");

    let mut usable = Vec::new();
    for range in set.iter() {
        usable.extend((range.start / PAGE..range.end / PAGE).collect::<Vec<_>>());
    }
    let mut entries = std::collections::HashSet::new();
    for &pfn in &usable {
        let entry = map.entry(pfn).unwrap_or_else(|| panic!("pfn {pfn:#x} has no entry"));
        assert!(entries.insert(entry as *const _ as usize), "pfn {pfn:#x} shares an entry");
    }
    let mut walked = Vec::new();
    map.for_each(|pfn, _| walked.push(pfn));
    assert_eq!(walked, usable);

    let carved: Vec<u64> = before.into_iter().filter(|pfn| !usable.contains(pfn)).collect();
    assert_eq!(carved.len(), map.stats().carved_pages());
    let holes = [0x30_0000 / PAGE, 0x50_0000 / PAGE, 0x81f_f000 / PAGE, 0x8a0_0000 / PAGE,
        0x2_0000_0000 / PAGE, 0x11_8020_0000 / PAGE, 0x4000_0000_0000 / PAGE, u64::MAX / PAGE];
    for &pfn in holes.iter().chain(&carved) {
        assert!(map.entry(pfn).is_none(), "pfn {pfn:#x} is not usable RAM but has an entry");
        assert_eq!(map.claim(pfn, 1, 0), Err(ClaimError::Untracked));
        assert_eq!(map.retire(pfn, 0), ReturnOutcome::RefusedUntracked);
    }
}

/// 64 ranges of 768 KiB, spread across 1 TiB. A layout that needs a
/// contiguous 1 MiB array per section fits in 0 of the 64. The page-granular
/// layout places the metadata in at most one page more per range than 768 KiB
/// covers (192 pages at 32-byte entries, 256 at E3's 64-byte ones), with one
/// root page, at most 16 leaf pages and at most 64 descriptors, no larger
/// together than those pages (196 KiB at 32-byte entries).
#[test]
fn sparse_ranges_across_a_terabyte_need_no_large_run() {
    let ranges: Vec<(u64, u64)> = (0..64u64)
        .map(|i| {
            let start = (1 << 30) + i * (16 << 30) + (i % 3) * (128 << 10);
            (start, start + (768 << 10))
        })
        .collect();
    assert!(ranges.iter().all(|&(start, end)| end - start < 1 << 20));
    assert!(ranges.last().unwrap().1 < 1 << 40);
    let memory = Memory::new(&ranges);
    let mut set = range_set(&memory);
    let map = frame_meta::build(&mut set, &memory).expect("frame metadata");
    let stats = map.stats();

    let covered = frame_meta::ENTRIES_PER_PAGE as u64 * PAGE;
    assert!(stats.metadata_pages as u64 <= 64 * (((768u64 << 10).div_ceil(covered)) + 1), "{stats:?}");
    assert_eq!(stats.root_pages, 1, "{stats:?}");
    assert!(stats.leaf_pages <= 16 && stats.sections <= 64, "{stats:?}");
    let directory = (stats.root_pages + stats.leaf_pages + stats.descriptor_pages) as u64 * PAGE;
    // A section descriptor holds a pointer per metadata page of 2^15 frames.
    let descriptor = (1u64 << 15) / frame_meta::ENTRIES_PER_PAGE as u64 * 8;
    assert!(directory <= 17 * PAGE + (64 * descriptor).next_multiple_of(PAGE), "{stats:?}");

    for range in set.iter() {
        for pfn in range.start / PAGE..range.end / PAGE {
            assert!(map.entry(pfn).is_some(), "pfn {pfn:#x}");
        }
        for pfn in [range.start / PAGE - 1, range.end / PAGE, (range.end + (1 << 30)) / PAGE] {
            assert!(map.entry(pfn).is_none(), "pfn {pfn:#x}");
        }
    }
}

/// 40 MiB of dense RAM at 1 GiB, then 4864 spans of 512 KiB above it that
/// each hold two pages: 78 MiB together. The carve takes pages from the top, so
/// it empties sparse spans, and an emptied span needs no metadata. Carving
/// what the starting set needs costs 4956 pages and leaves 58.6 MiB, under the
/// x86 64 MiB boot heap. Carving only what the final set needs leaves
/// more than 64 MiB, with at most one page per directory level unused.
#[test]
fn carve_costs_only_the_metadata_the_final_set_needs() {
    const BOOT_HEAP: u64 = 64 << 20;
    let mut ranges = vec![(1 << 30, (1 << 30) + (40 << 20))];
    ranges.extend((0..4864u64).map(|i| {
        let start = (2 << 30) + i * (512 << 10);
        (start, start + 2 * PAGE)
    }));
    let memory = Memory::new(&ranges);
    let mut set = range_set(&memory);
    let pages = |set: &RangeSet| set.iter().map(|range| (range.end - range.start) / PAGE).sum::<u64>();
    let before = pages(&set);
    let map = frame_meta::build(&mut set, &memory).expect("frame metadata");
    let stats = map.stats();

    assert_eq!(before - pages(&set), stats.carved_pages() as u64, "{stats:?}");
    assert!(stats.spare_pages <= 4, "{stats:?}");
    assert!(pages(&set) * PAGE >= BOOT_HEAP, "{} pages left, {stats:?}", pages(&set));
}

/// 64 single pages, the even pages of the 512 KiB at 32 TiB, so no two
/// usable pages are adjacent. Each directory page is carved alone, so
/// the build places the metadata and each page left resolves.
#[test]
fn ram_at_32_tib_needs_no_contiguous_directory_run() {
    let base = 32u64 << 40;
    let ranges: Vec<(u64, u64)> = (0..64u64).map(|i| (base + 2 * i * PAGE, base + (2 * i + 1) * PAGE)).collect();
    let memory = Memory::new(&ranges);
    let mut set = range_set(&memory);
    // The range set keeps its own storage in one of the 64 pages.
    let before = set.iter().count();
    let map = frame_meta::build(&mut set, &memory).expect("frame metadata");

    let left: Vec<u64> = set.iter().flat_map(|range| range.start / PAGE..range.end / PAGE).collect();
    assert_eq!(left.len() + map.stats().carved_pages(), before, "{:?}", map.stats());
    assert!(left.len() >= 56, "{:?}", map.stats());
    for &pfn in &left {
        assert!(map.entry(pfn).is_some(), "pfn {pfn:#x}");
        assert!(map.entry(pfn + 1).is_none(), "pfn {:#x}", pfn + 1);
    }
}
