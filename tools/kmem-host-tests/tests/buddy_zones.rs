//! E1-8: the buddy allocator, zones and per-CPU page caches (E1 plan 5.1 to
//! 5.5 and 4.3's block leases), over the kernel's own modules.
#![allow(dead_code)]

#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/memory/boot_ranges.rs"]
mod boot_ranges;
#[path = "../../../kernel/src/memory/buddy.rs"]
mod buddy;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/frame_meta.rs"]
mod frame_meta;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/heap_index.rs"]
mod heap_index;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kmem_core.rs"]
mod kmem_core;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/page_cache_cpu.rs"]
mod page_cache_cpu;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/zone.rs"]
mod zone;
#[path = "buddy/world.rs"]
mod world;

use buddy::{Mobility, PAGEBLOCK_FRAMES};
use frame_meta::{BlockLease, LeafMappingClass, LeafStep, ReturnOutcome, ST_ALLOCATED};
use kmem_core::{AllocError, Ctx};
use page_cache_cpu::allocate_or_reclaim;
use world::{Caches, Rng, World, PAGE};
use zone::{Want, Watermarks, DMA32, NORMAL};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const BASE: u64 = GIB / PAGE;

/// A world of one `DMA32` zone over `frames` frames at 1 GiB, plus the pages
/// the metadata is carved from, sealed with no `NORMAL` zone.
fn one_zone(frames: u64, class: Mobility) -> World {
    let world = World::new(&[(GIB, GIB + frames * PAGE + (frames * size_of::<frame_meta::FrameMeta>() as u64).next_multiple_of(PAGE) + 4 * MIB)]);
    world.seed(DMA32, BASE, BASE + frames, class);
    world.seal(0);
    world
}

/// Take the zone's free frames straight from the buddy until it has 0, claimed.
fn take_all(world: &World, zone: usize) -> Vec<u64> {
    let mut taken = Vec::new();
    while let Some(pfn) = world.zones.zone(zone).buddy.alloc(&world.map, 0, Mobility::Movable) {
        world.claim(pfn);
        taken.push(pfn);
    }
    taken
}

/// Invariants after each operation of a 10^5-operation workload with fixed
/// seeds: order-0 frames through two CPUs' caches, blocks of order 1 to 4
/// straight from the zones, frees in a random order, and drains. Two zones,
/// so a block that merged across the zone boundary would show.
#[test]
fn invariants_hold_after_each_of_100000_operations_seed_e1080010() {
    let world = World::new(&[(GIB, GIB + 4 * MIB + 2 * MIB)]);
    world.seed(DMA32, BASE, BASE + 512, Mobility::Movable);
    world.seed(NORMAL, BASE + 512, BASE + 1024, Mobility::Movable);
    world.seal(512);
    let caches = Caches::new(2, [8, 8]);
    let mut rng = Rng(0xe108_0010);
    let mut held: Vec<(u64, Option<BlockLease>)> = Vec::new();
    let classes = Mobility::ALL;
    for step in 0..100_000u32 {
        let roll = rng.below(100);
        let cpu = Some(rng.below(2) as usize);
        if roll < 45 {
            let want = if rng.below(4) == 0 { Want::Dma32 } else { Want::Any };
            let class = classes[rng.below(3) as usize];
            if let Ok(pfn) = page_cache_cpu::allocate(&world.map, &world.zones, &caches, cpu, want, class, Ctx::Normal) {
                world.claim(pfn);
                if want == Want::Dma32 {
                    assert_eq!(world.map.entry(pfn).unwrap().zone() as usize, DMA32, "step {step}: a DMA32 request got a NORMAL frame");
                }
                held.push((pfn, None));
            }
        } else if roll < 55 {
            let order = 1 + rng.below(4) as u8;
            let class = classes[rng.below(3) as usize];
            if let Ok((pfn, _)) = zone::alloc_block(&world.map, &world.zones, Want::Any, order, class, Ctx::Normal) {
                let lease = world.map.claim_block(pfn, order, 1, 0, class as u8).expect("a free block claims");
                held.push((pfn, Some(lease)));
            }
        } else if roll < 98 && !held.is_empty() {
            let index = rng.below(held.len() as u64) as usize;
            let (pfn, lease) = held.swap_remove(index);
            match lease {
                None => world.give(&caches, cpu, pfn),
                Some(lease) => {
                    let (head, order) = world.map.return_block(lease).expect("an unmapped block returns");
                    let zone = world.map.entry(head).unwrap().zone() as usize;
                    world.zones.zone(zone).free(&world.map, head, order);
                }
            }
        } else {
            page_cache_cpu::drain_cpus(&world.map, &world.zones, &caches, cpu, Ctx::Normal);
        }
        let (_, _, allocated) = world.check(&caches);
        let held_frames: u64 = held.iter().map(|(_, lease)| lease.as_ref().map_or(1, |l| 1u64 << l.order())).sum();
        assert_eq!(allocated, held_frames, "step {step}: allocated frames");
    }
}

/// The choices of one run. `next` moves to the following run: the last
/// choice that can still grow does, and those after it begin again.
#[derive(Default)]
struct Choices {
    taken: Vec<(u64, u64)>,
    at: usize,
}

impl Choices {
    /// A number below `n`.
    fn below(&mut self, n: u64) -> u64 {
        if self.at == self.taken.len() {
            self.taken.push((0, n));
        }
        self.at += 1;
        self.taken[self.at - 1].0
    }

    fn next(&mut self) -> bool {
        self.at = 0;
        while self.taken.pop_if(|(choice, n)| *choice + 1 == *n).is_some() {}
        self.taken.last_mut().map(|last| last.0 += 1).is_some()
    }
}

/// Every sequence of a few operations on a zone within one aligned block of 8
/// frames, for every range seeded there: `alloc` of each order, `take_run` of
/// each other length, `take_frame` of each frame, and the free of each thing
/// taken before. After each step, no frame has two owners or none: the free
/// blocks on the lists and what is handed out cover the range exactly once.
#[test]
fn every_short_sequence_gives_each_frame_one_owner() {
    const FRAMES: u64 = 8;
    let world = one_zone(FRAMES, Mobility::Movable);
    let map = &world.map;
    let bits = |pfn: u64, count: u64| ((1u32 << count) - 1) << (pfn - BASE);
    let mut runs = 0u32;
    for (steps, classes, orders_only) in [(3, 2, false), (4, 2, true)] {
        let mut pick = Choices::default();
        loop {
            runs += 1;
            for pfn in BASE..BASE + FRAMES {
                map.entry(pfn).unwrap().set_flags(0, 0);
            }
            let mut buddy = buddy::Buddy::new(DMA32 as u8);
            let start = pick.below(FRAMES);
            let end = BASE + start + 1 + pick.below(FRAMES - start);
            let start = BASE + start;
            buddy.seed(map, start, end, Mobility::from_u8(pick.below(classes) as u8));
            let mut held: Vec<(u64, u64)> = Vec::new();
            for _ in 0..steps {
                // Orders 0 to 3, runs of 3, 5, 6, and 7, and each frame.
                let fresh = if orders_only { 4 } else { 8 + FRAMES };
                let what = pick.below(fresh + held.len() as u64);
                let took = match what {
                    _ if what >= fresh => {
                        let (pfn, count) = held.swap_remove((what - fresh) as usize);
                        buddy.free_range(map, pfn, pfn + count);
                        None
                    }
                    0..4 => {
                        let class = Mobility::from_u8(pick.below(classes) as u8);
                        buddy.alloc(map, what as u8, class).map(|pfn| (pfn, 1 << what))
                    }
                    4..8 => {
                        let count = [3, 5, 6, 7][what as usize - 4];
                        let class = Mobility::from_u8(pick.below(classes) as u8);
                        buddy.take_run(map, count, class).map(|pfn| (pfn, count))
                    }
                    _ => {
                        let pfn = BASE + what - 8;
                        buddy.take_frame(map, pfn).then_some((pfn, 1))
                    }
                };
                if let Some((pfn, count)) = took {
                    assert!(start <= pfn && pfn + count <= end, "{:?}: outside the zone", pick.taken);
                    held.push((pfn, count));
                }
                let mut owned = 0u32;
                let mut own = |pfn: u64, count: u64| {
                    assert_eq!(owned & bits(pfn, count), 0, "{:?}: a frame has two owners", pick.taken);
                    owned |= bits(pfn, count);
                };
                held.iter().for_each(|&(pfn, count)| own(pfn, count));
                let mut free = 0;
                buddy.for_each_free(map, |pfn, order, _| {
                    own(pfn, 1 << order);
                    free += 1u64 << order;
                });
                assert_eq!(owned, bits(start, end - start), "{:?}: a frame is lost", pick.taken);
                assert_eq!(buddy.free_frames(), free, "{:?}: the count of free frames", pick.taken);
            }
            if !pick.next() {
                break;
            }
        }
    }
    println!("{runs} sequences");
}

/// The blocks seeding cuts `[start, end)` into: each the largest naturally
/// aligned block that fits.
fn maximal_blocks(mut start: u64, end: u64) -> Vec<(u64, u8)> {
    let mut blocks = Vec::new();
    while start < end {
        let mut order = buddy::MAX_ORDER;
        while start % (1 << order) != 0 || start + (1 << order) > end {
            order -= 1;
        }
        blocks.push((start, order));
        start += 1 << order;
    }
    blocks
}

/// Fragmentation, first part: after allocating blocks of mixed orders
/// until the zone is empty and freeing each in a seeded random order,
/// the free lists hold only the maximal blocks of the zone's range.
#[test]
fn freeing_everything_leaves_only_maximal_blocks_seed_e1080011() {
    let frames = 64 * MIB / PAGE;
    let world = one_zone(frames, Mobility::Movable);
    let mut rng = Rng(0xe108_0011);
    let mut held = Vec::new();
    loop {
        let order = rng.below(4) as u8;
        let class = Mobility::ALL[rng.below(3) as usize];
        match world.zones.zone(DMA32).buddy.alloc(&world.map, order, class) {
            Some(pfn) => held.push((pfn, order)),
            None if order == 0 => break,
            None => {}
        }
    }
    rng.shuffle(&mut held);
    for (pfn, order) in held {
        world.zones.zone(DMA32).buddy.free(&world.map, pfn, order);
    }
    let mut free = Vec::new();
    world.zones.zone(DMA32).buddy.for_each_free(&world.map, |pfn, order, _| free.push((pfn, order)));
    free.sort_unstable();
    assert_eq!(free, maximal_blocks(BASE, BASE + frames));
}

/// The 2 MiB pageblocks that hold a frame from `unmovable`.
fn pageblocks_with(unmovable: &[u64]) -> usize {
    let mut blocks: Vec<u64> = unmovable.iter().map(|pfn| pfn / PAGEBLOCK_FRAMES).collect();
    blocks.sort_unstable();
    blocks.dedup();
    blocks.len()
}

/// Run the mixed workload of the fragmentation check on a 64 MiB zone: fill
/// three quarters of it with movable frames, then 20,000 steps that each
/// free a random movable frame and allocate one, 10% of the allocations
/// unmovable and held for the whole run. `grouped` false asks for each
/// frame as movable, the ungrouped variant. Returns the unmovable frames.
fn mixed_workload(grouped: bool, seed: u64) -> Vec<u64> {
    let frames = 64 * MIB / PAGE;
    let world = one_zone(frames, Mobility::Movable);
    let mut rng = Rng(seed);
    let alloc = |class| {
        let pfn = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, class).expect("a quarter of the zone is free");
        world.claim(pfn);
        pfn
    };
    let mut movable: Vec<u64> = (0..frames * 3 / 4).map(|_| alloc(Mobility::Movable)).collect();
    let mut unmovable = Vec::new();
    for _ in 0..20_000 {
        let pfn = movable.swap_remove(rng.below(movable.len() as u64) as usize);
        let generation = world.map.current_generation(pfn);
        assert_eq!(world.map.retire(pfn, generation), ReturnOutcome::Returned);
        world.zones.zone(DMA32).buddy.free(&world.map, pfn, 0);
        if rng.below(10) == 0 {
            unmovable.push(alloc(if grouped { Mobility::Unmovable } else { Mobility::Movable }));
        } else {
            movable.push(alloc(Mobility::Movable));
        }
    }
    unmovable
}

/// Fragmentation, second part (5.5): with 10% of allocations unmovable and
/// held, the pageblocks that hold an unmovable frame stay within twice the
/// minimum those frames need. The ungrouped variant of the same workload
/// spreads them past that bound.
#[test]
fn unmovable_frames_stay_in_few_pageblocks_seed_e1080012() {
    let grouped = mixed_workload(true, 0xe108_0012);
    let minimum = grouped.len().div_ceil(PAGEBLOCK_FRAMES as usize);
    assert!(minimum >= 1);
    let used = pageblocks_with(&grouped);
    assert!(used <= 2 * minimum, "grouped: {} unmovable frames in {used} pageblocks, minimum {minimum}", grouped.len());

    let ungrouped = mixed_workload(false, 0xe108_0012);
    let minimum = ungrouped.len().div_ceil(PAGEBLOCK_FRAMES as usize);
    let used = pageblocks_with(&ungrouped);
    assert!(used > 2 * minimum, "ungrouped: {} unmovable frames in {used} pageblocks, minimum {minimum}", ungrouped.len());
}

/// DEV-282: the aged guest of hl-allfix-20261205-a, where the page cache's
/// unmovable frames had re-tagged most pageblocks and left movable memory no
/// free block of its own. Each pageblock of a 64 MiB zone is unmovable and
/// keeps one allocated frame in each 64, so its free frames lie in blocks of
/// order 5 and below, and no whole pageblock is free. Movable frames taken
/// from those pageblocks, half of what is free, cost the fallback at most two
/// metadata reads or writes per frame (`Buddy::steal_reads`), not a read of
/// the pageblock per frame.
#[test]
fn movable_frames_from_unmovable_pageblocks_cost_no_pageblock_read_each() {
    let frames = 64 * MIB / PAGE;
    let world = one_zone(frames, Mobility::Movable);
    let unmovable: Vec<u64> = (0..frames)
        .map(|_| {
            let pfn = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Unmovable).expect("the zone has frames");
            world.claim(pfn);
            pfn
        })
        .collect();
    for &pfn in unmovable.iter().filter(|&&pfn| (pfn - BASE) % 64 != 0) {
        let generation = world.map.current_generation(pfn);
        assert_eq!(world.map.retire(pfn, generation), ReturnOutcome::Returned);
        world.zones.zone(DMA32).buddy.free(&world.map, pfn, 0);
    }
    let caches = Caches::new(1, [8, 8]);
    let (free, _, _) = world.check(&caches);
    assert_eq!(free, frames - frames / 64);
    for class in [Mobility::Movable, Mobility::Reclaimable] {
        assert!((0..=buddy::MAX_ORDER).all(|order| world.zones.zone(DMA32).buddy.blocks(class, order) == 0));
    }
    assert!((6..=buddy::MAX_ORDER).all(|order| world.zones.zone(DMA32).buddy.blocks(Mobility::Unmovable, order) == 0));

    let wanted = free / 2;
    let before = world.zones.zone(DMA32).buddy.steal_reads();
    for _ in 0..wanted {
        let pfn = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Movable).expect("half the free frames are asked for");
        world.claim(pfn);
    }
    let reads = world.zones.zone(DMA32).buddy.steal_reads() - before;
    assert!(reads <= 2 * wanted, "{wanted} movable frames cost the fallback {reads} metadata reads, {} per frame", reads / wanted);
    world.check(&caches);
}

/// The watermarks and reserve of the design's first draft, with no cap by
/// the zone's own size.
fn first_draft(dma32: u64, normal: u64) -> (Watermarks, u64) {
    let min = (dma32 / 1024).max(128);
    (Watermarks { min, low: min * 5 / 4, high: min * 3 / 2 }, normal / 256)
}

fn bounds_hold(dma32: u64, marks: Watermarks, reserve: u64) -> bool {
    marks.min * 10 < dma32 && marks.high * 10 < dma32 && reserve * 4 <= dma32
}

/// Reserves (5.2, 5.3): `DMA32` zones of 256 frames, 64 MiB and 4 GiB under
/// a 64 GiB `NORMAL` zone. `min` and `high` stay below 1/10 of the zone and
/// the fallback reserve at most 1/4; a `NORMAL` request falls back until the
/// reserve is reached, and a `DMA32` request then succeeds until free
/// frames reach `min`. The `NORMAL` zone's 2^24 frames are all allocated, so
/// only its size enters, through the reserve. With the first draft's
/// uncapped formulas the 256-frame and 64 MiB zones fail the bounds.
#[test]
fn small_dma32_zones_stay_usable_under_a_large_normal_zone() {
    const NORMAL_FRAMES: u64 = 1 << 24;
    for (dma32, draft_fails) in [(256u64, true), (16_384, true), (1 << 20, false)] {
        let (draft_marks, draft_reserve) = first_draft(dma32, NORMAL_FRAMES);
        assert_eq!(!bounds_hold(dma32, draft_marks, draft_reserve), draft_fails, "the first draft at {dma32} frames");

        let world = one_zone(dma32, Mobility::Movable);
        world.zones.set_exists(NORMAL, true);
        world.seal(NORMAL_FRAMES);
        let (marks, reserve) = { let z = world.zones.zone(DMA32); (z.marks(), z.reserve_frames()) };
        assert!(bounds_hold(dma32, marks, reserve), "{dma32} frames: {marks:?}, reserve {reserve}");

        let take = |want| zone::alloc_block(&world.map, &world.zones, want, 0, Mobility::Movable, Ctx::Normal);
        let mut fallback = 0;
        while let Ok((_, zone)) = take(Want::Any) {
            assert_eq!(zone, DMA32);
            fallback += 1;
        }
        assert_eq!(world.zones.zone(DMA32).free_frames(), marks.min + reserve, "{dma32}: NORMAL stops at the reserve");
        assert_eq!(fallback, dma32 - marks.min - reserve);
        while take(Want::Dma32).is_ok() {}
        assert_eq!(world.zones.zone(DMA32).free_frames(), marks.min, "{dma32}: DMA32 stops at min");
    }
}

/// Zones (5.2): a `DMA32` request does not get a `NORMAL` frame, even with
/// `NORMAL` free; a `NORMAL` request prefers `NORMAL`.
#[test]
fn a_dma32_request_never_gets_a_normal_frame() {
    let world = World::new(&[(GIB, GIB + 8 * MIB)]);
    world.seed(DMA32, BASE, BASE + 512, Mobility::Movable);
    world.seed(NORMAL, BASE + 512, BASE + 1024, Mobility::Movable);
    world.seal(512);
    let take = |want| zone::alloc_block(&world.map, &world.zones, want, 0, Mobility::Unmovable, Ctx::Normal);
    assert_eq!(take(Want::Any).map(|(_, zone)| zone), Ok(NORMAL));
    let mut got = 0;
    while let Ok((pfn, zone)) = take(Want::Dma32) {
        assert_eq!((zone, pfn < BASE + 512), (DMA32, true));
        got += 1;
    }
    assert_eq!(got, 512 - world.zones.zone(DMA32).marks().min);
    assert!(world.zones.zone(NORMAL).free_frames() > 400);
    assert_eq!(take(Want::Dma32), Err(AllocError::NoFrames { zone: DMA32 as u8, order: 0 }));
}

/// Per-CPU caches (5.4): a refill and a drain each move `batch` frames in
/// one zone-lock hold; a remote drain empties another CPU's cache; a cached
/// frame is not merged with its free buddy; and a CPU whose slot is not
/// published allocates from the zone directly (5.4a).
#[test]
fn page_caches_move_batches_and_drain_remotely() {
    let world = one_zone(2048, Mobility::Movable);
    let caches = Caches::new(2, [8, 8]);
    let holds = |world: &World| world.zones.holds.get();

    let before = holds(&world);
    let first = page_cache_cpu::allocate(&world.map, &world.zones, &caches, Some(0), Want::Any, Mobility::Movable, Ctx::Normal).unwrap();
    world.claim(first);
    assert_eq!(holds(&world) - before, 1, "one zone-lock hold for the refill");
    assert_eq!(caches.cache(0).len(DMA32, Mobility::Movable), 7, "the refill took batch frames");

    let mut taken = Vec::new();
    while taken.len() < 33 {
        let pfn = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Movable).unwrap();
        world.claim(pfn);
        taken.push(pfn);
    }
    for &pfn in &taken[..25] {
        world.give(&caches, Some(0), pfn);
    }
    assert_eq!(caches.cache(0).len(DMA32, Mobility::Movable), 32, "at high");
    let before = holds(&world);
    world.give(&caches, Some(0), taken[25]);
    assert_eq!(holds(&world) - before, 1, "one zone-lock hold for the drain");
    assert_eq!(caches.cache(0).len(DMA32, Mobility::Movable), 33 - 8, "the drain gave batch frames back");

    // A cached frame is not merged with its free buddy.
    let cached = taken[26];
    world.give(&caches, Some(1), cached);
    let buddy = cached ^ 1;
    let index = taken.iter().position(|&pfn| pfn == buddy);
    if let Some(index) = index {
        world.give(&caches, None, taken[index]);
        let meta = world.map.entry(buddy).unwrap();
        assert_eq!((meta.flags() & frame_meta::BUDDY_HEAD, meta.order()), (frame_meta::BUDDY_HEAD, 0), "the buddy stays unmerged");
    }
    world.check(&caches);

    // A remote drain empties CPU 1's cache from CPU 0.
    assert_eq!(caches.cache(1).len(DMA32, Mobility::Movable), 1);
    page_cache_cpu::drain_cpus(&world.map, &world.zones, &caches, Some(0), Ctx::Normal);
    assert_eq!(caches.cache(1).len(DMA32, Mobility::Movable), 0);
    assert_eq!(caches.cache(0).len(DMA32, Mobility::Movable), 0);
    world.check(&caches);

    // An unpublished CPU takes the zone directly and caches 0 frames.
    caches.publish(1, false);
    let before = holds(&world);
    let pfn = page_cache_cpu::allocate(&world.map, &world.zones, &caches, Some(1), Want::Any, Mobility::Movable, Ctx::Normal).unwrap();
    world.claim(pfn);
    assert_eq!(holds(&world) - before, 1);
    caches.publish(1, true);
    assert_eq!(caches.cache(1).len(DMA32, Mobility::Movable), 0);
    world.check(&caches);
}

/// Classes in the per-CPU caches (5.4): a cached `MOVABLE` frame is not
/// handed to an `UNMOVABLE` request, which is served from an `UNMOVABLE`
/// pageblock; and a frame returns to its own pageblock's list whatever
/// class its allocation named. One list per zone, the design's first
/// draft, would hand the `MOVABLE` frame out.
#[test]
fn page_caches_do_not_mix_classes() {
    let world = World::new(&[(GIB, GIB + 8 * MIB)]);
    world.seed(DMA32, BASE, BASE + 512, Mobility::Unmovable);
    world.seed(DMA32, BASE + 512, BASE + 1536, Mobility::Movable);
    world.seal(0);
    let caches = Caches::new(1, [8, 8]);

    let movable = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Movable).unwrap();
    world.claim(movable);
    assert!(movable >= BASE + 512, "a movable frame from a movable pageblock");
    world.give(&caches, Some(0), movable);
    assert_eq!(caches.cache(0).len(DMA32, Mobility::Movable), 1);

    let pfn = page_cache_cpu::allocate(&world.map, &world.zones, &caches, Some(0), Want::Any, Mobility::Unmovable, Ctx::Normal).unwrap();
    world.claim(pfn);
    assert_ne!(pfn, movable);
    assert_eq!(world.map.entry(pfn).unwrap().block_class(), Mobility::Unmovable as u8, "served from an unmovable pageblock");
    assert_eq!(caches.cache(0).len(DMA32, Mobility::Movable), 1, "the movable frame is still cached");

    // A movable request served from the unmovable pageblock returns there.
    let mut held = Vec::new();
    while let Some(pfn) = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Movable) {
        world.claim(pfn);
        held.push(pfn);
        if pfn < BASE + 512 {
            break;
        }
    }
    let stray = *held.last().unwrap();
    assert!(stray < BASE + 512, "the movable pageblocks ran out");
    assert_eq!(world.map.entry(stray).unwrap().class(), Mobility::Movable as u8, "its allocation named movable");
    let before = caches.cache(0).len(DMA32, Mobility::Unmovable);
    world.give(&caches, Some(0), stray);
    assert_eq!(caches.cache(0).len(DMA32, Mobility::Unmovable), before + 1, "it returned to its pageblock's list");
    world.check(&caches);
}

/// Pressure across CPUs (7.2 step 2): with the zone empty except for frames
/// in CPU 1's caches, an allocation on CPU 0 succeeds after the remote
/// drain. With CPU 1's lock held, in this fixed schedule, it skips CPU 1
/// without waiting and returns `AllocError`.
#[test]
fn a_remote_cache_is_drained_or_skipped_when_busy() {
    let world = one_zone(512, Mobility::Movable);
    let caches = Caches::new(2, [16, 16]);
    let taken = take_all(&world, DMA32);
    assert_eq!(world.zones.zone(DMA32).free_frames(), 0);
    for &pfn in &taken[..60] {
        world.give(&caches, Some(1), pfn);
    }
    assert_eq!(world.zones.zone(DMA32).free_frames(), 0, "each returned frame is in CPU 1's cache");
    let min = world.zones.zone(DMA32).marks().min;
    assert!(60 > min);
    let request = (Want::Any, 0, Mobility::Movable, Ctx::Normal);

    caches.hold(1, true);
    let result = allocate_or_reclaim(&world.map, &world.zones, &caches, Some(0), request, || 0);
    assert_eq!(result, Err(AllocError::NoFrames { zone: DMA32 as u8, order: 0 }));
    assert_eq!(caches.cache(1).len(DMA32, Mobility::Movable), 60, "CPU 1 was skipped, not drained");

    caches.hold(1, false);
    let (pfn, _) = allocate_or_reclaim(&world.map, &world.zones, &caches, Some(0), request, || 0).unwrap();
    world.claim(pfn);
    assert_eq!(caches.cache(1).len(DMA32, Mobility::Movable), 0);
    world.check(&caches);
}

/// Watermarks (5.3): an ordinary allocation stops at `min`; an `Atomic` one
/// may go on to half of `min`; and the rest is there for a thread that writes
/// pages to swap or reads them back.
#[test]
fn ordinary_requests_stop_at_min_atomic_ones_at_half_and_paging_ones_at_none() {
    let world = one_zone(4096, Mobility::Movable);
    let min = world.zones.zone(DMA32).marks().min;
    let take = |ctx| zone::alloc_block(&world.map, &world.zones, Want::Any, 0, Mobility::Movable, ctx);
    while take(Ctx::Normal).is_ok() {}
    assert_eq!(world.zones.zone(DMA32).free_frames(), min);
    assert!(take(Ctx::NoReclaim).is_err());
    while take(Ctx::Atomic).is_ok() {}
    assert_eq!(world.zones.zone(DMA32).free_frames(), min / 2);
    while take(Ctx::Paging).is_ok() {}
    assert_eq!(world.zones.zone(DMA32).free_frames(), 0);
}

/// Defect: a request that falls back to `DMA32` is refused at `min` plus the
/// reserve, and the zone came under pressure at 5/4 of `min`, below that. The page
/// daemon never ran, and the writer of a large file freed each page by itself.
#[test]
fn a_zone_is_under_pressure_before_it_refuses_a_request_that_falls_back() {
    let world = World::new(&[(GIB, GIB + 64 * MIB)]);
    world.seed(DMA32, BASE, BASE + 4096, Mobility::Movable);
    world.seed(NORMAL, BASE + 4096, BASE + 8192, Mobility::Movable);
    world.seal(1 << 18);
    let zone = world.zones.zone(DMA32);
    let (marks, reserve) = (zone.marks(), zone.reserve_frames());
    drop(zone);
    assert!(marks.min + reserve > marks.high, "the reserve is above the watermarks");
    let mut called = None;
    let mut taken = Vec::new();
    while let Ok((pfn, id)) = zone::alloc_block(&world.map, &world.zones, Want::Any, 0, Mobility::Movable, Ctx::Normal) {
        if id == DMA32 {
            taken.push(pfn);
        }
        let zone = world.zones.zone(DMA32);
        if zone.pressure() && called.is_none() {
            called = Some(zone.free_frames());
        }
    }
    assert_eq!(called, Some(marks.low + reserve - 1), "the free frames at which the daemon is called");
    // It is content where requests that fall back have room again.
    let mut free = world.zones.zone(DMA32).free_frames();
    for pfn in taken {
        let mut zone = world.zones.zone(DMA32);
        if !zone.pressure() {
            break;
        }
        zone.free(&world.map, pfn, 0);
        free = zone.free_frames();
    }
    assert_eq!(free, marks.high + reserve);
}

/// Between the page daemon's call and the first refusal lies a 512th of the zone
/// at least: 8 MiB of 4 GiB, a few milliseconds of a fast writer. It was 1 MiB.
#[test]
fn the_page_daemon_has_a_part_of_the_zone_to_start_in() {
    for frames in [256, 16_384, 1 << 20, 1 << 24] {
        let marks = Watermarks::for_frames(frames);
        assert!(marks.low - marks.min >= frames / 512 && marks.high - marks.low >= frames / 512, "{frames}: {marks:?}");
    }
}

/// The zones as `frame_allocator::only_aside_is_left` sees them.
fn levels(world: &World) -> [zone::Level; 2] {
    [DMA32, NORMAL].map(|id| {
        let zone = world.zones.zone(id);
        zone::Level { free: zone.free_frames(), min: zone.marks().min, aside: zone.aside(), reserve: zone.reserve_frames() }
    })
}

/// Defect: a commit of the filesystem that holds a swap file asks for up to 1 MiB
/// at once, and a machine with less than 1 GB for its zone set fewer frames than
/// that aside for it. With memory full, the commit, `swapd`, and each fault then
/// waited for good. What is set aside while swap is in a file does not depend on
/// the machine's size, and no other request takes any of it.
#[test]
fn a_commit_finds_what_is_set_aside_for_swap_however_small_the_machine_is() {
    const RUN: u64 = 256;
    const ASIDE: u64 = 1024;
    // The frames of a machine, and `min` before and with a swap file.
    for (frames, min) in [(512 * MIB / PAGE, 128), (943 * MIB / PAGE, 235), (2 * GIB / PAGE, 512)] {
        let world = one_zone(frames, Mobility::Movable);
        let take = |count, ctx| zone::alloc_run(&world.map, &world.zones, Want::Any, count, ctx);
        let free = || world.zones.zone(DMA32).free_frames();
        assert_eq!(world.zones.zone(DMA32).marks().min, min);
        zone::set_aside(&world.zones, ASIDE);
        assert_eq!(world.zones.zone(DMA32).marks().min, min + ASIDE);
        while take(1, Ctx::Normal).is_ok() {}
        assert_eq!(free(), min + ASIDE);
        // A thread that frees memory takes these at once, while they last.
        let only_aside = |free, count| {
            let [dma32, normal] = levels(&world);
            zone::only_aside_is_left(&[zone::Level { free, ..dma32 }, normal], Want::Any, count)
        };
        assert!(only_aside(free(), 1) && only_aside(free(), ASIDE) && only_aside(min + 1, 1));
        assert!(!only_aside(free() + 1, 1) && !only_aside(min, 1) && !only_aside(free(), ASIDE + 1));
        while take(1, Ctx::Atomic).is_ok() {}
        // An interrupt handler has its half of `min`, and no more.
        assert_eq!(free(), min / 2 + ASIDE);
        for _ in 0..ASIDE / RUN {
            assert!(take(RUN, Ctx::Paging).is_ok(), "{frames} frames: a run was refused");
        }
        zone::set_aside(&world.zones, 0);
        assert_eq!(world.zones.zone(DMA32).marks(), Watermarks::for_frames(frames));
    }
    // Little memory above 4 GiB: that zone gives a sixteenth, and the other the rest.
    let world = World::new(&[(GIB, GIB + 128 * MIB)]);
    world.seed(DMA32, BASE, BASE + 24_576, Mobility::Movable);
    world.seed(NORMAL, BASE + 24_576, BASE + 28_672, Mobility::Movable);
    world.seal(16);
    let before = [DMA32, NORMAL].map(|id| world.zones.zone(id).marks().min);
    zone::set_aside(&world.zones, ASIDE);
    let after = [DMA32, NORMAL].map(|id| world.zones.zone(id).marks().min);
    assert_eq!([after[0] - before[0], after[1] - before[1]], [ASIDE - 256, 256]);
}

/// Defect: with two zones, a request for others that falls back to `DMA32` leaves
/// that zone's reserve too, and the frames of the reserve counted as free for it.
/// Each request of a thread that frees memory then looked at every page first.
#[test]
fn only_what_is_set_aside_is_left_when_a_fallback_meets_the_reserve() {
    let world = World::new(&[(GIB, GIB + 128 * MIB)]);
    world.seed(DMA32, BASE, BASE + 24_576, Mobility::Movable);
    world.seed(NORMAL, BASE + 24_576, BASE + 28_672, Mobility::Movable);
    world.seal(4096);
    zone::set_aside(&world.zones, 1024);
    let take = |want, ctx| zone::alloc_block(&world.map, &world.zones, want, 0, Mobility::Movable, ctx).is_ok();
    let only_aside = |want| zone::only_aside_is_left(&levels(&world), want, 1);
    // `only_aside` holds from the first request that finds no frame, and not before.
    while !only_aside(Want::Any) {
        assert!(take(Want::Any, Ctx::Normal));
    }
    assert!(!take(Want::Any, Ctx::Normal));
    let [dma32, normal] = levels(&world);
    assert_eq!((dma32.free, dma32.reserve, normal.free), (dma32.min + 16, 16, normal.min));
    // A device's request leaves no reserve, so it still finds those frames.
    while !only_aside(Want::Dma32) {
        assert!(take(Want::Dma32, Ctx::Normal));
    }
    assert!(!take(Want::Dma32, Ctx::Normal));
    assert_eq!(levels(&world)[DMA32].free, dma32.min);
    assert!(only_aside(Want::Any) && take(Want::Any, Ctx::Paging));
}

/// OOM (7.2): with each frame allocated, a block request drains the page
/// caches, runs the shrinkers once, and returns `AllocError`.
#[test]
fn with_each_frame_allocated_the_request_fails_after_reclaim() {
    let world = one_zone(1024, Mobility::Movable);
    let caches = Caches::new(2, [8, 8]);
    let taken = take_all(&world, DMA32);
    assert!(!taken.is_empty());
    let mut runs = 0;
    let result = allocate_or_reclaim(&world.map, &world.zones, &caches, Some(0), (Want::Any, 3, Mobility::Unmovable, Ctx::Normal), || {
        runs += 1;
        0
    });
    assert_eq!(result, Err(AllocError::NoFrames { zone: DMA32 as u8, order: 3 }));
    assert_eq!(runs, 1, "the shrinkers ran once");
    world.check(&caches);
}

/// A waiting reclaim pass between attempts (E1 7.2 step 4b, E3 plan 12.4,
/// DEV-275(3)), for `alloc_pages` and contiguous runs as for single frames:
/// with `DMA32` at its `min` and shrinkers that free 0 frames, an order-2
/// request is served after a pass frees an aligned block of four into this
/// CPU's page cache. A pass that frees 0 frames ends the retries, and so
/// do passes that have freed what was reclaimable at the first refusal. The block cache's metadata buffers are such
/// blocks, and at 68129230e a refusal there reached the bbench sequential
/// writer as ENOMEM with 1.5 GB of clean cache (run hl-seqmem-20261205-d).
#[test]
fn a_block_request_retries_after_each_waiting_pass_that_frees_frames() {
    let world = one_zone(1024, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    let mut taken = Vec::new();
    while let Some(pfn) = world.zones.zone(DMA32).alloc(&world.map, 0, Mobility::Movable, Ctx::Normal, false) {
        world.claim(pfn);
        taken.push(pfn);
    }
    let quad = *taken
        .iter()
        .find(|&&pfn| pfn % 4 == 0 && (1..4).all(|i| taken.contains(&(pfn + i))))
        .expect("an aligned block of four taken");
    let request = (Want::Dma32, 2, Mobility::Movable, Ctx::Normal);
    let attempt = || allocate_or_reclaim(&world.map, &world.zones, &caches, Some(0), request, || 0);
    let refusal = Err(AllocError::NoFrames { zone: DMA32 as u8, order: 2 });

    let mut passes = 0;
    let found = page_cache_cpu::retry_while_reclaiming(attempt, || {
        passes += 1;
        1
    }, || 0);
    assert_eq!((found, passes), (refusal, 0), "nothing reclaimable, or a request that may not wait, runs no pass");

    let mut passes = 0;
    let found = page_cache_cpu::retry_while_reclaiming(attempt, || {
        passes += 1;
        0
    }, || 4);
    assert_eq!((found, passes), (refusal, 1), "a pass that freed 0 frames ends the retries");

    let mut passes = 0;
    let found = page_cache_cpu::retry_while_reclaiming(attempt, || {
        passes += 1;
        1
    }, || 4);
    assert_eq!((found, passes), (refusal, 4), "passes that freed what was reclaimable end the retries");

    let mut passes = 0;
    let (pfn, zone) = page_cache_cpu::retry_while_reclaiming(attempt, || {
        passes += 1;
        for frame in quad..quad + 4 {
            world.give(&caches, Some(0), frame);
        }
        4
    }, || 4)
    .expect("the block request after the pass");
    assert_eq!((zone, passes), (DMA32, 1));
    for frame in pfn..pfn + 4 {
        world.claim(frame);
    }
    world.check(&caches);
}

/// A block request against a fragmented cache (DEV-275(3), review of
/// #3582): with `DMA32` at its `min` and shrinkers that free 0 frames, the
/// page cache's frames in LRU order are first 40 single frames whose
/// buddies stay in use, five passes' worth at eight frames a pass, and then
/// an aligned block of four. The order-2 request is served once the passes
/// reach the block. Red at ddc2e9629, where the retries ended after four
/// passes that had freed only single frames, with 12 of the cache's 44
/// frames left.
#[test]
fn a_block_request_waits_through_passes_that_free_no_block() {
    const PASS: usize = 8;
    const SINGLES: usize = 5 * PASS;
    let world = one_zone(1024, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    let taken = take_all(&world, DMA32);
    let quads: Vec<u64> =
        taken.iter().copied().filter(|&pfn| pfn % 4 == 0 && (1..4).all(|i| taken.contains(&(pfn + i)))).collect();
    // The zone's `min` free frames are single frames too, one from each of
    // the last blocks of four, so no free order-2 block exists to begin with.
    let min = world.zones.zone(DMA32).marks().min as usize;
    assert!(quads.len() > SINGLES + 1 + min, "aligned blocks of four taken: {}", quads.len());
    for &quad in &quads[quads.len() - min..] {
        world.give(&caches, None, quad + 1);
    }
    let block = quads[SINGLES];
    let mut lru: std::collections::VecDeque<u64> =
        quads[..SINGLES].iter().map(|&quad| quad + 1).chain(block..block + 4).collect();
    let held = lru.len();
    let request = (Want::Dma32, 2, Mobility::Movable, Ctx::Normal);
    let attempt = || allocate_or_reclaim(&world.map, &world.zones, &caches, Some(0), request, || 0);

    let mut passes = 0;
    let found = page_cache_cpu::retry_while_reclaiming(attempt, || {
        passes += 1;
        let mut freed = 0;
        while freed < PASS {
            let Some(frame) = lru.pop_front() else { break };
            world.give(&caches, Some(0), frame);
            freed += 1;
        }
        freed
    }, || held);
    let (pfn, zone) = found
        .unwrap_or_else(|error| panic!("refused after {passes} passes with {} of {held} cache frames left: {error:?}", lru.len()));
    assert_eq!((zone, pfn, passes), (DMA32, block, 6), "the block and the passes it took");
    for frame in pfn..pfn + 4 {
        world.claim(frame);
    }
    world.check(&caches);
}

/// The waiting step's sources for `a_block_request_waits_for_the_pending_unmaps_that_form_its_block`:
/// empty page and block caches, and kernel unmaps pending over `pending`.
struct UnmapsOnly<'a> {
    world: &'a World,
    caches: &'a Caches,
    pending: std::cell::RefCell<Vec<u64>>,
    walks: std::cell::Cell<usize>,
}

impl page_cache_cpu::WaitingReclaim for UnmapsOnly<'_> {
    fn flush_unmaps(&self) -> usize {
        let pending = std::mem::take(&mut *self.pending.borrow_mut());
        for &frame in &pending {
            self.world.give(self.caches, Some(0), frame);
        }
        pending.len()
    }
    fn walk_pages(&self, _ask: usize) -> usize {
        self.walks.set(self.walks.get() + 1);
        0
    }
    fn walk_blocks(&self, _ask: usize) -> usize {
        self.walks.set(self.walks.get() + 1);
        0
    }
    fn listed(&self) -> usize {
        0
    }
    fn pending_unmaps(&self) -> usize {
        self.pending.borrow().len()
    }
}

/// DEV-281 (X), review of #3582: on x86 the frames that would form an
/// order-2 block can sit in the kernel windows' pending unmaps. With `DMA32`
/// at its `min` and 0 frames listed in the page and block caches, the first attempt's
/// shrinkers meet their target with 12 scattered slab frames whose buddies
/// stay in use and stop before the `kva-pending` shrinker; an aligned block
/// of four is pending unmap. The waiting step flushes the pending unmaps,
/// counts their frames as progress and serves the request from them, walking
/// no cache. Red at 0ace85f83, whose waiting step neither counted nor flushed
/// pending unmaps, so it refused the request with no pass.
#[test]
fn a_block_request_waits_for_the_pending_unmaps_that_form_its_block() {
    const SLAB: usize = 12;
    let world = one_zone(1024, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    let taken = take_all(&world, DMA32);
    let quads: Vec<u64> =
        taken.iter().copied().filter(|&pfn| pfn % 4 == 0 && (1..4).all(|i| taken.contains(&(pfn + i)))).collect();
    let min = world.zones.zone(DMA32).marks().min as usize;
    assert!(quads.len() > SLAB + 1 + min, "aligned blocks of four taken: {}", quads.len());
    for &quad in &quads[quads.len() - min..] {
        world.give(&caches, None, quad + 1);
    }
    let slab: Vec<u64> = quads[..SLAB].iter().map(|&quad| quad + 1).collect();
    let block = quads[SLAB];
    let reclaim = UnmapsOnly {
        world: &world,
        caches: &caches,
        pending: std::cell::RefCell::new((block..block + 4).collect()),
        walks: std::cell::Cell::new(0),
    };
    let request = (Want::Dma32, 2, Mobility::Movable, Ctx::Normal);
    let mut shrinks = 0;
    let found = page_cache_cpu::wait_for_reclaim(4, true, &reclaim, |shrink| {
        allocate_or_reclaim(&world.map, &world.zones, &caches, Some(0), request, || {
            if !shrink {
                return 0;
            }
            shrinks += 1;
            for &frame in &slab {
                world.give(&caches, Some(0), frame);
            }
            slab.len()
        })
    });
    let (pfn, zone) = found.unwrap_or_else(|error| {
        panic!("refused with {} frames pending unmap: {error:?}", reclaim.pending.borrow().len())
    });
    assert_eq!((zone, pfn, shrinks), (DMA32, block, 1), "the block the flushed unmaps formed");
    assert!(reclaim.pending.borrow().is_empty(), "the pending unmaps were flushed");
    assert_eq!(reclaim.walks.get(), 0, "no cache was walked once the flush formed the block");
    for frame in pfn..pfn + 4 {
        world.claim(frame);
    }
    world.check(&caches);
}

/// The slow path (7.2): with `DMA32` at its `min`, a shrinker that frees a
/// pair of buddy frames leaves them in this CPU's page cache, below its
/// `high`. The retry after reclaim still finds them, for a one-frame DMA
/// run (`alloc_run_or_reclaim`, the path of `dma::alloc`) and for an order-1
/// block (`allocate_or_reclaim`, the path of `alloc_pages`).
#[test]
fn frames_a_shrinker_frees_into_a_page_cache_serve_the_retry() {
    for block in [false, true] {
        let world = one_zone(1024, Mobility::Movable);
        let caches = Caches::new(1, [8, 8]);
        let mut taken = Vec::new();
        while let Some(pfn) = world.zones.zone(DMA32).alloc(&world.map, 0, Mobility::Movable, Ctx::Normal, false) {
            world.claim(pfn);
            taken.push(pfn);
        }
        let min = world.zones.zone(DMA32).marks().min;
        assert_eq!(world.zones.zone(DMA32).free_frames(), min);
        let pair = *taken.iter().find(|&&pfn| pfn % 2 == 0 && taken.contains(&(pfn + 1))).expect("two buddy frames taken");
        let mut runs = 0;
        let reclaim = || {
            runs += 1;
            world.give(&caches, Some(0), pair);
            world.give(&caches, Some(0), pair + 1);
            2
        };
        let found = if block {
            allocate_or_reclaim(&world.map, &world.zones, &caches, Some(0), (Want::Dma32, 1, Mobility::Movable, Ctx::Normal), reclaim)
        } else {
            page_cache_cpu::alloc_run_or_reclaim(&world.map, &world.zones, &caches, Some(0), Want::Dma32, 1, reclaim)
        };
        let (pfn, zone) = found.unwrap_or_else(|error| panic!("block {block}: the retry missed the reclaimed frames: {error:?}"));
        assert_eq!((zone, runs), (DMA32, 1), "block {block}");
        let frames = if block { 2 } else { 1 };
        for frame in pfn..pfn + frames {
            world.claim(frame);
        }
        world.check(&caches);
    }
}

/// A claimed block of order 2 from the zone.
fn claimed_block(world: &World) -> BlockLease {
    let pfn = world.zones.zone(DMA32).buddy.alloc(&world.map, 2, Mobility::Unmovable).unwrap();
    world.map.claim_block(pfn, 2, 1, 0, Mobility::Unmovable as u8).unwrap()
}

/// Block returns (4.3): a block whose third frame is mapped is refused as
/// `RefusedLiveLeaf`, and 0 of its frames reach a free list.
#[test]
fn a_block_with_a_mapped_frame_is_refused_whole() {
    let world = one_zone(1024, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    let lease = claimed_block(&world);
    let pfn = lease.pfn();
    assert_eq!(world.map.acquire_leaf(pfn + 2), Ok(LeafMappingClass::Owned));
    let free = world.zones.zone(DMA32).free_frames();
    assert_eq!(world.map.return_block(lease), Err(ReturnOutcome::RefusedLiveLeaf));
    assert_eq!(world.zones.zone(DMA32).free_frames(), free);
    for frame in pfn..pfn + 4 {
        assert_eq!(world.map.entry(frame).unwrap().state(), ST_ALLOCATED, "frame {frame:#x} did not move");
    }
    world.check(&caches);
}

/// Block returns (4.3): a mapping acquired between the return's two passes,
/// in each fixed order of the four steps. Exactly one side wins, and no
/// mapped frame reaches a free list.
#[test]
fn a_mapping_racing_a_block_return_has_one_winner() {
    // check (return), increment (acquire), transition (return), re-check (acquire)
    let world = one_zone(1024, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    let lease = claimed_block(&world);
    let (pfn, tail) = (lease.pfn(), lease.pfn() + 2);
    let checked = world.map.check_block(lease).expect("nothing is mapped yet");
    let ticket = world.map.leaf_observe(tail).expect("the tail is live");
    assert_eq!(world.map.leaf_count(&ticket), Ok(LeafStep::Counted));
    assert_eq!(world.map.transition_block(checked), Err(ReturnOutcome::RefusedLiveLeaf), "the return sees the mapping");
    assert_eq!(world.map.leaf_confirm(ticket, LeafStep::Counted), Ok(LeafMappingClass::Owned), "the mapping wins");
    assert_eq!(world.map.retire(pfn, world.map.current_generation(pfn)), ReturnOutcome::RefusedDoubleRelease, "a moved frame is not reused");
    // The two frames before the mapped one moved to free and leak with it.
    world.leaked.set(2);
    world.check(&caches);
    let free = world.zones.zone(DMA32).free_frames();
    assert_eq!(world.map.entry(tail).unwrap().state(), ST_ALLOCATED);
    assert_eq!(world.zones.zone(DMA32).free_frames(), free);

    // check (return), transition (return), increment (acquire): the return wins.
    let lease = claimed_block(&world);
    let (pfn, tail) = (lease.pfn(), lease.pfn() + 2);
    let checked = world.map.check_block(lease).unwrap();
    let (head, order) = world.map.transition_block(checked).expect("the return wins");
    assert!(world.map.leaf_observe(tail).is_err(), "the acquire backs out of a free frame");
    assert_eq!(world.map.leaf_refs(tail), 0);
    world.zones.zone(DMA32).free(&world.map, head, order);
    assert_eq!(head, pfn);
    world.check(&caches);
}

/// Frame returns (4.3, `retire` and each frame of `transition_block`): a
/// mapping acquire (observe, count, confirm) against a return (begin,
/// finish), in each of the 10 orders of those five steps. Exactly one side
/// wins: a frame the mapper owns stays allocated at its generation with one
/// reference, and a returned frame is free with 0 references.
#[test]
fn a_mapping_racing_a_frame_return_has_one_winner_in_10_orders() {
    let world = one_zone(1024, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    for first in 0..5 {
        for second in first + 1..5 {
            let order = format!("return steps at {first} and {second} of 5");
            let pfn = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Movable).unwrap();
            let generation = world.claim(pfn);
            let (mut ticket, mut counted, mut mapper) = (None, None, None);
            let (mut begun, mut returned) = (None, None);
            let mut mapper_steps = 0;
            for slot in 0..5 {
                if slot == first {
                    match world.map.free_begin(pfn, Some(generation)) {
                        Ok(step) => begun = Some(step),
                        Err(refused) => returned = Some(refused),
                    }
                } else if slot == second {
                    if let Some(step) = begun.take() {
                        returned = Some(world.map.free_finish(step));
                    }
                } else {
                    mapper_steps += 1;
                    match mapper_steps {
                        1 => match world.map.leaf_observe(pfn) {
                            Ok(observed) => ticket = Some(observed),
                            Err(_) => mapper = Some(false),
                        },
                        2 => {
                            if let Some(observed) = ticket.as_ref() {
                                counted = Some(world.map.leaf_count(observed).expect("a count of a tracked frame"));
                            }
                        }
                        _ => {
                            if let (Some(observed), Some(step)) = (ticket.take(), counted) {
                                mapper = Some(world.map.leaf_confirm(observed, step) == Ok(LeafMappingClass::Owned));
                            }
                        }
                    }
                }
            }
            let owned = mapper == Some(true);
            let freed = returned == Some(ReturnOutcome::Returned);
            assert!(owned != freed, "{order}: mapper owned {owned}, return {returned:?}");
            let meta = world.map.entry(pfn).unwrap();
            if owned {
                assert_eq!((meta.state(), meta.generation(), meta.leaf_refs()), (ST_ALLOCATED, generation, 1), "{order}");
                assert_eq!(world.map.decref_leaf(pfn), frame_meta::Decref::Last);
                assert_eq!(world.map.retire(pfn, generation), ReturnOutcome::Returned);
            } else {
                assert_eq!((meta.state(), meta.leaf_refs()), (frame_meta::ST_FREE, 0), "{order}");
            }
            world.zones.zone(DMA32).free(&world.map, pfn, 0);
        }
    }
    world.check(&caches);
}

/// A mapping acquire that observed a frame live, then stalled while the
/// frame was returned and handed to a new owner, does not attach to the new
/// allocation: its confirm fails and its count is backed out, whether the
/// new owner keeps the frame counted or marks it external. A frame marked
/// external is never given back.
#[test]
fn a_delayed_acquire_does_not_attach_to_the_next_allocation() {
    let world = one_zone(1024, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    for external in [false, true] {
        let pfn = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Movable).unwrap();
        let first = world.claim(pfn);
        let ticket = world.map.leaf_observe(pfn).expect("the frame is live");
        assert_eq!(world.map.retire(pfn, first), ReturnOutcome::Returned);
        let second = world.claim(pfn);
        if external {
            assert_eq!(world.map.mark_external(pfn), Ok(true));
        }
        let step = world.map.leaf_count(&ticket).expect("a count of a tracked frame");
        assert!(world.map.leaf_confirm(ticket, step).is_err(), "external {external}: the stale acquire attached");
        let meta = world.map.entry(pfn).unwrap();
        assert_eq!((meta.state(), meta.generation()), (ST_ALLOCATED, second));
        if external {
            assert_eq!(meta.leaf_refs(), frame_meta::LEAF_EXTERNAL);
            assert_eq!(world.map.retire(pfn, second), ReturnOutcome::RefusedLiveLeaf);
            assert_eq!((meta.state(), meta.leaf_refs()), (ST_ALLOCATED, frame_meta::LEAF_EXTERNAL));
            continue;
        }
        assert_eq!(meta.leaf_refs(), 0, "external {external}: the stale count was not backed out");
        assert_eq!(world.map.retire(pfn, second), ReturnOutcome::Returned);
        world.zones.zone(DMA32).free(&world.map, pfn, 0);
    }
    world.check(&caches);
}

/// Block returns (4.3): after `split_block`, a block lease rebuilt from the
/// head generation recorded before the split is refused as stale, so the
/// block cannot be returned twice; the per-frame leases return each frame.
#[test]
fn a_split_block_cannot_be_returned_as_a_block() {
    let world = one_zone(1024, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    let lease = claimed_block(&world);
    let (pfn, generation) = (lease.pfn(), lease.generation());
    let mut frames = Vec::new();
    world.map.split_block(lease, |frame, generation| frames.push((frame, generation))).unwrap();
    assert_eq!(frames.len(), 4);
    assert_eq!(world.map.return_block(BlockLease::forged(pfn, 2, generation)), Err(ReturnOutcome::RefusedStale));
    for (frame, generation) in frames {
        assert_eq!(world.map.retire(frame, generation), ReturnOutcome::Returned);
        world.zones.zone(DMA32).free(&world.map, frame, 0);
    }
    world.check(&caches);
}

/// Take frames of `zone` straight from its buddy, claimed, until it has `free`.
fn take_down_to(world: &World, zone: usize, free: u64) {
    while world.zones.zone(zone).free_frames() > free {
        let pfn = world.zones.zone(zone).buddy.alloc(&world.map, 0, Mobility::Movable).unwrap();
        world.claim(pfn);
    }
}

/// K5 PR 1 (anonymous fault-ahead): the frames a fault maps ahead of itself
/// come only from above each zone's low watermark plus its fallback reserve,
/// checked under the zone's lock, and the take refills no CPU's cache. A
/// refill moves `batch` frames toward `min` before any level is read, and a
/// frame that is then refused goes back to the cache with the rest, so the
/// zone stays below low while those frames sit in one CPU's cache.
#[test]
fn an_ahead_take_stops_at_low_and_refills_no_cache() {
    let world = one_zone(4096, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    let low = world.zones.zone(DMA32).marks().low;
    take_down_to(&world, DMA32, low + 3);
    let before = world.zones.holds.get();
    let mut out = [0u64; 15];
    let taken = page_cache_cpu::allocate_ahead(&world.map, &world.zones, &caches, Some(0), (Want::Any, Mobility::Movable, Ctx::Normal), &mut out);
    for &pfn in &out[..taken] {
        world.claim(pfn);
    }
    assert_eq!(
        (taken, world.zones.zone(DMA32).free_frames(), caches.cached()),
        (3, low, 0),
        "three frames down to low, none parked in a CPU cache"
    );
    assert_eq!(world.zones.holds.get() - before, 1, "one zone-lock hold for the run");
    let again = page_cache_cpu::allocate_ahead(&world.map, &world.zones, &caches, Some(0), (Want::Any, Mobility::Movable, Ctx::Normal), &mut out);
    assert_eq!((again, world.zones.zone(DMA32).free_frames(), caches.cached()), (0, low, 0), "at low: nothing more");
    world.check(&caches);
}

/// The same floor in fallback order: `NORMAL` at its low watermark gives 0
/// frames, and `DMA32` gives frames only down to its low watermark plus the
/// reserve it keeps against `NORMAL`'s fallback requests.
#[test]
fn an_ahead_take_keeps_each_zones_low_and_the_fallback_reserve() {
    let world = World::new(&[(GIB, GIB + 32 * MIB)]);
    world.seed(DMA32, BASE, BASE + 2048, Mobility::Movable);
    world.seed(NORMAL, BASE + 2048, BASE + 4096, Mobility::Movable);
    world.seal(2048);
    let caches = Caches::new(1, [8, 8]);
    let normal_low = world.zones.zone(NORMAL).marks().low;
    let (dma_low, reserve) = { let z = world.zones.zone(DMA32); (z.marks().low, z.reserve_frames()) };
    assert!(reserve > 0, "the fixture has a fallback reserve");
    take_down_to(&world, NORMAL, normal_low);
    take_down_to(&world, DMA32, dma_low + reserve + 2);
    let mut out = [0u64; 15];
    let taken = page_cache_cpu::allocate_ahead(&world.map, &world.zones, &caches, Some(0), (Want::Any, Mobility::Movable, Ctx::Normal), &mut out);
    for &pfn in &out[..taken] {
        world.claim(pfn);
    }
    assert_eq!(taken, 2, "two frames from DMA32 down to low plus reserve");
    assert!(out[..taken].iter().all(|&pfn| pfn < BASE + 2048), "the frames are DMA32's");
    assert_eq!(world.zones.zone(NORMAL).free_frames(), normal_low, "NORMAL keeps its low watermark");
    assert_eq!(world.zones.zone(DMA32).free_frames(), dma_low + reserve, "DMA32 keeps low plus reserve");
    assert_eq!(caches.cached(), 0);
    world.check(&caches);
}

/// Frames already in this CPU's cache serve the run first, without touching
/// the zone's free count, but only while the zone itself holds its floor.
/// The floor is read before any frame leaves the list: one hold of the
/// list and one of the zone's lock per take, above the floor and below it.
/// Taking each frame and then checking the zone, returning one that fails,
/// ends in the same counts, but holds both locks once per frame above the
/// floor and the list twice below it.
#[test]
fn an_ahead_take_uses_cached_frames_only_above_the_floor() {
    let world = one_zone(4096, Mobility::Movable);
    let caches = Caches::new(1, [8, 8]);
    let mut held = Vec::new();
    for _ in 0..5 {
        let pfn = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Movable).unwrap();
        world.claim(pfn);
        held.push(pfn);
    }
    for &pfn in &held {
        world.give(&caches, Some(0), pfn);
    }
    let free = world.zones.zone(DMA32).free_frames();
    let holds = || (caches.holds.get(), world.zones.holds.get());
    let mut out = [0u64; 3];
    let before = holds();
    let taken = page_cache_cpu::allocate_ahead(&world.map, &world.zones, &caches, Some(0), (Want::Any, Mobility::Movable, Ctx::Normal), &mut out);
    let after = holds();
    for &pfn in &out[..taken] {
        world.claim(pfn);
    }
    assert_eq!((taken, caches.cached(), world.zones.zone(DMA32).free_frames()), (3, 2, free), "three cached frames, the zone untouched");
    assert!(out.iter().all(|pfn| held.contains(pfn)));
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1), "one list hold and one zone-lock hold for the run");

    let low = world.zones.zone(DMA32).marks().low;
    take_down_to(&world, DMA32, low - 1);
    let before = holds();
    let taken = page_cache_cpu::allocate_ahead(&world.map, &world.zones, &caches, Some(0), (Want::Any, Mobility::Movable, Ctx::Normal), &mut out);
    let after = holds();
    assert_eq!((taken, caches.cached(), world.zones.zone(DMA32).free_frames()), (0, 2, low - 1), "below low: the cache is left alone");
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1), "below low: the floor is read before a frame leaves the list");
    world.check(&caches);
}
