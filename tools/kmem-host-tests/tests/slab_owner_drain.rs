//! Plan section 24.7(3): the owner-local magazine protocol of section 24.3,
//! through the kernel's own `magazine.rs` and, for a request that misses,
//! the allocator's own front (`kmem_core.rs`), with simulated CPUs, a
//! simulated page layer and a fake clock. No threads and no timing: each
//! CPU's steps run in the order a test names. A CPU takes its drain
//! interrupt only where a test delivers it, and a delivery runs
//! `Kmem::drain_interrupt`, the body of the kernel's `SGI_SLAB_DRAIN`
//! handler, again each time it raises itself.
//!
//! - Bound, through the front: another owner's one maximum-capacity
//!   magazine (127 rounds) is the only supply. A request misses, and the
//!   front drains its own CPU, asks the others (`Kmem::drain_others`, as
//!   `KernelSmall::drain_others` calls it) and retries once. An owner that
//!   takes its interrupt lets the retry succeed before the deadline. One
//!   that withholds it keeps exactly that magazine, 127 × S bytes; the wait
//!   ends at `DRAIN_WAIT_NS`, the retry fails, and the delayed interrupt
//!   then moves the magazine once.
//! - Spill: a free that finds a full 127-round magazine, with an empty spare
//!   present, publishes it to the depot and keeps one populated magazine.
//! - A request published after the owner read its requests stays pending.
//! - Mutual drain: two masked requesters, each asking for the class the other
//!   holds, serve each other's requests from their wait loops and both
//!   complete; neither edits the other's magazines.
//! - Freeze: a diagnostic freeze completes only once each owner has
//!   acknowledged it, and an acknowledgement that arrives after the
//!   controller cancelled leaves the owner unfrozen and does not satisfy a
//!   later freeze.
//! - A masked wait poll serves one step of its own mailbox, then reads the
//!   clock (review of #3537).
//!
//! Check-first: on origin/main eae00a31a a requester drains other CPUs'
//! magazines itself under their locks, and a free keeps a full magazine as
//! the previous one, so the protocol tests fail there.
use std::alloc::Layout;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ptr::NonNull;
use std::sync::atomic::AtomicPtr;

#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kmem_core.rs"]
mod kmem_core;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/magazine.rs"]
mod magazine;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/slab_cache.rs"]
mod slab_cache;

use kmem_core::{AllocError, Cpu, Ctx, Front, Large, Miss, Pool, Reclaim, Registry, Small, Stats};
use magazine::owner::{daif_holds_drain_off, FreezeKind, RemoteEnv, WaitEnd, DRAIN_WAIT_NS};
use magazine::{CpuCaches, Kmem, ROUNDS};
use slab_cache::{class_of, Backing, Short, Slab, CLASSES};

const PAGE: usize = 4096;

struct SimPages {
    limit: Cell<usize>,
    in_use: RefCell<HashSet<usize>>,
    slabs: RefCell<HashMap<usize, usize>>,
    /// The next pages are of those set aside for a thread that frees memory.
    paging: Cell<bool>,
}

fn page_layout() -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(PAGE, PAGE).unwrap()
}

impl Backing for SimPages {
    fn take_page(&self, _wait: bool) -> Result<NonNull<u8>, Short> {
        if self.in_use.borrow().len() >= self.limit.get() {
            return Err(Short::NoPage);
        }
        let page = NonNull::new(unsafe { std::alloc::alloc(page_layout()) }).ok_or(Short::NoPage)?;
        self.in_use.borrow_mut().insert(page.as_ptr() as usize);
        Ok(page)
    }

    fn give_page(&self, page: NonNull<u8>) {
        assert!(self.in_use.borrow_mut().remove(&(page.as_ptr() as usize)));
        unsafe { std::alloc::dealloc(page.as_ptr(), page_layout()) };
    }

    fn set_slab(&self, page: NonNull<u8>, slab: *mut Slab) {
        let address = page.as_ptr() as usize;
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
        0
    }

    fn set_aside(&self) -> bool {
        self.paging.get()
    }
}

/// `cpus` registered CPUs over an ample page layer.
fn world(cpus: usize) -> &'static Kmem<SimPages> {
    let kmem: &'static Kmem<SimPages> = Box::leak(Box::new(Kmem::new(SimPages {
        limit: Cell::new(usize::MAX),
        in_use: RefCell::new(HashSet::new()),
        slabs: RefCell::new(HashMap::new()),
        paging: Cell::new(false),
    })));
    let slots: Vec<AtomicPtr<CpuCaches>> = (0..cpus).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
    assert!(kmem.install_slots(Box::leak(slots.into_boxed_slice())));
    for cpu in 0..cpus {
        assert!(kmem.register(cpu, Box::leak(Box::new(CpuCaches::new()))));
    }
    kmem
}

/// The clock's reading when a test starts.
const START: u64 = 1_000;
/// The largest magazine: `ROUNDS`'s last index.
const MAX: usize = ROUNDS.len() - 1;

/// One requester's CPU: a fake clock, the kicks it sent, and its mask. Each
/// masked section (`quiet`, where a poll serves its own mailbox) advances
/// the clock by `serve_ns`, so a test can tell a clock read after the
/// service from one before it.
struct Env {
    now: u64,
    kicks: Vec<usize>,
    masked: bool,
    cpu: Option<usize>,
    serve_ns: u64,
}

impl Env {
    fn on(cpu: usize, masked: bool) -> Self {
        Self { now: START, kicks: Vec::new(), masked, cpu: Some(cpu), serve_ns: 0 }
    }
}

impl RemoteEnv for Env {
    fn kick(&mut self, cpu: usize) {
        self.kicks.push(cpu);
    }

    fn now_ns(&mut self) -> u64 {
        self.now
    }

    fn masked(&self) -> bool {
        self.masked
    }

    fn quiet<R>(&mut self, f: impl FnOnce(Option<usize>) -> R) -> R {
        let result = f(self.cpu);
        self.now += self.serve_ns;
        result
    }

    fn relax(&mut self) {}
}

/// Deliver CPU `cpu`'s drain interrupt: `Kmem::drain_interrupt`, again each
/// time it raises itself. Returns the deliveries.
fn interrupt(kmem: &Kmem<SimPages>, cpu: usize) -> usize {
    let mut env = Env::on(cpu, true);
    let mut deliveries = 0;
    loop {
        deliveries += 1;
        kmem.drain_interrupt(cpu, &mut env);
        if !env.kicks.contains(&cpu) {
            return deliveries;
        }
        env.kicks.clear();
    }
}

/// A requester's CPU in a machine of simulated CPUs. Between two polls of a
/// wait (`relax`) the clock advances `tick` ns, and each kicked CPU that
/// takes its drain interrupt runs it (`Kmem::drain_interrupt`): the
/// requester's own CPU when its interrupts are not masked, another CPU when
/// it is in `answers`. A kick to a CPU that does not take it stays pending.
struct Machine {
    kmem: &'static Kmem<SimPages>,
    now: u64,
    tick: u64,
    masked: bool,
    cpu: usize,
    answers: HashSet<usize>,
    pending: Vec<usize>,
    delivered: Vec<usize>,
}

impl Machine {
    fn new(kmem: &'static Kmem<SimPages>, cpu: usize, answers: &[usize]) -> Self {
        Self {
            kmem,
            now: START,
            tick: DRAIN_WAIT_NS / 50,
            masked: false,
            cpu,
            answers: answers.iter().copied().collect(),
            pending: Vec::new(),
            delivered: Vec::new(),
        }
    }

    /// Run the drain interrupt of each kicked CPU that takes it.
    fn deliver(&mut self) {
        for cpu in std::mem::take(&mut self.pending) {
            let takes = if cpu == self.cpu { !self.masked } else { self.answers.contains(&cpu) };
            if takes {
                self.delivered.push(cpu);
                let kmem = self.kmem;
                kmem.drain_interrupt(cpu, self);
            } else {
                self.pending.push(cpu);
            }
        }
    }
}

impl RemoteEnv for Machine {
    fn kick(&mut self, cpu: usize) {
        self.pending.push(cpu);
    }

    fn now_ns(&mut self) -> u64 {
        self.now
    }

    fn masked(&self) -> bool {
        self.masked
    }

    fn quiet<R>(&mut self, f: impl FnOnce(Option<usize>) -> R) -> R {
        f(Some(self.cpu))
    }

    fn relax(&mut self) {
        self.now += self.tick;
        self.deliver();
    }
}

/// The slab layer as `KernelSmall` reaches it on ARM64, over the host
/// `Kmem`: the same owner calls on the requester's CPU, `machine.cpu`.
/// Before each of the front's calls the requester moves to the next CPU on
/// `route`, if any is left, as a thread that migrates between them would.
/// `takes` records each allocation attempt's `wait` argument, in order.
struct OwnerSmall {
    kmem: &'static Kmem<SimPages>,
    machine: RefCell<Machine>,
    route: RefCell<VecDeque<usize>>,
    takes: RefCell<Vec<bool>>,
}

impl OwnerSmall {
    fn new(kmem: &'static Kmem<SimPages>, route: &[usize], answers: &[usize]) -> Self {
        Self {
            kmem,
            machine: RefCell::new(Machine::new(kmem, route[0], answers)),
            route: RefCell::new(route.iter().copied().collect()),
            takes: RefCell::new(Vec::new()),
        }
    }

    /// The CPU the requester runs this call on.
    fn step(&self) -> usize {
        let mut machine = self.machine.borrow_mut();
        if let Some(next) = self.route.borrow_mut().pop_front() {
            machine.cpu = next;
        }
        machine.cpu
    }
}

fn layout_class(layout: Layout) -> Option<usize> {
    class_of(layout.size(), layout.align())
}

impl Small for OwnerSmall {
    fn serves(&self, layout: Layout) -> bool {
        layout_class(layout).is_some()
    }

    fn take(&self, layout: Layout, wait: bool) -> Result<NonNull<u8>, Miss> {
        let class = layout_class(layout).ok_or(Miss::Exhausted)?;
        self.takes.borrow_mut().push(wait);
        let cpu = self.step();
        self.kmem.owner_alloc(class, Some(cpu), wait).map_err(|short| match short {
            Short::Busy => Miss::Busy,
            Short::NoPage => Miss::Exhausted,
        })
    }

    unsafe fn give(&self, ptr: NonNull<u8>, layout: Layout) {
        let class = layout_class(layout).expect("a slab layout");
        if self.kmem.is_set_aside(ptr, class) {
            return self.kmem.free_set_aside(ptr, class);
        }
        self.kmem.check(ptr, class);
        let cpu = self.step();
        self.kmem.owner_free(ptr, class, Some(cpu));
    }

    fn same_object(&self, old: Layout, new: Layout) -> bool {
        layout_class(old) == layout_class(new)
    }

    fn drain_own(&self, wait: bool) {
        let cpu = self.step();
        self.kmem.owner_drain_local(cpu, wait);
    }

    fn drain(&self, cpu: usize) -> bool {
        self.machine.borrow().cpu == cpu && self.kmem.owner_drain_local(cpu, false)
    }

    fn drain_others(&self, wanted: Option<Layout>) {
        let class = wanted.and_then(layout_class);
        self.step();
        let mut machine = self.machine.borrow_mut();
        self.kmem.drain_others(class, &mut *machine);
    }

    fn cpus(&self) -> usize {
        self.kmem.slot_count()
    }

    fn release_freed(&self, _target: usize) -> usize {
        0
    }
}

/// No span or vmap layer: these tests route only slab requests.
struct NoLarge;

impl Large for NoLarge {
    fn take(&self, _: Layout, _: Ctx) -> Result<NonNull<u8>, AllocError> {
        Err(AllocError::NO_FRAME)
    }

    fn contains(&self, _: NonNull<u8>) -> bool {
        false
    }

    unsafe fn give(&self, _: NonNull<u8>, _: Layout) {
        unreachable!("no block comes from this layer")
    }

    unsafe fn resize(&self, _: NonNull<u8>, _: Layout, _: usize, _: Ctx) -> Result<NonNull<u8>, AllocError> {
        unreachable!("no block comes from this layer")
    }
}

/// An empty emergency reserve.
struct NoReserve;

impl Pool for NoReserve {
    fn take(&self, _: Layout, _: bool) -> Result<NonNull<u8>, Miss> {
        Err(Miss::Exhausted)
    }

    fn contains(&self, _: NonNull<u8>) -> bool {
        false
    }

    unsafe fn give(&self, _: NonNull<u8>) {
        unreachable!("the reserve gives no block")
    }

    unsafe fn resize(&self, _: NonNull<u8>, _: usize) -> bool {
        false
    }
}

struct OnCpu(usize);

impl Cpu for OnCpu {
    fn in_irq_context(&self) -> bool {
        false
    }

    fn id(&self) -> usize {
        self.0
    }

    fn masked<R>(&self, f: impl FnOnce() -> R) -> R {
        f()
    }
}

/// One `class` request through the allocator's front in `NoReclaim`, which
/// runs 7.2's drains and its one retry but no shrinker.
fn front_allocate(small: &OwnerSmall, class: usize) -> Result<NonNull<u8>, AllocError> {
    let (shrinkers, reclaim, stats) = (Registry::new(), Reclaim::new(), Stats::new());
    let front = Front { large: &NoLarge, reserve: &NoReserve, small, shrinkers: &shrinkers, reclaim: &reclaim, stats: &stats };
    let cpu = small.machine.borrow().cpu;
    front.allocate(Layout::from_size_align(CLASSES[class], 8).unwrap(), Ctx::NoReclaim, &OnCpu(cpu))
}

fn class(size: usize) -> usize {
    class_of(size, 8).unwrap()
}

/// `n` objects of `class` from the shared path, which touches no magazine.
fn objects(kmem: &Kmem<SimPages>, class: usize, n: usize) -> Vec<NonNull<u8>> {
    (0..n).map(|_| kmem.owner_alloc(class, None, true).expect("an object")).collect()
}

/// Give owner `cpu` one populated magazine of `class` holding `n` rounds.
fn populate(kmem: &Kmem<SimPages>, cpu: usize, class: usize, n: usize) {
    for object in objects(kmem, class, n) {
        kmem.owner_free(object, class, Some(cpu));
    }
    assert_eq!(kmem.cpu_rounds(cpu, class), (n, 0), "setup: CPU {cpu} holds one magazine of {n} rounds");
}

/// Take the free objects left in `class`'s slabs and allow no new page, so
/// the only supply left is in magazines and the depot.
fn exhaust(kmem: &Kmem<SimPages>, class: usize) -> Vec<NonNull<u8>> {
    let backing = kmem.backing();
    backing.limit.set(backing.in_use.borrow().len());
    let mut taken = Vec::new();
    while let Ok(object) = kmem.owner_alloc(class, None, true) {
        taken.push(object);
    }
    taken
}

/// Plan 24.3(3) and 24.7(3): a free that spills a full 127-round magazine,
/// with an empty spare present, publishes the full one to the depot and
/// refills the loaded slot from the spare, so the owner keeps one populated
/// magazine. On origin/main the full magazine stays as the previous one.
#[test]
fn a_spill_with_an_empty_spare_leaves_one_populated_magazine_with_the_owner() {
    let kmem = world(2);
    let c = class(64);
    kmem.set_magazine_size(c, MAX);
    let size = ROUNDS[MAX];
    assert_eq!(size, 127);
    populate(kmem, 1, c, size);
    let mut held: Vec<NonNull<u8>> = objects(kmem, c, 1);
    kmem.owner_free(held.pop().unwrap(), c, Some(1));
    // The loaded magazine runs out and the next exchange installs the
    // filled one, leaving the emptied one as the spare.
    for _ in 0..size + 1 {
        held.push(kmem.owner_alloc(c, Some(1), true).expect("an object"));
    }
    // Free until the loaded magazine is full, then once more: the spill.
    let (loaded, _) = kmem.cpu_rounds(1, c);
    for _ in 0..(size - loaded) + 1 {
        kmem.owner_free(held.pop().unwrap(), c, Some(1));
    }
    assert_eq!(
        kmem.cpu_rounds(1, c),
        (1, 0),
        "after the spill the owner holds the one round it pushed into its spare, and no other round"
    );
    assert_eq!(kmem.depot_rounds(c), size, "the spilled magazine's rounds are in the depot");
}

/// DEV-254(2): an owner whose allocations and frees alternate across a
/// magazine boundary (fork-exec's pattern) trades at the depot in its first
/// cycle and in 0 of the 39 after it. A refill right after a spill keeps
/// half of the depot's magazine and returns the other half in the same
/// exchange, so the owner sits mid-magazine instead of at the full edge. On
/// afb06cc26 the refill installs the whole magazine and each of the 39
/// cycles pays two exchanges (the profile counted 5.0 depot exchanges each
/// way per fork-exec there, 1.4 on main). The owner holds at most one
/// magazine's rounds after each of the 40 cycles.
#[test]
fn an_owner_alternating_across_a_magazine_boundary_settles_without_depot_exchanges() {
    let kmem = world(2);
    let c = class(64);
    let size = ROUNDS[0];
    populate(kmem, 1, c, size);
    // One more free spills the full magazine: the owner keeps one round.
    kmem.owner_free(objects(kmem, c, 1)[0], c, Some(1));
    assert_eq!((kmem.cpu_rounds(1, c), kmem.depot_rounds(c)), ((1, 0), size), "setup: the spill");
    let mut seen = Vec::new();
    for cycle in 0..40 {
        let held: Vec<NonNull<u8>> = (0..3).map(|_| kmem.owner_alloc(c, Some(1), true).expect("an object")).collect();
        let after_alloc = kmem.depot_rounds(c);
        for object in held {
            kmem.owner_free(object, c, Some(1));
        }
        let after_free = kmem.depot_rounds(c);
        let (loaded, previous) = kmem.cpu_rounds(1, c);
        assert!(loaded <= size && previous == 0, "cycle {cycle}: the owner holds ({loaded}, {previous}) rounds");
        if cycle > 0 {
            seen.push((after_alloc, after_free));
        }
    }
    // An exchange moves rounds into or out of the depot (a spill adds a
    // full magazine, a refill takes at least one round), so a settled owner
    // leaves the depot's count the same after both phases of a cycle.
    let first = seen[0];
    assert!(
        seen.iter().all(|&(after_alloc, after_free)| after_alloc == after_free && (after_alloc, after_free) == first),
        "the depot's rounds after each allocation and free phase moved, so the owner kept trading at the depot: {seen:?}"
    );
}

/// DEV-254(2): only a refill that follows a spill keeps half. An owner
/// that only allocates installs each depot magazine whole, so a sustained
/// one-way flow pays one exchange per magazine, as before.
#[test]
fn a_refill_with_no_spill_before_it_installs_the_depot_magazine_whole() {
    let kmem = world(2);
    let c = class(64);
    let size = ROUNDS[0];
    // CPU 0 frees three magazines' worth: two spills reach the depot.
    for object in objects(kmem, c, 3 * size) {
        kmem.owner_free(object, c, Some(0));
    }
    assert_eq!(kmem.depot_rounds(c), 2 * size, "setup: two spilled magazines in the depot");
    // CPU 1 has not spilled. Its first allocation installs one magazine,
    // and once that runs out the next refill installs the other one whole.
    let mut held: Vec<NonNull<u8>> = Vec::new();
    for _ in 0..size + 1 {
        held.push(kmem.owner_alloc(c, Some(1), true).expect("an object"));
    }
    assert_eq!(kmem.cpu_rounds(1, c), (size - 1, 0), "the second refill kept less than the whole magazine");
    assert_eq!(kmem.depot_rounds(c), 0, "the second refill returned rounds to the depot");
}

/// DEV-254(2): the split refill keeps the owner's loaded magazine in place
/// and returns the depot's magazine, which no window of this owner has
/// read. At ecf8a7786 the split published the emptied loaded magazine to
/// the depot and installed the depot's one; that kernel failed 2 of 2
/// profile boots (breenfs-commit overflowed its stack in
/// `OrderedMap::try_clone_with`, serials under
/// ~/Library/Caches/fastr-rollout/2026-12-04/slab-forkexec/run3-failed),
/// and with the split disabled it booted 1 of 1.
#[test]
fn the_split_refill_keeps_the_loaded_magazine_in_place() {
    let kmem = world(2);
    let c = class(64);
    let size = ROUNDS[0];
    populate(kmem, 1, c, size);
    kmem.owner_free(objects(kmem, c, 1)[0], c, Some(1));
    let loaded = kmem.loaded_magazine(1, c);
    assert_ne!(loaded, 0, "setup: the spill installed a magazine");
    // The one round, then the refill that follows the spill.
    let held: Vec<NonNull<u8>> = (0..2).map(|_| kmem.owner_alloc(c, Some(1), true).expect("an object")).collect();
    assert_eq!(kmem.loaded_magazine(1, c), loaded, "the split refill installed another magazine");
    let (rounds, previous) = kmem.cpu_rounds(1, c);
    assert_eq!((rounds, previous), (size - size / 2 - 1, 0), "the owner kept other than half of the depot's magazine");
    assert_eq!(kmem.depot_rounds(c), size / 2, "the depot's magazine went back without the other half");
    for object in held {
        kmem.owner_free(object, c, Some(1));
    }
}

/// Plan 24.3(4), 24.7(3) and 24.10, the bound, through the allocator's
/// front. Owner B holds the class's only supply in one 127-round magazine.
/// A request on A misses; the front drains A, asks B through
/// `Kmem::drain_others` and retries once.
/// - B takes its drain interrupt: the wait completes before its deadline
///   and the retry succeeds from the depot.
/// - B withholds it: the wait ends at `DRAIN_WAIT_NS`, the retry fails with
///   no frame, and B keeps exactly one magazine, 127 × S bytes. The delayed
///   interrupt then moves it to the depot once, and a later request gets a
///   round.
///
/// On both branches the front makes exactly two attempts (plan 24.7(3),
/// "exactly one retry"): the first, which may not wait, and the one retry
/// after the drains, which may. A second retry after a failed one would
/// otherwise go unseen, since neither attempt advances the fake clock and B's
/// rounds stay with it either way (review of #3537).
#[test]
fn the_fronts_one_retry_after_an_owner_answers_or_withholds_a_full_magazine() {
    for answers in [true, false] {
        let kmem = world(2);
        let c = class(64);
        kmem.set_magazine_size(c, MAX);
        let (a, b) = (0, 1);
        populate(kmem, b, c, ROUNDS[MAX]);
        let _live = exhaust(kmem, c);
        let answering: &[usize] = if answers { &[b] } else { &[] };
        let small = OwnerSmall::new(kmem, &[a], answering);

        let result = front_allocate(&small, c);
        let now = small.machine.borrow().now;
        assert_eq!(
            *small.takes.borrow(),
            vec![false, true],
            "the front's attempts (each one's `wait`) are not the first attempt and exactly one retry, with B {}",
            if answers { "answering" } else { "withholding" }
        );
        if answers {
            assert!(result.is_ok(), "the front's one retry failed after the owner drained");
            assert!(now < START + DRAIN_WAIT_NS, "the wait reached its deadline although the owner answered");
            assert_eq!(small.machine.borrow().delivered, vec![b], "B's drain interrupt ran other than once");
            assert_eq!(kmem.cpu_rounds(b, c), (0, 0), "B kept rounds after its drain");
            assert_eq!(
                (kmem.cpu_rounds(a, c), kmem.depot_rounds(c)),
                ((ROUNDS[MAX] - 1, 0), 0),
                "the retry did not take B's drained magazine from the depot"
            );
            continue;
        }
        assert_eq!(result.err(), Some(AllocError::NO_FRAME), "the retry found a round although B withheld its only supply");
        assert!(now >= START + DRAIN_WAIT_NS, "the wait ended before its deadline");
        let (stranded, previous) = kmem.cpu_rounds(b, c);
        assert_eq!(previous, 0, "the withheld owner holds a second populated magazine");
        assert_eq!(stranded, 127, "the withheld owner keeps other than one full magazine");
        assert_eq!(stranded * CLASSES[c], 127 * 64, "the stranded bytes are not one 127-round magazine of 64-byte objects");
        assert_eq!(kmem.depot_rounds(c), 0);

        // B takes the pending interrupt late: its magazine moves once.
        small.machine.borrow_mut().answers.insert(b);
        small.machine.borrow_mut().relax();
        assert_eq!(kmem.cpu_rounds(b, c), (0, 0), "the delayed interrupt left B's magazine with it");
        assert_eq!(kmem.depot_rounds(c), 127, "the delayed interrupt did not move B's rounds to the depot");
        assert_eq!(interrupt(kmem, b), 1, "a second late interrupt raised itself again");
        assert_eq!(kmem.depot_rounds(c), 127, "a second late interrupt moved rounds again");
        assert!(front_allocate(&small, c).is_ok(), "a request after the delayed drain got no round");
    }
}

/// Review of #3537 (Major): a requester that migrates during reclaim still
/// asks each CPU holding the class, B included. The front's request starts on
/// A and drains A, is on B when it asks the others, and retries on C. B
/// holds the class's only supply and takes its drain interrupt; the request
/// runs unmasked, so on B it would take B's interrupt too. When B is left
/// out of the fan-out because the request ran there when it asked, its
/// magazine stays with it, and the retry on C fails.
#[test]
fn a_requester_that_migrates_during_reclaim_leaves_no_cpu_unasked() {
    let kmem = world(3);
    let c = class(64);
    let (a, b, other) = (0, 1, 2);
    populate(kmem, b, c, ROUNDS[0]);
    let _live = exhaust(kmem, c);
    // take (A), drain_own (A), drain_others (B), the retry (C).
    let small = OwnerSmall::new(kmem, &[a, a, b, other], &[a, b, other]);
    let result = front_allocate(&small, c);
    assert_eq!(kmem.cpu_rounds(b, c), (0, 0), "B, where the request ran when it asked, kept its magazine");
    assert!(result.is_ok(), "the retry on C found no round although B's magazine was the supply");
    assert_eq!(small.machine.borrow().cpu, other, "the request did not finish on C");
}

/// Plan 24.3(4): a request published after an owner read its requests is
/// not completed by that owner's acknowledgement of the earlier one; the
/// owner's next drain interrupt serves it.
#[test]
fn a_request_published_during_service_stays_pending() {
    let kmem = world(3);
    let c = class(64);
    let (first_cpu, owner, newer_cpu) = (0, 1, 2);
    populate(kmem, owner, c, ROUNDS[0]);
    let mut first_env = Env::on(first_cpu, false);
    let first = kmem.begin_remote_drain(1 << c, &mut first_env);
    let mut newer_env = Env::on(newer_cpu, false);
    let mut newer = None;
    let more = kmem.serve_mailbox_observed(owner, || {
        newer = Some(kmem.begin_remote_drain(1 << c, &mut newer_env));
    });
    let newer = newer.expect("the newer request was published inside the service");
    assert!(more, "the service did not raise its interrupt again for the newer request");
    assert_eq!(kmem.step_remote_drain(&first, &mut first_env), Some(WaitEnd::Complete));
    assert_eq!(
        kmem.step_remote_drain(&newer, &mut newer_env),
        None,
        "the acknowledgement of the earlier request completed a request published after the owner read its requests"
    );
    interrupt(kmem, owner);
    assert_eq!(kmem.step_remote_drain(&newer, &mut newer_env), Some(WaitEnd::Complete));
    assert_eq!(kmem.depot_rounds(c), ROUNDS[0], "the owner's rounds did not reach the depot once");
}

/// Plan 24.3(4) and 24.7(3), mutual drain: A and B, both masked, each ask
/// for the class the other holds before either polls. Each serves the other's
/// request from its own wait loop, sees the other's acknowledgement before
/// the deadline, and its one retry succeeds. Late interrupts move no round.
/// With the inline service off (unmasked waiters whose interrupts are withheld),
/// both reach the deadline.
#[test]
fn two_masked_owners_draining_each_other_both_complete() {
    for masked in [true, false] {
        let kmem = world(2);
        let (a, b) = (0, 1);
        let (ca, cb) = (class(64), class(128));
        let n = ROUNDS[0];
        populate(kmem, a, ca, n);
        populate(kmem, b, cb, n);
        let mut env_a = Env::on(a, masked);
        let mut env_b = Env::on(b, masked);
        let wait_a = kmem.begin_remote_drain(1 << cb, &mut env_a);
        let wait_b = kmem.begin_remote_drain(1 << ca, &mut env_b);
        assert_eq!(kmem.cpu_rounds(b, cb), (n, 0), "A edited B's live magazine");
        assert_eq!(kmem.cpu_rounds(a, ca), (n, 0), "B edited A's live magazine");
        assert_eq!(env_a.kicks, vec![b]);
        assert_eq!(env_b.kicks, vec![a]);

        let mut end_a = None;
        let mut end_b = None;
        for _ in 0..1_000 {
            if end_a.is_none() {
                end_a = kmem.step_remote_drain(&wait_a, &mut env_a);
            }
            if end_b.is_none() {
                end_b = kmem.step_remote_drain(&wait_b, &mut env_b);
            }
            if end_a.is_some() && end_b.is_some() {
                break;
            }
            env_a.now += DRAIN_WAIT_NS / 20;
            env_b.now += DRAIN_WAIT_NS / 20;
        }
        if !masked {
            assert_eq!(
                (end_a, end_b),
                (Some(WaitEnd::TimedOut), Some(WaitEnd::TimedOut)),
                "unmasked waiters whose interrupts never came still completed"
            );
            continue;
        }
        assert_eq!((end_a, end_b), (Some(WaitEnd::Complete), Some(WaitEnd::Complete)));
        assert!(env_a.now < START + DRAIN_WAIT_NS && env_b.now < START + DRAIN_WAIT_NS, "a mutual drain waited out its deadline");
        assert_eq!((kmem.depot_rounds(ca), kmem.depot_rounds(cb)), (n, n), "each side moved its magazine once");
        assert_eq!(interrupt(kmem, a) + interrupt(kmem, b), 2, "a late interrupt raised itself again");
        assert_eq!((kmem.depot_rounds(ca), kmem.depot_rounds(cb)), (n, n), "the late interrupts moved rounds again");
        assert!(kmem.owner_alloc(cb, Some(a), false).is_ok(), "A's retry");
        assert!(kmem.owner_alloc(ca, Some(b), false).is_ok(), "B's retry");
    }
}

/// Plan 24.3(5): a diagnostic freeze completes only after each registered
/// owner acknowledges it; a frozen owner leaves its magazines alone and
/// takes the shared path; an acknowledgement that arrives after the
/// controller cancelled leaves the owner unfrozen and does not satisfy the
/// next freeze.
#[test]
fn a_freeze_completes_only_on_acknowledgement_and_a_late_one_after_cancel_is_dropped() {
    let kmem = world(2);
    let c = class(64);
    let n = ROUNDS[0];
    populate(kmem, 1, c, n);
    let mut env = Env::on(0, false);

    let turn = kmem.freeze_begin(FreezeKind::Stamp, &mut env).expect("the freeze turn");
    assert_eq!(kmem.freeze_step(&turn, &mut env), None, "the freeze completed before either owner acknowledged");
    interrupt(kmem, 0);
    interrupt(kmem, 1);
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::Complete));
    let live = kmem.frozen_class_live(&turn, c).expect("a frozen reading");
    assert_eq!(live.live, 0, "the magazine's rounds are not live objects");
    let shared = kmem.owner_alloc(c, Some(1), true).expect("a frozen owner's allocation");
    assert_eq!(kmem.cpu_rounds(1, c), (n, 0), "a frozen owner took a round from its magazine");
    assert!(kmem.freeze_begin(FreezeKind::Stamp, &mut Env::on(1, false)).is_none(), "a second controller took the turn");
    kmem.freeze_end(turn);
    kmem.owner_free(shared, c, None);
    let _thawed = kmem.owner_alloc(c, Some(1), true).expect("a thawed owner's allocation");
    assert_eq!(kmem.cpu_rounds(1, c), (n - 1, 0), "the owner did not thaw after the freeze ended");

    // Cancel: owner 1 does not acknowledge before the deadline.
    let turn = kmem.freeze_begin(FreezeKind::Stamp, &mut env).expect("the freeze turn");
    interrupt(kmem, 0);
    env.now += DRAIN_WAIT_NS + 1;
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::TimedOut));
    kmem.freeze_end(turn);
    interrupt(kmem, 1);
    let _late = kmem.owner_alloc(c, Some(1), true).expect("an allocation after the late acknowledgement");
    assert_eq!(kmem.cpu_rounds(1, c), (n - 2, 0), "the late acknowledgement left the owner frozen");
    let turn = kmem.freeze_begin(FreezeKind::Stamp, &mut env).expect("the next freeze turn");
    interrupt(kmem, 0);
    assert_eq!(kmem.freeze_step(&turn, &mut env), None, "a stale acknowledgement satisfied a later freeze");
    interrupt(kmem, 1);
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::Complete));
    kmem.freeze_end(turn);

    // A release freeze moves each owner's magazines to the depots before it
    // acknowledges, one magazine per interrupt.
    let turn = kmem.freeze_begin(FreezeKind::Release, &mut env).expect("a release turn");
    assert_eq!(kmem.freeze_step(&turn, &mut env), None);
    assert_eq!(interrupt(kmem, 1), 2, "the owner did not move its magazine in one interrupt and acknowledge in the next");
    interrupt(kmem, 0);
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::Complete));
    assert_eq!(kmem.cpu_rounds(1, c), (0, 0), "a released owner still holds rounds");
    assert_eq!(kmem.depot_rounds(c), n - 2);
    kmem.freeze_end(turn);
}

/// Review of #3537 (Major): a masked wait poll makes one service step of its
/// own mailbox and then reads the clock, so requests that keep arriving
/// while it serves cannot hold a requester or a freeze controller past its
/// deadline. Here three classes are pending on the polling CPU, the clock
/// reads 1 ns before the deadline when the poll starts, and the poll's
/// service step takes 2 ns (`Env::serve_ns`): the poll moves one class's
/// magazine to the depot and, reading the clock after that step, ends the
/// wait. A poll that read the clock before its service would see time left
/// and admit another poll and another service step (review of #3537,
/// fix-only round).
#[test]
fn a_masked_poll_serves_one_step_and_then_reads_the_clock() {
    let (me, other) = (0, 1);
    let classes = [class(64), class(128), class(256)];
    let mask = classes.iter().fold(0u32, |mask, &c| mask | 1 << c);
    let moved = |kmem: &Kmem<SimPages>| classes.iter().filter(|&&c| kmem.depot_rounds(c) > 0).count();

    // A requester's poll.
    let kmem = world(2);
    for &c in &classes {
        populate(kmem, me, c, ROUNDS[0]);
    }
    let silent = class(512);
    populate(kmem, other, silent, ROUNDS[0]);
    let _pending = kmem.begin_remote_drain(mask, &mut Env::on(other, false));
    let mut env = Env::on(me, true);
    let wait = kmem.begin_remote_drain(1 << silent, &mut env);
    env.now = START + DRAIN_WAIT_NS - 1;
    env.serve_ns = 2;
    assert_eq!(
        kmem.step_remote_drain(&wait, &mut env),
        Some(WaitEnd::TimedOut),
        "a requester poll whose service step crossed the deadline did not end the wait: it read the clock before serving"
    );
    assert_eq!(env.now, START + DRAIN_WAIT_NS + 1, "the requester poll did not serve exactly one masked step");
    assert_eq!(moved(kmem), 1, "one requester poll at its deadline served {} classes before it read the clock", moved(kmem));

    // A freeze controller's poll: a release freeze has the controller's own
    // CPU move its three classes, one per step.
    let kmem = world(2);
    for &c in &classes {
        populate(kmem, me, c, ROUNDS[0]);
    }
    let mut env = Env::on(me, true);
    let turn = kmem.freeze_begin(FreezeKind::Release, &mut env).expect("the freeze turn");
    env.now = START + DRAIN_WAIT_NS - 1;
    env.serve_ns = 2;
    assert_eq!(
        kmem.freeze_step(&turn, &mut env),
        Some(WaitEnd::TimedOut),
        "a freeze poll whose service step crossed the deadline did not end the wait: it read the clock before serving"
    );
    assert_eq!(env.now, START + DRAIN_WAIT_NS + 1, "the freeze poll did not serve exactly one masked step");
    assert_eq!(moved(kmem), 1,"one freeze poll at its deadline served {} classes before it read the clock", moved(kmem));
    kmem.freeze_end(turn);
}

/// Review of #3537 (Critical): the kernel's `KernelEnv::masked` decides with
/// `daif_holds_drain_off`, which must treat DAIF.I alone and DAIF.F alone as
/// holding the drain interrupt off. VMware delivers the GIC's interrupts as
/// FIQs and QEMU and Parallels as IRQs, so a predicate that waits for both
/// bits lets a waiter with only the delivering bit set skip its inline
/// service while its drain interrupt is held off.
#[test]
fn either_daif_interrupt_bit_alone_holds_the_drain_interrupt_off() {
    const I: u64 = 1 << 7;
    const F: u64 = 1 << 6;
    // D and A (bits 9 and 8) do not mask an interrupt.
    const D_A: u64 = (1 << 9) | (1 << 8);
    for (daif, held, what) in [
        (I, true, "DAIF.I alone (IRQ delivery: QEMU, Parallels)"),
        (F, true, "DAIF.F alone (FIQ delivery: VMware)"),
        (I | F, true, "DAIF.I and DAIF.F"),
        (0, false, "neither bit"),
        (I | D_A, true, "DAIF.I with D and A"),
        (F | D_A, true, "DAIF.F with D and A"),
        (D_A, false, "D and A only"),
    ] {
        assert_eq!(daif_holds_drain_off(daif), held, "{what}: daif {daif:#x}");
    }
}

/// A suite memory reading's release as ARM64's `kmem::release_slab_caches` runs it,
/// with `kmem` frozen as `Release` and each of its `cpus` owners answering at once:
/// the owners move their magazines to the depots, then the reading's shrinker.
/// Returns whether the release was complete.
fn reading_release(kmem: &Kmem<SimPages>, cpus: usize) -> bool {
    let mut env = Env::on(0, false);
    let turn = kmem.freeze_begin(FreezeKind::Release, &mut env).expect("a release turn");
    for cpu in 0..cpus {
        interrupt(kmem, cpu);
    }
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::Complete));
    let (_, room) = kmem.shrink_for_reading();
    let complete = room && kmem.reclaimable_for_reading() == 0;
    kmem.freeze_end(turn);
    complete
}

/// DEV-392(3), breengel windows/churn on ARM64 QEMU at 349cdf88a ("kinds magazines
/// +1" and 18 frames at kmem.rs:302): a reading release retires the magazines, and
/// an owner's first allocation and free of a class after it make up to two, the
/// loaded one filled from the slabs and, as that free finds it full, an empty one
/// beside the full one it spills (an owner that finds a filled magazine in the
/// depot takes that one instead). Four owners touching each of the 25 classes make
/// up to 200 magazines of the smallest size, 144 bytes with the slab's rounding, 28
/// to a page. A release that kept one empty magazine slab left room for 28, so the
/// pages a reading counts followed how many classes the CPUs touched between the
/// release and the reading, which the scheduling decides. Here each owner touches
/// each class after the release, and the magazines take no page; the next release
/// gives back what they hold and counts the same pages again.
#[test]
fn magazines_each_owner_makes_for_every_class_after_a_reading_release_take_no_page() {
    const CPUS: usize = 4;
    let kmem = world(CPUS);
    let touch = |kmem: &Kmem<SimPages>| {
        for cpu in 0..CPUS {
            for c in 0..CLASSES.len() {
                let object = kmem.owner_alloc(c, Some(cpu), true).expect("an object");
                kmem.owner_free(object, c, Some(cpu));
            }
        }
    };
    touch(kmem);
    assert!(reading_release(kmem, CPUS), "a release with every lock free reported itself incomplete");
    let released = kmem.magazine_pages();
    touch(kmem);
    assert_eq!(
        kmem.magazine_pages(),
        released,
        "the magazines {CPUS} owners made for each of {} classes after the release took pages",
        CLASSES.len()
    );
    assert!(reading_release(kmem, CPUS), "the second release reported itself incomplete");
    assert_eq!(kmem.magazine_pages(), released, "the second release left the magazine caches different pages");
}

/// `a_page_set_aside_serves_only_the_requests_it_is_set_aside_for` of slab_magazine.rs,
/// for an owner's slow path: no magazine gets a page that was set aside, and a free
/// knows such an object by its slab.
#[test]
fn an_owner_puts_no_page_set_aside_in_a_magazine() {
    let kmem = world(1);
    let class = class_of(PAGE, 8).unwrap();
    let pages = || kmem.backing().in_use.borrow().len();
    // The class has a magazine, and it is empty.
    let mut ordinary = vec![kmem.owner_alloc(class, Some(0), true).unwrap()];
    while kmem.class_stats(class).cpu_rounds != 0 {
        ordinary.push(kmem.owner_alloc(class, Some(0), true).unwrap());
    }
    let before = pages();
    kmem.backing().paging.set(true);
    let object = kmem.owner_alloc(class, Some(0), true).unwrap();
    kmem.backing().paging.set(false);
    assert_eq!((pages(), kmem.class_stats(class).cpu_rounds), (before + 1, 0));
    assert!(!kmem.is_set_aside(ordinary[0], class) && kmem.is_set_aside(object, class));
    kmem.free_set_aside(object, class);
    assert_eq!(pages(), before);
}
