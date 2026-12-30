//! E1-6: slab caches with per-CPU magazines, through the allocator's front.
//!
//! The front, the slab caches and the magazine layer are the kernel's own
//! code. The page layer underneath is simulated, with a page limit. CPUs are
//! simulated as explicit parameters under a fixed schedule: no threads and no
//! timing.
use std::alloc::Layout;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ptr::NonNull;
use std::sync::atomic::AtomicPtr;

#[allow(dead_code)]
#[path = "../../../kernel/src/memory/heap_index.rs"]
mod heap_index;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kmem_core.rs"]
mod kmem_core;
// The kernel's glue reads the descriptor cache and the overhead pages.
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/magazine.rs"]
mod magazine;
#[path = "../../../kernel/src/memory/slab_cache.rs"]
mod slab_cache;

use heap_index::Heap;
use kmem_core::{cpu_of_base, AllocError, Cpu, Ctx, Front, Large, Miss, Pool, Reclaim, ReclaimCtx, Registry, Shrinker, Small, Stats};
use magazine::{CpuCaches, Kmem, UPDATE_MS};
use slab_cache::{class_of, Backing, Short, Slab, CLASSES, CLASS_COUNT, PAGE};

const ARENA_BYTES: usize = 1 << 20;

/// A heap_index heap behind a lock that counts its acquisitions.
struct Arena {
    backing: Vec<u64>,
    heap: RefCell<Heap>,
    acquisitions: Cell<u64>,
}

impl Arena {
    fn new(bytes: usize) -> Self {
        let mut backing = vec![0u64; bytes / 8];
        let mut heap = Heap::empty();
        unsafe { heap.init(backing.as_mut_ptr().cast(), bytes) };
        Self { backing, heap: RefCell::new(heap), acquisitions: Cell::new(0) }
    }

    fn locked(&self) -> std::cell::RefMut<'_, Heap> {
        self.acquisitions.set(self.acquisitions.get() + 1);
        self.heap.borrow_mut()
    }
}

impl Pool for Arena {
    fn take(&self, layout: Layout, _wait: bool) -> Result<NonNull<u8>, Miss> {
        self.locked().allocate(layout).0.ok_or(Miss::Exhausted)
    }

    fn contains(&self, ptr: NonNull<u8>) -> bool {
        let start = self.backing.as_ptr() as usize;
        (start..start + self.backing.len() * 8).contains(&(ptr.as_ptr() as usize))
    }

    unsafe fn give(&self, ptr: NonNull<u8>) {
        unsafe { self.locked().deallocate(ptr) }
    }

    unsafe fn resize(&self, ptr: NonNull<u8>, new_size: usize) -> bool {
        unsafe { self.locked().resize_in_place(ptr, new_size) }
    }
}

/// The layers above a page as one heap whose lock counts acquisitions, as
/// the reserve's does: the shared lock these tests count against.
impl Large for Arena {
    fn take(&self, layout: Layout, _ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
        self.locked().allocate(layout).0.ok_or(AllocError::NO_FRAME)
    }

    fn contains(&self, ptr: NonNull<u8>) -> bool {
        Pool::contains(self, ptr)
    }

    unsafe fn give(&self, ptr: NonNull<u8>, _layout: Layout) {
        unsafe { self.locked().deallocate(ptr) }
    }

    unsafe fn resize(&self, ptr: NonNull<u8>, _layout: Layout, new_size: usize, _ctx: Ctx) -> Result<NonNull<u8>, AllocError> {
        if unsafe { self.locked().resize_in_place(ptr, new_size) } {
            Ok(ptr)
        } else {
            Err(AllocError::NO_FRAME)
        }
    }
}

/// The page layer: page-aligned host pages, at most `limit` at once, and the
/// per-page slab record that `FrameMeta` holds in the kernel.
struct SimPages {
    limit: Cell<usize>,
    in_use: RefCell<HashSet<usize>>,
    slabs: RefCell<HashMap<usize, usize>>,
    now: Cell<u64>,
    /// Another CPU holds the frame allocator's free-list lock.
    frame_lock_held: Cell<bool>,
    /// Page requests that waited for that held lock.
    frame_waits: Cell<u64>,
    /// The pages past `limit` for a thread that frees memory, and whether it is
    /// one that asks.
    aside: Cell<usize>,
    paging: Cell<bool>,
    /// The pages that went back as set aside ones.
    aside_back: Cell<usize>,
}

fn page_layout() -> Layout {
    Layout::from_size_align(PAGE, PAGE).unwrap()
}

impl Backing for SimPages {
    fn take_page(&self, wait: bool) -> Result<NonNull<u8>, Short> {
        if self.frame_lock_held.get() {
            if !wait {
                return Err(Short::Busy);
            }
            // A waiting request waits for the free-list lock; the holder is
            // modelled as releasing it.
            self.frame_waits.set(self.frame_waits.get() + 1);
        }
        let aside = if self.paging.get() { self.aside.get() } else { 0 };
        if self.in_use.borrow().len() >= self.limit.get().saturating_add(aside) {
            return Err(Short::NoPage);
        }
        let page = NonNull::new(unsafe { std::alloc::alloc(page_layout()) }).ok_or(Short::NoPage)?;
        self.in_use.borrow_mut().insert(page.as_ptr() as usize);
        Ok(page)
    }

    fn give_page(&self, page: NonNull<u8>) {
        let address = page.as_ptr() as usize;
        assert!(self.in_use.borrow_mut().remove(&address), "a page given back twice or never taken");
        assert!(!self.slabs.borrow().contains_key(&address), "a page given back with its slab record set");
        unsafe { std::alloc::dealloc(page.as_ptr(), page_layout()) };
    }

    fn give_page_set_aside(&self, page: NonNull<u8>) {
        self.aside_back.set(self.aside_back.get() + 1);
        self.give_page(page);
    }

    fn set_slab(&self, page: NonNull<u8>, slab: *mut Slab) {
        let address = page.as_ptr() as usize;
        assert!(self.in_use.borrow().contains(&address), "a slab record for a page not taken");
        if slab.is_null() {
            self.slabs.borrow_mut().remove(&address);
        } else {
            self.slabs.borrow_mut().insert(address, slab as usize);
        }
    }

    fn slab(&self, page: NonNull<u8>) -> *mut Slab {
        self.slabs.borrow().get(&(page.as_ptr() as usize)).map_or(std::ptr::null_mut(), |&slab| slab as *mut Slab)
    }

    fn now_ms(&self) -> u64 {
        self.now.get()
    }

    fn set_aside(&self) -> bool {
        self.paging.get()
    }
}

/// The small-object layer as the kernel's `KernelSmall` presents it, over the
/// simulated pages, on the CPU the schedule is running on.
struct SimSmall<'a> {
    kmem: &'a Kmem<SimPages>,
    cpu: Option<usize>,
    /// Off: the slow path's step 2 reaches no other CPU, as the plan's first
    /// draft had it.
    remote_drains: bool,
}

fn miss(short: Short) -> Miss {
    match short {
        Short::Busy => Miss::Busy,
        Short::NoPage => Miss::Exhausted,
    }
}

impl Small for SimSmall<'_> {
    fn serves(&self, layout: Layout) -> bool {
        class_of(layout.size(), layout.align()).is_some()
    }

    fn take(&self, layout: Layout, wait: bool) -> Result<NonNull<u8>, Miss> {
        let class = class_of(layout.size(), layout.align()).ok_or(Miss::Exhausted)?;
        self.kmem.alloc(class, self.cpu, wait).map_err(miss)
    }

    unsafe fn give(&self, ptr: NonNull<u8>, layout: Layout) {
        let class = class_of(layout.size(), layout.align()).unwrap();
        if self.kmem.is_set_aside(ptr, class) {
            return self.kmem.free_set_aside(ptr, class);
        }
        self.kmem.free(ptr, class, self.cpu);
    }

    fn same_object(&self, old: Layout, new: Layout) -> bool {
        let old = class_of(old.size(), old.align());
        old.is_some() && old == class_of(new.size(), new.align())
    }

    fn drain_own(&self, wait: bool) {
        if let Some(cpu) = self.cpu {
            self.kmem.drain(cpu, wait);
        }
    }

    fn drain(&self, cpu: usize) -> bool {
        if !self.remote_drains && Some(cpu) != self.cpu {
            return true;
        }
        self.kmem.drain(cpu, false)
    }

    fn cpus(&self) -> usize {
        self.kmem.slot_count()
    }

    fn release_freed(&self, target: usize) -> usize {
        self.drain_own(false);
        self.kmem.shrink(target)
    }
}

struct SimCpu {
    id: usize,
    interrupt: bool,
}

impl Cpu for SimCpu {
    fn in_irq_context(&self) -> bool {
        self.interrupt
    }

    fn id(&self) -> usize {
        self.id
    }

    fn masked<R>(&self, f: impl FnOnce() -> R) -> R {
        f()
    }
}

struct World {
    main: Arena,
    reserve: Arena,
    kmem: Kmem<SimPages>,
    shrinkers: Registry,
    reclaim: Reclaim,
    stats: Stats,
    cpu: Cell<Option<usize>>,
    remote_drains: Cell<bool>,
}

thread_local! {
    static WORLD: Cell<Option<&'static World>> = const { Cell::new(None) };
}

fn world() -> &'static World {
    WORLD.with(Cell::get).expect("no world on this thread")
}

fn slab_count() -> usize {
    world().kmem.reclaimable()
}

fn slab_scan(target: usize, _ctx: ReclaimCtx) -> usize {
    world().kmem.shrink(target)
}

impl World {
    /// A world whose firmware describes `cpus` CPUs, with 0 of them
    /// registered, over a page layer of at most `pages` pages, with the slab
    /// shrinker registered.
    fn new(cpus: usize, pages: usize) -> &'static World {
        let world: &'static World = Box::leak(Box::new(World {
            main: Arena::new(ARENA_BYTES),
            reserve: Arena::new(ARENA_BYTES / 16),
            kmem: Kmem::new(SimPages {
                limit: Cell::new(pages),
                in_use: RefCell::new(HashSet::new()),
                slabs: RefCell::new(HashMap::new()),
                now: Cell::new(0),
                frame_lock_held: Cell::new(false),
                frame_waits: Cell::new(0),
                aside: Cell::new(0),
                paging: Cell::new(false),
                aside_back: Cell::new(0),
            }),
            shrinkers: Registry::new(),
            reclaim: Reclaim::new(),
            stats: Stats::new(),
            cpu: Cell::new(None),
            remote_drains: Cell::new(true),
        }));
        WORLD.with(|cell| cell.set(Some(world)));
        let slots: Vec<AtomicPtr<CpuCaches>> = (0..cpus).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
        assert!(world.kmem.install_slots(Box::leak(slots.into_boxed_slice())));
        world.shrinkers.register(Box::leak(Box::new(Shrinker::new("slab", 10, slab_count, slab_scan))));
        world
    }

    /// A world of `cpus` registered CPUs and an ample page layer.
    fn registered(cpus: usize) -> &'static World {
        let world = World::new(cpus, usize::MAX);
        for cpu in 0..cpus {
            assert!(world.register(cpu));
        }
        world
    }

    fn register(&self, cpu: usize) -> bool {
        self.kmem.register(cpu, Box::leak(Box::new(CpuCaches::new())))
    }

    fn on(&self, cpu: usize) {
        self.cpu.set(Some(cpu));
    }

    fn try_alloc(&self, layout: Layout) -> Result<NonNull<u8>, AllocError> {
        self.try_alloc_on(layout, false)
    }

    /// A `Normal` request from an interrupt handler, which the front lowers
    /// to `Atomic`.
    fn try_alloc_in_interrupt(&self, layout: Layout) -> Result<NonNull<u8>, AllocError> {
        self.try_alloc_on(layout, true)
    }

    fn try_alloc_on(&self, layout: Layout, interrupt: bool) -> Result<NonNull<u8>, AllocError> {
        let small = SimSmall { kmem: &self.kmem, cpu: self.cpu.get(), remote_drains: self.remote_drains.get() };
        let front = Front {
            large: &self.main,
            reserve: &self.reserve,
            small: &small,
            shrinkers: &self.shrinkers,
            reclaim: &self.reclaim,
            stats: &self.stats,
        };
        front.allocate(layout, Ctx::Normal, &SimCpu { id: self.cpu.get().unwrap_or(0), interrupt })
    }

    /// The frame allocator's slow path for `frames` frames, on this CPU.
    fn reclaim_frames(&self, frames: usize, interrupt: bool) -> usize {
        let small = SimSmall { kmem: &self.kmem, cpu: self.cpu.get(), remote_drains: self.remote_drains.get() };
        let front = Front {
            large: &self.main,
            reserve: &self.reserve,
            small: &small,
            shrinkers: &self.shrinkers,
            reclaim: &self.reclaim,
            stats: &self.stats,
        };
        front.reclaim_frames(frames, &SimCpu { id: self.cpu.get().unwrap_or(0), interrupt })
    }

    fn alloc(&self, layout: Layout) -> NonNull<u8> {
        self.try_alloc(layout).expect("allocation")
    }

    fn free(&self, ptr: NonNull<u8>, layout: Layout) {
        let small = SimSmall { kmem: &self.kmem, cpu: self.cpu.get(), remote_drains: true };
        let front = Front {
            large: &self.main,
            reserve: &self.reserve,
            small: &small,
            shrinkers: &self.shrinkers,
            reclaim: &self.reclaim,
            stats: &self.stats,
        };
        unsafe { front.deallocate(ptr, layout) }
    }

    /// Acquisitions of the locks the CPUs share: the heap's and the
    /// reserve's, and each depot, slab, descriptor and magazine cache lock.
    fn shared_acquisitions(&self) -> u64 {
        self.main.acquisitions.get() + self.reserve.acquisitions.get() + self.kmem.shared_acquisitions()
    }

    fn pages_in_use(&self) -> usize {
        self.kmem.backing().in_use.borrow().len()
    }

    /// Each class's objects are live, in a CPU's magazine, in the depot, or
    /// free in a slab, and the slab layer's count of handed-out objects is
    /// the first three together.
    fn assert_conserved(&self, live: &HashMap<usize, Layout>) {
        let mut by_class = [0usize; CLASS_COUNT];
        for layout in live.values() {
            by_class[class_of(layout.size(), layout.align()).unwrap()] += 1;
        }
        for (class, &live) in by_class.iter().enumerate() {
            let stats = self.kmem.class_stats(class);
            assert_eq!(
                live + stats.cpu_rounds + stats.depot_rounds,
                stats.slabs.objects,
                "class {}: live + magazine rounds + depot rounds is not the objects the slabs handed out",
                CLASSES[class]
            );
            assert!(stats.slabs.objects <= stats.slabs.slabs * stats.slabs.per_slab);
        }
    }
}

fn bytes(size: usize) -> Layout {
    Layout::from_size_align(size, 8).unwrap()
}

/// Check first (E1-6): 4 CPUs allocate and free 64-byte objects under a fixed
/// schedule. Once each CPU has run once, its operations must take no lock
/// another CPU takes. The fixed heap's front took its global lock on each.
#[test]
fn small_objects_on_four_cpus_take_no_shared_lock_on_the_fast_path() {
    let world = World::registered(4);
    let layout = bytes(64);
    // Each CPU's first operations may fill its per-CPU layer.
    for cpu in 0..4 {
        world.on(cpu);
        let objects: Vec<_> = (0..8).map(|_| world.alloc(layout)).collect();
        for object in objects {
            world.free(object, layout);
        }
    }
    let before = world.shared_acquisitions();
    let mut operations = 0;
    for _round in 0..16 {
        for cpu in 0..4 {
            world.on(cpu);
            let objects: Vec<_> = (0..4).map(|_| world.alloc(layout)).collect();
            for object in objects {
                world.free(object, layout);
            }
            operations += 8;
        }
    }
    assert_eq!(
        world.shared_acquisitions() - before,
        0,
        "{operations} fast-path operations on 4 CPUs took a lock the CPUs share"
    );
}

/// A fixed xorshift sequence.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn objects_are_conserved_and_never_handed_out_twice_seed_5eede106() {
    let world = World::registered(4);
    let sizes = [8, 16, 40, 64, 100, 160, 200, 512, 700, 1360, 2000, 4096];
    let mut rng = Rng(0x5eed_e106);
    let mut live: HashMap<usize, Layout> = HashMap::new();
    for step in 0..40_000 {
        world.on(rng.below(4));
        if live.is_empty() || (live.len() < 3_000 && rng.below(2) == 0) {
            let layout = bytes(sizes[rng.below(sizes.len())]);
            let object = world.alloc(layout);
            assert!(live.insert(object.as_ptr() as usize, layout).is_none(), "an object was handed out twice");
        } else {
            // Free a live object, often on a CPU other than its allocator's.
            let index = rng.below(live.len());
            let (&address, &layout) = live.iter().nth(index).unwrap();
            live.remove(&address);
            world.free(NonNull::new(address as *mut u8).unwrap(), layout);
        }
        if step % 1_000 == 0 {
            world.assert_conserved(&live);
        }
    }
    world.assert_conserved(&live);
    for (address, layout) in live.drain() {
        world.free(NonNull::new(address as *mut u8).unwrap(), layout);
    }
    for cpu in 0..4 {
        assert!(world.kmem.drain(cpu, true));
    }
    // The shrinker reclaim calls under memory pressure keeps no slab, the magazine
    // caches' included; a reading release keeps one per magazine cache
    // (`a_magazine_built_after_a_reading_release_takes_no_page`).
    world.kmem.shrink(usize::MAX);
    assert_eq!(world.pages_in_use(), 0, "pages stayed held after every object was freed and the layer shrunk");
    assert_eq!(world.kmem.reclaimable(), 0);
}

#[test]
fn an_object_freed_on_another_cpu_returns_to_a_slab_of_its_cache() {
    let world = World::registered(2);
    let layout = bytes(64);
    let class = class_of(64, 8).unwrap();
    world.on(0);
    let object = world.alloc(layout);
    world.on(1);
    world.free(object, layout);
    assert_eq!(
        world.kmem.class_stats(class).cpu_rounds,
        16,
        "CPU 0's 15-round fill after its own object, plus CPU 1's free"
    );
    for cpu in 0..2 {
        assert!(world.kmem.drain(cpu, true));
    }
    world.kmem.trim_depot(class);
    let stats = world.kmem.class_stats(class);
    assert_eq!((stats.slabs.objects, stats.slabs.slabs, stats.slabs.empty), (0, 1, 1));
    // No other class received it.
    for other in (0..CLASS_COUNT).filter(|&other| other != class) {
        assert_eq!(world.kmem.class_stats(other).slabs.slabs, 0);
    }
}

#[test]
fn cpus_register_into_a_table_sized_from_the_firmware_count() {
    let world = World::new(12, usize::MAX);
    assert_eq!(world.kmem.slot_count(), 12);
    let layout = bytes(64);
    let class = class_of(64, 8).unwrap();
    let mut live: HashMap<usize, Layout> = HashMap::new();
    let alloc = |world: &World, live: &mut HashMap<usize, Layout>| {
        let object = world.alloc(layout);
        assert!(live.insert(object.as_ptr() as usize, layout).is_none(), "an object was handed out twice");
        object
    };
    // Before CPU 0 publishes its slot, its requests take the shared path.
    world.on(0);
    let early: Vec<_> = (0..3).map(|_| alloc(world, &mut live)).collect();
    live.remove(&(early[2].as_ptr() as usize));
    world.free(early[2], layout);
    assert_eq!(world.kmem.class_stats(class).slabs.objects, 2, "a shared-path free did not reach the slab");
    world.assert_conserved(&live);

    assert!(world.register(0));
    assert!(world.register(1));
    // CPU 2's block exists before it is published, and no CPU may touch it.
    let cpu2: &'static CpuCaches = Box::leak(Box::new(CpuCaches::new()));
    world.on(0);
    let a = alloc(world, &mut live);
    // CPU 0's first fill came from the slab the shared path used.
    assert_eq!(world.kmem.class_stats(class).slabs.slabs, 1, "the shared path's slab was not found afterwards");
    world.on(1);
    let b = alloc(world, &mut live);
    assert_eq!(cpu2.acquisitions(), 0, "an operation touched CPU 2's slot before CPU 2 published it");
    assert!(world.kmem.register(2, cpu2));
    world.on(0);
    live.remove(&(a.as_ptr() as usize));
    world.free(a, layout);
    world.on(2);
    let c = alloc(world, &mut live);
    world.on(1);
    live.remove(&(b.as_ptr() as usize));
    world.free(b, layout);
    world.on(2);
    live.remove(&(c.as_ptr() as usize));
    world.free(c, layout);
    world.on(0);
    for object in &early[..2] {
        live.remove(&(object.as_ptr() as usize));
        world.free(*object, layout);
    }
    assert!(cpu2.acquisitions() > 0, "CPU 2 did not use its published slot");
    world.assert_conserved(&live);

    // CPUs past 8 have slots; a CPU past the firmware's count stays shared.
    assert!(world.register(11));
    assert!(!world.register(12), "a CPU past the table's end was given a slot");
    world.on(12);
    let shared = alloc(world, &mut live);
    world.assert_conserved(&live);
    world.free(shared, layout);
    live.remove(&(shared.as_ptr() as usize));
    world.assert_conserved(&live);
}

#[test]
fn drained_cpus_and_a_trimmed_depot_leave_one_empty_slab_per_cache() {
    let world = World::registered(4);
    let layout = bytes(64);
    let class = class_of(64, 8).unwrap();
    for cpu in 0..4 {
        world.on(cpu);
        let objects: Vec<_> = (0..100).map(|_| world.alloc(layout)).collect();
        world.on((cpu + 1) % 4);
        for object in objects {
            world.free(object, layout);
        }
    }
    assert!(world.kmem.class_stats(class).slabs.slabs > 1);
    for cpu in 0..4 {
        assert!(world.kmem.drain(cpu, true));
    }
    world.kmem.trim_depot(class);
    let stats = world.kmem.class_stats(class);
    assert_eq!((stats.cpu_rounds, stats.depot_rounds, stats.slabs.objects), (0, 0, 0));
    assert_eq!((stats.slabs.slabs, stats.slabs.empty), (1, 1), "a cache kept other than one empty slab");
    world.kmem.shrink(usize::MAX);
    assert_eq!(world.kmem.class_stats(class).slabs.slabs, 0, "the shrinker did not return the kept slab");
}

/// The page layer is empty, and the only free objects of the 4096-byte class
/// are in CPU 1's magazines, which fill whole slabs. A request on CPU 0 that
/// needs a page succeeds once the slow path drains CPU 1 (step 2) and the
/// slab shrinker returns the emptied slabs (step 3).
#[test]
fn a_page_request_under_pressure_is_met_from_another_cpus_magazines() {
    for remote_drains in [true, false] {
        let world = World::registered(2);
        world.remote_drains.set(remote_drains);
        let page_object = bytes(4096);
        world.on(1);
        let objects: Vec<_> = (0..15).map(|_| world.alloc(page_object)).collect();
        for object in objects {
            world.free(object, page_object);
        }
        let stats = world.kmem.class_stats(class_of(4096, 8).unwrap());
        // The first object, then a 15-round fill: 16 page-sized objects.
        assert_eq!((stats.cpu_rounds, stats.slabs.slabs), (16, 16));
        world.kmem.backing().limit.set(world.pages_in_use());
        world.on(0);
        let result = world.try_alloc(bytes(64));
        if remote_drains {
            assert!(result.is_ok(), "the slow path did not reach CPU 1's magazines");
        } else {
            assert_eq!(result, Err(AllocError::NO_FRAME), "a slow path that drains only its own CPU must fail here");
        }
    }
}

#[test]
fn each_object_meets_its_alignment_and_stays_inside_its_page() {
    let world = World::registered(1);
    world.on(0);
    for size in [1, 8, 16, 24, 100, 160, 161, 500, 1000, 1500, 3000, 4096] {
        for align in (0..=12).map(|shift| 1usize << shift) {
            let Some(class) = class_of(size, align) else { continue };
            let layout = Layout::from_size_align(size, align).unwrap();
            let objects: Vec<_> = (0..3).map(|_| world.alloc(layout)).collect();
            for object in &objects {
                let address = object.as_ptr() as usize;
                assert_eq!(address % align, 0, "{size} bytes aligned to {align}: {address:#x}");
                assert!(CLASSES[class] >= size);
                assert!(address % PAGE + CLASSES[class] <= PAGE, "an object crosses its slab's page");
            }
            for object in objects {
                world.free(object, layout);
            }
        }
    }
}

#[test]
fn each_class_matches_the_plans_page_arithmetic() {
    for &class in &CLASSES {
        assert_eq!(class % 16, 0, "{class} is not a multiple of 16");
        let per_page = PAGE / class;
        let tail = PAGE - per_page * class;
        assert!(tail <= 96, "{class} leaves {tail} bytes of a page unused");
        if class.is_power_of_two() {
            assert_eq!(tail, 0);
        }
        if class > 128 {
            assert_eq!(class, (PAGE / per_page) / 16 * 16, "{class} is not the largest multiple of 16 for {per_page} a page");
        }
    }
    assert_eq!(CLASSES[..10], [16, 32, 48, 64, 80, 96, 112, 128, 144, 160]);
}

/// ARM64 leaves TPIDR_EL1's reset value UNKNOWN, and firmware runs before the
/// kernel, so the register may hold a leftover value until
/// `per_cpu_aarch64::init_cpu` sets it. The address of an entry of the per-CPU
/// array names a CPU; the 7 other values below must give an empty `Option`,
/// so the slab layer does not read through them.
#[test]
fn only_a_per_cpu_array_entry_names_a_cpu() {
    let (first, stride, count) = (0xffff_0000_4010_0000u64, 0x140u64, 8usize);
    assert_eq!(cpu_of_base(0, first, stride, count), None, "0 before per-CPU init");
    for leftover in [0x8000_0000u64, 0xdead_beef_0000, first - stride, first + 1, first + 2 * stride + 8] {
        assert_eq!(cpu_of_base(leftover, first, stride, count), None, "{leftover:#x} is not an entry");
    }
    assert_eq!(cpu_of_base(first + 8 * stride, first, stride, count), None, "past the array's end");
    for cpu in 0..count {
        assert_eq!(cpu_of_base(first + cpu as u64 * stride, first, stride, count), Some(cpu));
    }
}

/// A cold CPU's first request when the page layer has 2 pages left: one for
/// the 64-byte class's slab and one for the descriptor cache's slab, which
/// holds that slab's descriptor. That meets the request. A magazine for the
/// CPU needs a third page, so the request must not depend on one.
#[test]
fn a_cold_refill_with_two_pages_left_meets_the_request_before_building_a_magazine() {
    let world = World::new(1, 2);
    assert!(world.register(0));
    world.on(0);
    let layout = bytes(64);
    let object = world.try_alloc(layout).expect("2 pages meet a cold 64-byte request");
    world.free(object, layout);
}

/// 6.6: an interrupt-context miss reaches at most one `try_lock` per layer
/// and then the emergency reserve. A cold CPU's request needs a page while
/// another CPU holds the frame allocator's free-list lock, so the slab layer
/// must report the lock busy, and the reserve meets the request.
#[test]
fn an_interrupt_request_does_not_wait_for_the_frame_lock() {
    let world = World::registered(2);
    world.on(0);
    world.kmem.backing().frame_lock_held.set(true);
    let before = world.kmem.shared_waiting();
    let layout = bytes(64);
    let object = world.try_alloc_in_interrupt(layout).expect("the emergency reserve meets it");
    assert_eq!(world.kmem.backing().frame_waits.get(), 0, "the request waited for the frame lock");
    assert_eq!(world.kmem.shared_waiting() - before, 0, "the request waited for a slab-layer lock");
    assert!(Pool::contains(&world.reserve, object), "the reserve did not meet the request");
    world.free(object, layout);
}

/// The first refill after a 15-second interval detaches the depot's surplus
/// magazines (6.3). Returning their rounds takes the class's slab lock and
/// the magazine cache's lock, so a refill that may not wait must leave that
/// to a context that may.
#[test]
fn an_interrupt_refill_at_the_interval_waits_for_no_slab_lock() {
    let world = World::registered(3);
    let layout = bytes(64);
    world.on(1);
    let objects: Vec<_> = (0..64).map(|_| world.alloc(layout)).collect();
    for object in objects {
        world.free(object, layout);
    }
    // CPU 1's frees left 4 full magazines in the depot. CPU 0's refill, the
    // first exchange after 15 s, starts an interval and takes 1 of them.
    assert_eq!(world.kmem.class_stats(class_of(64, 8).unwrap()).depot_rounds, 4 * 15);
    world.kmem.backing().now.set(UPDATE_MS);
    world.on(0);
    let held = world.alloc(layout);
    // 15 s more with no exchange: the depot's other 3 are surplus.
    world.kmem.backing().now.set(2 * UPDATE_MS);
    world.on(2);
    let before = world.kmem.shared_waiting();
    let object = world.try_alloc_in_interrupt(layout).expect("the slabs meet it");
    assert_eq!(world.kmem.shared_waiting() - before, 0, "the refill waited for a lock to return the surplus");
    world.free(object, layout);
    world.on(0);
    world.free(held, layout);
}

/// 7.2: the slab shrinker runs with interrupts masked, so its work is bounded
/// by its target plus a fixed batch, and the count it reports is the pages it
/// gave back, which the slow path compares with its target.
#[test]
fn the_slab_shrinker_does_bounded_work_and_counts_the_pages_it_returns() {
    let world = World::registered(2);
    let page_object = bytes(4096);
    let class = class_of(4096, 8).unwrap();
    world.on(1);
    let objects: Vec<_> = (0..40 * 15).map(|_| world.alloc(page_object)).collect();
    for object in objects {
        world.free(object, page_object);
    }
    let depot_before = world.kmem.class_stats(class).depot_rounds;
    assert!(depot_before >= 30 * 15, "the depot holds {depot_before} rounds");
    let pages_before = world.pages_in_use();
    let reported = world.kmem.shrink(1);
    let returned = pages_before - world.pages_in_use();
    assert_eq!(reported, returned, "the shrinker reported {reported} pages and gave back {returned}");
    let retired = depot_before - world.kmem.class_stats(class).depot_rounds;
    let bound = (1 + 8) * 15;
    assert!(retired <= bound, "a target of 1 page retired {retired} rounds, past the bound of {bound}");
    assert!(reported >= 1);
}

thread_local! {
    /// The page-sized buffers the stand-in block cache holds.
    static BLOCKS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

fn blocks_count() -> usize {
    BLOCKS.with(|blocks| blocks.borrow().len())
}

/// The block cache's shrinker (7.3, third): it frees clean buffers through
/// the allocator, on the reclaiming CPU, and counts each as a frame.
fn blocks_scan(target: usize, _ctx: ReclaimCtx) -> usize {
    let freed: Vec<usize> = BLOCKS.with(|blocks| {
        let mut blocks = blocks.borrow_mut();
        let keep = blocks.len().saturating_sub(target);
        blocks.split_off(keep)
    });
    for &block in &freed {
        world().free(NonNull::new(block as *mut u8).unwrap(), bytes(4096));
    }
    freed.len()
}

/// The page layer is full. A 64-byte request needs a page, and the block
/// cache's shrinker frees page-sized buffers. They go to this CPU's
/// magazines, not the page layer, so the slow path must return them to the
/// page layer before its retry.
#[test]
fn buffers_a_shrinker_frees_reach_the_page_layer_before_the_retry() {
    let world = World::registered(1);
    world.shrinkers.register(Box::leak(Box::new(Shrinker::new("blocks", 30, blocks_count, blocks_scan))));
    world.on(0);
    // 1 object and a 15-round fill: the 16 leave CPU 0's magazine empty.
    let blocks: Vec<usize> = (0..16).map(|_| world.alloc(bytes(4096)).as_ptr() as usize).collect();
    BLOCKS.with(|held| *held.borrow_mut() = blocks);
    world.kmem.backing().limit.set(world.pages_in_use());
    let layout = bytes(64);
    let object = world.try_alloc(layout).expect("the freed buffers' pages meet the request");
    world.free(object, layout);
}

/// A page fault asks the frame allocator for a frame, not the slab layer.
/// With the page layer full and 16 freed page-sized objects in CPU 1's
/// magazines, the frame allocator's slow path on CPU 0 must give their pages
/// back (7.2 steps 1-4). From an interrupt handler it must return 0 (6.6).
#[test]
fn a_frame_request_with_no_frame_gets_back_pages_other_cpus_magazines_hold() {
    let world = World::registered(2);
    let page_object = bytes(4096);
    world.on(1);
    let objects: Vec<_> = (0..16).map(|_| world.alloc(page_object)).collect();
    for object in objects {
        world.free(object, page_object);
    }
    world.kmem.backing().limit.set(world.pages_in_use());
    let before = world.pages_in_use();
    world.on(0);
    assert_eq!(world.reclaim_frames(1, true), 0, "an interrupt handler ran reclaim");
    assert_eq!(world.pages_in_use(), before);
    let freed = world.reclaim_frames(1, false);
    let returned = before - world.pages_in_use();
    assert!(returned >= 1, "the slow path gave back {returned} pages");
    assert!(freed >= 1, "the slow path reported {freed} frames, so the frame allocator would not retry");
}

/// The writer of a large file in memory full of clean file pages asks for one
/// frame after another, and each reclaim drains every CPU's magazines and page
/// caches first. With a batch of 8 frames, 1,024 frames took 114 reclaims.
#[test]
fn a_thousand_frames_take_sixteen_reclaims() {
    let world = World::registered(2);
    world.shrinkers.register(Box::leak(Box::new(Shrinker::new("pages", 28, || 1 << 20, |target, _| target))));
    let (mut free, mut reclaims) = (0, 0);
    for _ in 0..1024 {
        if free == 0 {
            free = world.reclaim_frames(1, false);
            reclaims += 1;
        }
        free -= 1;
    }
    assert!(reclaims <= 16, "{reclaims} reclaims");
}

/// The R240 at 8090eef3c, breengel windows/churn: "kinds magazines +1". A reading
/// release retires the CPUs' magazines and gave back each magazine cache's last slab, so
/// the first allocation of a class on a CPU after it built a magazine on a new page;
/// which CPU allocated first between the release and the reports decided the magazines'
/// pages at a point. Before #3714 the reports' own allocations rebuilt magazines before
/// each read. A magazine cache now keeps its one empty slab, as `put` keeps one in each
/// cache, and a magazine built after a release takes no page.
#[test]
fn a_magazine_built_after_a_reading_release_takes_no_page() {
    let world = World::registered(2);
    let layout = bytes(64);
    world.on(1);
    let object = world.alloc(layout);
    world.free(object, layout);
    let (_, complete) = world.kmem.release_cached();
    assert!(complete, "a release with every lock free reported itself incomplete");
    assert_eq!(world.kmem.reclaimable_for_reading(), 0, "the release left pages a later one could give back");
    let released = world.kmem.magazine_pages();
    for cpu in [0, 1] {
        world.on(cpu);
        let object = world.alloc(layout);
        world.free(object, layout);
        assert_eq!(world.kmem.magazine_pages(), released, "CPU {cpu}'s magazine after the release took a page");
    }
    assert!(world.kmem.release_cached().1);
    assert_eq!(world.kmem.magazine_pages(), released);
}

/// The review of #3763 (Major 1): x86 masks only the releasing CPU's interrupts, so
/// another CPU runs through a reading release. CPU 1, allocating and freeing once just
/// after its drain, makes a magazine from a room slab before the shrinker's top-up, and
/// the top-up then grows the room past it: the magazine caches hold one page more than
/// a quiet release leaves, which the reading would count as "kinds magazines +1". Such
/// a release must report itself incomplete, so the reading retries it; the next quiet
/// release leaves the magazine caches as they were.
#[test]
fn a_magazine_made_between_a_drain_and_the_top_up_makes_the_release_incomplete() {
    let world = World::registered(4);
    let layout = bytes(64);
    world.on(1);
    let object = world.alloc(layout);
    world.free(object, layout);
    assert!(world.kmem.release_cached().1, "a release with every lock free reported itself incomplete");
    let released = world.kmem.magazine_pages();
    let (_, complete) = world.kmem.release_cached_observed(|cpu| {
        if cpu == 1 {
            let object = world.alloc(layout);
            world.free(object, layout);
        }
    });
    let pages = world.kmem.magazine_pages();
    assert!(
        !complete,
        "a release that CPU 1's magazine crossed reported itself complete with {pages} magazine pages against {released}"
    );
    assert!(world.kmem.release_cached().1, "a quiet release after it reported itself incomplete");
    assert_eq!(world.kmem.magazine_pages(), released, "the quiet release left the magazine caches different pages");
}

/// DEV-351: a suite's memory reading counts the descriptor cache page for page, so a
/// reading release must leave it holding only as many slabs as its descriptors need.
/// A slab takes its descriptor from whichever descriptor slab has room when it is made,
/// so slabs made in a burst and mostly given back leave their survivors' descriptors
/// spread over the burst's descriptor pages. Here 630 slabs of the 4096-byte class and
/// 250 of the 1024-byte class take their descriptors page after page; 1 slab in 21 of
/// the first and 1 object in 32 of the second stay (slabs on their caches' full and
/// partial lists). Before the pack, the release left 63 descriptors on 15 pages. After
/// it, the descriptor cache holds ceil(descriptors / 63) pages, `reclaimable_for_reading`
/// is 0, and each moved descriptor still serves its slab: the 62 surviving objects free
/// through it (`check` and `put`), and both classes' slabs go back.
#[test]
fn a_reading_release_packs_the_descriptors_of_the_slabs_that_stay() {
    let world = World::registered(1);
    world.on(0);
    let room = PAGE / 64 - 1;
    let (page, quarter) = (bytes(4096), bytes(1024));
    let pages: Vec<_> = (0..630).map(|_| world.alloc(page)).collect();
    let quarters: Vec<_> = (0..1000).map(|_| world.alloc(quarter)).collect();
    let mut kept = Vec::new();
    for (index, &object) in pages.iter().enumerate() {
        if index % 21 == 0 { kept.push((object, page)) } else { world.free(object, page) }
    }
    for (index, &object) in quarters.iter().enumerate() {
        if index % 32 == 0 { kept.push((object, quarter)) } else { world.free(object, quarter) }
    }
    let (_, complete) = world.kmem.release_cached();
    assert!(complete, "a release with every lock free reported itself incomplete");
    assert_eq!(world.kmem.reclaimable_for_reading(), 0, "the release left pages a later one could give back");
    let descriptors = world.kmem.descriptors().stats().objects;
    assert!(descriptors >= 60, "the fixture's 60 slabs that stay hold {descriptors} descriptors");
    assert_eq!(
        world.kmem.descriptor_pages(),
        descriptors.div_ceil(room),
        "{descriptors} descriptors after a reading release are not on the fewest pages that hold them"
    );
    for (object, layout) in kept {
        world.free(object, layout);
    }
    let (_, complete) = world.kmem.release_cached();
    assert!(complete);
    for class in [class_of(4096, 8).unwrap(), class_of(1024, 8).unwrap()] {
        assert_eq!(world.kmem.class_stats(class).slabs.slabs, 0, "class {}'s slabs stayed", CLASSES[class]);
    }
    let descriptors = world.kmem.descriptors().stats().objects;
    assert_eq!(world.kmem.descriptor_pages(), descriptors.div_ceil(room));
    world.assert_conserved(&HashMap::new());
}

/// A suite's memory reading (DEV-139) counts only after a release that
/// reached the cached objects (the review of #3421): what it skipped, a
/// later release could give back and so offset a leak. With the 64-byte class's depot
/// lock busy, CPU 1's magazines stay with the CPU and the release reports
/// itself incomplete; once the lock is free, a release reaches them and
/// leaves 0 pages the shrinker could still give back (`reclaimable`).
#[test]
fn a_release_that_meets_a_busy_depot_lock_is_incomplete() {
    let world = World::registered(2);
    let layout = bytes(64);
    let class = class_of(64, 8).unwrap();
    world.on(1);
    let objects: Vec<_> = (0..100).map(|_| world.alloc(layout)).collect();
    for object in objects {
        world.free(object, layout);
    }
    {
        let _busy = world.kmem.hold_depot(class);
        let (_, complete) = world.kmem.release_cached();
        assert!(!complete, "a release that skipped a busy depot reported itself complete");
    }
    assert!(world.kmem.class_stats(class).cpu_rounds > 0, "CPU 1's rounds left it although the depot was busy");
    let (pages, complete) = world.kmem.release_cached();
    assert!(complete, "a release with every lock free reported itself incomplete");
    assert!(pages > 0);
    let stats = world.kmem.class_stats(class);
    assert_eq!((stats.cpu_rounds, stats.depot_rounds, stats.slabs.slabs), (0, 0, 0));
    assert_eq!(world.kmem.reclaimable_for_reading(), 0, "the release left pages a later one could give back");
}

/// DEV-158(2)(a): a suite memory reading counts the slab layer by each class's live
/// objects, so the stamp a reading release takes must be exact for them. CPU 1 holds 40
/// of 100 64-byte objects; the other 60 are rounds in its magazines and the depot,
/// handed out by the slabs but free. The stamp counts 40 live, whatever the rounds, and
/// the slabs and empty slabs the class's own counts give, before and after a release.
/// A busy depot lock, a busy CPU lock, or rounds a retire has taken off the depot's
/// count but not yet put back into the slabs, leave no stamp: read then, the live
/// count would be wrong by those rounds.
#[test]
fn a_reading_stamp_counts_a_class_by_its_live_objects() {
    let world = World::registered(2);
    let layout = bytes(64);
    let class = class_of(64, 8).unwrap();
    world.on(1);
    let objects: Vec<_> = (0..100).map(|_| world.alloc(layout)).collect();
    let (kept, freed) = objects.split_at(40);
    for &object in freed {
        world.free(object, layout);
    }
    let stats = world.kmem.class_stats(class);
    assert!(stats.cpu_rounds + stats.depot_rounds > 0, "the fixture left no rounds in the magazines");
    let stamp = world.kmem.class_live(class).expect("a stamp with every lock free");
    assert_eq!(
        (stamp.slabs, stamp.live, stamp.empty),
        (stats.slabs.slabs, kept.len(), stats.slabs.empty),
        "the stamp is not the class's slabs, live objects and empty slabs"
    );
    let (_, complete) = world.kmem.release_cached();
    assert!(complete);
    let stats = world.kmem.class_stats(class);
    let stamp = world.kmem.class_live(class).expect("a stamp with every lock free");
    assert_eq!((stamp.slabs, stamp.live, stamp.empty), (stats.slabs.slabs, kept.len(), stats.slabs.empty));
    {
        let _busy = world.kmem.hold_depot(class);
        assert!(world.kmem.class_live(class).is_none(), "a stamp read past a busy depot lock");
    }
    {
        let _busy = world.kmem.hold_cpu(1);
        assert!(world.kmem.class_live(class).is_none(), "a stamp read past a busy CPU lock");
    }
    {
        let _retiring = world.kmem.hold_retire(class);
        assert!(world.kmem.class_live(class).is_none(), "a stamp read while a retire held rounds outside both counts");
    }
    assert!(world.kmem.class_live(class).is_some());
    for &object in kept {
        world.free(object, layout);
    }
}

/// The review of e0ba6976a: a stamp that reads one CPU's magazines and lets its lock go
/// before it reads the next CPU's. Once CPU 0's rounds are read, CPU 0 allocates an
/// object out of its loaded magazine and CPU 1 frees a live object into its own: the live
/// count is the same before and after, but the stamp counts CPU 0's popped round and CPU
/// 1's pushed one as rounds and reads one live object short. In the 4096-byte class one
/// object is a page of slack credited against a leak. Each CPU moves a round only under
/// its own lock, so the stamp must keep each CPU's lock it took until its last CPU is
/// read; a CPU whose lock the stamp holds does its allocation or free after the stamp.
#[test]
fn a_reading_stamp_holds_every_cpus_magazines_until_it_has_read_them_all() {
    let world = World::registered(2);
    let layout = bytes(4096);
    let class = class_of(4096, 8).unwrap();
    // Each CPU's first allocation fills its loaded magazine; CPU 1's second leaves it room.
    world.on(0);
    let first = world.alloc(layout);
    world.on(1);
    let freed_later = world.alloc(layout);
    let second = world.alloc(layout);
    let live = 3;
    let stamp_before = world.kmem.class_live(class).expect("a stamp with every lock free");
    assert_eq!(stamp_before.live, live, "the fixture's stamp before the moves");

    let mut moved = None;
    let stamp = world.kmem.class_live_observed(class, |cpu| {
        if cpu != 0 || moved.is_some() {
            return;
        }
        // CPU 0's next allocation and CPU 1's next free, each if its CPU's lock is free.
        let free_now = |cpu| world.kmem.try_hold_cpu(cpu).is_some();
        if free_now(0) && free_now(1) {
            world.on(0);
            let object = world.alloc(layout);
            world.on(1);
            world.free(freed_later, layout);
            moved = Some(object);
        }
    }).expect("a stamp with every lock free");
    assert_eq!(stamp.live, live, "the stamp is not the class's live objects, before or after the other CPUs' moves");

    world.on(1);
    match moved {
        Some(object) => {
            world.on(0);
            world.free(object, layout);
        }
        None => world.free(freed_later, layout),
    }
    world.on(0);
    world.free(first, layout);
    world.on(1);
    world.free(second, layout);
}

/// The round 2 review of #3443, Major 7: the stamp's limit counted the whole slot table,
/// null slots included. On x86-64 the table is sized from the firmware's raw MADT entry
/// count (`init_cpu_slots`), which can exceed the CPUs the scheduler brings up, so a
/// 257-entry table with two CPUs registered refused each stamp and left each reading
/// release incomplete. The limit is on the CPUs whose magazines the stamp holds.
#[test]
fn a_reading_stamp_counts_populated_slots_not_the_table() {
    let world = World::new(257, usize::MAX);
    assert!(world.register(0));
    assert!(world.register(200));
    let layout = bytes(512);
    let class = class_of(512, 8).unwrap();
    world.on(0);
    let first = world.alloc(layout);
    world.on(200);
    let second = world.alloc(layout);
    let stamp = world.kmem.class_live(class).expect("a stamp of a 257-slot table with two CPUs registered");
    assert_eq!(stamp.live, 2, "the stamp is not the class's live objects");
    world.on(0);
    world.free(first, layout);
    world.on(200);
    world.free(second, layout);
}

/// Defect: one small request of a commit that swap waits for filled a whole magazine
/// with the pages set aside for it, and any other request took the rest: a queued
/// message kept them for good. Each such request takes one page at most, and no other
/// gets any of that page, neither while it is in use nor after. So an emptied one
/// goes back as what it is, and not to the CPU's cache of frames, which gives a
/// frame to anyone.
#[test]
fn a_page_set_aside_serves_only_the_requests_it_is_set_aside_for() {
    let world = World::registered(1);
    world.on(0);
    // A descriptor slab with room, as there always is one on a running machine.
    let _running = world.alloc(bytes(2048));
    let pages = world.kmem.backing();
    let full = world.pages_in_use();
    pages.limit.set(full);
    pages.aside.set(4);
    let take = |size, paging| {
        pages.paging.set(paging);
        let object = world.kmem.alloc(class_of(size, 8).unwrap(), Some(0), true);
        pages.paging.set(false);
        object
    };
    let free = |object, size| world.free(object, bytes(size));
    let whole: Vec<_> = (1..=3)
        .map(|taken| {
            let object = take(4096, true).expect("a page set aside");
            assert_eq!(world.pages_in_use(), full + taken);
            assert_eq!(take(4096, false), Err(Short::NoPage), "another request got a page set aside");
            object
        })
        .collect();
    // Small objects share a page, but with none of the others' requests.
    let small = [take(64, true).unwrap(), take(64, true).unwrap()];
    assert_eq!(world.pages_in_use(), full + 4);
    assert_eq!(take(64, false), Err(Short::NoPage));
    free(small[0], 64);
    assert_eq!(take(64, false), Err(Short::NoPage), "a freed object went to another request");
    assert_eq!(take(64, true), Ok(small[0]));
    // A full slab, and back.
    let rest: Vec<_> = (2..PAGE / 64).map(|_| take(64, true).unwrap()).collect();
    assert_eq!((world.pages_in_use(), take(64, true)), (full + 4, Err(Short::NoPage)));
    for object in rest.into_iter().chain(small) {
        free(object, 64);
    }
    assert_eq!(world.pages_in_use(), full + 3, "the emptied page was kept");
    assert_eq!(pages.aside_back.get(), 1);
    for object in whole {
        free(object, 4096);
        assert_eq!(take(4096, false), Err(Short::NoPage), "a freed page went to another request");
    }
    assert_eq!((world.pages_in_use(), pages.aside_back.get()), (full, 4));
    // An ordinary page goes back as one.
    pages.limit.set(usize::MAX);
    let ordinary = [take(4096, false).unwrap(), take(4096, false).unwrap()];
    ordinary.map(|object| free(object, 4096));
    world.kmem.shrink(usize::MAX);
    assert_eq!(pages.aside_back.get(), 4);
}
