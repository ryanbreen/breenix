//! E1-4: allocation failure, contexts and reclaim, over the kernel's heap_index.
//!
//! One simulated CPU drives the front. Other CPUs exist only as holders of a
//! lock under a fixed schedule (`sim::SimLock`), so the interleavings are
//! fixed, and the tests use neither threads nor time.
//!
//! E1-9 retired the fixed heap these tests first drove. Requests above a
//! page now go to the span and vmap layers, which a `heap_index` heap behind
//! a simulated lock stands in for here (`Arena` as `Large`), and the same
//! properties are checked of that path: one scan relieves a full layer, an
//! interrupt-context or `Atomic` request makes one `try_lock` and runs no
//! shrinker, a `NoReclaim` request runs 0 shrinkers, a shrinker's own request is
//! `Atomic`, and a held shrinker lock is skipped.
use std::alloc::Layout;
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::sync::atomic::Ordering;

#[allow(dead_code)]
#[path = "../../../kernel/src/memory/heap_index.rs"]
mod heap_index;
// The front's own code; the report-only helpers are the kernel's.
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kmem_core.rs"]
mod kmem_core;
#[path = "kmem_front/sim.rs"]
mod sim;

use heap_index::Heap;
use kmem_core::{AllocError, Cpu, Ctx, Front, Large, Miss, Pool, Reclaim, ReclaimCtx, Registry, Shrinker, Small, Stats};
use sim::SimLock;

const ARENA_BYTES: usize = 64 * 1024;
const RESERVE_BYTES: usize = 16 * 1024;
const HELD_BLOCK: usize = 1024;
const PAGE: usize = 4096;
/// `Stats`'s index of `Ctx::Atomic`.
const ATOMIC: usize = 2;

/// A heap_index heap behind a simulated lock.
struct Arena {
    backing: Vec<u64>,
    lock: SimLock<Heap>,
}

impl Arena {
    fn new(bytes: usize) -> Self {
        let mut backing = vec![0u64; bytes / 8];
        let mut heap = Heap::empty();
        unsafe { heap.init(backing.as_mut_ptr().cast(), bytes) };
        Self { backing, lock: SimLock::new(heap) }
    }
}

impl Pool for Arena {
    fn take(&self, layout: Layout, wait: bool) -> Result<NonNull<u8>, Miss> {
        let mut heap = if wait { self.lock.lock() } else { self.lock.try_lock().ok_or(Miss::Busy)? };
        heap.allocate(layout).0.ok_or(Miss::Exhausted)
    }

    fn contains(&self, ptr: NonNull<u8>) -> bool {
        let start = self.backing.as_ptr() as usize;
        (start..start + self.backing.len() * 8).contains(&(ptr.as_ptr() as usize))
    }

    unsafe fn give(&self, ptr: NonNull<u8>) {
        unsafe { self.lock.lock().deallocate(ptr) }
    }

    unsafe fn resize(&self, ptr: NonNull<u8>, new_size: usize) -> bool {
        unsafe { self.lock.lock().resize_in_place(ptr, new_size) }
    }
}

/// The span and vmap layers as one `heap_index` heap: a request that may not
/// wait takes the lock with one `try_lock`, and a held lock is `Refused`, as
/// the kernel's layers report it; a heap with no extent is `NoFrames`.
impl Large for Arena {
    fn take(&self, layout: Layout, ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
        let mut heap = if ctx.may_wait() { self.lock.lock() } else { self.lock.try_lock().ok_or(AllocError::Refused)? };
        heap.allocate(layout).0.ok_or(AllocError::NO_FRAME)
    }

    fn contains(&self, ptr: NonNull<u8>) -> bool {
        Pool::contains(self, ptr)
    }

    unsafe fn give(&self, ptr: NonNull<u8>, _layout: Layout) {
        unsafe { self.lock.lock().deallocate(ptr) }
    }

    unsafe fn resize(&self, ptr: NonNull<u8>, layout: Layout, new_size: usize, ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
        if unsafe { self.lock.lock().resize_in_place(ptr, new_size) } {
            return Ok(ptr);
        }
        let new_layout = Layout::from_size_align(new_size, layout.align()).unwrap();
        let new_ptr = Large::take(self, new_layout, ctx)?;
        unsafe {
            std::ptr::copy_nonoverlapping(ptr.as_ptr(), new_ptr.as_ptr(), layout.size().min(new_size));
            self.lock.lock().deallocate(ptr);
        }
        Ok(new_ptr)
    }
}

/// These tests drive the path above a page, so their front has a
/// small-object layer that serves no request (`slab_magazine.rs` drives that
/// layer).
struct NoSmall;

impl Small for NoSmall {
    fn serves(&self, _: Layout) -> bool {
        false
    }

    fn take(&self, _: Layout, _: bool) -> Result<NonNull<u8>, Miss> {
        unreachable!("no request is routed to this layer")
    }

    unsafe fn give(&self, _: NonNull<u8>, _: Layout) {
        unreachable!("no request is routed to this layer")
    }

    fn same_object(&self, _: Layout, _: Layout) -> bool {
        false
    }

    fn drain_own(&self, _: bool) {}

    fn drain(&self, _: usize) -> bool {
        true
    }

    fn cpus(&self) -> usize {
        0
    }

    fn release_freed(&self, _target: usize) -> usize {
        0
    }
}

/// The simulated CPU. Masking interrupts on one CPU with no interrupt
/// source is the identity.
struct SimCpu {
    interrupt: bool,
}

impl Cpu for SimCpu {
    fn in_irq_context(&self) -> bool {
        self.interrupt
    }

    fn id(&self) -> usize {
        0
    }

    fn masked<R>(&self, f: impl FnOnce() -> R) -> R {
        f()
    }
}

/// A heap, its reserve, and the cache that holds most of the heap.
struct World {
    main: Arena,
    reserve: Arena,
    shrinkers: Registry,
    reclaim: Reclaim,
    stats: Stats,
    /// Blocks the cache holds and its shrinker can give back.
    held: RefCell<Vec<NonNull<u8>>>,
    /// The cache's own lock, which its shrinker takes with `try_lock`.
    cache_lock: SimLock<()>,
    scans: Cell<u32>,
    /// A request the shrinker makes before it gives memory back, and its result.
    scan_request: Cell<Option<Layout>>,
    scan_result: Cell<Option<Result<NonNull<u8>, AllocError>>>,
}

thread_local! {
    static WORLD: Cell<Option<&'static World>> = const { Cell::new(None) };
}

fn world() -> &'static World {
    WORLD.with(Cell::get).expect("no world on this thread")
}

fn cache_count() -> usize {
    world().held.borrow().len() * HELD_BLOCK / PAGE
}

/// The cache's shrinker: `try_lock` its lock, then free blocks from the end
/// of its list until the target's bytes are given back.
fn cache_scan(target: usize, _ctx: ReclaimCtx) -> usize {
    let world = world();
    world.scans.set(world.scans.get() + 1);
    let Some(_guard) = world.cache_lock.try_lock() else {
        return 0;
    };
    if let Some(layout) = world.scan_request.take() {
        let result = allocate(world, Request { layout, ctx: Ctx::Normal, in_irq_context: false });
        world.scan_result.set(Some(result));
    }
    let mut freed = 0;
    while freed < target * PAGE {
        let Some(ptr) = world.held.borrow_mut().pop() else {
            break;
        };
        unsafe { world.main.lock.lock().deallocate(ptr) };
        freed += HELD_BLOCK;
    }
    freed / PAGE
}

impl World {
    /// A heap filled to capacity by the cache's blocks, with an empty reserve
    /// and the cache's shrinker registered.
    fn full() -> &'static World {
        let world: &'static World = Box::leak(Box::new(World {
            main: Arena::new(ARENA_BYTES),
            reserve: Arena::new(RESERVE_BYTES),
            shrinkers: Registry::new(),
            reclaim: Reclaim::new(),
            stats: Stats::new(),
            held: RefCell::new(Vec::new()),
            cache_lock: SimLock::new(()),
            scans: Cell::new(0),
            scan_request: Cell::new(None),
            scan_result: Cell::new(None),
        }));
        WORLD.with(|cell| cell.set(Some(world)));
        let block = Layout::from_size_align(HELD_BLOCK, 8).unwrap();
        while let (Some(ptr), _) = world.main.lock.lock().allocate(block) {
            world.held.borrow_mut().push(ptr);
        }
        assert!(world.held.borrow().len() >= 8, "the cache holds enough to relieve a 4 KiB request");
        let shrinker = Box::leak(Box::new(Shrinker::new("cache", 1, cache_count, cache_scan)));
        world.shrinkers.register(shrinker);
        world
    }
}

/// One request as the CPU makes it.
struct Request {
    layout: Layout,
    ctx: Ctx,
    in_irq_context: bool,
}

/// The front under test.
fn allocate(world: &'static World, request: Request) -> Result<NonNull<u8>, AllocError> {
    let front = Front {
        large: &world.main,
        reserve: &world.reserve,
        small: &NoSmall,
        shrinkers: &world.shrinkers,
        reclaim: &world.reclaim,
        stats: &world.stats,
    };
    front.allocate(request.layout, request.ctx, &SimCpu { interrupt: request.in_irq_context })
}

fn page() -> Layout {
    Layout::from_size_align(4096, 8).unwrap()
}

#[test]
fn a_full_heap_is_relieved_by_its_shrinker_after_one_scan() {
    let world = World::full();
    let ptr = allocate(world, Request { layout: page(), ctx: Ctx::Normal, in_irq_context: false });
    assert!(ptr.is_ok(), "a full heap whose cache can give back enough bytes failed the request");
    assert_eq!(world.scans.get(), 1, "the request ran the shrinker exactly once");
}

#[test]
fn an_interrupt_request_never_waits_for_a_held_heap_lock() {
    let world = World::full();
    // Another CPU holds the heap lock and releases it only after three polls.
    world.main.lock.hold_elsewhere(Some(3));
    let ptr = allocate(world, Request { layout: page(), ctx: Ctx::Normal, in_irq_context: true });
    assert_eq!(world.main.lock.waits(), 0, "an interrupt-context request waited on the heap lock");
    assert_eq!(world.main.lock.try_locks(), 1, "an interrupt-context request makes one try_lock");
    assert_eq!(world.scans.get(), 0, "an interrupt-context request ran a shrinker");
    // With the layer's lock busy it is served from the reserve. The kernel's
    // layers count the busy lock as a refusal themselves (`STATS.refuse`).
    assert!(ptr.is_ok(), "the reserve did not serve an interrupt-context request");
    assert!(world.reserve.lock.lock().used() > 0, "the request did not come from the reserve");
    assert_eq!(world.stats.slow[ATOMIC].load(Ordering::Relaxed), 1, "the request did not run as Atomic");
    assert_eq!(world.stats.reserve_hits.load(Ordering::Relaxed), 1);
}

#[test]
fn an_atomic_request_the_reserve_cannot_serve_fails_without_waiting() {
    let world = World::full();
    world.main.lock.hold_elsewhere(Some(3));
    world.reserve.lock.hold_elsewhere(Some(3));
    let result = allocate(world, Request { layout: page(), ctx: Ctx::Atomic, in_irq_context: false });
    assert_eq!(result, Err(AllocError::Refused));
    assert_eq!((world.main.lock.try_locks(), world.main.lock.waits()), (1, 0));
    assert_eq!((world.reserve.lock.try_locks(), world.reserve.lock.waits()), (1, 0));
    assert_eq!(world.scans.get(), 0);
    // An exhausted heap and a reserve too small for the request.
    let world = World::full();
    let big = Layout::from_size_align(RESERVE_BYTES, 8).unwrap();
    let result = allocate(world, Request { layout: big, ctx: Ctx::Atomic, in_irq_context: false });
    assert_eq!(result, Err(AllocError::NO_FRAME));
    assert_eq!(world.scans.get(), 0);
}

/// A thread that brings a page back from swap can wait for a lock, and must not
/// be refused for one that is busy.
#[test]
fn a_paging_request_waits_for_the_reserve() {
    let world = World::full();
    world.main.lock.hold_elsewhere(Some(3));
    world.reserve.lock.hold_elsewhere(Some(3));
    let result = allocate(world, Request { layout: page(), ctx: Ctx::Paging, in_irq_context: false });
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(world.scans.get(), 0, "a Paging request ran a shrinker");
    assert_eq!(world.stats.reserve_hits.load(Ordering::Relaxed), 1);
}

/// A slab layer with no page left but those set aside for swap, which it reaches
/// only in an attempt that may wait (`frame_allocator::allocate_slab_frame`).
struct SetAside(Arena);

impl Small for SetAside {
    fn serves(&self, layout: Layout) -> bool {
        layout.size() <= PAGE
    }

    fn take(&self, layout: Layout, wait: bool) -> Result<NonNull<u8>, Miss> {
        if wait { Pool::take(&self.0, layout, true) } else { Err(Miss::Exhausted) }
    }

    unsafe fn give(&self, ptr: NonNull<u8>, _: Layout) {
        unsafe { Pool::give(&self.0, ptr) }
    }

    fn same_object(&self, _: Layout, _: Layout) -> bool {
        false
    }

    fn drain_own(&self, _: bool) {}

    fn drain(&self, _: usize) -> bool {
        true
    }

    fn cpus(&self) -> usize {
        0
    }

    fn release_freed(&self, _: usize) -> usize {
        0
    }
}

/// Defect: the small requests of a commit that swap waits for had only the heap's
/// emergency reserve, 0.5 MiB with 1 GB, which they share with interrupt handlers.
#[test]
fn a_small_paging_request_gets_a_page_set_aside_before_the_reserve() {
    let world = World::full();
    let small = SetAside(Arena::new(ARENA_BYTES));
    let front = Front {
        large: &world.main,
        reserve: &world.reserve,
        small: &small,
        shrinkers: &world.shrinkers,
        reclaim: &world.reclaim,
        stats: &world.stats,
    };
    let layout = Layout::from_size_align(64, 8).unwrap();
    let cpu = SimCpu { interrupt: false };
    let block = front.allocate(layout, Ctx::Paging, &cpu).unwrap();
    assert!(Pool::contains(&small.0, block));
    // An interrupt handler's still comes from the reserve.
    let block = front.allocate(layout, Ctx::Atomic, &cpu).unwrap();
    assert!(Pool::contains(&world.reserve, block));
}

#[test]
fn a_noreclaim_request_runs_no_shrinker() {
    let world = World::full();
    let result = allocate(world, Request { layout: page(), ctx: Ctx::NoReclaim, in_irq_context: false });
    assert_eq!(result, Err(AllocError::NO_FRAME));
    assert_eq!(world.scans.get(), 0, "a NoReclaim request ran a shrinker");
    assert_eq!(world.reserve.lock.try_locks(), 0, "a NoReclaim request used the reserve");
}

#[test]
fn a_shrinker_that_allocates_gets_an_atomic_allocation_and_no_recursive_reclaim() {
    let world = World::full();
    world.scan_request.set(Some(Layout::from_size_align(HELD_BLOCK, 8).unwrap()));
    let outer = allocate(world, Request { layout: page(), ctx: Ctx::Normal, in_irq_context: false });
    assert!(outer.is_ok(), "the outer request is met after the scan");
    let inner = world.scan_result.take().expect("the shrinker made its request");
    assert!(inner.is_ok(), "the shrinker's request is served from the reserve");
    assert_eq!(world.scans.get(), 1, "the shrinker's request reclaimed again");
    assert_eq!(world.stats.reclaim_busy.load(Ordering::Relaxed), 0, "the shrinker's request entered reclaim");
    assert_eq!(world.stats.slow[ATOMIC].load(Ordering::Relaxed), 1, "the shrinker's request did not run as Atomic");
    assert_eq!(world.stats.reserve_hits.load(Ordering::Relaxed), 1);
}

#[test]
fn a_shrinker_whose_lock_is_held_is_skipped_without_waiting() {
    let world = World::full();
    // The caller itself holds the cache's lock while it allocates.
    world.cache_lock.hold_elsewhere(None);
    let result = allocate(world, Request { layout: page(), ctx: Ctx::Normal, in_irq_context: false });
    assert_eq!(result, Err(AllocError::NO_FRAME));
    assert_eq!(world.scans.get(), 1);
    assert_eq!((world.cache_lock.try_locks(), world.cache_lock.waits()), (1, 0));
}

thread_local! {
    static ORDER: RefCell<Vec<(&'static str, usize)>> = const { RefCell::new(Vec::new()) };
}

fn one() -> usize {
    1
}

fn scan_named(name: &'static str, target: usize, gives: usize) -> usize {
    ORDER.with(|order| order.borrow_mut().push((name, target)));
    target.min(gives)
}

fn scan_cheap(target: usize, _: ReclaimCtx) -> usize {
    scan_named("cheap", target, 3)
}

fn scan_middle(target: usize, _: ReclaimCtx) -> usize {
    scan_named("middle", target, 10)
}

fn scan_dear(target: usize, _: ReclaimCtx) -> usize {
    scan_named("dear", target, 5)
}

static CHEAP: Shrinker = Shrinker::new("cheap", 1, one, scan_cheap);
static MIDDLE: Shrinker = Shrinker::new("middle", 2, one, scan_middle);
static DEAR: Shrinker = Shrinker::new("dear", 3, one, scan_dear);

#[test]
fn shrinkers_run_in_cost_order_and_stop_at_the_target() {
    let registry = Registry::new();
    for shrinker in [&DEAR, &CHEAP, &MIDDLE] {
        registry.register(shrinker);
    }
    assert_eq!(registry.reclaim(9), 9);
    let order = ORDER.with(|order| order.borrow().clone());
    assert_eq!(order, [("cheap", 9), ("middle", 6)], "a shrinker ran out of cost order or after the target was met");
}

/// Check first (E1 plan, E1-7): a heap_index block with a free extent after
/// it. `realloc` to a larger size keeps the block's address when the extent
/// after it holds the growth, and a shrink keeps it too and gives the tail
/// back. The old realloc allocates a new block and copies on each call, so
/// both pointers move.
#[test]
fn a_block_with_free_space_after_it_is_resized_in_place() {
    let main = Arena::new(ARENA_BYTES);
    let reserve = Arena::new(RESERVE_BYTES);
    let (shrinkers, reclaim, stats) = (Registry::new(), Reclaim::new(), Stats::new());
    let front = Front { large: &main, reserve: &reserve, small: &NoSmall, shrinkers: &shrinkers, reclaim: &reclaim, stats: &stats };
    let cpu = SimCpu { interrupt: false };
    let layout = Layout::from_size_align(8192, 8).unwrap();
    let ptr = front.allocate(layout, Ctx::Normal, &cpu).unwrap();
    let bytes = |ptr: NonNull<u8>, len: usize| unsafe { std::slice::from_raw_parts(ptr.as_ptr(), len).to_vec() };
    let pattern: Vec<u8> = (0..8192).map(|i| (i * 7 + 3) as u8).collect();
    unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), ptr.as_ptr(), pattern.len()) };

    let grown = unsafe { front.reallocate(ptr, layout, 3 * 8192, &cpu) }.unwrap();
    assert_eq!(grown, ptr, "a block with a free extent after it moved when it grew");
    assert_eq!(bytes(grown, 8192), pattern);
    let used = main.lock.lock().used();

    let grown_layout = Layout::from_size_align(3 * 8192, 8).unwrap();
    let shrunk = unsafe { front.reallocate(grown, grown_layout, 4096, &cpu) }.unwrap();
    assert_eq!(shrunk, ptr, "a block moved when it shrank");
    assert_eq!(bytes(shrunk, 4096), pattern[..4096]);
    assert_eq!(used - main.lock.lock().used(), 3 * 8192 - 4096, "the shrink gave its tail back");

    unsafe { front.deallocate(shrunk, Layout::from_size_align(4096, 8).unwrap()) };
    let heap = main.lock.lock();
    assert_eq!((heap.used(), heap.free_shape()), (0, (1, ARENA_BYTES as u32)), "the heap coalesced whole");
}
