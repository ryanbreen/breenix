//! E1-8 check-first cases for contiguous runs (E1 plan 5.1 and 5.6): what the
//! frame allocator can hand a device once the boot frontier has passed.
#![allow(dead_code)]

// The tests use the range set and the x86 builder, not the ARM64 map readers.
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
#[path = "../../../kernel/src/drivers/ahci/port_dma.rs"]
mod port_dma;

use buddy::Mobility;
use kmem_core::Ctx;
use world::{Rng, World};
use zone::DMA32;

const MIB: u64 = 1 << 20;
const PAGE: u64 = 4096;
const GIB: u64 = 1 << 30;

/// The frame allocator a device's run comes from.
trait Frames {
    /// One frame, if one is free.
    fn one(&mut self) -> Option<u64>;
    /// Return one frame.
    fn free(&mut self, pfn: u64);
    /// `count` physically contiguous frames; the first pfn.
    fn run(&mut self, count: usize) -> Option<u64>;
}

/// The pure buddy of one zone, with no watermark: the layer below the zone.
struct Pure(World);

impl Frames for Pure {
    fn one(&mut self) -> Option<u64> {
        let pfn = self.0.zones.zone(DMA32).buddy.alloc(&self.0.map, 0, Mobility::Movable)?;
        self.0.claim(pfn);
        Some(pfn)
    }

    fn free(&mut self, pfn: u64) {
        let generation = self.0.map.current_generation(pfn);
        assert_eq!(self.0.map.retire(pfn, generation), frame_meta::ReturnOutcome::Returned);
        self.0.zones.zone(DMA32).buddy.free(&self.0.map, pfn, 0);
    }

    fn run(&mut self, count: usize) -> Option<u64> {
        let base = self.0.zones.zone(DMA32).buddy.take_run(&self.0.map, count as u64, Mobility::Unmovable)?;
        for pfn in base..base + count as u64 {
            self.0.claim(pfn);
        }
        Some(base)
    }
}

/// The allocator under test, over the usable frames of `[base, base +
/// frames)` less the frame metadata carved from them.
fn subject(base: u64, frames: usize) -> impl Frames {
    let world = World::new(&[(base * PAGE, (base + frames as u64) * PAGE)]);
    world.seed_all(DMA32, Mobility::Movable);
    Pure(world)
}

/// Plan 11 (E1-8), check first: once the frontier has reached the end of a
/// 64 MiB map, a 2 MiB run must still come back when 512 naturally aligned
/// frames are returned in a random order. The frontier allocator cannot:
/// its only source of runs is the frontier, which is at the end. The case
/// runs below the zone layer, with no watermark.
#[test]
fn a_2mib_run_returns_after_the_frontier_passes_seed_e1080001() {
    let base = 1 << 18; // 1 GiB, as on the ARM64 rig
    let frames = (64 * MIB / PAGE) as usize;
    let mut allocator = subject(base, frames);
    let mut taken = Vec::new();
    while let Some(pfn) = allocator.one() {
        taken.push(pfn);
    }
    // The metadata takes one page per ENTRIES_PER_PAGE frames and a few
    // directory pages; twice the former bounds both (256 at 32-byte entries,
    // 512 at E3's 64-byte ones).
    let metadata = 2 * frames / frame_meta::ENTRIES_PER_PAGE;
    assert!(taken.len() > frames - metadata, "the map less its metadata is allocated");

    let run_start = base + 7 * 512;
    let mut back: Vec<u64> = taken.iter().copied().filter(|&pfn| (run_start..run_start + 512).contains(&pfn)).collect();
    assert_eq!(back.len(), 512);
    Rng(0xe108_0001).shuffle(&mut back);
    for pfn in back {
        allocator.free(pfn);
    }

    assert_eq!(allocator.run(512), Some(run_start), "the 512 returned frames are one aligned 2 MiB run");
}

/// The same 2 MiB run through the zone layer, with `min` frames also freed
/// elsewhere in the zone: it succeeds within the watermark, with no slow
/// path, and leaves exactly `min` free.
#[test]
fn the_2mib_run_through_the_zone_leaves_exactly_min_free_seed_e1080002() {
    let world = World::new(&[(GIB, GIB + 64 * MIB)]);
    world.seed_all(DMA32, Mobility::Movable);
    world.seal(0);
    let mut taken = Vec::new();
    while let Some(pfn) = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Movable) {
        world.claim(pfn);
        taken.push(pfn);
    }
    let min = world.zones.zone(DMA32).marks().min;
    let run_start = GIB / PAGE + 3 * 512;
    let mut rng = Rng(0xe108_0002);
    let mut back: Vec<u64> = taken.iter().copied().filter(|&pfn| (run_start..run_start + 512).contains(&pfn)).collect();
    let mut elsewhere: Vec<u64> = taken.iter().copied().filter(|&pfn| pfn >= run_start + 4 * 512).collect();
    rng.shuffle(&mut elsewhere);
    back.extend(elsewhere.into_iter().take(min as usize));
    rng.shuffle(&mut back);
    for pfn in back {
        let generation = world.map.current_generation(pfn);
        assert_eq!(world.map.retire(pfn, generation), frame_meta::ReturnOutcome::Returned);
        world.zones.zone(DMA32).free(&world.map, pfn, 0);
    }

    let run = world.zones.zone(DMA32).take_run(&world.map, 512, Mobility::Unmovable, Ctx::Normal, false);
    assert_eq!(run, Some(run_start), "the run is taken within the watermark");
    assert_eq!(world.zones.zone(DMA32).free_frames(), min, "the run leaves exactly min free");
}

/// Plan 11 (E1-8), check first: an exact run (5.6). The zone's free frames
/// are an order-1 block at pfn 0x102 and an order-0 block at 0x104, with
/// 0x101 and 0x105 allocated and no free order-2 block: 3 contiguous free
/// frames, not inside one aligned 4-frame block. That is RTL8139's 3-frame
/// receive buffer (`drivers/rtl8139.rs`, `RX_BUFFER_FRAMES`). A request
/// rounded to order 2 finds no block and fails; the exact-run search
/// returns 0x102-0x104 and leaves the rest of the zone as it was.
#[test]
fn three_free_frames_across_aligned_blocks_make_one_run() {
    let world = World::new(&[(0x10_0000, 0x20_0000)]);
    world.seed_all(DMA32, Mobility::Movable);
    let mut taken = Vec::new();
    while let Some(pfn) = world.zones.zone(DMA32).buddy.alloc(&world.map, 0, Mobility::Movable) {
        world.claim(pfn);
        taken.push(pfn);
    }
    for pfn in [0x102, 0x103, 0x104] {
        assert!(taken.contains(&pfn));
        let generation = world.map.current_generation(pfn);
        assert_eq!(world.map.retire(pfn, generation), frame_meta::ReturnOutcome::Returned);
        world.zones.zone(DMA32).buddy.free(&world.map, pfn, 0);
    }
    let mut free = Vec::new();
    world.zones.zone(DMA32).buddy.for_each_free(&world.map, |pfn, order, _| free.push((pfn, order)));
    free.sort_unstable();
    assert_eq!(free, [(0x102, 1), (0x104, 0)], "the fixture's free blocks");

    let run = world.zones.zone(DMA32).buddy.take_run(&world.map, 3, Mobility::Unmovable);
    assert_eq!(run, Some(0x102), "an exact 3-frame run");
    assert_eq!(world.zones.zone(DMA32).buddy.free_frames(), 0, "the run took exactly 3 frames");
    for pfn in taken.iter().copied().filter(|pfn| !(0x102..0x105).contains(pfn)) {
        assert_eq!(world.map.entry(pfn).unwrap().state(), frame_meta::ST_ALLOCATED, "{pfn:#x} is unchanged");
    }
}

/// Plan 11 (E1-8), check first: device limits. A two-zone map with free
/// frames in both zones, `DMA32` at 1 GiB and `NORMAL` at 5 GiB. An AHCI
/// port on an HBA without CAP.S64A is placed through the driver's own
/// placement (`drivers/ahci/port_dma.rs`) over the zoned allocator. Taking
/// any run, as `allocate_contiguous_frames` and then the driver's own
/// address test do, gets a `NORMAL` run, and the port is not attached. The
/// port must be attached, with its memory below 4 GiB.
#[test]
fn an_ahci_port_without_s64a_gets_memory_below_4gib() {
    const PORT_BYTES: u64 = 66 * PAGE;
    let world = World::new(&[(GIB, GIB + 8 * MIB), (5 * GIB, 5 * GIB + 8 * MIB)]);
    world.seed(DMA32, GIB / PAGE, GIB / PAGE + 1024, Mobility::Movable);
    world.seed(zone::NORMAL, 5 * GIB / PAGE, 5 * GIB / PAGE + 1024, Mobility::Movable);
    world.seal(1024);
    let given_back = std::cell::Cell::new(0);
    let placed = port_dma::place(
        0,
        PORT_BYTES,
        |frames, below_4g| {
            let want = if below_4g { zone::Want::Dma32 } else { zone::Want::Any };
            let (pfn, _) = zone::alloc_run(&world.map, &world.zones, want, frames as u64, Ctx::Normal).ok()?;
            (pfn..pfn + frames as u64).for_each(|frame| { world.claim(frame); });
            Some(pfn * PAGE)
        },
        |phys, frames| {
            given_back.set(frames);
            for pfn in phys / PAGE..phys / PAGE + frames as u64 {
                let generation = world.map.current_generation(pfn);
                assert_eq!(world.map.retire(pfn, generation), frame_meta::ReturnOutcome::Returned);
                let zone = world.map.entry(pfn).unwrap().zone() as usize;
                world.zones.zone(zone).free(&world.map, pfn, 0);
            }
        },
    );
    assert_eq!(given_back.get(), 0, "the port's run was given back: it was above 4 GiB");
    let phys = placed.expect("the port is attached");
    assert!(phys + PORT_BYTES <= 1 << 32, "the port's memory {phys:#x} is below 4 GiB");
}
