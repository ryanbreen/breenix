//! Per-CPU magazines and the depot in front of the slab caches (E1 plan,
//! 6.3 and 5.4a), after J. Bonwick and J. Adams, "Magazines and Vmem:
//! Extending the Slab Allocator to Many CPUs and Arbitrary Resources",
//! USENIX Annual Technical Conference 2001.
//!
//! Each CPU holds, for each size class, a loaded and a previous magazine.
//! Allocation pops from the loaded one; when it is empty and the previous
//! one holds rounds, the two swap; otherwise the CPU trades its empty
//! magazine for a filled one at the class's depot, and when the depot has
//! 0 filled magazines it fills a magazine from the slabs. Free is the mirror image. The fast path
//! takes only its own CPU's lock, which another CPU takes only to drain it.
//!
//! CPUs are found through a slot table sized at boot from the CPU count the
//! firmware describes, not from a constant. A slot starts null. A CPU whose
//! slot is null, or that cannot name itself yet, takes the shared path: the
//! class's slabs under their lock. A CPU publishes its own slot once its
//! per-CPU id is readable, and only after that does any CPU touch it.
//!
//! Each depot keeps Bonwick and Adams's working set: the fewest filled and
//! empty magazines it held during each 15-second interval were not needed,
//! and the next exchange after the interval returns them. The magazine size
//! starts at 15 rounds and grows a step when the depot lock was contended
//! during the interval.
//!
//! The operations here run with the calling CPU's interrupts masked; the
//! kernel's caller (`memory/kmem.rs`) masks them, so the CPU neither
//! migrates nor reenters its own lock from an interrupt handler. On ARM64
//! the hits run unmasked in restartable windows and a CPU's magazines are
//! edited only by that CPU (`owner`, plan section 24.3).

use super::slab_cache::{Backing, CacheStats, Guard, Short, SlabCache, SpinLock, CLASSES, CLASS_COUNT};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

/// The magazine sizes in rounds; a depot starts at the first.
pub const ROUNDS: [usize; 4] = [15, 31, 63, 127];
const HEADER: usize = 16;
/// The working set's update interval (Bonwick and Adams use 15 seconds).
pub const UPDATE_MS: u64 = 15_000;
/// Contended depot acquisitions within one interval that grow the magazine.
pub const CONTENTION_LIMIT: u64 = 16;
/// Surplus magazines of each kind one update returns, so an exchange's work
/// stays bounded; the rest stay unused and are counted again next interval.
const TRIM_BATCH: usize = 8;
/// Magazines one shrinker call may retire beyond its target in pages, as
/// 7.2's fixed batch (the allocator's `RECLAIM_BATCH_FRAMES`).
const SHRINK_BATCH: usize = 8;
/// Magazines of each class a reading release leaves room for on each
/// registered CPU (`Kmem::reading_room`): a CPU's first allocation and free
/// of a class after the release make two, the filled one and, as the free
/// finds it full, the empty one installed beside it.
const READING_MAGAZINES: usize = 2;

const fn magazine_bytes(rounds: usize) -> usize {
    HEADER + rounds * core::mem::size_of::<*mut u8>()
}

/// A magazine: a header, then `capacity` object pointers.
#[repr(C)]
struct Magazine {
    next: *mut Magazine,
    rounds: u32,
    capacity: u32,
}

const _: () = assert!(core::mem::size_of::<Magazine>() == HEADER);
// ARM64's slab windows read the count at 8, the capacity at 12 and the
// rounds from `HEADER` (`arch_impl/aarch64/slab_window.rs`).
const _: () = assert!(
    core::mem::offset_of!(Magazine, rounds) == 8 && core::mem::offset_of!(Magazine, capacity) == 12 && HEADER == 16
);

unsafe fn round(magazine: *mut Magazine, index: usize) -> *mut *mut u8 {
    unsafe { magazine.cast::<u8>().add(HEADER).cast::<*mut u8>().add(index) }
}

unsafe fn rounds(magazine: *mut Magazine) -> usize {
    if magazine.is_null() {
        0
    } else {
        unsafe { (*magazine).rounds as usize }
    }
}

unsafe fn has_room(magazine: *mut Magazine) -> bool {
    !magazine.is_null() && unsafe { (*magazine).rounds < (*magazine).capacity }
}

unsafe fn pop(magazine: *mut Magazine) -> NonNull<u8> {
    unsafe {
        (*magazine).rounds -= 1;
        NonNull::new_unchecked(round(magazine, (*magazine).rounds as usize).read())
    }
}

unsafe fn push(magazine: *mut Magazine, object: NonNull<u8>) {
    unsafe {
        round(magazine, (*magazine).rounds as usize).write(object.as_ptr());
        (*magazine).rounds += 1;
    }
}

/// A singly linked stack of magazines.
struct Stack {
    head: *mut Magazine,
    len: usize,
}

impl Stack {
    const fn new() -> Self {
        Self { head: ptr::null_mut(), len: 0 }
    }

    unsafe fn link(&mut self, magazine: *mut Magazine) {
        unsafe { (*magazine).next = self.head };
        self.head = magazine;
        self.len += 1;
    }

    unsafe fn pop(&mut self) -> *mut Magazine {
        let magazine = self.head;
        if !magazine.is_null() {
            self.head = unsafe { (*magazine).next };
            self.len -= 1;
        }
        magazine
    }
}

struct DepotState {
    filled: Stack,
    empty: Stack,
    /// Surplus an exchange that may not wait detached: returning it takes
    /// waiting locks, so the next exchange that may wait, or the shrinker,
    /// returns it. Its rounds stay in `Depot::rounds` until then.
    pending: Surplus,
    /// The fewest filled and empty magazines held since the last update.
    filled_min: usize,
    empty_min: usize,
    updated_at: u64,
    contended_at: u64,
}

impl DepotState {
    unsafe fn pop_filled(&mut self) -> *mut Magazine {
        let magazine = unsafe { self.filled.pop() };
        self.filled_min = self.filled_min.min(self.filled.len);
        magazine
    }

    unsafe fn pop_empty(&mut self) -> *mut Magazine {
        let magazine = unsafe { self.empty.pop() };
        self.empty_min = self.empty_min.min(self.empty.len);
        magazine
    }

    /// At the first exchange after an interval: detach the working set's
    /// surplus, grow the magazine size (`size`, an index in `ROUNDS`) if the
    /// lock was contended, and start the next interval. An exchange that may
    /// wait (`wait`) gets the surplus to return, plus the surplus already
    /// pending; one that may not leaves the surplus pending and gets an empty
    /// one (6.6).
    unsafe fn update(&mut self, now: u64, contentions: u64, size: &AtomicUsize, wait: bool) -> Surplus {
        let mut surplus = self.interval(now, contentions, size);
        if wait {
            unsafe { surplus.absorb(&mut self.pending) };
            surplus
        } else {
            unsafe { self.pending.absorb(&mut surplus) };
            Surplus::new()
        }
    }

    unsafe fn interval(&mut self, now: u64, contentions: u64, size: &AtomicUsize) -> Surplus {
        let mut surplus = Surplus::new();
        if now.wrapping_sub(self.updated_at) < UPDATE_MS {
            return surplus;
        }
        for _ in 0..self.filled_min.min(TRIM_BATCH) {
            unsafe { surplus.filled.link(self.filled.pop()) };
        }
        for _ in 0..self.empty_min.min(TRIM_BATCH) {
            unsafe { surplus.empty.link(self.empty.pop()) };
        }
        let current = size.load(Ordering::Relaxed);
        if contentions.wrapping_sub(self.contended_at) > CONTENTION_LIMIT && current + 1 < ROUNDS.len() {
            size.store(current + 1, Ordering::Relaxed);
        }
        self.contended_at = contentions;
        self.filled_min = self.filled.len;
        self.empty_min = self.empty.len;
        self.updated_at = now;
        surplus
    }

    /// Detach at most `limit` magazines for the shrinker: pending surplus
    /// first, then filled, then empty ones.
    unsafe fn detach(&mut self, limit: usize) -> (Surplus, usize) {
        let mut surplus = Surplus::new();
        let mut count = 0;
        while count < limit {
            // SAFETY: the magazines are the depot's, under its lock.
            unsafe {
                let filled = if self.pending.filled.head.is_null() { self.pop_filled() } else { self.pending.filled.pop() };
                if filled.is_null() {
                    let empty = if self.pending.empty.head.is_null() { self.pop_empty() } else { self.pending.empty.pop() };
                    if empty.is_null() {
                        break;
                    }
                    surplus.empty.link(empty);
                } else {
                    surplus.filled.link(filled);
                }
            }
            count += 1;
        }
        (surplus, count)
    }

    /// Detach the filled and the empty stacks, and the pending surplus
    /// (`trim_depot`, which the shrinker's bounded `detach` replaces).
    fn take_all(&mut self) -> Surplus {
        let mut surplus = Surplus {
            filled: core::mem::replace(&mut self.filled, Stack::new()),
            empty: core::mem::replace(&mut self.empty, Stack::new()),
        };
        // SAFETY: the pending magazines are the depot's, under its lock.
        unsafe { surplus.absorb(&mut self.pending) };
        self.filled_min = 0;
        self.empty_min = 0;
        surplus
    }
}

/// Magazines detached from a depot, returned outside its lock.
struct Surplus {
    filled: Stack,
    empty: Stack,
}

impl Surplus {
    const fn new() -> Self {
        Self { filled: Stack::new(), empty: Stack::new() }
    }

    /// Move `other`'s magazines into this surplus.
    unsafe fn absorb(&mut self, other: &mut Surplus) {
        unsafe {
            loop {
                let magazine = other.filled.pop();
                if magazine.is_null() {
                    break;
                }
                self.filled.link(magazine);
            }
            loop {
                let magazine = other.empty.pop();
                if magazine.is_null() {
                    break;
                }
                self.empty.link(magazine);
            }
        }
    }
}

/// One class's depot of filled and empty magazines.
pub struct Depot {
    state: SpinLock<DepotState>,
    /// Rounds in the depot's filled magazines.
    rounds: AtomicUsize,
    /// The index in `ROUNDS` of the size new magazines get; written under
    /// the lock.
    size: AtomicUsize,
    /// Retires in progress: each takes its rounds off `rounds` before it
    /// puts them back in the slabs, so between the two they are in neither
    /// count (`Kmem::class_live`).
    retiring: AtomicUsize,
}

impl Depot {
    const fn new() -> Self {
        Self {
            state: SpinLock::new(DepotState {
                filled: Stack::new(),
                empty: Stack::new(),
                pending: Surplus::new(),
                filled_min: 0,
                empty_min: 0,
                updated_at: 0,
                contended_at: 0,
            }),
            rounds: AtomicUsize::new(0),
            size: AtomicUsize::new(0),
            retiring: AtomicUsize::new(0),
        }
    }

    unsafe fn accept(&self, state: &mut DepotState, magazine: *mut Magazine) {
        let held = unsafe { rounds(magazine) };
        if held == 0 {
            unsafe { state.empty.link(magazine) };
        } else {
            self.rounds.fetch_add(held, Ordering::Relaxed);
            unsafe { state.filled.link(magazine) };
        }
    }
}

/// A class's two magazine slots. ARM64's windows read `loaded` at the
/// pair's start, with pairs 16 bytes apart.
#[derive(Clone, Copy)]
#[repr(C)]
struct Loaded {
    loaded: *mut Magazine,
    previous: *mut Magazine,
}

/// One CPU's magazines, a pair per class, under that CPU's lock.
pub struct CpuCaches {
    lock: SpinLock<[Loaded; CLASS_COUNT]>,
    /// ARM64's owner-local protocol: the mailbox, the classes held and the
    /// freeze state (`owner`).
    #[cfg(any(target_arch = "aarch64", test))]
    owner: OwnerState,
}

const _: () = assert!(core::mem::size_of::<Loaded>() == 16);

impl CpuCaches {
    pub const fn new() -> Self {
        Self {
            lock: SpinLock::new(
                [Loaded { loaded: ptr::null_mut(), previous: ptr::null_mut() }; CLASS_COUNT],
            ),
            #[cfg(any(target_arch = "aarch64", test))]
            owner: OwnerState::new(),
        }
    }

    /// Acquisitions of this CPU's lock, for the host model.
    pub fn acquisitions(&self) -> u64 {
        self.lock.acquisitions()
    }
}

impl Default for CpuCaches {
    fn default() -> Self {
        Self::new()
    }
}

/// One class's counts, as `/proc/breenix/kmem` reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClassStats {
    pub slabs: CacheStats,
    /// Rounds in the depot's filled magazines.
    pub depot_rounds: usize,
    /// Rounds in the CPUs' magazines, of the CPUs whose lock was free.
    pub cpu_rounds: usize,
    /// Rounds each new magazine of this class holds.
    pub magazine_rounds: usize,
}

/// The most CPUs whose magazine locks a reading stamp holds at once
/// (`Kmem::class_live`): the largest CPU count the kernel builds for
/// (`MAX_CPUS` in kernel/src/memory/layout.rs). It bounds the registered
/// CPUs, not the slot table, which x86-64 sizes from the firmware's raw
/// MADT entry count (the round 2 review of #3443, Major 7). A stamp that
/// finds more registered CPUs is refused, which leaves the reading's
/// release incomplete.
pub const STAMP_CPUS: usize = 256;

/// One class's slabs, live objects and empty slabs as one state, as a suite
/// memory reading's release stamps them (DEV-158(2)(a)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClassLive {
    pub slabs: usize,
    /// Objects in use: handed out by the slabs and in no magazine.
    pub live: usize,
    pub empty: usize,
}

impl ClassLive {
    pub const ZERO: ClassLive = ClassLive { slabs: 0, live: 0, empty: 0 };
}

/// The slab caches of each size class, their depots, the descriptor and
/// magazine caches, and the per-CPU slot table.
pub struct Kmem<B: Backing> {
    backing: B,
    classes: [SlabCache; CLASS_COUNT],
    depots: [Depot; CLASS_COUNT],
    descriptors: SlabCache,
    /// One cache per magazine size. These have no magazine layer of their
    /// own, which ends the recursion.
    magazines: [SlabCache; ROUNDS.len()],
    slots: AtomicPtr<AtomicPtr<CpuCaches>>,
    slot_count: AtomicUsize,
    /// ARM64's freeze turn: epoch, kind and active bit (`owner`).
    #[cfg(any(target_arch = "aarch64", test))]
    freeze: core::sync::atomic::AtomicU64,
}

impl<B: Backing> Kmem<B> {
    pub const fn new(backing: B) -> Self {
        let mut classes = [const { SlabCache::new("", 16) }; CLASS_COUNT];
        let mut index = 0;
        while index < CLASS_COUNT {
            classes[index] = SlabCache::new("size_class", CLASSES[index]);
            index += 1;
        }
        let mut magazines = [const { SlabCache::new("", 16) }; ROUNDS.len()];
        let mut index = 0;
        while index < ROUNDS.len() {
            magazines[index] = SlabCache::new("magazine", magazine_bytes(ROUNDS[index]));
            index += 1;
        }
        Self {
            backing,
            classes,
            depots: [const { Depot::new() }; CLASS_COUNT],
            descriptors: SlabCache::descriptors(),
            magazines,
            slots: AtomicPtr::new(ptr::null_mut()),
            slot_count: AtomicUsize::new(0),
            #[cfg(any(target_arch = "aarch64", test))]
            freeze: core::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn backing(&self) -> &B {
        &self.backing
    }

    /// The descriptor cache, which named caches outside this set share.
    pub fn descriptors(&self) -> &SlabCache {
        &self.descriptors
    }

    /// Install the slot table, once: one null slot per CPU the firmware
    /// describes. Returns false if a table is already installed.
    pub fn install_slots(&self, table: &'static [AtomicPtr<CpuCaches>]) -> bool {
        if !self.slots.load(Ordering::Acquire).is_null() {
            return false;
        }
        self.slot_count.store(table.len(), Ordering::Relaxed);
        self.slots
            .compare_exchange(
                ptr::null_mut(),
                table.as_ptr() as *mut AtomicPtr<CpuCaches>,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    pub fn slot_count(&self) -> usize {
        if self.slots.load(Ordering::Acquire).is_null() {
            0
        } else {
            self.slot_count.load(Ordering::Relaxed)
        }
    }

    fn slot(&self, cpu: usize) -> Option<&CpuCaches> {
        let table = self.slots.load(Ordering::Acquire);
        if table.is_null() || cpu >= self.slot_count.load(Ordering::Relaxed) {
            return None;
        }
        // SAFETY: the table has `slot_count` entries, and a published block
        // lives for the kernel's lifetime.
        unsafe { (*table.add(cpu)).load(Ordering::Acquire).as_ref() }
    }

    /// Publish `caches` as CPU `cpu`'s, with a release store. Called by that
    /// CPU once its per-CPU id is readable and before it enables interrupts.
    /// Returns false when the table has no slot for `cpu` or the slot is
    /// taken; the CPU then stays on the shared path.
    pub fn register(&self, cpu: usize, caches: &'static CpuCaches) -> bool {
        let table = self.slots.load(Ordering::Acquire);
        if table.is_null() || cpu >= self.slot_count.load(Ordering::Relaxed) {
            return false;
        }
        // SAFETY: as in `slot`.
        unsafe {
            (*table.add(cpu))
                .compare_exchange(
                    ptr::null_mut(),
                    caches as *const CpuCaches as *mut CpuCaches,
                    Ordering::Release,
                    Ordering::Relaxed,
                )
                .is_ok()
        }
    }

    /// One object of `class` for CPU `cpu`, which is absent for a CPU that
    /// cannot name itself. With `wait` false each lock is taken with one
    /// `try_lock`.
    pub fn alloc(&self, class: usize, cpu: Option<usize>, wait: bool) -> Result<NonNull<u8>, Short> {
        let Some(caches) = cpu.and_then(|cpu| self.slot(cpu)) else {
            return self.take_one(class, wait);
        };
        let mut pairs = caches.lock.lock_if(wait).ok_or(Short::Busy)?;
        let pair = &mut pairs[class];
        // SAFETY: the pair's magazines are this CPU's, under its lock.
        unsafe {
            if rounds(pair.loaded) > 0 {
                return Ok(pop(pair.loaded));
            }
            if rounds(pair.previous) > 0 {
                core::mem::swap(&mut pair.loaded, &mut pair.previous);
                return Ok(pop(pair.loaded));
            }
            self.refill(class, pair, wait)
        }
    }

    /// The loaded and previous magazines hold no rounds: trade at the depot,
    /// or fill a magazine from the slabs.
    unsafe fn refill(&self, class: usize, pair: &mut Loaded, wait: bool) -> Result<NonNull<u8>, Short> {
        let depot = &self.depots[class];
        let mut state = depot.state.lock_if(wait).ok_or(Short::Busy)?;
        let surplus = unsafe { state.update(self.backing.now_ms(), depot.state.contentions(), &depot.size, wait) };
        let filled = unsafe { state.pop_filled() };
        if !filled.is_null() {
            depot.rounds.fetch_sub(unsafe { rounds(filled) }, Ordering::Relaxed);
            if !pair.previous.is_null() {
                unsafe { state.empty.link(pair.previous) };
            }
            pair.previous = pair.loaded;
            pair.loaded = filled;
        }
        let size = depot.size.load(Ordering::Relaxed);
        drop(state);
        unsafe { self.retire(class, surplus) };
        if !filled.is_null() {
            return Ok(unsafe { pop(pair.loaded) });
        }
        if pair.loaded.is_null() {
            core::mem::swap(&mut pair.loaded, &mut pair.previous);
        }
        if pair.loaded.is_null() {
            // This CPU has no magazine for the class yet. The request's
            // object comes first, so the request's page goes to the request;
            // a magazine is built after it if a page is left, and filled as
            // far as the slabs go.
            let object = self.take_one(class, wait)?;
            if let Some(magazine) = self.new_magazine(size, wait) {
                pair.loaded = magazine;
                // SAFETY: the new magazine is this CPU's and holds no rounds.
                let _ = unsafe { self.fill(class, magazine, wait) };
            }
            return Ok(object);
        }
        let magazine = pair.loaded;
        // SAFETY: the magazine is this CPU's and holds no rounds.
        unsafe {
            self.fill(class, magazine, wait)?;
            Ok(pop(magazine))
        }
    }

    /// Fill an empty magazine from the class's slabs; at least one round on
    /// success. The round slots hold initialized pointers: `new_magazine`
    /// writes them null, and a reused magazine's hold earlier rounds. A request
    /// that gets a page set aside (`Backing::set_aside`) takes its own object only.
    unsafe fn fill(&self, class: usize, magazine: *mut Magazine, wait: bool) -> Result<(), Short> {
        unsafe {
            let capacity = if self.backing.set_aside() { 1 } else { (*magazine).capacity as usize };
            let out = core::slice::from_raw_parts_mut(round(magazine, 0), capacity);
            let taken = self.classes[class].take(out, wait, &self.backing, &self.descriptors)?;
            (*magazine).rounds = taken as u32;
        }
        Ok(())
    }

    fn take_one(&self, class: usize, wait: bool) -> Result<NonNull<u8>, Short> {
        let mut one = [ptr::null_mut(); 1];
        self.classes[class].take(&mut one, wait, &self.backing, &self.descriptors)?;
        // SAFETY: `take` filled the slot it reported.
        Ok(unsafe { NonNull::new_unchecked(one[0]) })
    }

    /// None too for a request that gets a page set aside, which fills no magazine.
    fn new_magazine(&self, size: usize, wait: bool) -> Option<*mut Magazine> {
        if self.backing.set_aside() {
            return None;
        }
        let mut one = [ptr::null_mut(); 1];
        self.magazines[size].take(&mut one, wait, &self.backing, &self.descriptors).ok()?;
        let magazine = one[0].cast::<Magazine>();
        // SAFETY: the object is a magazine-sized block of this cache. Its
        // round slots are written null here, so `fill`'s typed slice over
        // them covers initialized pointers.
        unsafe {
            magazine.write(Magazine { next: ptr::null_mut(), rounds: 0, capacity: ROUNDS[size] as u32 });
            for index in 0..ROUNDS[size] {
                round(magazine, index).write(ptr::null_mut());
            }
        }
        Some(magazine)
    }

    /// Returns the pages given back.
    unsafe fn free_magazine(&self, magazine: *mut Magazine) -> usize {
        let capacity = unsafe { (*magazine).capacity } as usize;
        let size = ROUNDS.iter().position(|&rounds| rounds == capacity).expect("magazine size");
        self.magazines[size].put(&[magazine.cast()], &self.backing, &self.descriptors)
    }

    /// Return detached magazines' rounds to the slabs, and the magazines to
    /// their caches. Returns the pages given back.
    unsafe fn retire(&self, class: usize, mut surplus: Surplus) -> usize {
        let mut pages = 0;
        // Between a magazine's rounds leaving the depot's count and reaching
        // the slabs they are in neither; a reading stamp met then is refused.
        let depot = &self.depots[class];
        depot.retiring.fetch_add(1, Ordering::SeqCst);
        loop {
            let magazine = unsafe { surplus.filled.pop() };
            if magazine.is_null() {
                break;
            }
            // SAFETY: a detached magazine is the caller's.
            unsafe {
                let held = rounds(magazine);
                depot.rounds.fetch_sub(held, Ordering::SeqCst);
                let objects = core::slice::from_raw_parts(round(magazine, 0), held);
                pages += self.classes[class].put(objects, &self.backing, &self.descriptors);
                pages += self.free_magazine(magazine);
            }
        }
        depot.retiring.fetch_sub(1, Ordering::SeqCst);
        loop {
            let magazine = unsafe { surplus.empty.pop() };
            if magazine.is_null() {
                break;
            }
            pages += unsafe { self.free_magazine(magazine) };
        }
        pages
    }

    /// Whether `object`, in use, is on a page that was set aside. Then
    /// `free_set_aside` frees it, as a magazine would give it to any request.
    #[inline]
    pub fn is_set_aside(&self, object: NonNull<u8>, class: usize) -> bool {
        self.classes[class].is_set_aside(object, &self.backing)
    }

    /// Free such an object of `class` to its slab, checked as `free` checks one.
    pub fn free_set_aside(&self, object: NonNull<u8>, class: usize) {
        self.classes[class].check(object, &self.backing);
        self.classes[class].put(&[object.as_ptr()], &self.backing, &self.descriptors);
    }

    /// Free an object of `class` on CPU `cpu`. The object is checked against
    /// its slab first, and a mismatch panics (6.2).
    pub fn free(&self, object: NonNull<u8>, class: usize, cpu: Option<usize>) {
        self.classes[class].check(object, &self.backing);
        let Some(caches) = cpu.and_then(|cpu| self.slot(cpu)) else {
            self.classes[class].put(&[object.as_ptr()], &self.backing, &self.descriptors);
            return;
        };
        let mut pairs = caches.lock.lock();
        let pair = &mut pairs[class];
        // SAFETY: the pair's magazines are this CPU's, under its lock.
        unsafe {
            if has_room(pair.loaded) {
                return push(pair.loaded, object);
            }
            if !pair.previous.is_null() && rounds(pair.previous) == 0 {
                core::mem::swap(&mut pair.loaded, &mut pair.previous);
                return push(pair.loaded, object);
            }
            // The loaded magazine is full or absent, and the previous one
            // holds rounds or is absent: trade for an empty magazine.
            let depot = &self.depots[class];
            let mut state = depot.state.lock();
            let surplus = state.update(self.backing.now_ms(), depot.state.contentions(), &depot.size, true);
            let mut empty = state.pop_empty();
            let size = depot.size.load(Ordering::Relaxed);
            drop(state);
            self.retire(class, surplus);
            if empty.is_null() {
                match self.new_magazine(size, true) {
                    Some(magazine) => empty = magazine,
                    None => {
                        self.classes[class].put(&[object.as_ptr()], &self.backing, &self.descriptors);
                        return;
                    }
                }
            }
            if !pair.previous.is_null() {
                let mut state = depot.state.lock();
                depot.accept(&mut state, pair.previous);
            }
            pair.previous = pair.loaded;
            pair.loaded = empty;
            push(empty, object);
        }
    }

    /// Move CPU `cpu`'s magazines into the depots (7.2 steps 1 and 2). With
    /// `wait` false the CPU's lock and each depot's are taken with
    /// `try_lock`; a busy depot leaves that magazine with the CPU. Returns
    /// false when the CPU's lock was busy or a busy depot left a magazine
    /// with the CPU.
    pub fn drain(&self, cpu: usize, wait: bool) -> bool {
        let Some(caches) = self.slot(cpu) else {
            return true;
        };
        let Some(mut pairs) = caches.lock.lock_if(wait) else {
            return false;
        };
        let mut moved = true;
        for (class, pair) in pairs.iter_mut().enumerate() {
            for magazine in [&mut pair.loaded, &mut pair.previous] {
                if magazine.is_null() {
                    continue;
                }
                let depot = &self.depots[class];
                if let Some(mut state) = depot.state.lock_if(wait) {
                    // SAFETY: the magazine leaves this CPU for the depot.
                    unsafe { depot.accept(&mut state, *magazine) };
                    *magazine = ptr::null_mut();
                } else {
                    moved = false;
                }
            }
        }
        moved
    }

    /// Give the cached objects back with no target, for a suite's memory
    /// reading (DEV-139): each CPU's magazines into the depots, then the
    /// slab shrinker with no target. Its locks are taken with `try_lock`.
    /// Returns the pages given back and whether the release was complete: a
    /// busy lock that left a magazine with a CPU, or rounds or an empty slab
    /// the shrinker could still give back (`reclaimable`), makes it
    /// incomplete, since a later release could give those back and offset
    /// a leak between two readings (the review of #3421).
    pub fn release_cached(&self) -> (usize, bool) {
        self.release_cached_observed(|_| {})
    }

    /// `release_cached`, calling `between(cpu)` after it drains CPU `cpu`:
    /// where the host model puts a CPU's allocations and frees after its
    /// drain, as x86, which masks only the releasing CPU's interrupts, lets
    /// the other CPUs run through the release.
    pub fn release_cached_observed(&self, mut between: impl FnMut(usize)) -> (usize, bool) {
        let mut drained = true;
        for cpu in 0..self.slot_count() {
            drained &= self.drain(cpu, false);
            between(cpu);
        }
        let (pages, room) = self.shrink_for_reading();
        (pages, drained && room && self.reclaimable_for_reading() == 0)
    }

    /// Hold class `class`'s depot lock, as another CPU inside it holds it.
    #[cfg(test)]
    pub fn hold_depot(&self, class: usize) -> impl Sized + '_ {
        self.depots[class].state.lock()
    }

    /// Hold CPU `cpu`'s magazine lock, as that CPU inside an allocation holds it.
    #[cfg(test)]
    pub fn hold_cpu(&self, cpu: usize) -> impl Sized + '_ {
        self.slot(cpu).expect("a registered CPU").lock.lock()
    }

    /// CPU `cpu`'s magazine lock if it is free now, as that CPU's next
    /// allocation or free would find it.
    #[cfg(test)]
    pub fn try_hold_cpu(&self, cpu: usize) -> Option<impl Sized + '_> {
        self.slot(cpu).expect("a registered CPU").lock.try_lock()
    }

    /// Count a retire of class `class` in progress until the guard drops, as
    /// one between its rounds leaving the depot's count and reaching the slabs.
    #[cfg(test)]
    pub fn hold_retire(&self, class: usize) -> impl Sized + '_ {
        struct Retiring<'a>(&'a AtomicUsize);
        impl Drop for Retiring<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let retiring = &self.depots[class].retiring;
        retiring.fetch_add(1, Ordering::SeqCst);
        Retiring(retiring)
    }

    /// Class `class`'s slabs, live objects and empty slabs as one state, for
    /// a suite memory reading's release (DEV-158(2)(a)); no state when a lock
    /// it needs is busy or a retire is in progress, which leaves the
    /// reading's release incomplete.
    ///
    /// Live objects are the objects the slabs handed out less the rounds in
    /// the depot and in each CPU's magazines. The depot's lock and the
    /// class's slab lock are held for the whole read: an object then moves
    /// between the slabs and a magazine, or out of a magazine to a caller,
    /// only on a CPU holding its own lock. The read takes each CPU's lock
    /// with `try_lock` and keeps it until the last CPU is read (the review of
    /// e0ba6976a: a lock let go after its CPU was read let that CPU allocate
    /// while a CPU not yet read freed, and the read came out one object
    /// short), so no round moves anywhere between the counts. A retire takes
    /// its rounds off the depot's count before the slabs get them back,
    /// outside both locks; one in progress (`retiring`, read after the
    /// rounds) would have the read count those rounds live, so it gives no
    /// state. So does a table with more than [`STAMP_CPUS`] registered CPUs;
    /// null slots take no lock and no guard.
    pub fn class_live(&self, class: usize) -> Option<ClassLive> {
        self.class_live_observed(class, |_| {})
    }

    /// `class_live`, calling `between(cpu)` after it reads CPU `cpu`'s
    /// rounds and before the next CPU's: where the host model puts other
    /// CPUs' allocations and frees.
    pub fn class_live_observed(&self, class: usize, mut between: impl FnMut(usize)) -> Option<ClassLive> {
        let depot = &self.depots[class];
        let count = self.slot_count();
        let _depot = depot.state.try_lock()?;
        self.classes[class].read_locked(|stats| {
            let mut held = depot.rounds.load(Ordering::SeqCst);
            // Each registered CPU's lock, kept until the read is over, in the
            // next free guard. A lock is a `try_lock`, so the read waits for
            // no CPU while it holds others.
            let mut holds: [Option<Guard<'_, [Loaded; CLASS_COUNT]>>; STAMP_CPUS] = [const { None }; STAMP_CPUS];
            let mut guards = holds.iter_mut();
            for cpu in 0..count {
                let Some(caches) = self.slot(cpu) else { continue };
                let hold = guards.next()?;
                let pairs = caches.lock.try_lock()?;
                // SAFETY: the magazines are the CPU's, under its lock.
                held += unsafe { rounds(pairs[class].loaded) + rounds(pairs[class].previous) };
                *hold = Some(pairs);
                between(cpu);
            }
            if depot.retiring.load(Ordering::SeqCst) != 0 {
                return None;
            }
            Some(ClassLive { slabs: stats.slabs, live: stats.objects.checked_sub(held)?, empty: stats.empty })
        })?
    }

    /// Return class `class`'s depot magazines to its slabs (7.2 step 3), if
    /// the depot's lock is free now. Slabs that empty go back to the page
    /// layer except the one each cache keeps.
    pub fn trim_depot(&self, class: usize) {
        if let Some(mut state) = self.depots[class].state.try_lock() {
            let surplus = state.take_all();
            drop(state);
            // SAFETY: the magazines were detached from the depot.
            unsafe { self.retire(class, surplus) };
        }
    }

    /// The slab shrinker (7.3, first): return depot magazines to the slabs
    /// and empty slabs to the page layer, the one kept per cache included,
    /// until `target` pages are back. It runs with interrupts masked, so its
    /// work is bounded (7.2): it retires at most `target` plus
    /// `SHRINK_BATCH` magazines, `TRIM_BATCH` per depot lock hold. A busy
    /// depot is skipped. Returns the pages given back, including the slabs
    /// that emptied while the rounds went back.
    pub fn shrink(&self, target: usize) -> usize {
        self.shrink_keeping(target, |_| 0)
    }

    /// The shrinker with no target, for a reading release: as `shrink`, but
    /// each magazine cache ends holding exactly its `reading_room` in empty
    /// slabs, given back past it and grown up to it. The release retires
    /// every magazine, and each CPU's first allocations and frees after it
    /// build magazines again before the reading is taken. In slabs of their
    /// own those would move the magazines' pages by which CPUs touched which
    /// classes in between, which the scheduling decides (breengel
    /// windows/churn on the R240 at 8090eef3c and on ARM64 QEMU at
    /// 349cdf88a, "kinds magazines +1"; tools/kmem-host-tests
    /// `magazines_each_owner_makes_for_every_class_after_a_reading_release_take_no_page`).
    /// The pages the reading counts then follow the CPUs and the classes'
    /// magazine sizes alone. Reclaim under memory pressure goes through
    /// `shrink`, which keeps no slab (claim-lint:ok:
    /// tools/kmem-host-tests/tests/slab_magazine.rs
    /// objects_are_conserved_and_never_handed_out_twice_seed_5eede106).
    /// Last, the descriptor cache packs its descriptors into as few slabs
    /// as hold them (`SlabCache::pack`, DEV-351) and gives the emptied
    /// ones back, so its pages follow the slabs that stay, not the order the
    /// suite made and gave back slabs in. Returns the pages given back, and
    /// whether each magazine cache held its room and no magazine at the
    /// growth (`SlabCache::hold_empty`): a magazine a CPU made after its
    /// drain took a room slab the growth then replaced, so the release that
    /// met one is incomplete (the review of #3763, Major 1; x86 lets the
    /// other CPUs run through the release, and ARM64's `Release` freeze
    /// holds every owner).
    pub fn shrink_for_reading(&self) -> (usize, bool) {
        let pages = self.shrink_keeping(usize::MAX, |index| self.reading_room(index));
        let mut room = true;
        for (index, cache) in self.magazines.iter().enumerate() {
            room &= cache.hold_empty(self.reading_room(index), &self.backing, &self.descriptors);
        }
        let pages = pages + self.descriptors.pack(&self.backing) + self.descriptors.release_empty(&self.backing, &self.descriptors);
        (pages, room)
    }

    /// The empty slabs magazine cache `index` holds after a reading release:
    /// room for `READING_MAGAZINES` magazines of each class whose magazines
    /// have that size (`ROUNDS[index]`), on each registered CPU.
    fn reading_room(&self, index: usize) -> usize {
        let cpus = (0..self.slot_count()).filter(|&cpu| self.slot(cpu).is_some()).count();
        let classes = self.depots.iter().filter(|depot| depot.size.load(Ordering::Relaxed) == index).count();
        (READING_MAGAZINES * cpus * classes).div_ceil(self.magazines[index].stats().per_slab)
    }

    fn shrink_keeping(&self, target: usize, keep: impl Fn(usize) -> usize) -> usize {
        let mut budget = target.saturating_add(SHRINK_BATCH);
        let mut pages = 0;
        for class in 0..CLASS_COUNT {
            while pages < target && budget > 0 {
                let Some(mut state) = self.depots[class].state.try_lock() else {
                    break;
                };
                // SAFETY: the magazines are detached under the depot's lock.
                let (surplus, count) = unsafe { state.detach(budget.min(TRIM_BATCH)) };
                drop(state);
                if count == 0 {
                    break;
                }
                budget -= count;
                // SAFETY: the magazines were detached from the depot.
                pages += unsafe { self.retire(class, surplus) };
            }
            pages += self.classes[class].release_empty(&self.backing, &self.descriptors);
            if pages >= target {
                break;
            }
        }
        for (index, cache) in self.magazines.iter().enumerate() {
            pages += cache.release_empty_past(keep(index), &self.backing, &self.descriptors);
        }
        pages + self.descriptors.release_empty(&self.backing, &self.descriptors)
    }

    /// Pages the shrinker could give back now, at most: the empty slabs, and
    /// the slabs the depots' rounds occupy.
    pub fn reclaimable(&self) -> usize {
        self.reclaimable_past(|_| 0)
    }

    /// The pages a later reading release (`shrink_for_reading`) would still
    /// move: `reclaimable` less the empty slabs each magazine cache holds as
    /// its room, the descriptor slabs a pack would empty (a descriptor whose
    /// cache lock was busy stays where it is), and the empty slabs a magazine
    /// cache is short of its room (a page or lock it could not have).
    pub fn reclaimable_for_reading(&self) -> usize {
        let short: usize = self
            .magazines
            .iter()
            .enumerate()
            .map(|(index, cache)| self.reading_room(index).saturating_sub(cache.stats().empty))
            .sum();
        self.reclaimable_past(|index| self.reading_room(index)) + self.descriptors.packable() + short
    }

    fn reclaimable_past(&self, keep: impl Fn(usize) -> usize) -> usize {
        let mut pages = self.descriptors.stats().empty;
        for (index, cache) in self.magazines.iter().enumerate() {
            pages += cache.stats().empty.saturating_sub(keep(index));
        }
        for (cache, depot) in self.classes.iter().zip(&self.depots) {
            let stats = cache.stats();
            pages += stats.empty + depot.rounds.load(Ordering::Relaxed).div_ceil(stats.per_slab);
        }
        pages
    }

    pub fn class_stats(&self, class: usize) -> ClassStats {
        let depot = &self.depots[class];
        let mut cpu_rounds = 0;
        for cpu in 0..self.slot_count() {
            if let Some(pairs) = self.slot(cpu).and_then(|caches| caches.lock.try_lock()) {
                // SAFETY: the magazines are the CPU's, under its lock.
                cpu_rounds += unsafe { rounds(pairs[class].loaded) + rounds(pairs[class].previous) };
            }
        }
        ClassStats {
            slabs: self.classes[class].stats(),
            depot_rounds: depot.rounds.load(Ordering::Relaxed),
            cpu_rounds,
            magazine_rounds: ROUNDS[depot.size.load(Ordering::Relaxed)],
        }
    }

    pub fn auxiliary_stats(&self) -> (CacheStats, [CacheStats; ROUNDS.len()]) {
        (self.descriptors.stats(), self.magazines.each_ref().map(SlabCache::stats))
    }

    /// Pages held by the descriptor and magazine caches.
    pub fn overhead_pages(&self) -> usize {
        self.descriptor_pages() + self.magazine_pages()
    }

    /// Pages held by the descriptor cache.
    pub fn descriptor_pages(&self) -> usize {
        self.descriptors.stats().slabs
    }

    /// Pages held by the magazine caches.
    pub fn magazine_pages(&self) -> usize {
        self.magazines.iter().map(|cache| cache.stats().slabs).sum()
    }

    /// Acquisitions of the locks CPUs share: each class's slab lock and
    /// depot lock, and the descriptor and magazine caches' locks.
    pub fn shared_acquisitions(&self) -> u64 {
        let classes: u64 = self.classes.iter().map(|cache| cache.lock_counts().0).sum();
        let depots: u64 = self.depots.iter().map(|depot| depot.state.acquisitions()).sum();
        let magazines: u64 = self.magazines.iter().map(|cache| cache.lock_counts().0).sum();
        classes + depots + magazines + self.descriptors.lock_counts().0
    }

    /// Acquisitions of those shared locks through `lock`, which waits for a
    /// held lock; a context that may not wait (6.6) makes 0.
    pub fn shared_waiting(&self) -> u64 {
        let classes: u64 = self.classes.iter().map(SlabCache::waiting_acquisitions).sum();
        let depots: u64 = self.depots.iter().map(|depot| depot.state.waiting_acquisitions()).sum();
        let magazines: u64 = self.magazines.iter().map(SlabCache::waiting_acquisitions).sum();
        classes + depots + magazines + self.descriptors.waiting_acquisitions()
    }
}

/// The owner-local magazine protocol of plan section 24.3, which ARM64's
/// kernel glue and the host tests drive. ARM64 hits run in restartable
/// windows with interrupts enabled (`arch_impl/aarch64/slab_window.rs`), so
/// a CPU's magazines are edited only by that CPU:
/// - Its slow paths (`owner_alloc`, `owner_free`, `owner_drain_local`) run
///   on it with interrupts masked, under its own lock as on x86-64, which no
///   other CPU takes. It keeps at most one populated magazine per class, the
///   loaded one; the second slot holds only an empty spare. A free that finds
///   the loaded magazine full publishes it to the depot and installs the
///   spare, a depot empty or a new magazine.
/// - A requester asks it to drain (`begin_remote_drain`): it ORs the classes
///   into the owner's mailbox, bumps the owner's request generation and sends
///   the drain interrupt. It asks each owner holding the classes, its own CPU
///   included, since a requester that runs with interrupts enabled can
///   migrate between draining its CPU and asking. The owner, in hard IRQ
///   context or in its own wait
///   loop when its interrupts are masked (`serve_mailbox`), moves one class's
///   magazines to that class's depot per step, under the depot lock taken
///   with `try_lock`, and acknowledges the generation it read with a release
///   store once each class it read is served. The requester waits for the
///   acknowledgements for at most `DRAIN_WAIT_NS`, holding no lock, and
///   retries its allocation once. An owner that does not answer keeps at
///   most one magazine per class: at most 127 rounds of each class.
/// - A diagnostic reading (`freeze_begin`) asks each owner to freeze: the
///   owner stops using its magazines (its windows miss and its slow paths
///   take the shared path) and acknowledges, so the controller can read or
///   release the magazines as one state. A `Release` freeze also has each
///   owner move its magazines to the depots first. The owner thaws at its
///   next slow path once the controller ends the turn.
#[cfg(any(target_arch = "aarch64", test))]
pub mod owner {
    use super::*;
    use core::sync::atomic::AtomicU64;

    /// How long a requester waits for owners to drain, in nanoseconds: a
    /// production constant (DEV-230(2)). The bytes an owner that does not
    /// answer keeps are bounded apart from it, by one magazine per class.
    pub const DRAIN_WAIT_NS: u64 = 200_000;

    /// The most CPUs one remote drain asks.
    const TICKET_CPUS: usize = 64;

    /// A freeze word: epoch above bit 2, `Release` in bit 1, active in bit 0.
    const FREEZE_ACTIVE: u64 = 1;
    const FREEZE_RELEASE: u64 = 2;

    /// One owner's mailbox and freeze state, in its `CpuCaches`.
    pub(super) struct OwnerState {
        /// Nonzero while the owner is frozen: the freeze word it obeyed. The
        /// windows read it at `frozen_offset` and miss when it is nonzero.
        frozen: AtomicU64,
        /// Classes with a magazine in either slot, set before a magazine is
        /// installed and cleared after both slots are emptied.
        attached: AtomicU64,
        /// The latest request generation, and the classes asked for.
        request: AtomicU64,
        classes: AtomicU64,
        /// The last generation acknowledged.
        ack: AtomicU64,
        /// The owner's own record of the classes it visited for `visited_gen`.
        visited_gen: AtomicU64,
        visited_mask: AtomicU64,
        /// The freeze word asked for, the last one acknowledged, and the last
        /// one the owner handled.
        freeze_req: AtomicU64,
        freeze_ack: AtomicU64,
        freeze_seen: AtomicU64,
        /// Classes whose last depot exchange on this owner was a spill.
        /// Only the owner reads or writes it, on its slow path.
        spilled: AtomicU64,
    }

    impl OwnerState {
        pub(super) const fn new() -> Self {
            Self {
                frozen: AtomicU64::new(0),
                attached: AtomicU64::new(0),
                request: AtomicU64::new(0),
                classes: AtomicU64::new(0),
                ack: AtomicU64::new(0),
                visited_gen: AtomicU64::new(0),
                visited_mask: AtomicU64::new(0),
                freeze_req: AtomicU64::new(0),
                freeze_ack: AtomicU64::new(0),
                freeze_seen: AtomicU64::new(0),
                spilled: AtomicU64::new(0),
            }
        }
    }

    /// The CPUs a requester asked, and the generation it waits for from each.
    pub struct RemoteWait {
        deadline: u64,
        tickets: [u64; TICKET_CPUS],
    }

    /// How a requester's wait ended.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WaitEnd {
        /// Each asked owner acknowledged.
        Complete,
        /// The deadline passed with an owner still to acknowledge.
        TimedOut,
    }

    /// Whether a CPU whose DAIF reads `daif` may not take its drain
    /// interrupt: DAIF.I (bit 7) or DAIF.F (bit 6) is set. Either one holds
    /// the kick off, since VMware delivers the GIC's interrupts as FIQs and
    /// QEMU and Parallels as IRQs (review of #3537).
    pub fn daif_holds_drain_off(daif: u64) -> bool {
        daif & ((1 << 7) | (1 << 6)) != 0
    }

    /// What a requester's wait needs from its CPU.
    pub trait RemoteEnv {
        /// Send CPU `cpu` the drain interrupt.
        fn kick(&mut self, cpu: usize);
        /// A monotonic clock in nanoseconds.
        fn now_ns(&mut self) -> u64;
        /// Whether this CPU may not take its own drain interrupt now: its
        /// IRQs or its FIQs are masked. VMware delivers the GIC's interrupts
        /// as FIQs, QEMU and Parallels as IRQs, so either bit can hold the
        /// kick off.
        fn masked(&self) -> bool;
        /// Run `f` with this CPU's IRQs and FIQs both masked, passing it the
        /// CPU it runs on, named inside the masked section. No hit, slow
        /// path or drain interrupt on this CPU runs while `f` edits the
        /// CPU's own magazines.
        fn quiet<R>(&mut self, f: impl FnOnce(Option<usize>) -> R) -> R;
        /// Between two polls of a wait.
        fn relax(&mut self);
    }

    /// A diagnostic freeze's kind (plan section 24.3(5)).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum FreezeKind {
        /// Read each owner's magazines as one state.
        Stamp,
        /// Move each owner's magazines to the depots and hold them there.
        Release,
    }

    /// A held freeze turn.
    pub struct FreezeTurn {
        deadline: u64,
        word: u64,
    }

    /// What one class's detach did.
    enum Detach {
        /// A magazine with rounds went to the depot.
        Moved,
        /// The slots held empty magazines or were empty.
        Empty,
        /// The depot's lock was busy; the magazines stay.
        Busy,
    }

    impl CpuCaches {
        /// The byte offset of the class pairs in a block, for the windows.
        pub fn pairs_offset(&self) -> u64 {
            self.lock.data_ptr() as u64 - self as *const Self as u64
        }

        /// The byte offset of the frozen word in a block, for the windows.
        pub fn frozen_offset(&self) -> u64 {
            &self.owner.frozen as *const AtomicU64 as u64 - self as *const Self as u64
        }
    }

    impl<B: Backing> Kmem<B> {
        /// The slot table's address, for the windows' root.
        pub fn slots_address(&self) -> u64 {
            self.slots.load(Ordering::Acquire) as u64
        }

        /// Check `object` against its slab; a mismatch panics (6.2).
        pub fn check(&self, object: NonNull<u8>, class: usize) {
            self.classes[class].check(object, &self.backing);
        }

        /// Whether the owner may use its magazines: true when it is not
        /// frozen, or its freeze has ended, which thaws it here.
        fn thawed(&self, caches: &CpuCaches) -> bool {
            let frozen = caches.owner.frozen.load(Ordering::Relaxed);
            if frozen == 0 {
                return true;
            }
            if self.freeze.load(Ordering::Acquire) == frozen {
                return false;
            }
            caches.owner.frozen.store(0, Ordering::Relaxed);
            true
        }

        /// One object of `class` on owner `cpu`'s slow path: a pop if the
        /// loaded magazine holds rounds, else an exchange at the depot or a
        /// fill from the slabs. A CPU with no slot, or frozen, takes the
        /// shared path.
        pub fn owner_alloc(&self, class: usize, cpu: Option<usize>, wait: bool) -> Result<NonNull<u8>, Short> {
            let Some(caches) = cpu.and_then(|cpu| self.slot(cpu)) else {
                return self.take_one(class, wait);
            };
            if !self.thawed(caches) {
                return self.take_one(class, wait);
            }
            let mut pairs = caches.lock.lock_if(wait).ok_or(Short::Busy)?;
            let pair = &mut pairs[class];
            // SAFETY: the pair's magazines are this CPU's, edited only by it,
            // with its interrupts masked.
            unsafe {
                if rounds(pair.loaded) > 0 {
                    return Ok(pop(pair.loaded));
                }
                self.owner_refill(class, caches, pair, wait)
            }
        }

        /// The loaded magazine is empty or absent and the spare is empty:
        /// trade for a filled magazine at the depot, or fill from the slabs.
        ///
        /// A refill whose class last spilled on this owner moves half of the
        /// depot's magazine into its emptied loaded magazine, which stays
        /// loaded, and returns the depot's magazine with the other half, in
        /// the same exchange (DEV-254(2)). The magazine that goes back came
        /// from the depot in this exchange, not from this owner's slots
        /// (`the_split_refill_keeps_the_loaded_magazine_in_place`). With one populated
        /// magazine, installing it whole leaves an owner that alternates
        /// allocations and frees across the boundary at the full edge, so its
        /// next frees spill it again: two depot exchanges a cycle, which main's
        /// two populated magazines absorb. Mid-magazine, the alternation runs
        /// in the loaded magazine. A refill with no spill before it installs
        /// the magazine whole, so a one-way flow still trades once a magazine.
        unsafe fn owner_refill(
            &self,
            class: usize,
            caches: &CpuCaches,
            pair: &mut Loaded,
            wait: bool,
        ) -> Result<NonNull<u8>, Short> {
            let bit = 1u64 << class;
            let depot = &self.depots[class];
            let mut state = depot.state.lock_if(wait).ok_or(Short::Busy)?;
            let spilled = caches.owner.spilled.fetch_and(!bit, Ordering::Relaxed) & bit != 0;
            let surplus = unsafe { state.update(self.backing.now_ms(), depot.state.contentions(), &depot.size, wait) };
            let filled = unsafe { state.pop_filled() };
            if !filled.is_null() {
                depot.rounds.fetch_sub(unsafe { rounds(filled) }, Ordering::Relaxed);
                let emptied = pair.loaded;
                caches.owner.attached.fetch_or(bit, Ordering::Release);
                if spilled && !emptied.is_null() && unsafe { rounds(emptied) } == 0 {
                    // SAFETY: `emptied` is this CPU's loaded magazine and holds
                    // no rounds (the caller found it empty); `filled` left the
                    // depot under its lock and no CPU's window has seen it.
                    // The loaded magazine stays in place and takes the kept
                    // half within its capacity; `filled` goes back with the
                    // rest, which `accept` counts into the depot under the
                    // same lock.
                    unsafe {
                        let keep = (rounds(filled) - rounds(filled) / 2).min((*emptied).capacity as usize);
                        for _ in 0..keep {
                            push(emptied, pop(filled));
                        }
                        depot.accept(&mut state, filled);
                    }
                } else {
                    if !pair.loaded.is_null() {
                        if pair.previous.is_null() {
                            pair.previous = pair.loaded;
                        } else {
                            unsafe { state.empty.link(pair.loaded) };
                        }
                    }
                    pair.loaded = filled;
                }
            }
            let size = depot.size.load(Ordering::Relaxed);
            drop(state);
            unsafe { self.retire(class, surplus) };
            if !filled.is_null() {
                return Ok(unsafe { pop(pair.loaded) });
            }
            if pair.loaded.is_null() {
                core::mem::swap(&mut pair.loaded, &mut pair.previous);
            }
            if pair.loaded.is_null() {
                // No magazine for the class yet: the request's object first,
                // then a magazine filled as far as the slabs go.
                let object = self.take_one(class, wait)?;
                if let Some(magazine) = self.new_magazine(size, wait) {
                    caches.owner.attached.fetch_or(bit, Ordering::Release);
                    pair.loaded = magazine;
                    // SAFETY: the new magazine is this CPU's and holds no rounds.
                    let _ = unsafe { self.fill(class, magazine, wait) };
                }
                return Ok(object);
            }
            let magazine = pair.loaded;
            // SAFETY: the magazine is this CPU's and holds no rounds.
            unsafe {
                self.fill(class, magazine, wait)?;
                Ok(pop(magazine))
            }
        }

        /// Free a checked object of `class` on owner `cpu`'s slow path: a
        /// push if the loaded magazine has room, else publish the full one to
        /// the depot and install the spare, a depot empty or a new magazine.
        /// A CPU with no slot, or frozen, takes the shared path.
        pub fn owner_free(&self, object: NonNull<u8>, class: usize, cpu: Option<usize>) {
            let shared = |object: NonNull<u8>| {
                self.classes[class].put(&[object.as_ptr()], &self.backing, &self.descriptors);
            };
            let Some(caches) = cpu.and_then(|cpu| self.slot(cpu)) else {
                return shared(object);
            };
            if !self.thawed(caches) {
                return shared(object);
            }
            let bit = 1u64 << class;
            let mut pairs = caches.lock.lock();
            let pair = &mut pairs[class];
            // SAFETY: as in `owner_alloc`.
            unsafe {
                if has_room(pair.loaded) {
                    return push(pair.loaded, object);
                }
                let depot = &self.depots[class];
                let mut state = depot.state.lock();
                let surplus = state.update(self.backing.now_ms(), depot.state.contentions(), &depot.size, true);
                if !pair.loaded.is_null() {
                    depot.accept(&mut state, pair.loaded);
                    pair.loaded = ptr::null_mut();
                    // The next refill keeps half (`owner_refill`).
                    caches.owner.spilled.fetch_or(bit, Ordering::Relaxed);
                }
                let mut empty = if pair.previous.is_null() {
                    state.pop_empty()
                } else {
                    core::mem::replace(&mut pair.previous, ptr::null_mut())
                };
                let size = depot.size.load(Ordering::Relaxed);
                drop(state);
                self.retire(class, surplus);
                if empty.is_null() {
                    match self.new_magazine(size, true) {
                        Some(magazine) => empty = magazine,
                        None => {
                            caches.owner.attached.fetch_and(!bit, Ordering::Release);
                            return shared(object);
                        }
                    }
                }
                caches.owner.attached.fetch_or(bit, Ordering::Release);
                pair.loaded = empty;
                push(empty, object);
            }
        }

        /// Move one class's magazines of owner `caches` to the depot.
        fn detach(&self, caches: &CpuCaches, class: usize, wait: bool) -> Detach {
            let bit = 1u64 << class;
            let Some(mut pairs) = caches.lock.lock_if(wait) else {
                return Detach::Busy;
            };
            let pair = &mut pairs[class];
            if pair.loaded.is_null() && pair.previous.is_null() {
                caches.owner.attached.fetch_and(!bit, Ordering::Release);
                return Detach::Empty;
            }
            let depot = &self.depots[class];
            let Some(mut state) = depot.state.lock_if(wait) else {
                return Detach::Busy;
            };
            // SAFETY: the magazines leave this CPU for the depot, under its
            // lock.
            let held = unsafe { rounds(pair.loaded) + rounds(pair.previous) };
            for magazine in [&mut pair.loaded, &mut pair.previous] {
                if !magazine.is_null() {
                    unsafe { depot.accept(&mut state, *magazine) };
                    *magazine = ptr::null_mut();
                }
            }
            drop(state);
            caches.owner.attached.fetch_and(!bit, Ordering::Release);
            if held == 0 {
                Detach::Empty
            } else {
                Detach::Moved
            }
        }

        /// Owner `cpu`'s magazines into the depots (7.2 step 1). Returns
        /// false when a busy lock left a magazine with the owner.
        pub fn owner_drain_local(&self, cpu: usize, wait: bool) -> bool {
            let Some(caches) = self.slot(cpu) else {
                return true;
            };
            let mut moved = true;
            let mut attached = caches.owner.attached.load(Ordering::Relaxed);
            while attached != 0 {
                let class = attached.trailing_zeros() as usize;
                attached &= attached - 1;
                if matches!(self.detach(caches, class, wait), Detach::Busy) {
                    moved = false;
                }
            }
            moved
        }

        /// 7.2 step 2 where owners drain only themselves: ask each owner
        /// holding `class` (each class when absent) to drain it, and wait for
        /// the acknowledgements, holding no lock, for at most
        /// `DRAIN_WAIT_NS`. The caller retries its allocation once after it.
        pub fn drain_others(&self, class: Option<usize>, env: &mut impl RemoteEnv) -> WaitEnd {
            let classes = class.map_or(u32::MAX >> (32 - CLASS_COUNT), |class| 1 << class);
            let wait = self.begin_remote_drain(classes, env);
            loop {
                if let Some(end) = self.step_remote_drain(&wait, env) {
                    return end;
                }
                env.relax();
            }
        }

        /// The drain interrupt on owner `cpu`, in hard IRQ context after
        /// the rewind: one service step (one class's magazines to its depot,
        /// or a freeze), and the interrupt again if more is due.
        pub fn drain_interrupt(&self, cpu: usize, env: &mut impl RemoteEnv) {
            if self.serve_mailbox(cpu) {
                env.kick(cpu);
            }
        }

        /// Ask each registered CPU with a magazine of a class in `classes`
        /// to drain those classes, and send it the drain interrupt. The
        /// requester's own CPU is asked too: no CPU is left out by an
        /// identity the requester read before it migrated (review of #3537).
        /// Its own request is served by its drain interrupt, or by its wait
        /// polls while it may not take that interrupt.
        pub fn begin_remote_drain(&self, classes: u32, env: &mut impl RemoteEnv) -> RemoteWait {
            let mut wait = RemoteWait { deadline: env.now_ns().saturating_add(DRAIN_WAIT_NS), tickets: [0; TICKET_CPUS] };
            for cpu in 0..self.slot_count().min(TICKET_CPUS) {
                let Some(caches) = self.slot(cpu) else { continue };
                let owner = &caches.owner;
                let wanted = owner.attached.load(Ordering::Acquire) & u64::from(classes);
                if wanted == 0 {
                    continue;
                }
                owner.classes.fetch_or(wanted, Ordering::AcqRel);
                wait.tickets[cpu] = owner.request.fetch_add(1, Ordering::AcqRel) + 1;
                env.kick(cpu);
            }
            wait
        }

        /// One poll of a requester's wait: the way it ended, or no result yet
        /// while it waits. A requester that may not take its own drain
        /// interrupt first serves one step of its own mailbox, with IRQs and
        /// FIQs masked (`serve_own_step`), so two masked requesters drain
        /// each other.
        pub fn step_remote_drain(&self, wait: &RemoteWait, env: &mut impl RemoteEnv) -> Option<WaitEnd> {
            self.serve_own_step(env);
            let complete = wait.tickets.iter().enumerate().all(|(cpu, &ticket)| {
                ticket == 0
                    || self.slot(cpu).is_none_or(|caches| caches.owner.ack.load(Ordering::Acquire) >= ticket)
            });
            if complete {
                return Some(WaitEnd::Complete);
            }
            (env.now_ns() >= wait.deadline).then_some(WaitEnd::TimedOut)
        }

        /// A wait poll's own service: when this CPU may not take its drain
        /// interrupt, one step of its mailbox with IRQs and FIQs masked. One
        /// step, so the poll reads the clock next: requests that keep
        /// arriving cannot hold the waiter past its deadline, and what is
        /// left is served by the next poll or the interrupt.
        fn serve_own_step(&self, env: &mut impl RemoteEnv) {
            if env.masked() {
                env.quiet(|cpu| {
                    if let Some(cpu) = cpu {
                        self.serve_mailbox(cpu);
                    }
                });
            }
        }

        /// Serve CPU `cpu`'s mailbox once, as its drain interrupt does, on
        /// that CPU with its interrupts masked. Returns whether another step
        /// is due.
        pub fn serve_mailbox(&self, cpu: usize) -> bool {
            self.serve_mailbox_observed(cpu, || {})
        }

        /// `serve_mailbox`, calling `between` after the owner reads the
        /// requests it will serve and before it serves them.
        pub fn serve_mailbox_observed(&self, cpu: usize, between: impl FnOnce()) -> bool {
            let Some(caches) = self.slot(cpu) else { return false };
            if let Some(more) = self.serve_freeze(caches) {
                return more;
            }
            let owner = &caches.owner;
            let generation = owner.request.load(Ordering::Acquire);
            if generation == owner.ack.load(Ordering::Relaxed) {
                return false;
            }
            // A frozen owner leaves its magazines to the freeze; the request
            // stays pending.
            if owner.frozen.load(Ordering::Relaxed) != 0 {
                return false;
            }
            let asked = owner.classes.load(Ordering::Acquire);
            between();
            if owner.visited_gen.load(Ordering::Relaxed) != generation {
                owner.visited_gen.store(generation, Ordering::Relaxed);
                owner.visited_mask.store(0, Ordering::Relaxed);
            }
            let mut visited = owner.visited_mask.load(Ordering::Relaxed);
            let unvisited = asked & !visited;
            if unvisited != 0 {
                let class = unvisited.trailing_zeros() as usize;
                visited |= 1 << class;
                owner.visited_mask.store(visited, Ordering::Relaxed);
                if !matches!(self.detach(caches, class, false), Detach::Busy) {
                    owner.classes.fetch_and(!(1u64 << class), Ordering::AcqRel);
                }
                if asked & !visited != 0 {
                    return true;
                }
            }
            if owner.classes.load(Ordering::Acquire) & asked == 0 {
                owner.ack.store(generation, Ordering::Release);
            }
            owner.request.load(Ordering::Acquire) != generation
        }

        /// The freeze part of a service step: no answer when the freeze
        /// request is not new, else whether another step is due.
        fn serve_freeze(&self, caches: &CpuCaches) -> Option<bool> {
            let owner = &caches.owner;
            let word = owner.freeze_req.load(Ordering::Acquire);
            if word == 0 || word == owner.freeze_seen.load(Ordering::Relaxed) {
                return None;
            }
            if self.freeze.load(Ordering::Acquire) != word {
                // Cancelled before this owner saw it: neither freeze nor
                // acknowledge.
                owner.freeze_seen.store(word, Ordering::Relaxed);
                return None;
            }
            if owner.frozen.load(Ordering::Relaxed) != word {
                owner.frozen.store(word, Ordering::Relaxed);
                core::sync::atomic::fence(Ordering::SeqCst);
                if self.freeze.load(Ordering::Acquire) != word {
                    owner.frozen.store(0, Ordering::Relaxed);
                    owner.freeze_seen.store(word, Ordering::Relaxed);
                    return None;
                }
            }
            if word & FREEZE_RELEASE != 0 {
                let attached = owner.attached.load(Ordering::Relaxed);
                if attached != 0 {
                    let class = attached.trailing_zeros() as usize;
                    return Some(!matches!(self.detach(caches, class, false), Detach::Busy));
                }
            }
            owner.freeze_ack.store(word, Ordering::Release);
            owner.freeze_seen.store(word, Ordering::Relaxed);
            Some(false)
        }

        /// Host tests: the address of owner `cpu`'s loaded magazine of
        /// `class` (0 when absent), to tell magazines apart.
        #[cfg(test)]
        pub fn loaded_magazine(&self, cpu: usize, class: usize) -> usize {
            self.slot(cpu).map_or(0, |caches| caches.lock.lock()[class].loaded as usize)
        }

        /// Rounds in owner `cpu`'s loaded and previous magazines of `class`,
        /// for a test whose owner is quiescent.
        pub fn cpu_rounds(&self, cpu: usize, class: usize) -> (usize, usize) {
            let Some(caches) = self.slot(cpu) else { return (0, 0) };
            let pairs = caches.lock.lock();
            // SAFETY: the magazines are the CPU's, under its lock.
            unsafe { (rounds(pairs[class].loaded), rounds(pairs[class].previous)) }
        }

        /// Owner `cpu`'s loaded magazine of `class`: its rounds, bottom first,
        /// copied into `out` as far as it reaches, and the counts of the
        /// loaded and previous magazines. For a test fixture whose owner is
        /// quiescent while it is read.
        pub fn peek_owner(&self, cpu: usize, class: usize, out: &mut [usize]) -> (usize, usize) {
            let Some(caches) = self.slot(cpu) else { return (0, 0) };
            let pairs = caches.lock.lock();
            let pair = pairs[class];
            // SAFETY: the magazines are the CPU's, under its lock.
            unsafe {
                let held = rounds(pair.loaded);
                for (index, slot) in out.iter_mut().enumerate().take(held) {
                    *slot = round(pair.loaded, index).read() as usize;
                }
                (held, rounds(pair.previous))
            }
        }

        /// Host tests: magazines of `class` made from now on hold
        /// `ROUNDS[index]` rounds, as the depot's growth (6.3) leaves them
        /// after contended intervals.
        #[cfg(test)]
        pub fn set_magazine_size(&self, class: usize, index: usize) {
            self.depots[class].size.store(index.min(ROUNDS.len() - 1), Ordering::Relaxed);
        }

        /// The latest request generation published to owner `cpu`.
        pub fn requested(&self, cpu: usize) -> u64 {
            self.slot(cpu).map_or(0, |caches| caches.owner.request.load(Ordering::Acquire))
        }

        /// The last request generation owner `cpu` acknowledged.
        pub fn acknowledged(&self, cpu: usize) -> u64 {
            self.slot(cpu).map_or(0, |caches| caches.owner.ack.load(Ordering::Acquire))
        }

        /// Rounds in class `class`'s depot.
        pub fn depot_rounds(&self, class: usize) -> usize {
            self.depots[class].rounds.load(Ordering::SeqCst)
        }

        /// `class_stats` with the rounds of owner `cpu` only, on that CPU
        /// with its interrupts masked: another owner's magazines are its own.
        pub fn class_stats_owner(&self, class: usize, cpu: Option<usize>) -> ClassStats {
            let depot = &self.depots[class];
            let cpu_rounds = cpu.map_or(0, |cpu| {
                let (loaded, previous) = self.cpu_rounds(cpu, class);
                loaded + previous
            });
            ClassStats {
                slabs: self.classes[class].stats(),
                depot_rounds: depot.rounds.load(Ordering::Relaxed),
                cpu_rounds,
                magazine_rounds: ROUNDS[depot.size.load(Ordering::Relaxed)],
            }
        }

        /// Take the freeze turn and ask each registered owner to freeze.
        /// Another turn in progress gives no turn.
        pub fn freeze_begin(&self, kind: FreezeKind, env: &mut impl RemoteEnv) -> Option<FreezeTurn> {
            let current = self.freeze.load(Ordering::Acquire);
            if current & FREEZE_ACTIVE != 0 {
                return None;
            }
            let release = if kind == FreezeKind::Release { FREEZE_RELEASE } else { 0 };
            let word = (((current >> 2) + 1) << 2) | release | FREEZE_ACTIVE;
            self.freeze.compare_exchange(current, word, Ordering::AcqRel, Ordering::Relaxed).ok()?;
            let deadline = env.now_ns().saturating_add(DRAIN_WAIT_NS);
            for cpu in 0..self.slot_count() {
                if let Some(caches) = self.slot(cpu) {
                    caches.owner.freeze_req.store(word, Ordering::Release);
                    env.kick(cpu);
                }
            }
            Some(FreezeTurn { deadline, word })
        }

        /// One poll of the freeze's acknowledgements: the way the wait ended,
        /// or no result yet. A controller that may not take its own drain
        /// interrupt first serves one step of its own mailbox, as
        /// `step_remote_drain` does.
        pub fn freeze_step(&self, turn: &FreezeTurn, env: &mut impl RemoteEnv) -> Option<WaitEnd> {
            self.serve_own_step(env);
            let complete = (0..self.slot_count()).all(|cpu| {
                self.slot(cpu).is_none_or(|caches| caches.owner.freeze_ack.load(Ordering::Acquire) == turn.word)
            });
            if complete {
                return Some(WaitEnd::Complete);
            }
            (env.now_ns() >= turn.deadline).then_some(WaitEnd::TimedOut)
        }

        /// Class `class`'s live objects, read while the freeze holds: each
        /// owner has acknowledged and leaves its magazines and its lock
        /// alone until the turn ends.
        pub fn frozen_class_live(&self, turn: &FreezeTurn, class: usize) -> Option<ClassLive> {
            let _ = turn;
            self.class_live(class)
        }

        /// End the turn; owners thaw at their next slow path.
        pub fn freeze_end(&self, turn: FreezeTurn) {
            self.freeze.store(turn.word & !FREEZE_ACTIVE, Ordering::Release);
        }
    }
}

#[cfg(any(target_arch = "aarch64", test))]
use owner::OwnerState;
