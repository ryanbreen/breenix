//! Kernel stacks under unbounded process churn at a bounded live count
//! (DEV-274(2)). The all-rows bbench sitting hl-enospclatch-20261205-a made
//! about 25,700 processes with 13 to 20 alive at a time. From about 830 s of
//! uptime `clone` failed to get a kernel stack 84 times while `/proc/meminfo`
//! still read about 1.1 GB of 2 GB free.
//!
//! This drives the kernel's own `kstack_core.rs` over the stack window
//! (`kva_window.rs`, `kva_extent.rs`, `kva_map.rs`) and the kernel's own
//! frame allocator (`buddy.rs`, `zone.rs`, `page_cache_cpu.rs`,
//! `frame_meta.rs`), as `memory/kernel_stack.rs` does:
//! - a stack's frames come from `page_cache_cpu::allocate_or_reclaim`, in
//!   blocks of the order `kstack_core` asks for, unmovable, and are mapped
//!   into the stack window with an unmapped guard page below;
//! - a freed stack is unmapped, flushed at once (ARM64's policy), and each of
//!   its frames returned by its own lease to the freeing CPU's page cache, as
//!   `kva::flush_window` does through `deallocate_frame`.
//!
//! Around the stacks, the rest of the kernel holds order-0 frames that
//! outlive the processes that caused them, and gives them back in an order
//! unrelated to the order they were taken in:
//! - slab pages, unmovable, about 4% of RAM (`Slab:` read 49 to 86 MB in
//!   that sitting);
//! - file-cache pages, movable, about 35% of RAM (MemFree fell from 1.84 GB
//!   to 1.11 GB over the sitting and rose again after reclaim).
//! Each is modelled as a cache with a fixed cap that evicts a frame chosen by
//! the fixed seed, which is what least-recently-used eviction under a mixed
//! workload looks like by address. A reclaim pass at an allocation miss
//! evicts as many frames as the miss asked for, as the kernel's shrinkers
//! do. Memory in use stays bounded, and most of the zone stays free.
//!
//! The CPUs are simulated under a fixed schedule from a fixed seed: no
//! threads, no timing.

#![allow(dead_code)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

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
#[path = "../../../kernel/src/memory/kstack_core.rs"]
mod kstack_core;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kva_extent.rs"]
mod kva_extent;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kva_map.rs"]
mod kva_map;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kva_window.rs"]
mod kva_window;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/page_cache_cpu.rs"]
mod page_cache_cpu;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/zone.rs"]
mod zone;
#[path = "buddy/world.rs"]
mod world;

use buddy::Mobility;
use kmem_core::Ctx;
use kstack_core::{Geometry, Space, Stack};
use kva_extent::Allocation;
use kva_map::{Format, TableMemory, TablePages, X86};
use kva_window::{FlushPolicy, KernelTlb, Placement, Window, WindowId};
use world::{Caches, Rng, World, PAGE};
use zone::{Want, DMA32};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
/// The zone's first pfn: RAM from 1 GiB, as on ARM64 QEMU.
const BASE: u64 = GIB / PAGE;
/// ARM64's and x86 production's stacks, 128 KiB each.
const STACKS: Geometry = Geometry::new(128 << 10);
/// RAM in the zone: 64 MiB, 16,384 frames.
const RAM: u64 = 64 * MIB;
const FRAMES: u64 = RAM / PAGE;
/// The stack window's slots for that RAM (1 GiB at a 132 KiB stride).
const WINDOW_SLOTS: u64 = GIB / (128 * 1024 + 4096);
/// Processes created: past the 15,887 slots of the sitting's 2 GiB window,
/// and past this window's 7,943.
const CYCLES: u64 = 20_000;
/// The most processes alive at once.
const MAX_LIVE: usize = 20;
/// Unmovable order-0 frames each process holds while it lives (page tables
/// and its own kernel objects).
const PROCESS_FRAMES: usize = 16;
/// Slab pages each process adds to the slab cache.
const SLAB_PER_PROCESS: usize = 2;
/// File-cache pages each process adds to the file cache.
const FILE_PER_PROCESS: usize = 24;
/// The slab cache's cap: 4% of RAM.
const SLAB_CAP: usize = (FRAMES / 25) as usize;
/// The file cache's cap: 35% of RAM.
const FILE_CAP: usize = (FRAMES * 35 / 100) as usize;
const CPUS: usize = 2;

#[repr(C, align(4096))]
struct Page([AtomicU64; 512]);

/// Window table pages, addressed by physical address. Page 0 is not handed
/// out. The window keeps its tables when a stack is freed.
struct Tables {
    pages: Box<[Page]>,
    next: std::cell::Cell<usize>,
}

impl Tables {
    fn new(pages: usize) -> Self {
        let pages = (0..pages).map(|_| Page([const { AtomicU64::new(0) }; 512])).collect();
        Tables { pages, next: std::cell::Cell::new(1) }
    }

    fn page(&self) -> Option<u64> {
        let index = self.next.get();
        (index < self.pages.len()).then(|| {
            self.next.set(index + 1);
            index as u64 * PAGE
        })
    }
}

impl TableMemory for Tables {
    fn load(&self, table: u64, index: usize) -> u64 {
        self.pages[(table / PAGE) as usize].0[index].load(Ordering::Acquire)
    }
    fn store(&self, table: u64, index: usize, value: u64) {
        self.pages[(table / PAGE) as usize].0[index].store(value, Ordering::Release);
    }
    fn compare_exchange(&self, table: u64, index: usize, current: u64, new: u64) -> Result<u64, u64> {
        self.pages[(table / PAGE) as usize].0[index].compare_exchange(current, new, Ordering::AcqRel, Ordering::Acquire)
    }
    fn zero(&self, page: u64) {
        for entry in self.pages[(page / PAGE) as usize].0.iter() {
            entry.store(0, Ordering::Relaxed);
        }
    }
    fn publish_table(&self) {}
}

struct TableSource<'a>(&'a Tables);

impl TablePages for TableSource<'_> {
    fn allocate(&mut self) -> Option<u64> {
        self.0.page()
    }
    fn free(&mut self, _page: u64) {}
}

/// ARM64's kernel-unmap flush as the window sees it: per page, broadcast by
/// hardware. This model keeps no TLB, so the flush has no entry to drop.
struct Broadcast;

impl KernelTlb for Broadcast {
    const POLICY: FlushPolicy = FlushPolicy::Chunked;
    fn flush_pages(&mut self, _pages: &[u64]) {}
    fn flush_all(&mut self) {}
}

/// A kernel cache that outlives processes, with a cap, evicting a frame the
/// seed chooses.
struct KernelCache {
    frames: RefCell<Vec<u64>>,
    cap: usize,
}

impl KernelCache {
    fn new(cap: usize) -> Self {
        KernelCache { frames: RefCell::new(Vec::new()), cap }
    }

    fn len(&self) -> usize {
        self.frames.borrow().len()
    }
}

/// One machine: the stack window over x86 tables, and one `DMA32` zone of
/// `RAM`, seeded movable as the kernel seeds it, with two CPUs' page caches.
struct Machine {
    tables: Tables,
    root: u64,
    window: Window,
    _nodes: Vec<u64>,
    world: World,
    caches: Caches,
    slab: KernelCache,
    files: KernelCache,
    rng: RefCell<Rng>,
    /// The CPU the next allocation or free runs on.
    cpu: usize,
}

impl Machine {
    fn new() -> Machine {
        let tables = Tables::new(64);
        let root = tables.page().unwrap();
        let pdpt = tables.page().unwrap();
        let slot = 300;
        tables.store(root, slot, X86::table(pdpt));
        let id = WindowId::Stack;
        let placement = Placement { id, first_slot: slot, slots: 1, base: kva_window::slot_va(slot), bytes: id.bytes(RAM) };
        let mut window = Window::new(placement, id.shape().0);
        let mut nodes = vec![0u64; 1 << 16];
        unsafe { window.extents.add_nodes(nodes.as_mut_ptr() as *mut u8, nodes.len() * 8) };
        window.open().unwrap();

        let meta_bytes = (FRAMES * size_of::<frame_meta::FrameMeta>() as u64).next_multiple_of(PAGE);
        let world = World::new(&[(GIB, GIB + RAM + meta_bytes + 4 * MIB)]);
        world.seed(DMA32, BASE, BASE + FRAMES, Mobility::Movable);
        world.seal(0);
        let batch = page_cache_cpu::batch_for(FRAMES, CPUS);
        let caches = Caches::new(CPUS, [batch, batch]);
        Machine {
            tables,
            root,
            window,
            _nodes: nodes,
            world,
            caches,
            slab: KernelCache::new(SLAB_CAP),
            files: KernelCache::new(FILE_CAP),
            rng: RefCell::new(Rng(0x5eed_4b57_ac4c_0002)),
            cpu: 0,
        }
    }

    /// Return a claimed frame by its lease to this CPU's page cache, as
    /// `deallocate_frame` does.
    fn give(&self, pfn: u64) {
        self.world.give(&self.caches, Some(self.cpu), pfn);
    }

    /// Evict up to `frames` frames from `cache`, each chosen by the seed.
    fn evict(&self, cache: &KernelCache, frames: usize) -> usize {
        let mut evicted = 0;
        while evicted < frames {
            let pfn = {
                let mut held = cache.frames.borrow_mut();
                if held.is_empty() {
                    break;
                }
                let index = self.rng.borrow_mut().below(held.len() as u64) as usize;
                held.swap_remove(index)
            };
            self.give(pfn);
            evicted += 1;
        }
        evicted
    }

    /// Put `pfn` in `cache`, evicting first if it is full.
    fn cache_insert(&self, cache: &KernelCache, pfn: u64) {
        if cache.len() >= cache.cap {
            self.evict(cache, 1);
        }
        cache.frames.borrow_mut().push(pfn);
    }

    /// The shrinkers: evict `frames` from the file cache, then the slab.
    fn reclaim(&self, frames: usize) -> usize {
        let from_files = self.evict(&self.files, frames);
        from_files + self.evict(&self.slab, frames - from_files)
    }

    /// 2^`order` claimed frames of `class` on this CPU, through the kernel's
    /// slow path, whose reclaim step is `reclaim`. A block is claimed whole
    /// and split into per-frame leases, as `alloc_pages` and `split_block`
    /// do.
    fn take(&self, order: u8, class: Mobility) -> Option<u64> {
        let request = (Want::Any, order, class, Ctx::Normal);
        let (pfn, _) = page_cache_cpu::allocate_or_reclaim(&self.world.map, &self.world.zones, &self.caches, Some(self.cpu), request, || {
            self.reclaim(1 << order)
        })
        .ok()?;
        if order == 0 {
            self.world.claim(pfn);
        } else {
            let lease = self.world.map.claim_block(pfn, order, 1, 0, class as u8).unwrap_or_else(|_| panic!("a free block {pfn:#x} claims"));
            self.world.map.split_block(lease, |_, _| {}).unwrap_or_else(|_| panic!("block {pfn:#x} splits"));
        }
        Some(pfn)
    }

    /// Flush the window's pending unmaps and return each frame they held.
    fn flush(&mut self) {
        let batch = self.window.take_pending();
        let flushed = batch.flush::<X86, _, _>(&self.tables, self.root, &mut Broadcast);
        let mut freed = Vec::new();
        flushed.reclaim::<X86, _>(&self.tables, self.root, |pa, bytes| {
            for page in (pa..pa + bytes).step_by(PAGE as usize) {
                freed.push(page / PAGE);
            }
        });
        self.window.release(flushed).unwrap();
        for pfn in freed {
            self.give(pfn);
        }
    }

    /// Free frames: on the zone's lists and in the CPUs' caches.
    fn free_frames(&self) -> u64 {
        self.world.zones.zone(DMA32).free_frames() + self.caches.cached()
    }

    /// The largest order with a free block on the zone's lists, if any.
    fn largest_free_order(&self) -> Option<u8> {
        let zone = self.world.zones.zone(DMA32);
        (0..=buddy::MAX_ORDER)
            .rev()
            .find(|&order| Mobility::ALL.iter().any(|&class| zone.buddy.blocks(class, order) != 0))
    }
}

impl Space for Machine {
    type Error = &'static str;

    fn base(&self) -> u64 {
        self.window.placement.base
    }

    fn reserve_va(&mut self, len: u64) -> Result<Allocation, &'static str> {
        self.window.reserve(len, PAGE).map_err(|_| "no VA")
    }

    /// `pages` unmovable frames in blocks of 2^`order`, mapped in order: the
    /// page at offset `o` to frame `o / PAGE` of the blocks laid end to end.
    /// A block that cannot be had gives back the frames taken so far.
    fn back(&mut self, allocation: &Allocation, pages: usize, order: u8) -> Result<(), &'static str> {
        let block = 1usize << order;
        assert_eq!(pages % block, 0, "a stack is whole blocks");
        let mut frames = Vec::with_capacity(pages);
        for _ in 0..pages / block {
            match self.take(order, Mobility::Unmovable) {
                Some(pfn) => frames.extend(pfn..pfn + block as u64),
                None => {
                    for pfn in frames {
                        self.give(pfn);
                    }
                    return Err("no frames");
                }
            }
        }
        kva_map::map_range::<X86, _>(&self.tables, self.root, allocation.start, pages as u64 * PAGE, 3, |o| frames[(o / PAGE) as usize] * PAGE, &mut TableSource(&self.tables))
            .map(|_| ())
            .map_err(|_| "no tables")
    }

    fn release(&mut self, allocation: Allocation) {
        self.window.unmap::<X86, _>(&self.tables, self.root, &allocation, || 0).unwrap();
    }

    fn clear(&mut self, _: &Allocation) {}
}

/// A live process: its kernel stack and its own unmovable frames.
struct Process {
    stack: Stack,
    frames: Vec<u64>,
}

/// 20,000 processes, at most 20 alive, each spawned and reaped on a CPU the
/// seed chooses. 20,000 of 20,000 stack requests must succeed while most of the
/// zone is free. At the end the stacks given less those freed are the live ones, the
/// window holds only their slots, and the zone accounts for every frame.
#[test]
fn kernel_stacks_survive_process_churn_at_a_bounded_live_count() {
    let mut machine = Machine::new();
    let mut rng = Rng(0x5eed_4b57_ac4c_0001);
    let mut live: Vec<Process> = Vec::new();
    let (mut given, mut freed) = (0u64, 0u64);
    let mut min_free = u64::MAX;

    while given < CYCLES {
        machine.cpu = rng.below(CPUS as u64) as usize;
        let spawn = live.is_empty() || (live.len() < MAX_LIVE && rng.below(2) == 0);
        if spawn {
            let free = machine.free_frames();
            let stack = kstack_core::allocate(&mut machine, STACKS).unwrap_or_else(|error| {
                panic!(
                    "process {given}: no kernel stack ({error:?}) with {} live and {free} of {FRAMES} frames free \
                     ({} MiB of {} MiB); largest free block order {:?}",
                    live.len(),
                    free * PAGE / MIB,
                    RAM / MIB,
                    machine.largest_free_order(),
                )
            });
            given += 1;
            let frames = (0..PROCESS_FRAMES)
                .map(|n| machine.take(0, Mobility::Unmovable).unwrap_or_else(|| panic!("process {given}: no frame {n}")))
                .collect();
            for _ in 0..FILE_PER_PROCESS {
                let pfn = machine.take(0, Mobility::Movable).unwrap_or_else(|| panic!("process {given}: no file page"));
                machine.cache_insert(&machine.files, pfn);
            }
            for _ in 0..SLAB_PER_PROCESS {
                let pfn = machine.take(0, Mobility::Unmovable).unwrap_or_else(|| panic!("process {given}: no slab page"));
                machine.cache_insert(&machine.slab, pfn);
            }
            live.push(Process { stack, frames });
        } else {
            let process = live.swap_remove(rng.below(live.len() as u64) as usize);
            for &pfn in &process.frames {
                machine.give(pfn);
            }
            kstack_core::release(&mut machine, process.stack);
            machine.flush();
            freed += 1;
        }
        min_free = min_free.min(machine.free_frames());
    }

    assert!(given > WINDOW_SLOTS, "the churn did not pass the window's {WINDOW_SLOTS} slots");
    assert!(min_free * 2 > FRAMES, "the zone fell to {min_free} free frames: that is exhaustion, not churn");
    assert_eq!(given - freed, live.len() as u64, "stacks given less stacks freed is not the live count");
    assert_eq!(
        machine.window.extents.free_bytes(),
        machine.window.placement.bytes - live.len() as u64 * STACKS.stride(),
        "the window holds more than the live stacks' slots"
    );
    let (_free, _cached, allocated) = machine.world.check(&machine.caches);
    let expected = live.len() as u64 * (STACKS.pages() + PROCESS_FRAMES) as u64 + (machine.slab.len() + machine.files.len()) as u64;
    assert_eq!(allocated, expected, "allocated frames are not the live stacks', the live processes' and the caches'");
}
