//! E1-7: span arenas, vmap allocations, the DMA bus-address check and the
//! layout routing (E1 plan 5.6, 6.1, 6.4, 6.5), driven through the kernel's
//! own `span_arena.rs`, `vmap.rs`, `dma_core.rs`, `kmem_core.rs` and E1-5's
//! window code over simulated page tables, frames and per-CPU TLBs.
//!
//! The CPUs are simulated under a fixed schedule: no threads, no timing.
//! The frames and kmem reports (#3714) run with this thread's heap served by
//! these layers, so a test sees what a report read leaves allocated.
#![feature(allocator_api)]
use std::alloc::{GlobalAlloc as _, Layout};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};

#[allow(dead_code)]
#[path = "../../../kernel/src/memory/dma_core.rs"]
mod dma_core;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/heap_index.rs"]
mod heap_index;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kmem_core.rs"]
mod kmem_core;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kva_extent.rs"]
mod kva_extent;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kva_map.rs"]
mod kva_map;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kva_window.rs"]
mod kva_window;
#[path = "../../../kernel/src/memory/large_check.rs"]
mod large_check;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/span_arena.rs"]
mod span_arena;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/tlb_request.rs"]
mod tlb_request;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/vmap.rs"]
mod vmap;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/slab_cache.rs"]
mod slab_cache;
#[path = "kmem_front/sim.rs"]
mod sim;
#[path = "../../../kernel/src/memory/frame_census.rs"]
mod frame_census;
#[allow(dead_code)]
#[path = "../../../kernel/src/fs/procfs/report.rs"]
mod report;
/// `crate::fs::procfs::report`, as the kernel's census names it.
mod fs {
    pub mod procfs {
        pub(crate) use crate::report;
    }
}

extern crate alloc;

use kmem_core::{AllocError, Cpu, Ctx, Drain, Front, Large, Layer, Miss, Pool, Reclaim, ReclaimCtx, Registry, Shrinker, Small, Stats};
use kva_extent::Allocation;
use kva_map::{Format, TableMemory, TablePages, Walk, X86};
use kva_window::{Placement, Window, WindowId};
use sim::SimLock;
use span_arena::{Arena, Unmapped, SPAN_BYTES};

const PAGE: u64 = 4096;

#[repr(C, align(4096))]
struct Page([AtomicU64; 512]);

/// Physical pages, addressed by physical address in one host allocation:
/// table pages and data frames alike, so a frame's bytes can be read where
/// a CPU would read them. Page 0 is not handed out.
struct Phys {
    pages: Box<[Page]>,
    next: Cell<usize>,
}

impl Phys {
    fn new(pages: usize) -> Self {
        let pages = (0..pages).map(|_| Page([const { AtomicU64::new(0) }; 512])).collect();
        Phys { pages, next: Cell::new(1) }
    }

    fn page(&self) -> u64 {
        let index = self.next.get();
        assert!(index < self.pages.len(), "fixture out of pages");
        self.next.set(index + 1);
        index as u64 * PAGE
    }

    fn bytes(&self, pa: u64) -> *mut u8 {
        self.pages[(pa / PAGE) as usize].0.as_ptr() as *mut u8
    }
}

impl TableMemory for Phys {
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

/// Table pages from the same physical pages.
struct TableSource<'a>(&'a Phys);

impl TablePages for TableSource<'_> {
    fn allocate(&mut self) -> Option<u64> {
        Some(self.0.page())
    }
    fn free(&mut self, _page: u64) {}
}

/// One CPU's TLB, following Intel SDM vol. 3A §4.10.4.1 with CR4.PGE set:
/// window leaves are global, so only `invlpg` or a PGE toggle drops them.
#[derive(Default)]
struct FakeTlb {
    entries: HashMap<u64, u64>,
}

impl tlb_request::TlbOps for FakeTlb {
    fn invlpg(&mut self, va: u64) {
        self.entries.remove(&(va & !(PAGE - 1)));
    }
    fn reload_cr3(&mut self) {}
    fn toggle_global_pages(&mut self) {
        self.entries.clear();
    }
    fn release_root(&mut self, _root: u64) {}
}

/// The CPUs as the x86 kernel-unmap shootdown reaches them.
struct FixtureCpus<'a> {
    tlbs: &'a mut [FakeTlb],
}

impl FixtureCpus<'_> {
    fn run(tlb: &mut FakeTlb, request: tlb_request::Request) {
        let (kind, arg) = tlb_request::encode(request);
        // SAFETY: the page list a request names outlives the flush call.
        unsafe { tlb_request::execute(kind, arg, tlb) };
    }
}

impl tlb_request::Shootdown for FixtureCpus<'_> {
    fn here(&mut self, request: tlb_request::Request) {
        Self::run(&mut self.tlbs[0], request);
    }
    fn others(&mut self, request: tlb_request::Request) {
        for tlb in self.tlbs[1..].iter_mut() {
            Self::run(tlb, request);
        }
    }
}

/// The frame `va` translates to through the tables, if any.
fn translate(phys: &Phys, root: u64, va: u64) -> Option<u64> {
    let Walk::Table(table) = kva_map::walk::<X86, _>(phys, root, va & !(PAGE - 1), 3) else {
        return None;
    };
    let leaf = phys.load(table, kva_map::index(va, 3));
    X86::is_valid(leaf).then(|| X86::address(leaf))
}

/// A kernel half with one window open in PML4 slot `slot`, over x86 tables
/// and 4 CPUs, and a frame allocator that hands out the frames in `pool` in
/// a fixed scattered order.
struct World {
    phys: Phys,
    root: u64,
    window: RefCell<Window>,
    _nodes: Vec<u64>,
    tlbs: RefCell<Vec<FakeTlb>>,
    pool: RefCell<Vec<u64>>,
    /// Frames handed out, and frames given back after a flush.
    taken: RefCell<Vec<u64>>,
    offered: RefCell<Vec<u64>>,
}

impl World {
    fn new(id: WindowId, slot: usize, frames: usize) -> World {
        let phys = Phys::new(frames + 64);
        let root = phys.page();
        let pdpt = phys.page();
        phys.store(root, slot, X86::table(pdpt));
        let placement = Placement { id, first_slot: slot, slots: 1, base: kva_window::slot_va(slot), bytes: 1 << 30 };
        let mut window = Window::new(placement, id.shape().0);
        let mut nodes = vec![0u64; 4096];
        unsafe { window.extents.add_nodes(nodes.as_mut_ptr() as *mut u8, nodes.len() * 8) };
        window.open().unwrap();
        // Frames from the fixture's pages, taken in an order that is not
        // ascending (seed 0x7e1), so consecutive pages get scattered frames.
        let mut pool: Vec<u64> = (0..frames).map(|_| phys.page()).collect();
        let mut seed = 0x7e1u64;
        for i in (1..pool.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            pool.swap(i, (seed % (i as u64 + 1)) as usize);
        }
        World {
            phys,
            root,
            window: RefCell::new(window),
            _nodes: nodes,
            tlbs: RefCell::new((0..4).map(|_| FakeTlb::default()).collect()),
            pool: RefCell::new(pool),
            taken: RefCell::new(Vec::new()),
            offered: RefCell::new(Vec::new()),
        }
    }

    fn take_frames(&self, count: u64) -> Result<Vec<u64>, &'static str> {
        let mut pool = self.pool.borrow_mut();
        if (pool.len() as u64) < count {
            return Err("no frames");
        }
        let frames: Vec<u64> = (0..count).map(|_| pool.pop().unwrap()).collect();
        self.taken.borrow_mut().extend(&frames);
        Ok(frames)
    }

    /// Each CPU reads each page of `[va, va + len)`, caching its translation.
    fn touch(&self, va: u64, len: u64) {
        for tlb in self.tlbs.borrow_mut().iter_mut() {
            for page in (va..va + len).step_by(PAGE as usize) {
                if let Some(pa) = translate(&self.phys, self.root, page) {
                    tlb.entries.insert(page, pa);
                }
            }
        }
    }

    /// Flush the window's pending unmaps with x86's kernel-unmap flush on
    /// each CPU, then give back their frames and VA. Returns the frames.
    fn flush(&self) -> usize {
        let mut window = self.window.borrow_mut();
        let batch = window.take_pending();
        let mut tlbs = self.tlbs.borrow_mut();
        let mut tlb = tlb_request::KernelUnmap(FixtureCpus { tlbs: &mut tlbs });
        let flushed = batch.flush::<X86, _, _>(&self.phys, self.root, &mut tlb);
        let mut frames = 0;
        flushed.reclaim::<X86, _>(&self.phys, self.root, |pa, bytes| {
            assert_eq!(bytes, PAGE);
            for (cpu, tlb) in tlbs.iter().enumerate() {
                assert!(!tlb.entries.values().any(|&cached| cached == pa), "CPU {cpu} still reaches frame {pa:#x} as it is offered back");
            }
            self.offered.borrow_mut().push(pa);
            frames += 1;
        });
        window.release(flushed).unwrap();
        frames
    }

    /// Map a span: 2 MiB of the span window, 512 scattered frames, and a
    /// host buffer, 2 MiB aligned, for the bytes the arena writes.
    fn map_span(&self) -> Unmapped<(Allocation, usize)> {
        let span = SPAN_BYTES as u64;
        let allocation = self.window.borrow_mut().reserve(span, span).unwrap();
        let frames = self.take_frames(span / PAGE).unwrap();
        kva_map::map_range::<X86, _>(&self.phys, self.root, allocation.start, span, 3, |o| frames[(o / PAGE) as usize], &mut TableSource(&self.phys))
            .unwrap();
        self.touch(allocation.start, span);
        let layout = Layout::from_size_align(SPAN_BYTES, SPAN_BYTES).unwrap();
        let host = unsafe { std::alloc::alloc(layout) };
        Unmapped { base: NonNull::new(host).unwrap(), token: (allocation, host as usize), unmapped_pages: 0 }
    }

    fn unmap_span(&self, span: Unmapped<(Allocation, usize)>) {
        let (allocation, host) = span.token;
        assert_eq!(host, span.base.as_ptr() as usize);
        self.window.borrow_mut().unmap::<X86, _>(&self.phys, self.root, &allocation, || 0).unwrap();
        unsafe { std::alloc::dealloc(host as *mut u8, Layout::from_size_align(SPAN_BYTES, SPAN_BYTES).unwrap()) };
    }
}

type SpanArena = Arena<(Allocation, usize)>;

/// Allocate `layout` from `arena`, mapping a span when it needs one.
fn span_alloc(world: &World, arena: &mut SpanArena, layout: Layout, mapped: &mut usize) -> NonNull<u8> {
    match arena.allocate(layout) {
        Ok(ptr) => ptr,
        Err(span_arena::Miss::NeedSpan) => {
            *mapped += 1;
            let span = world.map_span();
            unsafe { arena.adopt(span.base, span.token, layout) }.ok().unwrap()
        }
        Err(miss) => panic!("{miss:?}"),
    }
}

/// Span lifecycle (6.4): a span is mapped only when no span fits, a span
/// whose last block is freed is unmapped except one empty span the arena
/// keeps, and an unmapped span's frames are offered back only after the
/// flush, when no CPU's TLB still reaches them.
#[test]
fn spans_are_mapped_on_demand_unmapped_when_empty_and_freed_after_the_flush() {
    let world = World::new(WindowId::Span, 300, 3 * 512);
    let mut arena = SpanArena::new(0);
    let block = Layout::from_size_align(300 << 10, 4096).unwrap();
    let mut mapped = 0;
    let first: Vec<NonNull<u8>> = (0..6).map(|_| span_alloc(&world, &mut arena, block, &mut mapped)).collect();
    assert_eq!(mapped, 1, "six 300 KiB blocks fit one span");
    let second: Vec<NonNull<u8>> = (0..3).map(|_| span_alloc(&world, &mut arena, block, &mut mapped)).collect();
    assert_eq!((mapped, arena.spans()), (2, 2), "a span is mapped when no span fits");
    let base = |ptr: NonNull<u8>| ptr.as_ptr() as usize & !(SPAN_BYTES - 1);
    assert!(first.iter().all(|&ptr| base(ptr) == base(first[0])) && base(second[0]) != base(first[0]));
    for &ptr in first.iter().chain(&second) {
        assert_eq!(ptr.as_ptr() as usize % 4096, 0);
        assert_eq!(unsafe { span_arena::owner::<(Allocation, usize)>(ptr) }, 0, "a block names its arena");
    }

    // The second span empties first and is kept.
    for &ptr in &second {
        assert!(unsafe { arena.free(ptr, block.size()) }.unwrap().is_none(), "the arena's only empty span was unmapped");
    }
    assert!(arena.has_retained());
    // The first span empties too; the arena keeps one empty span already.
    let mut unmapped = None;
    for &ptr in &first {
        if let Some(span) = unsafe { arena.free(ptr, block.size()) }.unwrap() {
            assert!(unmapped.is_none());
            unmapped = Some(span);
        }
    }
    let span = unmapped.expect("the second empty span is given back");
    assert_eq!(span.base.as_ptr() as usize, base(first[0]));
    assert_eq!(arena.spans(), 1);
    let frames: HashSet<u64> = (0..512).filter_map(|page| translate(&world.phys, world.root, span.token.0.start + page * PAGE)).collect();
    assert_eq!(frames.len(), 512);
    world.unmap_span(span);
    assert!(world.offered.borrow().is_empty(), "frames were offered back before the flush");
    assert_eq!(world.flush(), 512);
    let offered: HashSet<u64> = world.offered.borrow().iter().copied().collect();
    assert_eq!(offered, frames, "the unmapped span's frames, and only those, come back after the flush");

    // The kept span serves the next request without a new mapping.
    let again = span_alloc(&world, &mut arena, block, &mut mapped);
    assert_eq!((mapped, base(again)), (2, base(second[0])));
    // A free with a size the block does not hold is refused, and the block stays live.
    assert!(unsafe { arena.free(again, 4096) }.is_err());
    assert!(unsafe { arena.free(again, block.size()) }.unwrap().is_none());
}

/// A suite's memory reading gives back each arena's kept empty span
/// (DEV-141(3)): the processes and gui-apps suites each left one, 512 pages
/// short with about 100 KiB more live. A span holding a live block stays, so
/// a leak in it still counts. An unmap that cannot run now (its window busy)
/// leaves the span kept and the release incomplete, so the reading waits.
#[test]
fn a_reading_release_gives_back_the_kept_span_and_keeps_a_live_one() {
    let world = World::new(WindowId::Span, 300, 3 * 512);
    let mut arena = SpanArena::new(0);
    let block = Layout::from_size_align(300 << 10, 4096).unwrap();
    let mut mapped = 0;
    let first: Vec<NonNull<u8>> = (0..6).map(|_| span_alloc(&world, &mut arena, block, &mut mapped)).collect();
    let peak: Vec<NonNull<u8>> = (0..3).map(|_| span_alloc(&world, &mut arena, block, &mut mapped)).collect();
    assert_eq!((mapped, arena.spans()), (2, 2));
    // The suite's peak passes; its span empties and the arena keeps it.
    for &ptr in &peak {
        assert!(unsafe { arena.free(ptr, block.size()) }.unwrap().is_none());
    }
    assert!(arena.has_retained());
    let kept = peak[0].as_ptr() as usize & !(SPAN_BYTES - 1);

    // The window's lock is busy: the span is kept again, and the release
    // says it was incomplete.
    let mut tried = 0;
    let complete = arena.release_retained(|span| {
        tried += 1;
        Err(span)
    });
    assert!(!complete, "a release that left the kept span was reported complete");
    assert_eq!((tried, arena.spans()), (1, 2));
    assert!(arena.has_retained(), "a span whose unmap could not run was lost from the arena");

    // With the window free, the kept span goes and its frames come back
    // after the flush; the span with live blocks stays, and so do its bytes.
    unsafe { first[0].as_ptr().write_bytes(0x5a, block.size()) };
    let mut released = Vec::new();
    let complete = arena.release_retained(|span| {
        released.push(span.base.as_ptr() as usize);
        world.unmap_span(span);
        Ok(())
    });
    assert!(complete);
    assert_eq!(released, [kept], "the release gave back a span other than the kept one");
    assert_eq!((arena.spans(), arena.has_retained()), (1, false));
    assert_eq!(world.flush(), 512, "the kept span's frames did not come back");
    assert!(unsafe { std::slice::from_raw_parts(first[0].as_ptr(), block.size()) }.iter().all(|&byte| byte == 0x5a));

    // With no kept span the release is complete and calls no unmap. A span
    // holding one live block is not given back, so live growth in it counts.
    for &ptr in &first[1..] {
        assert!(unsafe { arena.free(ptr, block.size()) }.unwrap().is_none());
    }
    assert!(arena.release_retained(|_| panic!("a span with a live block was released")));
    assert_eq!(arena.spans(), 1);
    assert!(unsafe { arena.free(first[0], block.size()) }.unwrap().is_none());
    assert!(arena.has_retained(), "the emptied span is the arena's kept span again");

    // The arena's only span goes too when it is empty: a kept span is
    // capacity a later block fills without mapping a frame, so a release
    // that kept it would not be complete (#3421's rule, the review of #3426).
    let only = first[0].as_ptr() as usize & !(SPAN_BYTES - 1);
    let mut released = Vec::new();
    let complete = arena.release_retained(|span| {
        released.push(span.base.as_ptr() as usize);
        world.unmap_span(span);
        Ok(())
    });
    assert!(complete);
    assert_eq!(released, [only], "the arena's only empty span was kept through the release");
    assert_eq!((arena.spans(), arena.has_retained()), (0, false));
    assert_eq!(world.flush(), 512, "the only span's frames did not come back");
}

/// The review of #3426: with an arena's only empty span kept through the
/// before reading, a suite could fill it with a 2 MiB leak, then map a
/// second span for scratch and free it. The after reading gives the scratch
/// span back, so both readings would hold one span and the leak would pass.
/// Each kept empty span goes at each reading, so the leak's span is one the
/// before reading did not hold: 512 pages short.
#[test]
fn a_leak_filling_the_kept_span_reads_a_span_short() {
    let world = World::new(WindowId::Span, 300, 3 * 512);
    let mut arena = SpanArena::new(0);
    let block = Layout::from_size_align(300 << 10, 4096).unwrap();
    let mut mapped = 0;
    let early = span_alloc(&world, &mut arena, block, &mut mapped);
    assert!(unsafe { arena.free(early, block.size()) }.unwrap().is_none());
    assert_eq!((arena.spans(), arena.has_retained()), (1, true));

    // The before reading.
    let release = |arena: &mut SpanArena| {
        arena.release_retained(|span| {
            world.unmap_span(span);
            Ok(())
        })
    };
    assert!(release(&mut arena));
    let spans_before = arena.spans();
    world.flush();

    // The suite: six 300 KiB blocks it does not free fill a span, then three
    // scratch blocks map a second span and are freed.
    let _leak: Vec<NonNull<u8>> = (0..6).map(|_| span_alloc(&world, &mut arena, block, &mut mapped)).collect();
    let scratch: Vec<NonNull<u8>> = (0..3).map(|_| span_alloc(&world, &mut arena, block, &mut mapped)).collect();
    for &ptr in &scratch {
        assert!(unsafe { arena.free(ptr, block.size()) }.unwrap().is_none());
    }

    // The after reading.
    assert!(release(&mut arena));
    assert_eq!(
        arena.spans(),
        spans_before + 1,
        "a 2 MiB leak in the span the before reading kept read as no growth"
    );
}

/// A span block with a free block after it grows and shrinks in place
/// through its arena, keeping its bytes (6.4, 6.6).
#[test]
fn a_span_block_resizes_in_place() {
    let world = World::new(WindowId::Span, 301, 512);
    let mut arena = SpanArena::new(0);
    let mut mapped = 0;
    let layout = Layout::from_size_align(8192, 8).unwrap();
    let ptr = span_alloc(&world, &mut arena, layout, &mut mapped);
    unsafe { ptr.as_ptr().write_bytes(0x5a, 8192) };
    assert!(unsafe { arena.resize(ptr, 8192, 256 << 10) }.unwrap(), "a block with room after it did not grow");
    assert!(unsafe { arena.resize(ptr, 256 << 10, 12 << 10) }.unwrap());
    let bytes = unsafe { std::slice::from_raw_parts(ptr.as_ptr(), 8192) };
    assert!(bytes.iter().all(|&byte| byte == 0x5a));
    assert!(unsafe { arena.free(ptr, 12 << 10) }.unwrap().is_none());
    assert_eq!(mapped, 1);
}

// Pressure (7.2 step 2): one world per test thread, reached from the drain
// and shrinker hooks, which are plain functions.
thread_local! {
    static PRESSURE: Cell<Option<&'static Pressure>> = const { Cell::new(None) };
}

/// Two CPUs' span arenas behind simulated locks, over one span window.
struct Pressure {
    world: World,
    arenas: [SimLock<SpanArena>; 2],
}

fn pressure() -> &'static Pressure {
    PRESSURE.with(Cell::get).unwrap()
}

/// The span arenas' step-2 drain, as `large.rs` runs it: each arena's kept
/// empty span back to the window, skipping an arena whose lock is busy. On
/// x86 the frames wait for the flush, so it reports 0 free yet.
fn drain_spans() -> usize {
    let p = pressure();
    for arena in &p.arenas {
        let Some(mut arena) = arena.try_lock() else { continue };
        if let Some(span) = arena.take_retained() {
            p.world.unmap_span(span);
        }
    }
    0
}

/// x86's `kva-pending` shrinker: flush the window's pending unmaps.
fn pending_count() -> usize {
    (pressure().world.window.borrow().extents.retired_bytes() / PAGE) as usize
}

fn pending_scan(_target: usize, _ctx: ReclaimCtx) -> usize {
    pressure().world.flush()
}

static SPAN_DRAIN: Drain = Drain::new("span-empty", drain_spans);
static PENDING: Shrinker = Shrinker::new("kva-pending", 20, pending_count, pending_scan);

/// A pool with no memory: the frame request comes from outside the front.
struct NoPool;

impl Pool for NoPool {
    fn take(&self, _: Layout, _: bool) -> Result<NonNull<u8>, Miss> {
        Err(Miss::Exhausted)
    }
    fn contains(&self, _: NonNull<u8>) -> bool {
        false
    }
    unsafe fn give(&self, _: NonNull<u8>) {}
    unsafe fn resize(&self, _: NonNull<u8>, _: usize) -> bool {
        false
    }
}

/// Span and vmap layers with no memory.
struct NoLarge;

impl Large for NoLarge {
    fn take(&self, _: Layout, _: Ctx) -> Result<NonNull<u8>, AllocError> {
        Err(AllocError::NO_FRAME)
    }
    fn contains(&self, _: NonNull<u8>) -> bool {
        false
    }
    unsafe fn give(&self, _: NonNull<u8>, _: Layout) {}
    unsafe fn resize(&self, _: NonNull<u8>, _: Layout, _: usize, _: Ctx) -> Result<NonNull<u8>, AllocError> {
        Err(AllocError::NO_FRAME)
    }
}

/// A slab layer with no magazines to drain.
struct NoSmall;

impl Small for NoSmall {
    fn serves(&self, _: Layout) -> bool {
        false
    }
    fn take(&self, _: Layout, _: bool) -> Result<NonNull<u8>, Miss> {
        Err(Miss::Exhausted)
    }
    unsafe fn give(&self, _: NonNull<u8>, _: Layout) {}
    fn same_object(&self, _: Layout, _: Layout) -> bool {
        false
    }
    fn drain_own(&self, _: bool) {}
    fn drain(&self, _: usize) -> bool {
        true
    }
    fn cpus(&self) -> usize {
        2
    }
    fn release_freed(&self, _: usize) -> usize {
        0
    }
}

struct SimCpu;

impl Cpu for SimCpu {
    fn in_interrupt(&self) -> bool {
        false
    }
    fn id(&self) -> usize {
        0
    }
    fn masked<R>(&self, f: impl FnOnce() -> R) -> R {
        f()
    }
}

/// Pressure across CPUs (7.2 step 2): the frame allocator is empty, and the
/// only free memory is CPU 1's kept empty span. A frame request on CPU 0
/// runs the slow path, which unmaps that span through the registered drain,
/// and the `kva-pending` shrinker's flush then offers its 512 frames back.
/// With CPU 1's arena lock held under the fixed schedule, the drain skips it
/// without waiting and the span stays.
#[test]
fn the_slow_path_unmaps_each_cpus_kept_span_and_frees_its_frames_after_the_flush() {
    for held in [false, true] {
        let p: &'static Pressure = Box::leak(Box::new(Pressure {
            world: World::new(WindowId::Span, 302, 512),
            arenas: [SimLock::new(SpanArena::new(0)), SimLock::new(SpanArena::new(1))],
        }));
        PRESSURE.with(|cell| cell.set(Some(p)));
        {
            let mut arena = p.arenas[1].lock();
            let mut mapped = 0;
            let block = Layout::from_size_align(64 << 10, 8).unwrap();
            let ptr = span_alloc(&p.world, &mut arena, block, &mut mapped);
            assert!(unsafe { arena.free(ptr, block.size()) }.unwrap().is_none());
            assert!(arena.has_retained() && p.world.pool.borrow().is_empty(), "the frame allocator is empty");
        }
        if held {
            p.arenas[1].hold_elsewhere(None);
        }
        let (shrinkers, reclaim, stats) = (Registry::new(), Reclaim::new(), Stats::new());
        shrinkers.register_drain(&SPAN_DRAIN);
        shrinkers.register(&PENDING);
        let front = Front { large: &NoLarge, reserve: &NoPool, small: &NoSmall, shrinkers: &shrinkers, reclaim: &reclaim, stats: &stats };
        let freed = front.reclaim_frames(1, &SimCpu);
        if held {
            assert_eq!((freed, p.arenas[1].waits()), (0, 0), "a held arena lock was waited for or its span taken");
            assert_eq!(p.arenas[1].try_locks(), 1, "the drain tried CPU 1's arena once");
            assert!(p.world.offered.borrow().is_empty());
        } else {
            assert_eq!(freed, 512, "the slow path did not give the kept span's frames back");
            let offered: HashSet<u64> = p.world.offered.borrow().iter().copied().collect();
            let taken: HashSet<u64> = p.world.taken.borrow().iter().copied().collect();
            assert_eq!(offered, taken);
            assert!(!p.arenas[1].lock().has_retained());
        }
    }
}

/// The vmap window as `vmap.rs` reaches it, over the world's tables.
struct HostVmap<'a>(&'a World);

impl vmap::Space for HostVmap<'_> {
    type Error = &'static str;

    fn reserve(&mut self, len: u64, align: u64) -> Result<Allocation, &'static str> {
        self.0.window.borrow_mut().reserve(len, align).map_err(|_| "no VA")
    }
    fn extend(&mut self, allocation: &Allocation, extra: u64) -> Option<Allocation> {
        self.0.window.borrow_mut().extend(allocation, extra).ok()
    }
    fn settle(&mut self) {
        self.0.window.borrow_mut().settle();
    }
    fn retract(&mut self, allocation: &Allocation, extra: u64) -> Allocation {
        self.0.window.borrow_mut().retract(allocation, extra).unwrap()
    }
    fn map_fresh(&mut self, allocation: &Allocation, offset: u64, len: u64) -> Result<(), &'static str> {
        let frames = self.0.take_frames(len / PAGE)?;
        let world = self.0;
        kva_map::map_range::<X86, _>(&world.phys, world.root, allocation.start + offset, len, 3, |o| frames[(o / PAGE) as usize], &mut TableSource(&world.phys))
            .map(|_| ())
            .map_err(|_| "map")
    }
    fn map_moved(&mut self, from: &Allocation, to: &Allocation, moved: u64) -> Result<(), &'static str> {
        let frames = self.0.take_frames((to.len - moved) / PAGE)?;
        let world = self.0;
        kva_window::remap::<X86, _>(&world.phys, world.root, from, to, moved, |o| frames[((o - moved) / PAGE) as usize], &mut TableSource(&world.phys))
            .map(|_| ())
            .map_err(|_| "remap")
    }
    fn forward(&mut self, allocation: Allocation) {
        let world = self.0;
        world.window.borrow_mut().forward::<X86, _>(&world.phys, world.root, &allocation, || 0).unwrap();
    }
    fn release(&mut self, allocation: Allocation) {
        let world = self.0;
        world.window.borrow_mut().unmap::<X86, _>(&world.phys, world.root, &allocation, || 0).unwrap();
    }
}

/// The frames backing `[va, va + len)`, page by page.
fn frames_of(world: &World, va: u64, len: u64) -> Vec<Option<u64>> {
    (0..len / PAGE).map(|page| translate(&world.phys, world.root, va + page * PAGE)).collect()
}

/// Read `len` bytes at `va` through the tables, as a CPU would.
fn read(world: &World, va: u64, len: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len as usize);
    for page in (va..va + len).step_by(PAGE as usize) {
        let pa = translate(&world.phys, world.root, page).expect("an unmapped page in a live block");
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(world.phys.bytes(pa), PAGE as usize) });
    }
    out
}

/// vmap (6.5): a 4 MiB block is backed by scattered order-0 frames; a
/// resize with free VA after it grows in place; one without moves the
/// PTEs to a new range, where each old page's own frame now sits, so the
/// bytes are unchanged and no byte or frame was copied; the old range waits
/// for the flush, which gives back no frame of it; and freeing everything
/// gives each frame back exactly once.
#[test]
fn a_vmap_block_grows_in_place_or_moves_its_ptes_without_copying() {
    let world = World::new(WindowId::Vmap, 310, 4096);
    let mut space = HostVmap(&world);
    let mut block = vmap::allocate(&mut space, 4 << 20, 8).unwrap();
    let start = block.allocation.start;
    let frames: Vec<u64> = frames_of(&world, start, 4 << 20).into_iter().map(Option::unwrap).collect();
    assert_eq!(frames.iter().collect::<HashSet<_>>().len(), 1024);
    assert!(frames.windows(2).any(|pair| pair[1] != pair[0] + PAGE), "the fixture's frames are scattered");
    assert_eq!(translate(&world.phys, world.root, start + (4 << 20)), None, "a guard page after the block");
    for (index, &pa) in frames.iter().enumerate() {
        unsafe { world.phys.bytes(pa).write_bytes(index as u8 ^ 0xa5, PAGE as usize) };
    }
    let before = read(&world, start, 4 << 20);

    assert_eq!(vmap::resize(&mut space, &mut block, 6 << 20), Ok(vmap::Resized::InPlace));
    assert_eq!(block.allocation.start, start);
    assert_eq!(read(&world, start, 4 << 20), before);
    assert!(frames_of(&world, start, 6 << 20).iter().all(Option::is_some));
    assert_eq!(translate(&world.phys, world.root, start + (6 << 20)), None, "the guard page moved past the growth");

    let blocker = vmap::allocate(&mut space, 1 << 20, 8).unwrap();
    assert_eq!(blocker.allocation.extent.start, start + (6 << 20) + PAGE, "the second block sits right after the first");
    let old: Vec<u64> = frames_of(&world, start, 6 << 20).into_iter().map(Option::unwrap).collect();
    let taken = world.taken.borrow().len();
    world.touch(start, 6 << 20);

    assert_eq!(vmap::resize(&mut space, &mut block, 10 << 20), Ok(vmap::Resized::Moved));
    let moved = block.allocation.start;
    assert_ne!(moved, start);
    let now: Vec<u64> = frames_of(&world, moved, 6 << 20).into_iter().map(Option::unwrap).collect();
    assert_eq!(now, old, "each old page's frame sits at the same offset of the new range");
    assert_eq!(world.taken.borrow().len() - taken, 1024, "only the growth took frames");
    assert_eq!(read(&world, moved, 4 << 20), before, "the bytes moved with their frames");
    assert!(frames_of(&world, start, 6 << 20).iter().all(Option::is_none), "the old range still translates");
    assert_eq!(world.flush(), 0, "the flush of the moved range gave frames back");
    assert_eq!(read(&world, moved, 4 << 20), before, "the flush of the old range touched the new one");

    // A shrink keeps the block and its pages for a later growth within them.
    assert_eq!(vmap::resize(&mut space, &mut block, 700 << 10), Ok(vmap::Resized::InPlace));
    assert_eq!((block.allocation.start, block.size), (moved, 700 << 10));
    vmap::free(&mut space, block);
    vmap::free(&mut space, blocker);
    world.flush();
    let mut offered = world.offered.borrow().clone();
    let mut handed = world.taken.borrow().clone();
    offered.sort();
    handed.sort();
    assert_eq!(offered, handed, "each frame came back exactly once");
}

/// A vmap growth into the free VA after the block that cannot get its
/// frames (6.5) leaves the block and the window as they were: the block's
/// VA is its 1 MiB, and the 7 MiB the growth would have taken is free again
/// for other requests.
#[test]
fn a_failed_vmap_growth_gives_its_va_back() {
    let world = World::new(WindowId::Vmap, 311, 512);
    let mut space = HostVmap(&world);
    let mut block = vmap::allocate(&mut space, 1 << 20, 8).unwrap();
    let before = block;
    let free = world.window.borrow().extents.free_bytes();
    assert_eq!(vmap::resize(&mut space, &mut block, 8 << 20), Err("no frames"));
    assert_eq!(block, before, "a failed growth changed the block");
    assert_eq!(world.window.borrow().extents.free_bytes(), free, "a failed growth kept VA out of the window");
    let next = vmap::allocate(&mut space, 4096, 8).unwrap();
    assert_eq!(next.allocation.extent.start, block.allocation.extent.end(), "the VA after the block is not free");
    vmap::free(&mut space, next);
    vmap::free(&mut space, block);
}

/// The address space of a VMware-shaped ARM64 guest for the DMA check: the
/// direct map over 2 GiB of RAM from 1 GiB, whose linked window translates
/// to the IPA plus `ram_base_offset` (`arm64_boot_contract::kernel_va_to_ipa`),
/// a kernel image whose pages are mapped one by one, and two windows.
struct GuestSpace {
    image: HashMap<u64, u64>,
}

const DIRECT: u64 = arm64_boot_contract::HHDM_BASE;
const IMAGE: u64 = 0xffff_ffff_8000_0000;
const SPAN_BASE: u64 = 0xffff_0100_0000_0000;
const VMAP_BASE: u64 = 0xffff_0200_0000_0000;
const RAM_OFFSET: u64 = 0x4000_0000;

impl dma_core::AddressSpace for GuestSpace {
    fn region(&self, va: u64) -> dma_core::Region {
        use dma_core::Region;
        if (SPAN_BASE..SPAN_BASE + (1 << 30)).contains(&va) {
            Region::Window { window: WindowId::Span as u8 }
        } else if (VMAP_BASE..VMAP_BASE + (4 << 30)).contains(&va) {
            Region::Window { window: WindowId::Vmap as u8 }
        } else if self.image.contains_key(&(va & !(PAGE - 1))) {
            Region::Image
        } else if (DIRECT + (1 << 30)..DIRECT + (3 << 30)).contains(&va) {
            Region::DirectMap
        } else {
            Region::Other
        }
    }

    fn bus(&self, va: u64) -> Option<u64> {
        match self.region(va) {
            dma_core::Region::DirectMap => Some(arm64_boot_contract::kernel_va_to_ipa(va, RAM_OFFSET)),
            dma_core::Region::Image => Some(self.image[&(va & !(PAGE - 1))] + (va & (PAGE - 1))),
            _ => None,
        }
    }
}

/// `dma::bus_address` (5.6): span and vmap addresses are refused; a
/// direct-map range that crosses the end of the relocated linked window,
/// where the device's addresses jump, is refused at the jump; an image
/// range whose second page is mapped elsewhere is refused; contiguous
/// direct-map and image ranges are accepted with the first byte's address.
#[test]
fn bus_address_takes_only_physically_contiguous_direct_map_or_image_ranges() {
    use dma_core::{bus_address, DmaError};
    // Image pages 0 and 1 are contiguous; page 2 is not.
    let image = [(0, 0x4020_0000u64), (1, 0x4020_1000), (2, 0x4100_0000)]
        .into_iter()
        .map(|(page, pa)| (IMAGE + page * PAGE, pa))
        .collect();
    let space = GuestSpace { image };

    assert_eq!(bus_address(&space, SPAN_BASE + 0x40, 64), Err(DmaError::Window { window: 0 }));
    assert_eq!(bus_address(&space, VMAP_BASE + 3 * PAGE, 2 * PAGE), Err(DmaError::Window { window: 1 }));
    assert_eq!(bus_address(&space, DIRECT + 0x8000_0000, 0), Err(DmaError::BadRange));
    assert_eq!(bus_address(&space, DIRECT + 0x10, 64), Err(DmaError::NotDmaMemory));

    let window_end = DIRECT + arm64_boot_contract::LINKED_RAM_START + arm64_boot_contract::LINKED_RAM_SIZE;
    assert_eq!(bus_address(&space, window_end - PAGE - 0x100, 2 * PAGE), Err(DmaError::Discontiguous { offset: PAGE + 0x100 }));
    assert_eq!(bus_address(&space, window_end + 0x10, 3 * PAGE), Ok(0x6000_0010));
    assert_eq!(bus_address(&space, DIRECT + 0x4000_2000, 3 * PAGE), Ok(0x8000_2000));

    assert_eq!(bus_address(&space, IMAGE + 0x80, PAGE + 0x100), Ok(0x4020_0080));
    assert_eq!(bus_address(&space, IMAGE + PAGE + 0x80, PAGE), Err(DmaError::Discontiguous { offset: PAGE - 0x80 }));
}

/// The ARM64 image ranges the DMA check accepts (5.6) are the loaded image
/// and the `.dma` section, laid out as `linker.ld` places them: the gap
/// between `__kernel_writable_end` and `.dma` at physical `0x5000_0000`,
/// which holds the loader's boot stack and which the boot direct map
/// translates, is not image memory.
#[test]
fn the_arm64_image_ranges_leave_out_the_gap_before_dma() {
    let va = |pa: u64| arm64_boot_contract::HHDM_BASE + pa;
    let image = dma_core::ImageLayout {
        start: va(0x4020_0000),
        loaded_end: va(0x4280_0000),
        dma_start: va(0x5000_0000),
        dma_end: va(0x5000_4000),
    };
    let ranges = dma_core::image_ranges(image);
    let image_at = |pa: u64| dma_core::in_ranges(&ranges, va(pa));
    assert!(image_at(0x4020_0000) && image_at(0x427f_f000), "the loaded image");
    assert!(image_at(0x5000_0000) && image_at(0x5000_3fff), "the .dma section");
    let stack = arm64_boot_contract::LOADER_BOOT_STACK_BOTTOM_PHYS..arm64_boot_contract::LOADER_BOOT_STACK_TOP_PHYS;
    assert!(stack.clone().step_by(PAGE as usize).all(|pa| !image_at(pa)), "the loader boot stack counts as image memory");
    assert!(!image_at(0x4280_0000) && !image_at(0x4fff_f000), "the gap before .dma counts as image memory");
}

/// Routing (6.1): over each size in {1, 16, 4096, 4097, 512 KiB,
/// 512 KiB + 1, 4 MiB} and each alignment in {1, 16, 4096, 8192, 2 MiB,
/// 1 GiB}, the layout reaches one layer whose limits hold it: the slab
/// layer and the span arenas only up to 4096 alignment (a span's in-band
/// tag cannot sit before a 2 MiB-aligned block at its start), and vmap for
/// the rest, up to the vmap window's size. The design's first-draft table,
/// applied to the same grid as a model, matches two rows for
/// (4 MiB, 8 KiB), 0 rows for 1 GiB alignment, and sends (4096, 2 MiB) to a
/// span.
#[test]
fn every_layout_routes_to_exactly_one_layer_that_holds_it() {
    let sizes = [1, 16, 4096, 4097, 512 << 10, (512 << 10) + 1, 4 << 20];
    let aligns = [1, 16, 4096, 8192, 2 << 20, 1 << 30];
    let vmap_bytes = 4u64 << 30;
    // The first draft's rows, each tested on its own.
    let draft = |size: usize, align: usize| -> Vec<Layer> {
        let rows = [
            (size <= 4096 && align <= 4096, Layer::Slab),
            (size <= 512 << 10 && align <= 2 << 20, Layer::Span),
            (size > 512 << 10 && align <= 2 << 20, Layer::Vmap),
            (align > 4096 && align <= 2 << 20, Layer::Vmap),
        ];
        rows.into_iter().filter(|row| row.0).map(|row| row.1).collect()
    };
    assert_eq!(draft(4 << 20, 8192).len(), 2);
    assert!(aligns.iter().all(|_| sizes.iter().all(|&size| draft(size, 1 << 30).is_empty())));
    assert_eq!(draft(4096, 2 << 20).first(), Some(&Layer::Span));

    for &size in &sizes {
        for &align in &aligns {
            let layout = Layout::from_size_align(size, align).unwrap();
            let layer = kmem_core::route(layout, vmap_bytes).unwrap_or_else(|e| panic!("({size}, {align}) refused: {e:?}"));
            let holds = match layer {
                Layer::Slab => size <= 4096 && align <= 4096,
                Layer::Span => span_arena::serves(layout) && !(size <= 4096 && align <= 4096),
                Layer::Vmap => !span_arena::serves(layout) && align as u64 <= vmap_bytes,
            };
            assert!(holds, "({size}, {align}) routed to {layer:?}");
        }
    }
    let huge = Layout::from_size_align(16, 8 << 30).unwrap();
    assert_eq!(kmem_core::route(huge, vmap_bytes), Err(AllocError::NoVa { window: 1 }), "an alignment no window can meet");
}

/// `large::reallocate`'s fallback (6.6) keeps a moved block in a layer
/// `large::deallocate` frees, the span or vmap window, at each size and
/// alignment of the routing grid, including a span block grown to 4 KiB
/// at 4096 alignment, which the slab layer would serve as a fresh request.
#[test]
fn a_moved_large_block_stays_in_a_layer_large_frees() {
    let sizes = [1, 16, 4096, 4097, 512 << 10, (512 << 10) + 1, 4 << 20];
    let aligns = [1, 16, 4096, 8192, 2 << 20];
    for &size in &sizes {
        for &align in &aligns {
            let layout = Layout::from_size_align(size, align).unwrap();
            let layer = kmem_core::moved_layer(layout, 4 << 30).unwrap();
            assert_ne!(layer, Layer::Slab, "({size}, {align}) moves to the slab layer, which large::deallocate cannot free");
            if layer == Layer::Span {
                assert!(span_arena::serves(layout), "({size}, {align}) moves to a span that cannot hold it");
            }
        }
    }
}

/// Span search (6.4): a request whose worst case is above the span's largest
/// free extent is still served from an extent that holds it at its actual alignment.
/// One span is filled with 5000-byte blocks aligned to 4096, the gaps their
/// alignment leaves are filled with 64-byte blocks, and one 5000-byte block
/// is freed. Its extent, about 5 KiB, holds 4097 bytes at the old 4096-aligned
/// address, below the request's 8200-byte worst case.
#[test]
fn a_span_serves_an_aligned_request_from_a_hole_below_its_worst_case() {
    let world = World::new(WindowId::Span, 303, 512);
    let mut arena = SpanArena::new(0);
    let mut mapped = 0;
    let big = Layout::from_size_align(5000, 4096).unwrap();
    let mut blocks = vec![span_alloc(&world, &mut arena, big, &mut mapped)];
    while let Ok(ptr) = arena.allocate(big) {
        blocks.push(ptr);
    }
    let filler = Layout::from_size_align(64, 8).unwrap();
    while arena.allocate(filler).is_ok() {}
    assert!(mapped == 1 && blocks.len() > 100, "the fixture fills one span");
    let hole = blocks[blocks.len() / 2];
    assert!(unsafe { arena.free(hole, big.size()) }.unwrap().is_none());
    let request = Layout::from_size_align(4097, 4096).unwrap();
    assert_eq!(arena.allocate(request), Ok(hole), "the arena asked for a new span with a fitting hole");
}

/// The span and vmap layers as `large_check` reaches them, over the real
/// span arena and vmap code in two windows, as `large.rs` glues them: a
/// span block that cannot resize in place moves to `kmem_core::moved_layer`,
/// and each unmap is flushed at once, as on ARM64. The `fail_at`-th request
/// (allocation or resize) fails and changes no state. It records the blocks
/// live and the most data frames held at once.
struct HostLayers {
    spans: World,
    vmaps: World,
    arena: SpanArena,
    span_bases: HashSet<usize>,
    blocks: HashMap<u64, vmap::Block>,
    live: HashSet<usize>,
    requests: usize,
    fail_at: Option<usize>,
    peak: usize,
}

impl HostLayers {
    fn new(fail_at: Option<usize>) -> Self {
        Self::with_vmap_frames(fail_at, 4096)
    }

    /// The fixture's frames are not reused after a flush offers them back,
    /// so a run of many vmap blocks asks for more of them.
    fn with_vmap_frames(fail_at: Option<usize>, vmap_frames: usize) -> Self {
        HostLayers {
            spans: World::new(WindowId::Span, 320, 1024),
            vmaps: World::new(WindowId::Vmap, 321, vmap_frames),
            arena: SpanArena::new(0),
            span_bases: HashSet::new(),
            blocks: HashMap::new(),
            live: HashSet::new(),
            requests: 0,
            fail_at,
            peak: 0,
        }
    }

    fn held(&self) -> usize {
        [&self.spans, &self.vmaps].iter().map(|world| world.taken.borrow().len() - world.offered.borrow().len()).sum()
    }

    fn fails(&mut self) -> bool {
        let request = self.requests;
        self.requests += 1;
        self.fail_at == Some(request)
    }

    fn span_alloc(&mut self, layout: Layout) -> NonNull<u8> {
        match self.arena.allocate(layout) {
            Ok(ptr) => ptr,
            Err(span_arena::Miss::NeedSpan) => {
                let span = self.spans.map_span();
                self.span_bases.insert(span.base.as_ptr() as usize);
                unsafe { self.arena.adopt(span.base, span.token, layout) }.ok().unwrap()
            }
            Err(miss) => panic!("{miss:?}"),
        }
    }

    fn vmap_alloc(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        let block = vmap::allocate(&mut HostVmap(&self.vmaps), layout.size(), layout.align()).ok()?;
        self.blocks.insert(block.allocation.start, block);
        NonNull::new(block.allocation.start as *mut u8)
    }

    fn fresh(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        match kmem_core::route(layout, 1 << 30).ok()? {
            Layer::Vmap => self.vmap_alloc(layout),
            _ => Some(self.span_alloc(layout)),
        }
    }

    /// The host address of byte `i` of the block at `ptr`.
    fn byte(&self, ptr: NonNull<u8>, i: usize) -> *mut u8 {
        use large_check::Layers;
        match self.place(ptr) {
            large_check::Place::Vmap => {
                let va = ptr.as_ptr() as u64 + i as u64;
                let pa = translate(&self.vmaps.phys, self.vmaps.root, va).expect("an unmapped page in a live vmap block");
                unsafe { self.vmaps.phys.bytes(pa).add((va % PAGE) as usize) }
            }
            _ => unsafe { ptr.as_ptr().add(i) },
        }
    }
}

impl large_check::Layers for HostLayers {
    fn allocate(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        if self.fails() {
            return None;
        }
        let ptr = self.fresh(layout)?;
        self.live.insert(ptr.as_ptr() as usize);
        self.peak = self.peak.max(self.held());
        Some(ptr)
    }

    unsafe fn reallocate(&mut self, ptr: NonNull<u8>, layout: Layout, new_size: usize) -> Option<NonNull<u8>> {
        if self.fails() {
            return None;
        }
        let new_ptr = match self.place(ptr) {
            large_check::Place::Vmap => {
                let start = ptr.as_ptr() as u64;
                let mut block = self.blocks.remove(&start).unwrap();
                assert_eq!(block.size, layout.size());
                let resized = vmap::resize(&mut HostVmap(&self.vmaps), &mut block, new_size);
                self.vmaps.flush();
                self.blocks.insert(block.allocation.start, block);
                resized.ok()?;
                NonNull::new(block.allocation.start as *mut u8).unwrap()
            }
            _ if unsafe { self.arena.resize(ptr, layout.size(), new_size) }.unwrap() => ptr,
            _ => {
                let new_layout = Layout::from_size_align(new_size, layout.align()).unwrap();
                let new_ptr = match kmem_core::moved_layer(new_layout, 1 << 30).ok()? {
                    Layer::Vmap => self.vmap_alloc(new_layout)?,
                    _ => self.span_alloc(new_layout),
                };
                for i in 0..layout.size().min(new_size) {
                    unsafe { self.byte(new_ptr, i).write(self.byte(ptr, i).read()) };
                }
                self.live.insert(new_ptr.as_ptr() as usize);
                unsafe { self.deallocate(ptr, layout) };
                new_ptr
            }
        };
        self.live.remove(&(ptr.as_ptr() as usize));
        self.live.insert(new_ptr.as_ptr() as usize);
        self.peak = self.peak.max(self.held());
        Some(new_ptr)
    }

    unsafe fn deallocate(&mut self, ptr: NonNull<u8>, layout: Layout) {
        assert!(self.live.remove(&(ptr.as_ptr() as usize)), "a free of a block that is not live");
        match self.place(ptr) {
            large_check::Place::Vmap => {
                let block = self.blocks.remove(&(ptr.as_ptr() as u64)).unwrap();
                assert_eq!(block.size, layout.size());
                vmap::free(&mut HostVmap(&self.vmaps), block);
                self.vmaps.flush();
            }
            _ => {
                if let Some(span) = unsafe { self.arena.free(ptr, layout.size()) }.unwrap() {
                    self.span_bases.remove(&(span.base.as_ptr() as usize));
                    self.spans.unmap_span(span);
                    self.spans.flush();
                }
            }
        }
    }

    fn place(&self, ptr: NonNull<u8>) -> large_check::Place {
        let va = ptr.as_ptr() as u64;
        if va >= kva_window::slot_va(321) && va - kva_window::slot_va(321) < 1 << 30 {
            large_check::Place::Vmap
        } else if self.span_bases.contains(&(ptr.as_ptr() as usize & !(SPAN_BYTES - 1))) {
            large_check::Place::Span
        } else {
            large_check::Place::Elsewhere
        }
    }

    fn dma_refused(&self, ptr: NonNull<u8>, len: usize) -> bool {
        struct Windows(large_check::Place);
        impl dma_core::AddressSpace for Windows {
            fn region(&self, _: u64) -> dma_core::Region {
                match self.0 {
                    large_check::Place::Span => dma_core::Region::Window { window: WindowId::Span as u8 },
                    large_check::Place::Vmap => dma_core::Region::Window { window: WindowId::Vmap as u8 },
                    large_check::Place::Elsewhere => dma_core::Region::Other,
                }
            }
            fn bus(&self, _: u64) -> Option<u64> {
                None
            }
        }
        dma_core::bus_address(&Windows(self.place(ptr)), ptr.as_ptr() as u64, len as u64).is_err()
    }

    unsafe fn fill(&mut self, ptr: NonNull<u8>, len: usize, tag: u8) {
        for i in 0..len {
            unsafe { self.byte(ptr, i).write(large_check::pattern(tag, i)) };
        }
    }

    unsafe fn holds(&self, ptr: NonNull<u8>, len: usize, tag: u8) -> bool {
        (0..len).all(|i| unsafe { self.byte(ptr, i).read() } == large_check::pattern(tag, i))
    }
}

/// The boot self-check (E1-7) over the real layers: it passes, holds at
/// most one span and 16 pages of data frames at once, so it advances the
/// frame frontier by little more than the 2 MiB span the layer needs before
/// 32-bit DMA drivers take contiguous runs there; and a failure of each of
/// its requests in turn returns an error with 0 of its blocks live.
#[test]
fn the_self_check_holds_one_span_and_frees_its_blocks_on_each_failure() {
    let mut layers = HostLayers::new(None);
    assert_eq!(large_check::run(&mut layers), Ok(()));
    assert!(layers.live.is_empty(), "the passing check left blocks live");
    let (requests, peak) = (layers.requests, layers.peak);
    let leaks: Vec<(usize, usize)> = (0..requests)
        .filter_map(|fail_at| {
            let mut layers = HostLayers::new(Some(fail_at));
            assert!(large_check::run(&mut layers).is_err(), "a failed request {fail_at} passed the check");
            (!layers.live.is_empty()).then_some((fail_at, layers.live.len()))
        })
        .collect();
    assert!(
        peak <= 512 + 16 && leaks.is_empty(),
        "the check held {peak} data frames at once (bound 528); failed requests left blocks live, as (request, blocks): {leaks:?}"
    );
}

/// The slab layer as the routed front reaches it (6.1 row 1): whether it
/// serves a layout is the kernel's own `slab_cache::class_of`, and its
/// objects are host blocks, counted.
#[derive(Default)]
struct HostSmall {
    taken: Cell<usize>,
    given: Cell<usize>,
}

impl Small for HostSmall {
    fn serves(&self, layout: Layout) -> bool {
        slab_cache::class_of(layout.size(), layout.align()).is_some()
    }
    fn take(&self, layout: Layout, _: bool) -> Result<NonNull<u8>, Miss> {
        self.taken.set(self.taken.get() + 1);
        NonNull::new(unsafe { std::alloc::alloc(layout) }).ok_or(Miss::Exhausted)
    }
    unsafe fn give(&self, ptr: NonNull<u8>, layout: Layout) {
        self.given.set(self.given.get() + 1);
        unsafe { std::alloc::dealloc(ptr.as_ptr(), layout) }
    }
    fn same_object(&self, old: Layout, new: Layout) -> bool {
        let class = slab_cache::class_of(old.size(), old.align());
        class.is_some() && class == slab_cache::class_of(new.size(), new.align())
    }
    fn drain_own(&self, _: bool) {}
    fn drain(&self, _: usize) -> bool {
        true
    }
    fn cpus(&self) -> usize {
        1
    }
    fn release_freed(&self, _: usize) -> usize {
        0
    }
}

/// The span and vmap layers as the routed front reaches them (6.1 rows 2
/// and 3): `HostLayers`, the kernel's span arena and vmap code over the
/// simulated windows, counted.
struct HostLarge {
    layers: RefCell<HostLayers>,
    taken: Cell<usize>,
}

impl Large for HostLarge {
    fn take(&self, layout: Layout, _: Ctx) -> Result<NonNull<u8>, AllocError> {
        use large_check::Layers;
        self.taken.set(self.taken.get() + 1);
        self.layers.borrow_mut().allocate(layout).ok_or(AllocError::NO_FRAME)
    }
    fn contains(&self, ptr: NonNull<u8>) -> bool {
        use large_check::Layers;
        self.layers.borrow().place(ptr) != large_check::Place::Elsewhere
    }
    unsafe fn give(&self, ptr: NonNull<u8>, layout: Layout) {
        use large_check::Layers;
        unsafe { self.layers.borrow_mut().deallocate(ptr, layout) }
    }
    unsafe fn resize(&self, ptr: NonNull<u8>, layout: Layout, new_size: usize, _: Ctx) -> Result<NonNull<u8>, AllocError> {
        use large_check::Layers;
        unsafe { self.layers.borrow_mut().reallocate(ptr, layout, new_size) }.ok_or(AllocError::NO_FRAME)
    }
}

/// The routed front (6.1, 6.6) over the host layers, with no reserve.
struct Routed {
    small: HostSmall,
    large: HostLarge,
    shrinkers: Registry,
    reclaim: Reclaim,
    stats: Stats,
}

impl Routed {
    fn new() -> Routed {
        Routed {
            small: HostSmall::default(),
            large: HostLarge { layers: RefCell::new(HostLayers::with_vmap_frames(None, 8192)), taken: Cell::new(0) },
            shrinkers: Registry::new(),
            reclaim: Reclaim::new(),
            stats: Stats::new(),
        }
    }

    fn front(&self) -> Front<'_, HostLarge, NoPool, HostSmall> {
        Front { large: &self.large, reserve: &NoPool, small: &self.small, shrinkers: &self.shrinkers, reclaim: &self.reclaim, stats: &self.stats }
    }

    /// The layer the block at `ptr` lies in.
    fn place(&self, ptr: NonNull<u8>) -> Option<Layer> {
        use large_check::Layers;
        match self.large.layers.borrow().place(ptr) {
            large_check::Place::Span => Some(Layer::Span),
            large_check::Place::Vmap => Some(Layer::Vmap),
            large_check::Place::Elsewhere => None,
        }
    }
}

/// Routing through the front (plan E1-9, "Tests"; 6.1): for each size in
/// {1, 16, 4096, 4097, 512 KiB, 512 KiB + 1, 4 MiB} and each alignment in
/// {1, 16, 4096, 8192, 2 MiB, 1 GiB}, `GlobalAlloc`'s front gives the
/// request to exactly one layer, the one 6.1's table names, and the block it
/// returns meets the alignment. Its free goes back to that layer. The old
/// front sends each request above a page to the fixed heap and has no span
/// or vmap layer to give it to, so it does not build against this test.
#[test]
fn the_routed_front_gives_each_layout_to_one_layer_and_meets_its_alignment() {
    let sizes = [1, 16, 4096, 4097, 512 << 10, (512 << 10) + 1, 4 << 20];
    let aligns = [1, 16, 4096, 8192, 2 << 20, 1 << 30];
    let routed = Routed::new();
    let front = routed.front();
    for &size in &sizes {
        for &align in &aligns {
            let layout = Layout::from_size_align(size, align).unwrap();
            let before = (routed.small.taken.get(), routed.large.taken.get());
            let ptr = front.allocate(layout, Ctx::Normal, &SimCpu).unwrap_or_else(|e| panic!("({size}, {align}): {e:?}"));
            let reached = (routed.small.taken.get() - before.0, routed.large.taken.get() - before.1);
            // Independent oracle from the three rows of plan §6.1.
            let layer = match (size, align) {
                (..=4096, ..=4096) => Layer::Slab,
                (..=524_288, ..=4096) => Layer::Span,
                _ => Layer::Vmap,
            };
            match layer {
                Layer::Slab => assert_eq!(reached, (1, 0), "({size}, {align}) did not reach the slab layer alone"),
                _ => {
                    assert_eq!(reached, (0, 1), "({size}, {align}) did not reach the larger layers alone");
                    assert_eq!(routed.place(ptr), Some(layer), "({size}, {align}) is not in the {layer:?} window");
                }
            }
            assert_eq!(ptr.as_ptr() as usize % align, 0, "({size}, {align}) is misaligned");
            let given = routed.small.given.get();
            unsafe { front.deallocate(ptr, layout) };
            assert_eq!(routed.small.given.get() - given, usize::from(layer == Layer::Slab), "({size}, {align}) was freed to another layer");
        }
    }
    let layers = routed.large.layers.borrow();
    assert!(layers.live.is_empty() && layers.blocks.is_empty(), "a larger block outlived its free");
}

/// Cross-layer `realloc` (plan E1-9, "Tests"; 6.1, 6.6): a 1 MiB vmap block
/// shrunk in place to 300 KiB keeps its address, and its free with the new
/// layout goes to vmap, which holds it, though a fresh 300 KiB request
/// routes to a span arena: the front frees by address. A free whose layout
/// disagrees with the block's record panics with both sizes.
#[test]
fn a_vmap_block_shrunk_in_place_is_freed_to_vmap_with_its_new_layout() {
    let routed = Routed::new();
    let front = routed.front();
    let big = Layout::from_size_align(1 << 20, 8).unwrap();
    let ptr = front.allocate(big, Ctx::Normal, &SimCpu).unwrap();
    assert_eq!(routed.place(ptr), Some(Layer::Vmap));
    let shrunk = unsafe { front.reallocate(ptr, big, 300 << 10, &SimCpu) }.unwrap();
    assert_eq!(shrunk, ptr, "the shrink moved the block");
    let small = Layout::from_size_align(300 << 10, 8).unwrap();
    assert_eq!(kmem_core::route(small, 1 << 30), Ok(Layer::Span), "a layout-routed free would go to a span arena");
    unsafe { front.deallocate(shrunk, small) };
    {
        let layers = routed.large.layers.borrow();
        assert!(layers.blocks.is_empty() && layers.live.is_empty(), "the shrunk block was not freed to vmap");
        assert_eq!(layers.arena.spans(), 0, "the free reached a span arena");
    }

    let ptr = front.allocate(big, Ctx::Normal, &SimCpu).unwrap();
    let wrong = Layout::from_size_align(2 << 20, 8).unwrap();
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { front.deallocate(ptr, wrong) }))
        .expect_err("a free with a layout the block's record disagrees with was taken");
    let message = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(message.contains("1048576") && message.contains("2097152"), "the panic does not name both sizes: {message}");
}

/// The byte a purge writes over each held page's host bytes, which no heap
/// write may change while the page is held.
const HELD_POISON: u8 = 0xa5;

impl World {
    /// `large.rs`'s `purge_arena` over this world down to `keep` pages of
    /// slack: hold up to 4 runs at a time, poison their host bytes,
    /// invalidate their leaves, flush them on each CPU with x86's
    /// kernel-unmap flush (`flush_runs`), and only then clear the leaves and
    /// offer their frames back. Returns the frames.
    fn purge(&self, arena: &mut SpanArena, keep: usize) -> usize {
        let mut frames = 0;
        loop {
            let mut runs = Vec::new();
            let held = arena.purge(4, keep, |&(allocation, host), offset, len| {
                assert!(offset % PAGE as usize == 0 && len % PAGE as usize == 0 && len != 0);
                unsafe { std::ptr::write_bytes((host + offset) as *mut u8, HELD_POISON, len) };
                runs.push((allocation.start + offset as u64, len as u64));
            });
            for &(va, len) in &runs {
                let leaves = kva_map::invalidate_range::<X86, _>(&self.phys, self.root, va, len, |_| {});
                assert_eq!(leaves as u64, len / PAGE, "a purged run had a page that was not mapped");
            }
            let mut tlbs = self.tlbs.borrow_mut();
            kva_window::flush_runs(&runs, &mut tlb_request::KernelUnmap(FixtureCpus { tlbs: &mut tlbs }));
            for &(va, len) in &runs {
                kva_map::reclaim_range::<X86, _>(&self.phys, self.root, va, len, |pa, bytes| {
                    assert_eq!(bytes, PAGE);
                    for (cpu, tlb) in tlbs.iter().enumerate() {
                        assert!(!tlb.entries.values().any(|&cached| cached == pa), "CPU {cpu} still reaches purged frame {pa:#x}");
                    }
                    self.offered.borrow_mut().push(pa);
                    frames += 1;
                });
            }
            if held < 4 {
                return frames;
            }
        }
    }

    /// `large.rs`'s `recommit_allocate` before a new span: map fresh frames
    /// over the whole of the held run `recommit_pages` names for `layout`,
    /// checking the heap left its bytes alone while it was held.
    fn recommit(&self, arena: &mut SpanArena, layout: Layout) -> bool {
        let Some(pages) = arena.recommit_pages(layout) else { return false };
        let frames = self.take_frames(pages as u64).unwrap();
        arena.recommit(layout, pages, |&(allocation, host), offset, len| {
            assert_eq!(len, pages * PAGE as usize);
            let bytes = unsafe { std::slice::from_raw_parts((host + offset) as *const u8, len) };
            assert!(bytes.iter().all(|&byte| byte == HELD_POISON), "the heap wrote a held page");
            let va = allocation.start + offset as u64;
            kva_map::map_range::<X86, _>(&self.phys, self.root, va, len as u64, 3, |o| frames[(o / PAGE) as usize], &mut TableSource(&self.phys))
                .unwrap();
            self.touch(va, len as u64);
            true
        })
        .is_some()
    }

    /// The data frames this world has handed out and not had back.
    fn frames_held(&self) -> usize {
        self.taken.borrow().len() - self.offered.borrow().len()
    }
}

/// Allocate `layout` as `large.rs` does: from the arena's free extents,
/// then from a held run mapped again, then from a new span.
fn span_alloc_recommitting(world: &World, arena: &mut SpanArena, layout: Layout, mapped: &mut usize) -> NonNull<u8> {
    if let Ok(ptr) = arena.allocate(layout) {
        return ptr;
    }
    if world.recommit(arena, layout) {
        return arena.allocate(layout).expect("a recommitted run holds the request");
    }
    span_alloc(world, arena, layout, mapped)
}

/// The slack `large.rs`'s reading release leaves an arena (`READING_SLACK_PAGES`).
const READING_SLACK: usize = 512;

/// A suite's reading release as `large.rs` runs it on one arena: the kept
/// empty span goes, then the whole free pages past the slack the arena had
/// at its last reading release, at most one span's (`reading_keep`), then
/// the window's flush. Returns the arena's stamp: its spans, slack and mapped pages.
fn reading_release(world: &World, arena: &mut SpanArena) -> Stamp {
    assert!(arena.release_retained(|span| {
        world.unmap_span(span);
        Ok(())
    }));
    let keep = arena.reading_keep(READING_SLACK);
    world.purge(arena, keep);
    arena.note_reading();
    world.flush();
    Stamp { spans: arena.spans(), slack: arena.slack_pages(), mapped: arena.spans() * 512 - arena.held_pages() }
}

/// One arena's side of a suite's memory reading.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stamp {
    spans: usize,
    slack: usize,
    mapped: usize,
}

/// The pages libs/libbreenix/src/suite_memory.rs's verdict counts for one
/// arena between two readings: the mapped pages it took (the free count's
/// part) less its span credit, the slack growth up to the pages of the
/// spans it newly mapped (`span_credit`); and whether its slack grew by more
/// than one span (`span_slack_problem`).
fn counted(before: Stamp, after: Stamp) -> (i64, bool) {
    let grown = after.slack as i64 - before.slack as i64;
    let newly = (after.spans as i64 - before.spans as i64) * 512;
    (after.mapped as i64 - before.mapped as i64 - grown.min(newly.max(0)), grown > 512)
}

/// One preparation of the native panic screen (`gpu/panic/native.rs`
/// `prepare`), sized from the R240 span census of boot 20261210T215644Z:
/// 512 per-batch word blocks and 512 per-draw packets of 8 KiB, the
/// transients, with the long-lived blocks allocated among them (region
/// list, glyph offsets, holds, page lists, packet records, context). With
/// `others`, an unrelated live block lands in the same arena between
/// batches, as other work on that CPU does. Returns the long-lived and the
/// transient blocks.
fn prepare(world: &World, arena: &mut SpanArena, others: &mut Vec<(NonNull<u8>, usize)>, mapped: &mut usize)
    -> (Vec<(NonNull<u8>, usize)>, Vec<(NonNull<u8>, usize)>) {
    const LONG: [usize; 7] = [8640, 4792, 180_928, 20_480, 16_456, 8240, 5856];
    let block = |size: usize| Layout::from_size_align(size, 8).unwrap();
    let mut long = Vec::new();
    let mut transient = Vec::new();
    for step in 0..1024usize {
        transient.push((span_alloc_recommitting(world, arena, block(8192), mapped), 8192));
        if step % 146 == 145 {
            let size = LONG[step / 146];
            long.push((span_alloc_recommitting(world, arena, block(size), mapped), size));
        }
        if step % 300 == 299 {
            let size = 9000 + step * 7;
            others.push((span_alloc_recommitting(world, arena, block(size), mapped), size));
        }
    }
    (long, transient)
}

fn free_all(arena: &mut SpanArena, blocks: &[(NonNull<u8>, usize)], world: &World) {
    for &(ptr, size) in blocks {
        if let Some(span) = unsafe { arena.free(ptr, size) }.unwrap() {
            world.unmap_span(span);
        }
    }
}

/// #3705 part 2 and breengel's span check: a GPU recovery rebuilds the
/// panic screen on another CPU, in another arena, while the stale screen's
/// blocks and other work's blocks sit in the first arena's spans. Before
/// this change the rebuilt screen's long-lived blocks kept each span its
/// transients filled (3 more spans), and the stale arena kept its spans for
/// the other blocks beside the freed screen: 1,305 to 1,322 pages of slack
/// grew in one arena on the R240, and the verdict counted the moved screen
/// once in the arena that took it and did not give it back in the one it
/// left. A reading release now gives back an arena's slack past one span,
/// so no arena's slack grows by more than a span, and when the stale
/// arena's slack passes a span, as here, the verdict's own arithmetic
/// (`counted`) over both arenas counts the live pages the suite gained,
/// not the screen that moved. A stale arena left under a span of slack
/// gives the freed screen's whole pages back too, down to the slack it had
/// at its last reading (`blocks_moved_between_arenas_under_a_span_of_slack_count_no_pages`).
#[test]
fn a_cross_arena_rebuild_strands_no_span_after_a_reading_release() {
    let world = World::new(WindowId::Span, 304, 24 * 512);
    let mut old = SpanArena::new(0);
    let mut new = SpanArena::new(1);
    let mut mapped = 0;
    let mut others = Vec::new();
    let live = |old: &SpanArena, new: &SpanArena| (old.used_bytes() + new.used_bytes()).div_ceil(PAGE as usize) as i64;

    // Boot: the first screen in arena 0, beside other work.
    let (screen, transient) = prepare(&world, &mut old, &mut others, &mut mapped);
    free_all(&mut old, &transient, &world);
    let before = [reading_release(&world, &mut old), reading_release(&world, &mut new)];
    let live_before = live(&old, &new);

    // The recovery: the rebuild runs on CPU 1, then the stale screen goes.
    let mut others_new = Vec::new();
    let (rebuilt, transient) = prepare(&world, &mut new, &mut others_new, &mut mapped);
    free_all(&mut new, &transient, &world);
    free_all(&mut old, &screen, &world);
    let after = [reading_release(&world, &mut old), reading_release(&world, &mut new)];
    let gained = live(&old, &new) - live_before;

    let mut total = 0;
    for (arena, (&b, &a)) in before.iter().zip(&after).enumerate() {
        let (pages, problem) = counted(b, a);
        assert!(!problem, "arena {arena}'s slack grew by more than a span: {b:?} to {a:?}");
        assert!(a.slack <= READING_SLACK, "arena {arena} keeps {} pages no block holds", a.slack);
        total += pages;
    }
    // Each arena may round its live bytes up by a page at each reading.
    assert!(total <= gained + 4, "the verdict counts {total} pages for {gained} live pages gained");
    let mapped_pages = |arena: &SpanArena| arena.spans() * 512 - arena.held_pages();
    assert_eq!(world.frames_held(), mapped_pages(&old) + mapped_pages(&new));

    // Under reclaim (the span-empty drain) a purge keeps no slack; the old
    // arena's held runs then map again, whole, before it asks for a span:
    // a block too large for any free extent left there takes a run.
    world.purge(&mut old, 0);
    world.flush();
    let (spans, held_pages, frames) = (old.spans(), old.held_pages(), world.frames_held());
    let big = Layout::from_size_align(300 << 10, 8).unwrap();
    assert!(old.allocate(big).is_err(), "the fixture left a free extent that fits the block");
    let pages = old.recommit_pages(big).expect("no held run is long enough for the block");
    let ptr = span_alloc_recommitting(&world, &mut old, big, &mut mapped);
    assert_eq!(old.spans(), spans, "a held run was there but the arena mapped a span");
    assert_eq!((old.held_pages(), world.frames_held()), (held_pages - pages, frames + pages));
    unsafe { ptr.as_ptr().write_bytes(0x3c, big.size()) };

    // With the blocks freed, each span empties, its held runs with it, and
    // is given back with the pages its runs already gave back counted.
    free_all(&mut old, &others, &world);
    free_all(&mut old, &[(ptr, big.size())], &world);
    free_all(&mut new, &rebuilt, &world);
    free_all(&mut new, &others_new, &world);
    reading_release(&world, &mut old);
    reading_release(&world, &mut new);
    assert_eq!((old.spans(), new.spans(), old.held_pages(), new.held_pages()), (0, 0, 0, 0));
    assert_eq!(world.frames_held(), 0, "a frame of a purged or given-back span was not offered back");
}

/// R240 boot 20261211T225032Z-metal, signals and time after toolchain:
/// long-lived blocks a suite frees in one arena and allocates in another,
/// each arena under a span of slack. The freeing arena kept its freed pages
/// mapped (its slack stayed under a span), so the free count did not rise,
/// while the other arena's live bytes filled slack it already mapped, which
/// the verdict counts page for page: signals counted 123 pages and time 141
/// with free pages risen by 40 and fallen by 32. A reading release now
/// gives back the pages an arena freed since its last reading, down to the
/// slack it had then, so the verdict counts the live pages the suite
/// gained, here 0.
/// claim-lint:ok: the assertions below, and the R240 boot 20261211T225032Z-metal memory records (signals 123, time 141 counted).
#[test]
fn blocks_moved_between_arenas_under_a_span_of_slack_count_no_pages() {
    let world = World::new(WindowId::Span, 304, 24 * 512);
    let mut taking = SpanArena::new(0);
    let mut giving = SpanArena::new(1);
    let mut mapped = 0;
    let block = Layout::from_size_align(40 << 10, 8).unwrap();
    let live = |a: &SpanArena, b: &SpanArena| (a.used_bytes() + b.used_bytes()).div_ceil(PAGE as usize) as i64;
    // Each arena holds 30 blocks of 10 pages in one span: about 210 pages of slack.
    let mut held = |arena: &mut SpanArena| (0..30)
        .map(|_| (span_alloc(&world, arena, block, &mut mapped), block.size()))
        .collect::<Vec<_>>();
    let taken = held(&mut taking);
    let given = held(&mut giving);
    let before = [reading_release(&world, &mut taking), reading_release(&world, &mut giving)];
    assert!(before.iter().all(|stamp| stamp.spans == 1 && stamp.slack > 100 && stamp.slack < READING_SLACK),
        "the fixture needs one span under a span of slack in each arena: {before:?}");
    let live_before = live(&taking, &giving);

    // The suite frees ten of one arena's blocks and allocates ten in the other.
    free_all(&mut giving, &given[..10], &world);
    let moved: Vec<_> = (0..10).map(|_| (span_alloc_recommitting(&world, &mut taking, block, &mut mapped), block.size())).collect();
    let after = [reading_release(&world, &mut taking), reading_release(&world, &mut giving)];
    let gained = live(&taking, &giving) - live_before;
    assert_eq!(after[0].spans, 1, "the moved blocks needed a new span in the taking arena");

    let total: i64 = before.iter().zip(&after).map(|(&b, &a)| {
        let (pages, problem) = counted(b, a);
        assert!(!problem, "an arena's slack grew by more than a span: {b:?} to {a:?}");
        pages
    }).sum();
    assert!(total <= gained + 4, "the verdict counts {total} pages for {gained} live pages gained");
    let mapped_pages = |arena: &SpanArena| arena.spans() * 512 - arena.held_pages();
    assert_eq!(world.frames_held(), mapped_pages(&taking) + mapped_pages(&giving));

    free_all(&mut taking, &taken, &world);
    free_all(&mut taking, &moved, &world);
    free_all(&mut giving, &given[10..], &world);
    reading_release(&world, &mut taking);
    reading_release(&world, &mut giving);
    assert_eq!(world.frames_held(), 0, "a frame of a purged or given-back span was not offered back");
}

/// The R240 boot of the first version of this change (20261210T232412Z):
/// a reading needs the free count to hold still across releases, and each
/// release moved it by one frame, because a recommit mapped part of a held
/// run, the freed part could not join the rest still held, and the next
/// purge kept one more page mapped for the second run's header. A run now
/// maps again whole, so after each release the arena is as it was: the
/// same frames, slack and held pages, however often a transient between
/// releases needs a held run.
#[test]
fn readings_hold_still_when_transients_map_held_runs_between_them() {
    let world = World::new(WindowId::Span, 304, 24 * 512);
    let mut arena = SpanArena::new(0);
    let mut mapped = 0;
    let mut others = Vec::new();
    let (screen, transient) = prepare(&world, &mut arena, &mut others, &mut mapped);
    free_all(&mut arena, &transient, &world);
    // Under reclaim a purge keeps no slack, so the reading's transients need held runs.
    world.purge(&mut arena, 0);
    world.flush();
    let first = (reading_release(&world, &mut arena), world.frames_held());
    let mut recommits = 0;
    for size in [5 << 10, 40 << 10, 300 << 10, 12 << 10, 96 << 10, 5 << 10] {
        let layout = Layout::from_size_align(size, 8).unwrap();
        let needs_run = arena.allocate(layout).map(|ptr| free_all(&mut arena, &[(ptr, size)], &world)).is_err();
        if needs_run {
            let ptr = span_alloc_recommitting(&world, &mut arena, layout, &mut mapped);
            free_all(&mut arena, &[(ptr, size)], &world);
            recommits += 1;
        }
        world.purge(&mut arena, 0);
        world.flush();
        let again = (reading_release(&world, &mut arena), world.frames_held());
        assert_eq!(again, first, "a release after a {size}-byte transient moved the arena");
    }
    assert!(recommits >= 3, "only {recommits} transients needed a held run");
    free_all(&mut arena, &screen, &world);
    free_all(&mut arena, &others, &world);
    reading_release(&world, &mut arena);
    assert_eq!((arena.spans(), world.frames_held()), (0, 0));
}

/// The ARM64 QEMU boot of the first version of this change: a purge down to
/// no slack put an arena's fragmentation in the free count (slack 7 to 21
/// pages with the same span and fewer live bytes), so a reading release
/// keeps the slack an arena had at its last reading, its reserve, and gives
/// back only the whole free pages its slack gained since. Blocks freed
/// between readings, in scattered holes, then count no pages, and blocks
/// allocated into those holes again count no fragmentation: the reserve
/// the arena kept still serves them.
#[test]
fn an_arena_within_one_span_of_slack_counts_its_live_bytes_alone() {
    let world = World::new(WindowId::Span, 304, 8 * 512);
    let mut arena = SpanArena::new(0);
    let mut mapped = 0;
    let small = Layout::from_size_align(3000, 8).unwrap();
    let blocks: Vec<(NonNull<u8>, usize)> =
        (0..200).map(|_| (span_alloc(&world, &mut arena, small, &mut mapped), small.size())).collect();
    let before = reading_release(&world, &mut arena);
    assert!(before.slack <= READING_SLACK && arena.held_pages() == 0);
    // Free the odd-numbered blocks: the same span, half the live bytes, scattered holes.
    let (kept, freed): (Vec<_>, Vec<_>) = blocks.iter().enumerate().partition(|(i, _)| i % 2 == 0);
    let freed: Vec<_> = freed.into_iter().map(|(_, &block)| block).collect();
    free_all(&mut arena, &freed, &world);
    let after = reading_release(&world, &mut arena);
    assert_eq!(after.spans, before.spans);
    assert!(after.mapped <= before.mapped, "a reading release mapped pages: {before:?} to {after:?}");
    let (pages, problem) = counted(before, after);
    assert!(!problem && pages <= 0, "the verdict counts {pages} pages for blocks freed");
    // The same blocks again, as a churning suite allocates them: its live
    // bytes are back where they were, and the verdict counts no more.
    let again: Vec<_> = (0..freed.len())
        .map(|_| (span_alloc_recommitting(&world, &mut arena, small, &mut mapped), small.size())).collect();
    let refilled = reading_release(&world, &mut arena);
    assert_eq!(refilled.spans, before.spans);
    let (pages, problem) = counted(before, refilled);
    assert!(!problem && pages <= 1, "the verdict counts {pages} pages for the same live bytes");
    let kept: Vec<_> = kept.into_iter().map(|(_, &block)| block).collect();
    free_all(&mut arena, &kept, &world);
    free_all(&mut arena, &again, &world);
    reading_release(&world, &mut arena);
    assert_eq!(world.frames_held(), 0, "a frame of a purged or given-back span was not offered back");
}

/// Sweep 1 at 3b3cd6554 on the R240: ui-testing counted 360 pages against 48,
/// 342 of them arena 1's. The arena had one span and 342 held pages before
/// the suite; a block no free extent fitted mapped a held run again, whole,
/// and was freed, and the after reading kept the run's pages mapped, because
/// an arena with one span has at most a span of slack, so the
/// reading release purged nothing. The verdict credits slack growth only
/// against spans newly mapped, so it counted the run's pages. A
/// reading release now gives back each whole free page a recommit mapped,
/// whatever the arena's slack, so the arena maps what it mapped before the
/// block and the verdict counts nothing for it. A block still live at a
/// reading keeps its pages, which the verdict counts, and gives them back
/// at the first reading after its free.
/// claim-lint:ok: the assertions below, and the R240 sweep report for 3b3cd6554 (342 of 360 counted).
#[test]
fn a_reading_release_gives_back_the_pages_a_recommit_mapped_once_they_are_free() {
    let world = World::new(WindowId::Span, 304, 8 * 512);
    let mut arena = SpanArena::new(0);
    let mut mapped = 0;
    // One span of 5,000-byte blocks; four stay live, so its free extents are
    // about 100 blocks long, and the reclaim drain holds their whole pages.
    let small = Layout::from_size_align(5000, 8).unwrap();
    let blocks: Vec<(NonNull<u8>, usize)> =
        (0..300).map(|_| (span_alloc(&world, &mut arena, small, &mut mapped), small.size())).collect();
    assert_eq!(arena.spans(), 1);
    let (live, freed): (Vec<_>, Vec<_>) = blocks.iter().enumerate().partition(|(i, _)| [0, 100, 200, 299].contains(i));
    let freed: Vec<_> = freed.into_iter().map(|(_, &block)| block).collect();
    free_all(&mut arena, &freed, &world);
    world.purge(&mut arena, 0);
    world.flush();
    assert!(arena.held_pages() > 200, "the drain held {} pages", arena.held_pages());
    let before = (reading_release(&world, &mut arena), world.frames_held());

    // A transient no free extent fits maps a held run whole, and is freed.
    let big = Layout::from_size_align(300 << 10, 8).unwrap();
    assert!(arena.allocate(big).is_err(), "the fixture left a free extent that fits the block");
    let run = arena.recommit_pages(big).expect("no held run is long enough for the block");
    let ptr = span_alloc_recommitting(&world, &mut arena, big, &mut mapped);
    assert_eq!((arena.spans(), world.frames_held()), (1, before.1 + run));
    free_all(&mut arena, &[(ptr, big.size())], &world);
    let after = (reading_release(&world, &mut arena), world.frames_held());
    assert_eq!(after, before, "a reading after a {run}-page run mapped for a freed block keeps its pages");
    let (pages, problem) = counted(before.0, after.0);
    assert!(!problem && pages <= 0, "the verdict counts {pages} pages for a block allocated and freed");

    // Live across a reading, the block's pages stay and count; freed, they go.
    let ptr = span_alloc_recommitting(&world, &mut arena, big, &mut mapped);
    unsafe { ptr.as_ptr().write_bytes(0x5a, big.size()) };
    let during = reading_release(&world, &mut arena);
    let (pages, _) = counted(before.0, during);
    assert!(pages >= (big.size() / PAGE as usize) as i64, "the verdict counts {pages} pages for a live {}-byte block", big.size());
    assert!(unsafe { std::slice::from_raw_parts(ptr.as_ptr(), big.size()) }.iter().all(|&b| b == 0x5a));
    // The reading held the run's free pages past the block, and that held
    // run's header sits in the block's last page; after the free, the purge
    // joins the freed pages to that held run, so the header's page goes back
    // with the rest.
    free_all(&mut arena, &[(ptr, big.size())], &world);
    let end = (reading_release(&world, &mut arena), world.frames_held());
    assert_eq!(end, before, "a reading after the live block's free keeps pages of its run");
    // The next run mapped there goes back whole.
    let ptr = span_alloc_recommitting(&world, &mut arena, big, &mut mapped);
    free_all(&mut arena, &[(ptr, big.size())], &world);
    let again = (reading_release(&world, &mut arena), world.frames_held());
    assert_eq!(again, before, "a later run kept pages");

    let live: Vec<_> = live.into_iter().map(|(_, &block)| block).collect();
    free_all(&mut arena, &live, &world);
    reading_release(&world, &mut arena);
    assert_eq!((arena.spans(), world.frames_held()), (0, 0));
}

/// The review of 31ea13990: a purge joins held runs into longer ones, and a
/// recommit mapped its run whole, so a small request needed the frames of
/// the whole run (an 8 KiB request, 500 pages) and could fail where the
/// shorter run it found before would have fitted. A recommit now maps the
/// request's pages from the run's front and keeps the rest held (the review
/// of f9aa98137: a page more than the request failed it when exactly its
/// pages were free); a reading after the block's free joins the front back
/// to the rest.
#[test]
fn a_request_recommits_its_own_pages_from_a_long_held_run() {
    let world = World::new(WindowId::Span, 304, 4 * 512);
    let mut arena = SpanArena::new(0);
    let mut mapped = 0;
    let small = Layout::from_size_align(5000, 8).unwrap();
    let anchor = (span_alloc(&world, &mut arena, small, &mut mapped), small.size());
    let rest: Vec<(NonNull<u8>, usize)> =
        (0..300).map(|_| (span_alloc(&world, &mut arena, small, &mut mapped), small.size())).collect();
    free_all(&mut arena, &rest, &world);
    world.purge(&mut arena, 0);
    world.flush();
    let before = (reading_release(&world, &mut arena), world.frames_held());
    let run = arena.held_pages();
    assert!(run > 400, "the drain held {run} pages");

    for kib in [8, 16, 64, 8, 200, 8] {
        let layout = Layout::from_size_align(kib << 10, 8).unwrap();
        assert!(arena.allocate(layout).is_err(), "the fixture left a free extent that fits {kib} KiB");
        let pages = arena.recommit_pages(layout).expect("the held run is long enough");
        // The request's bytes and its 8-byte header, in whole pages: no more.
        assert_eq!(pages, ((kib << 10) + 8).div_ceil(PAGE as usize), "a {kib} KiB request maps {pages} pages of a {run}-page run");
        let ptr = span_alloc_recommitting(&world, &mut arena, layout, &mut mapped);
        assert_eq!(world.frames_held(), before.1 + pages);
        unsafe { ptr.as_ptr().write_bytes(0x5a, layout.size()) };
        assert!(unsafe { std::slice::from_raw_parts(ptr.as_ptr(), layout.size()) }.iter().all(|&b| b == 0x5a));
        free_all(&mut arena, &[(ptr, layout.size())], &world);
        let after = (reading_release(&world, &mut arena), world.frames_held());
        assert_eq!(after, before, "a reading after a {kib} KiB block's free kept pages");
        assert_eq!(arena.held_pages(), run);
    }
    assert_eq!(mapped, 1);

    free_all(&mut arena, &[anchor], &world);
    reading_release(&world, &mut arena);
    assert_eq!((arena.spans(), world.frames_held()), (0, 0));
}

/// The review of 04ec90518: a block live across a reading leaves the run
/// held past it with its header in the block's last page, and the free
/// extent the block leaves ends at that header. A purge that held only the
/// extent's own whole pages kept the header's page mapped; a smaller block
/// next time split the run at a lower page and kept another, a page for
/// each size (49 pages for sizes from 400 KiB down to 16 KiB by 8 KiB, with
/// one 5,000-byte block live). A purge now joins a free extent to the held
/// runs beside it, so the pages between them go back with it.
#[test]
fn held_run_headers_do_not_pin_a_page_a_reading() {
    // Each block maps the whole held run again, about a span of frames,
    // which the fixture does not reuse: 17 sizes, 24 KiB apart.
    let world = World::new(WindowId::Span, 304, 20 * 512);
    let mut arena = SpanArena::new(0);
    let mut mapped = 0;
    let small = Layout::from_size_align(5000, 8).unwrap();
    let anchor = (span_alloc(&world, &mut arena, small, &mut mapped), small.size());
    let rest: Vec<(NonNull<u8>, usize)> =
        (0..300).map(|_| (span_alloc(&world, &mut arena, small, &mut mapped), small.size())).collect();
    assert_eq!(arena.spans(), 1);
    free_all(&mut arena, &rest, &world);
    world.purge(&mut arena, 0);
    world.flush();
    let before = (reading_release(&world, &mut arena), world.frames_held());
    assert!(before.0.mapped <= 3, "the drain left {before:?} with one 5,000-byte block live");

    for kib in (16..=400).rev().step_by(24) {
        let layout = Layout::from_size_align(kib << 10, 8).unwrap();
        let ptr = span_alloc_recommitting(&world, &mut arena, layout, &mut mapped);
        reading_release(&world, &mut arena);
        free_all(&mut arena, &[(ptr, layout.size())], &world);
        let after = (reading_release(&world, &mut arena), world.frames_held());
        assert_eq!(after, before, "a {kib} KiB block live across a reading kept pages after its free");
    }
    assert_eq!(mapped, 1);

    free_all(&mut arena, &[anchor], &world);
    reading_release(&world, &mut arena);
    assert_eq!((arena.spans(), world.frames_held()), (0, 0));
}

/// Sweep 2 at 0d14d4630 on the R240: breengel counted 56 pages against 48,
/// 14 of them arena 3's, whose live bytes were the same at both readings
/// (950,256) while its held pages fell from 293 to 279 with no recommitted
/// page left and its slack rose from 498 to 512. A span holding purged runs
/// emptied during the suite, a reading inside it gave the span back with
/// its held runs, and the blocks allocated again mapped a new span whole;
/// the arena then had under a span of slack, so the after reading kept the
/// new span's free pages mapped. A reading release now gives back the free pages an arena mapped
/// since its last reading, down to the slack it had then, so the same live
/// blocks map no more pages than before.
/// claim-lint:ok: the assertions below, and the R240 sweep report for 0d14d4630 (breengel 56 counted, arena 3 rows).
#[test]
fn a_span_given_back_with_held_runs_and_mapped_again_keeps_no_pages() {
    let world = World::new(WindowId::Span, 304, 8 * 512);
    let mut arena = SpanArena::new(0);
    let mut mapped = 0;
    let small = Layout::from_size_align(5000, 8).unwrap();
    let anchor = Layout::from_size_align(200 << 10, 8).unwrap();
    // Span A full of live 5,000-byte blocks; the first block that does not
    // fit it maps span B.
    let mut full = Vec::new();
    while arena.spans() < 2 {
        full.push((span_alloc(&world, &mut arena, small, &mut mapped), small.size()));
    }
    let first_b = full.pop().unwrap();
    // B: that block and a 200 KiB one stay; transients beside them go, and
    // the drain holds their whole pages.
    let anchor_b = (span_alloc(&world, &mut arena, anchor, &mut mapped), anchor.size());
    let transients: Vec<(NonNull<u8>, usize)> =
        (0..250).map(|_| (span_alloc(&world, &mut arena, small, &mut mapped), small.size())).collect();
    assert_eq!((arena.spans(), mapped), (2, 2));
    free_all(&mut arena, &transients, &world);
    world.purge(&mut arena, 0);
    world.flush();
    let before = (reading_release(&world, &mut arena), arena.held_pages());
    assert!(before.0.slack <= READING_SLACK && before.1 > 300, "the fixture's before reading: {before:?}");

    // The suite: B's blocks are freed, B empties and is kept, and a reading
    // gives it back with its held runs.
    free_all(&mut arena, &[first_b, anchor_b], &world);
    reading_release(&world, &mut arena);
    assert_eq!((arena.spans(), arena.held_pages()), (1, 0), "the reading did not give back the emptied span");
    // The same blocks again: A has no room and no held run, so a new span.
    let again = [
        (span_alloc_recommitting(&world, &mut arena, small, &mut mapped), small.size()),
        (span_alloc_recommitting(&world, &mut arena, anchor, &mut mapped), anchor.size()),
    ];
    assert_eq!((arena.spans(), mapped), (2, 3), "the blocks did not map a new span");

    let after = (reading_release(&world, &mut arena), arena.held_pages());
    assert_eq!(arena.recommitted_pages(), 0);
    let (pages, problem) = counted(before.0, after.0);
    assert!(!problem && after.0.mapped <= before.0.mapped && pages <= 0,
        "the same live blocks map {} pages after, {} before ({before:?} to {after:?}): the verdict counts {pages}",
        after.0.mapped, before.0.mapped);

    free_all(&mut arena, &again, &world);
    free_all(&mut arena, &full, &world);
    reading_release(&world, &mut arena);
    assert_eq!((arena.spans(), world.frames_held()), (0, 0));
}

// ---------------------------------------------------------------------------
// #3714: the frames and kmem reports leave the allocator as they found it.
//
// While a test arms it, this thread's heap is the kernel's, as the kernel's
// layers serve a layout (`kmem_core::route`): a size class (pages held until
// a reading release gives back empty slabs), this file's span arena over the
// simulated window (with `large.rs`'s recommit before a new span), or a vmap
// block. A report run with the heap armed shows in the arena's spans, its
// kept span, its recommitted pages and each layer's frames.

/// The kernel heap one armed test thread allocates from.
struct KernelHeap {
    world: *const World,
    arena: SpanArena,
    mapped: usize,
    /// Per size class: live objects and pages held.
    slabs: [(usize, usize); slab_cache::CLASS_COUNT],
    vmap_frames: usize,
    /// Each block the armed heap handed out: its layer and size.
    blocks: HashMap<usize, (Layer, usize)>,
}

/// What a report read may not move: the span arena's spans, whether it keeps
/// an empty one, its recommitted and held pages, and each layer's frames.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HeapState {
    spans: usize,
    kept: bool,
    recommitted: usize,
    held: usize,
    span_frames: usize,
    slab_pages: [usize; slab_cache::CLASS_COUNT],
    vmap_frames: usize,
}

impl KernelHeap {
    fn new(world: &World) -> KernelHeap {
        KernelHeap {
            world,
            arena: SpanArena::new(0),
            mapped: 0,
            slabs: [(0, 0); slab_cache::CLASS_COUNT],
            vmap_frames: 0,
            blocks: HashMap::new(),
        }
    }

    fn world(&self) -> &World {
        // SAFETY: the world outlives the heap (`KernelHeap::new`'s caller keeps both).
        unsafe { &*self.world }
    }

    fn allocate(&mut self, layout: Layout) -> *mut u8 {
        let layer = kmem_core::route(layout, 1 << 30).expect("a layout the kernel heap serves");
        let ptr = match layer {
            Layer::Slab => {
                let class = slab_cache::class_of(layout.size(), layout.align()).unwrap();
                let per_page = 4096 / slab_cache::CLASSES[class];
                let (live, pages) = &mut self.slabs[class];
                if *live == *pages * per_page {
                    *pages += 1;
                }
                *live += 1;
                unsafe { std::alloc::System.alloc(layout) }
            }
            Layer::Span => {
                // SAFETY: as `world`; the arena is this heap's own.
                let world = unsafe { &*self.world };
                span_alloc_recommitting(world, &mut self.arena, layout, &mut self.mapped).as_ptr()
            }
            Layer::Vmap => {
                self.vmap_frames += layout.size().div_ceil(4096);
                unsafe { std::alloc::System.alloc(layout) }
            }
        };
        self.blocks.insert(ptr as usize, (layer, layout.size()));
        ptr
    }

    /// Free `ptr` when this heap handed it out; false when it did not.
    fn free(&mut self, ptr: *mut u8, layout: Layout) -> bool {
        let Some((layer, size)) = self.blocks.remove(&(ptr as usize)) else { return false };
        match layer {
            Layer::Slab => {
                let class = slab_cache::class_of(layout.size(), layout.align()).unwrap();
                self.slabs[class].0 -= 1;
                unsafe { std::alloc::System.dealloc(ptr, layout) };
            }
            Layer::Span => {
                if let Some(span) = unsafe { self.arena.free(NonNull::new(ptr).unwrap(), size) }.unwrap() {
                    self.world().unmap_span(span);
                }
            }
            Layer::Vmap => {
                self.vmap_frames -= size.div_ceil(4096);
                unsafe { std::alloc::System.dealloc(ptr, layout) };
            }
        }
        true
    }

    /// A suite's reading release: the arena's (`reading_release`), and each
    /// size class gives back its empty slabs.
    fn reading_release(&mut self) {
        // SAFETY: as `world`.
        let world = unsafe { &*self.world };
        reading_release(world, &mut self.arena);
        for (class, (live, pages)) in self.slabs.iter_mut().enumerate() {
            *pages = live.div_ceil(4096 / slab_cache::CLASSES[class]);
        }
    }

    fn state(&self) -> HeapState {
        HeapState {
            spans: self.arena.spans(),
            kept: self.arena.has_retained(),
            recommitted: self.arena.recommitted_pages(),
            held: self.arena.held_pages(),
            span_frames: self.world().frames_held(),
            slab_pages: self.slabs.map(|(_, pages)| pages),
            vmap_frames: self.vmap_frames,
        }
    }
}

thread_local! {
    /// The armed heap of this thread, or null. Taken while the heap itself
    /// runs, so the fixture's own allocations go to the host.
    static ARMED: Cell<*mut KernelHeap> = const { Cell::new(std::ptr::null_mut()) };
}

struct TestHeap;

unsafe impl std::alloc::GlobalAlloc for TestHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let heap = ARMED.with(|armed| armed.replace(std::ptr::null_mut()));
        if heap.is_null() {
            return unsafe { std::alloc::System.alloc(layout) };
        }
        let ptr = unsafe { (*heap).allocate(layout) };
        ARMED.with(|armed| armed.set(heap));
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let heap = ARMED.with(|armed| armed.replace(std::ptr::null_mut()));
        let freed = !heap.is_null() && unsafe { (*heap).free(ptr, layout) };
        if !heap.is_null() {
            ARMED.with(|armed| armed.set(heap));
        }
        if !freed {
            unsafe { std::alloc::System.dealloc(ptr, layout) };
        }
    }
}

#[global_allocator]
static TEST_HEAP: TestHeap = TestHeap;

/// Run `f` with this thread's heap armed as `heap`. Each block the armed heap
/// handed out must be freed inside `f`.
fn armed<R>(heap: &mut KernelHeap, f: impl FnOnce() -> R) -> R {
    ARMED.with(|armed| armed.set(heap));
    let result = f();
    ARMED.with(|armed| armed.set(std::ptr::null_mut()));
    assert!(heap.blocks.is_empty(), "{} blocks of the armed heap outlived it", heap.blocks.len());
    result
}

/// A frame metadata of `frames` allocated frames over the sites in `SITES`,
/// for the census to walk.
struct Census {
    frames: Vec<frame_census::Frame>,
}

const CENSUS_SITES: [(&str, u32); 6] = [
    ("kernel/src/memory/large.rs", 294),
    ("kernel/src/memory/anon_map.rs", 158),
    ("kernel/src/memory/process_memory.rs", 77),
    ("kernel/src/memory/kernel_stack.rs", 40),
    // The same location twice, as codegen units can duplicate it.
    ("kernel/src/memory/anon_map.rs", 158),
    ("/build/registry/src/x86_64-0.15.4/src/structures/paging/mapper.rs", 12),
];

impl frame_census::Source for Census {
    fn walk(&self, visit: &mut dyn FnMut(frame_census::Frame)) {
        self.frames.iter().for_each(|&frame| visit(frame));
    }
    fn site(&self, slot: usize) -> Option<(&'static str, u32)> {
        CENSUS_SITES.get(slot).copied()
    }
    fn site_owner(&self, file: Option<&'static str>, mapped: bool) -> u8 {
        match file {
            None => 7,
            Some(file) if file.contains("process_memory") => 3,
            Some(file) if file.contains("kernel_stack") => 5,
            Some(_) if mapped => 2,
            Some(_) => 7,
        }
    }
    fn owners(&self) -> &[(u8, &'static str)] {
        &[(1, "user_stacks"), (2, "user_pages"), (3, "page_tables"), (4, "page_cache"), (5, "kernel_stacks"), (6, "buffers"), (7, "other")]
    }
    fn used_and_free(&self) -> (usize, usize) {
        (self.frames.len() + 3, 9000)
    }
}

fn census() -> Census {
    use frame_census::{Frame, Refs};
    let mut frames = Vec::new();
    for (site, count, refs) in [(1u16, 512, Refs::None), (2, 40, Refs::Owned), (3, 9, Refs::None), (4, 4, Refs::None), (5, 6, Refs::Owned), (6, 2, Refs::External), (0, 1, Refs::None)] {
        frames.extend((0..count).map(|_| Frame { site, refs, owner: 0 }));
    }
    frames.push(Frame { site: 3, refs: Refs::None, owner: 1 });
    Census { frames }
}

/// The census text, the format `/proc/breenix/frames` begins with: totals,
/// an owner row per owner, and a site row per location, most frames first,
/// with a location's duplicate statics merged.
const CENSUS_TEXT: &str = "used 578\nallocated 575\nlost 3\nfree_list 9000\n\
owner user_stacks 1\nowner user_pages 48\nowner page_tables 9\nowner page_cache 0\nowner kernel_stacks 4\nowner buffers 0\nowner other 513\n\
site 512 mapped=0 external=0 memory/large.rs:294\n\
site 46 mapped=46 external=0 memory/anon_map.rs:158\n\
site 10 mapped=0 external=0 memory/process_memory.rs:77\n\
site 4 mapped=0 external=0 memory/kernel_stack.rs:40\n\
site 2 mapped=0 external=2 x86_64-0.15.4/src/structures/paging/mapper.rs:12\n\
site 1 mapped=0 external=0 unknown:0\n";

/// A kmem report about as long as the kernel's: 120 lines.
fn kmem_lines(out: &mut dyn std::fmt::Write) -> std::fmt::Result {
    for line in 0..120 {
        writeln!(out, "span_arena_{line} spans=1 kept=0 used_bytes=123456 held_pages=17 recommitted_pages=0 epoch={line}")?;
    }
    Ok(())
}

/// The census text keeps its format: totals, owners, then sites most frames
/// first, duplicate locations merged and dependency paths shortened.
#[test]
fn the_frames_census_keeps_its_text() {
    static REPORTS: report::Reports = report::Reports::new();
    let reports = &REPORTS;
    assert!(reports.reserve_room(report::KMEM_TEXT));
    let source = census();
    let content = reports
        .open(report::Report::Frames, true, |out, scratch| Ok(frame_census::write(&source, out, scratch)?))
        .unwrap();
    assert_eq!(std::str::from_utf8(content.as_slice()).unwrap(), CENSUS_TEXT);
}

/// #3714: breengel windows/churn's held rule failed at the span site because
/// the frames and kmem reads it takes after a reading release mapped a span
/// (or recommitted pages) for their own text, which stayed after the read
/// for the next census to count. Each report, opened and read twice over and
/// closed after a reading release emptied the arena, leaves the arena's
/// spans, kept span, recommitted and held pages and each layer's frames as
/// they were.
#[test]
fn a_report_read_after_a_reading_release_leaves_the_allocator_as_it_was() {
    let world = World::new(WindowId::Span, 305, 8 * 512);
    // Boot: the reports' room is reserved before any reading.
    static REPORTS: report::Reports = report::Reports::new();
    let reports = &REPORTS;
    assert!(reports.reserve_room(report::KMEM_TEXT));
    let source = census();
    let mut kmem_text = String::new();
    kmem_lines(&mut kmem_text).unwrap();
    let mut heap = KernelHeap::new(&world);

    // Work before the reading leaves the arena a span, empty and kept; the
    // reading release gives it back.
    armed(&mut heap, || drop(Vec::<u8>::with_capacity(96 << 10)));
    assert!(heap.arena.has_retained());
    heap.reading_release();
    let before = heap.state();
    assert_eq!((before.spans, before.span_frames), (0, 0), "the reading release emptied the arena");

    let mut copy = vec![0u8; 64 << 10];
    let read = |report: report::Report, heap: &mut KernelHeap, copy: &mut [u8]| -> usize {
        armed(heap, || {
            let mut copied = 0;
            for _ in 0..2 {
                let content = match report {
                    report::Report::Frames => {
                        reports.open(report, true, |out, scratch| Ok(frame_census::write(&source, out, scratch)?))
                    }
                    report::Report::Kmem => reports.open(report, true, |out, _| Ok(kmem_lines(out)?)),
                }
                .unwrap();
                // A second descriptor on the same open, as dup and fork make.
                let shared = content.clone();
                copied = shared.len();
                copy[..copied].copy_from_slice(shared.as_slice());
                drop(content);
                assert_eq!(&copy[..copied], shared.as_slice(), "a copy's text moved when the other was closed");
            }
            copied
        })
    };

    let frames = read(report::Report::Frames, &mut heap, &mut copy);
    assert_eq!(std::str::from_utf8(&copy[..frames]).unwrap(), CENSUS_TEXT);
    assert_eq!(heap.state(), before, "the frames report moved the allocator it measures");

    let kmem = read(report::Report::Kmem, &mut heap, &mut copy);
    assert_eq!(&copy[..kmem], kmem_text.as_bytes());
    assert_eq!(heap.state(), before, "the kmem report moved the allocator it measures");
}

/// #3713 review: a slot is held until its last descriptor closes, and anyone
/// may open the reports, so an unprivileged process that kept descriptors
/// open could hold the 3 slots of a report and make root's readings (the
/// suites' memory records) EBUSY. However many unprivileged opens are held, root's open still
/// renders; only the unprivileged open that finds its slots held is EBUSY.
#[test]
fn descriptors_an_unprivileged_process_holds_leave_root_a_report_slot() {
    static REPORTS: report::Reports = report::Reports::new();
    assert!(REPORTS.reserve_room(report::KMEM_TEXT));
    for kind in [report::Report::Frames, report::Report::Kmem] {
        let open = |privileged| REPORTS.open(kind, privileged, |out, _| Ok(write!(out, "snapshot")?));
        let mut held = Vec::new();
        while let Ok(content) = open(false) {
            held.push(content);
            assert!(held.len() < report::SLOTS, "{kind:?}: unprivileged opens held every slot");
        }
        assert_eq!(open(false).err(), Some(-16), "{kind:?}: an unprivileged open past its slots");
        let root = open(true);
        assert_eq!(root.as_ref().map(|content| content.as_slice()).ok(), Some(&b"snapshot"[..]), "{kind:?}: root's open");
        drop(root);
        drop(held);
        assert!(open(false).is_ok(), "{kind:?}: a slot is free again once its descriptors close");
    }
}
