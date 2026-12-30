//! Thread-local free lists backed by size-class arenas. A slot is reserved
//! in its arena until it comes back to the central heap, whether it is in
//! use or in a thread's cache. Threads can therefore cache blocks they did
//! not allocate, without consulting or modifying the allocating thread.
use core::cell::UnsafeCell;
use core::ptr::{self, null_mut};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, Ordering::*};
use libbreenix::{raw, syscall::nr};

pub(super) const ALIGNMENT: usize = 16;
pub(super) const HEADER: usize = 2 * size_of::<usize>();
const CLASSES: usize = 12; // 16, 32, ... 32768 bytes
const MAX_ARENA_BYTES: usize = 256 * 1024;
const PAGE_SIZE: usize = 4096;
const ARENA_TAG: usize = 1;
const CLASS_MASK: usize = 0xf;
const FRESH: usize = 1 << 5;
const FUTEX_PRIVATE: u64 = 128;
// Owner-word polls before a contender registers to sleep.
const SPINS: u32 = 128;
const IDLE: u8 = 0;
const BUSY: u8 = 1;
const CLOSED: u8 = 2;

#[repr(C, align(16))]
struct Arena {
    all: Links,
    partial: Links,
    // Allocated or cached slots, including continuation slots of grown blocks.
    live: AtomicU64,
    // Pages that may still need discarding, and slots ever exposed to callers.
    touched: u64,
    used: u64,
    // A free reentering the owner defers its edit until the next acquisition.
    deferred: AtomicU64,
    class: usize,
}

#[derive(Default)]
struct Links {
    next: AtomicPtr<Arena>,
    prev: *mut Arena,
}

static OWNER: AtomicU32 = AtomicU32::new(0);
// Low word: contenders registered to sleep on OWNER. High word: fork epoch.
static SLEEPERS: AtomicU64 = AtomicU64::new(0);
const SLEEPER_EPOCH: u64 = 1 << 32;

fn sleeper_epoch(word: u64) -> u64 {
    word & !(SLEEPER_EPOCH - 1)
}
static PROCESS: AtomicU32 = AtomicU32::new(0);
static DEFERRED: AtomicBool = AtomicBool::new(false);
// Set while libc fork holds the lock across the fork syscall. A fork child
// inherits it and so tells fork's own hold from an interrupted allocator call.
static FORK_HELD: AtomicBool = AtomicBool::new(false);
// x86-64 only: the caches holding reservations, for fork recovery.
#[cfg(not(target_arch = "aarch64"))]
static CACHES: AtomicPtr<ThreadCache> = AtomicPtr::new(null_mut());
#[cfg(not(target_arch = "aarch64"))]
static FORK_CACHES_PENDING: AtomicBool = AtomicBool::new(false);
#[cfg(not(target_arch = "aarch64"))]
static FORK_SURVIVOR: AtomicPtr<ThreadCache> = AtomicPtr::new(null_mut());
static ALL: [AtomicPtr<Arena>; CLASSES] = [const { AtomicPtr::new(null_mut()) }; CLASSES];
static PARTIAL: [AtomicPtr<Arena>; CLASSES] = [const { AtomicPtr::new(null_mut()) }; CLASSES];
static EMPTY: [AtomicPtr<Arena>; CLASSES] = [const { AtomicPtr::new(null_mut()) }; CLASSES];

/// Why a malloc (`take`) or free (`put`) left its thread's cache for the
/// central heap, in the order of `CENTRAL`'s columns. libc reports the counts
/// at exit when BREENIX_MALLOC_STATS names a file (docs/abi/libc-abi.md).
pub const CENTRAL_REASONS: [&str; 6] = ["no-cache", "unbound", "id-mismatch", "busy", "bin", "oversize"];
// The caller has no cache: libc is not started, or the thread has no thread
// pointer.
const NO_CACHE: usize = 0;
// The cache the thread pointer reaches has no owner (AArch64).
#[cfg(target_arch = "aarch64")]
const UNBOUND_CACHE: usize = 1;
// The cache is bound to another thread ID than TPIDRRO_EL0's (AArch64).
#[cfg(target_arch = "aarch64")]
const ID_MISMATCH: usize = 2;
// The cache is held by an edit this call interrupted (or, on x86-64, that
// another thread sharing it is making).
const BUSY_CACHE: usize = 3;
// The thread's own cache had no block of the class (take) or a full bin (put):
// the batched refill and drain of a cache in use.
const BIN: usize = 4;
// A free of a block larger than its class keeps in a bin.
const OVERSIZE: usize = 5;
const TAKE: usize = 0;
const PUT: usize = 1;
static CENTRAL: [[AtomicU64; CENTRAL_REASONS.len()]; 2] =
    [const { [const { AtomicU64::new(0) }; CENTRAL_REASONS.len()] }; 2];
// Set at startup when BREENIX_MALLOC_STATS is in the environment; until then
// a central call costs one load and branch for the counter.
static COUNTING: AtomicBool = AtomicBool::new(false);

/// Start counting central heap entries for this process.
pub fn count_central_entries() {
    COUNTING.store(true, Relaxed);
}

/// The central heap entries counted so far: `[take, put]`, each by reason in
/// `CENTRAL_REASONS` order.
pub fn central_entries() -> [[u64; CENTRAL_REASONS.len()]; 2] {
    CENTRAL.each_ref().map(|row| row.each_ref().map(|count| count.load(Relaxed)))
}

// Called from refill and drain_or_put only, so a call its cache serves is
// not counted.
#[inline]
fn count_central(operation: usize, reason: impl FnOnce() -> usize) {
    if COUNTING.load(Relaxed) {
        CENTRAL[operation][reason()].fetch_add(1, Relaxed);
    }
}

/// Why `cache` turned this caller away, or `BIN` if it was the caller's own,
/// idle cache.
#[cfg(target_arch = "aarch64")]
fn central_reason(cache: Option<&ThreadCache>) -> usize {
    let Some(cache) = cache else {
        return NO_CACHE;
    };
    let owner = cache.owner.load(Relaxed);
    if owner == UNBOUND {
        UNBOUND_CACHE
    } else if owner != thread_id_register() {
        ID_MISMATCH
    } else if cache.state.load(Relaxed) != IDLE {
        BUSY_CACHE
    } else {
        BIN
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn central_reason(cache: Option<&ThreadCache>) -> usize {
    match cache {
        None => NO_CACHE,
        Some(cache) if cache.state.load(Relaxed) != IDLE => BUSY_CACHE,
        Some(_) => BIN,
    }
}

#[derive(Clone, Copy)]
struct Entry {
    block: *mut u8,
    tag: usize,
}

impl Entry {
    const EMPTY: Self = Self {
        block: null_mut(),
        tag: 0,
    };

    #[inline]
    unsafe fn allocation(self, clear: usize) -> (*mut u8, usize) {
        if clear != 0 && self.tag & FRESH == 0 {
            crate::string::memset(self.block, 0, clear);
        }
        (self.block, self.tag & !FRESH)
    }
}

/// Entries one central acquisition moves into a thread's bin (refill) or out
/// of it (drain), by class; a bin holds up to twice its batch. Nearly every
/// central entry is a bin refill or drain (BREENIX_MALLOC_STATS, bmake:
/// 1,410,524 and 912,600 of 2.4 million), so the number of central
/// acquisitions falls with the batch. Small classes take the largest batches;
/// from 2048 bytes up, a full bin keeps at most 64 KiB, and every bin together
/// fits the descriptor page the fork snapshot reads.
const BATCHES: [usize; CLASSES] = [16, 16, 16, 16, 16, 16, 12, 8, 4, 2, 1, 1];
const OFFSETS: [usize; CLASSES + 1] = {
    let mut offsets = [0; CLASSES + 1];
    let mut class = 0;
    while class < CLASSES {
        offsets[class + 1] = offsets[class] + 2 * BATCHES[class];
        class += 1;
    }
    offsets
};
const CACHE_ENTRIES: usize = OFFSETS[CLASSES];

/// Bounded LIFO free lists, one per class, stored end to end. The active
/// entries live together in the thread descriptor, so a fork can inspect a
/// list without looking inside free blocks.
struct Bins {
    entries: [Entry; CACHE_ENTRIES],
    lens: [u8; CLASSES],
}

impl Bins {
    const fn new() -> Self {
        Self {
            entries: [Entry::EMPTY; CACHE_ENTRIES],
            lens: [0; CLASSES],
        }
    }

    #[inline]
    fn pop(&mut self, class: usize) -> Option<Entry> {
        let len = self.lens[class].checked_sub(1)?;
        self.lens[class] = len;
        Some(self.entries[OFFSETS[class] + usize::from(len)])
    }

    #[inline]
    fn push(&mut self, class: usize, entry: Entry) -> bool {
        let len = usize::from(self.lens[class]);
        if len == 2 * BATCHES[class] {
            return false;
        }
        self.entries[OFFSETS[class] + len] = entry;
        self.lens[class] += 1;
        true
    }

    fn bin(&mut self, class: usize) -> Bin<'_> {
        Bin {
            entries: &mut self.entries[OFFSETS[class]..OFFSETS[class + 1]],
            len: &mut self.lens[class],
            #[cfg(test)]
            after_shorten: None,
        }
    }
}

/// One class's free list, for the central heap's edits.
struct Bin<'a> {
    entries: &'a mut [Entry],
    len: &'a mut u8,
    #[cfg(test)]
    after_shorten: Option<fn(&[Entry])>,
}

impl Bin<'_> {
    fn len(&self) -> usize {
        usize::from(*self.len)
    }

    fn room(&self) -> usize {
        self.entries.len() - self.len()
    }

    fn pop_entry(&mut self) -> Option<Entry> {
        let index = self.len().checked_sub(1)?;
        *self.len = index as u8;
        Some(self.entries[index])
    }

    fn push_entry(&mut self, entry: Entry) {
        self.entries[self.len()] = entry;
        *self.len += 1;
    }

    /// Take out the entries whose slots `mask` names in `arena`, passing each
    /// to `removed`.
    unsafe fn remove_slots(
        &mut self,
        arena: *mut Arena,
        class: usize,
        mask: u64,
        mut removed: impl FnMut(Entry),
    ) {
        let mut index = 0;
        while index < self.len() {
            let entry = self.entries[index];
            if self::arena(entry.tag) == arena
                && mask & (1 << slot_index(arena, entry.block, class)) != 0
            {
                let last = self.len() - 1;
                *self.len = last as u8;
                // A reaper taking over an abandoned edit must see each slot
                // at most once, even if the move is interrupted.
                core::sync::atomic::compiler_fence(SeqCst);
                #[cfg(test)]
                if let Some(check) = self.after_shorten {
                    check(&self.entries[..self.len()]);
                }
                self.entries[index] = self.entries[last];
                removed(entry);
            } else {
                index += 1;
            }
        }
    }

    /// The mask of the slots `mask` names in `arena` that this bin holds.
    unsafe fn holds(&self, arena: *mut Arena, class: usize, mask: u64) -> u64 {
        self.entries[..self.len()]
            .iter()
            .filter(|entry| self::arena(entry.tag) == arena)
            .map(|entry| 1 << slot_index(arena, entry.block, class))
            .fold(0, |held, bit: u64| held | bit)
            & mask
    }
}

/// A thread's cache.
///
/// On AArch64 only its owner edits its bins: the thread whose ID the kernel
/// installs in TPIDRRO_EL0 (docs/abi/kernel-user-abi.md), a register EL0
/// reads and cannot write. A raw clone made without CLONE_SETTLS keeps its
/// creator's thread pointer and so finds this cache, but runs under its own
/// ID and takes the central heap; a signal handler is the owner interrupting
/// itself. So entering and leaving are a plain flag and compiler fences, with
/// no atomic read-modify-write and no release store.
///
/// x86-64 has no thread register user code reads and cannot write, so any thread
/// that finds the cache may enter it, and an acquire compare-exchange guards
/// it, with a release store to leave. Fork recovery reads idle caches through
/// the CACHES list.
pub(crate) struct ThreadCache {
    // IDLE or BUSY. CLOSED is written once the owner has finished with the
    // cache: by the owner at its exit, or by the reaper after the kernel
    // reports the thread ended.
    state: AtomicU8,
    // The owner's thread ID, or UNBOUND; written by the owner.
    #[cfg(target_arch = "aarch64")]
    owner: AtomicU64,
    // Per-thread waiter count and fork epoch, packed like SLEEPERS. A raw
    // clone that borrowed this descriptor does not update this count.
    sleepers: AtomicU64,
    #[cfg(not(target_arch = "aarch64"))]
    waiter_owner: AtomicU32,
    // Set under the central lock before the cache first holds a reservation;
    // while it is clear, the cache holds no reservation to return at close.
    linked: AtomicBool,
    #[cfg(not(target_arch = "aarch64"))]
    next: AtomicPtr<Self>,
    bins: UnsafeCell<Bins>,
}

// Above the thread IDs the kernel hands out, so enter() turns a cache bound to
// it away.
#[cfg(target_arch = "aarch64")]
const UNBOUND: u64 = u64::MAX;

impl ThreadCache {
    /// A cache no thread owns until one binds it (on AArch64).
    pub(crate) fn new() -> Self {
        Self {
            state: AtomicU8::new(IDLE),
            #[cfg(target_arch = "aarch64")]
            owner: AtomicU64::new(UNBOUND),
            sleepers: AtomicU64::new(sleeper_epoch(SLEEPERS.load(Relaxed))),
            #[cfg(not(target_arch = "aarch64"))]
            waiter_owner: AtomicU32::new(0),
            linked: AtomicBool::new(false),
            #[cfg(not(target_arch = "aarch64"))]
            next: AtomicPtr::new(null_mut()),
            bins: UnsafeCell::new(Bins::new()),
        }
    }

    /// Make the calling thread the cache's owner: at startup, at a pthread's
    /// entry and in a fork child. Until then, and for other threads,
    /// the cache is bypassed for the central heap. A thread ID of 0 is a
    /// kernel that does not install one, under which no cache is entered.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn bind_to_caller(&self) {
        let id = thread_id_register();
        self.owner.store(if id == 0 { UNBOUND } else { id }, Relaxed);
    }

    /// Any thread that finds the cache may enter it on x86-64, but only
    /// its owner has a private registration count.
    #[cfg(not(target_arch = "aarch64"))]
    #[inline]
    pub(crate) fn bind_to_caller(&self) {
        self.waiter_owner.store(crate::fork_child_thread_id(), Relaxed);
    }

    fn owns_waiters(&self, id: u64) -> bool {
        #[cfg(target_arch = "aarch64")]
        let owner = self.owner.load(Relaxed);
        #[cfg(not(target_arch = "aarch64"))]
        let owner = u64::from(self.waiter_owner.load(Relaxed));
        id != 0 && owner == id
    }

    // A signal can interrupt even a local edit, and a raw clone can reach a
    // cache it does not own. Neither waits for this cache.
    #[cfg(target_arch = "aarch64")]
    #[inline]
    fn enter(&self) -> Option<CacheHold<'_>> {
        if self.owner.load(Relaxed) != thread_id_register() {
            return None;
        }
        // Only the owner gets here. A handler that interrupts it between this
        // load and the store below runs to completion and leaves IDLE behind;
        // one that interrupts it later sees BUSY.
        if self.state.load(Relaxed) != IDLE {
            return None;
        }
        self.state.store(BUSY, Relaxed);
        // A signal fence: the bins are not touched before BUSY is stored.
        core::sync::atomic::compiler_fence(SeqCst);
        Some(CacheHold(self))
    }

    // A raw clone can inherit its creator's descriptor, and a signal can
    // interrupt even a local edit. Neither caller waits for this cache.
    #[cfg(not(target_arch = "aarch64"))]
    #[inline]
    fn enter(&self) -> Option<CacheHold<'_>> {
        self.state
            .compare_exchange(IDLE, BUSY, Acquire, Relaxed)
            .ok()?;
        Some(CacheHold(self))
    }

    #[inline]
    unsafe fn pop(&self, class: usize) -> Option<Entry> {
        let _local = self.enter()?;
        (*self.bins.get()).pop(class)
    }

    #[inline]
    unsafe fn push(&self, class: usize, entry: Entry) -> bool {
        let Some(_local) = self.enter() else {
            return false;
        };
        self.linked.load(Relaxed) && (*self.bins.get()).push(class, entry)
    }
}

struct CacheHold<'a>(&'a ThreadCache);

impl Drop for CacheHold<'_> {
    #[cfg(target_arch = "aarch64")]
    #[inline]
    fn drop(&mut self) {
        // A signal fence: the edit is complete before IDLE is stored.
        core::sync::atomic::compiler_fence(SeqCst);
        self.0.state.store(IDLE, Relaxed);
    }

    #[cfg(not(target_arch = "aarch64"))]
    #[inline]
    fn drop(&mut self) {
        self.0.state.store(IDLE, Release);
    }
}

/// The calling thread's ID, from TPIDRRO_EL0. Read each time rather than
/// cached: a fork child runs under a new ID.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn thread_id_register() -> u64 {
    let id: u64;
    // SAFETY: reads a system register EL0 may read; no memory is accessed.
    unsafe {
        core::arch::asm!("mrs {}, tpidrro_el0", out(reg) id, options(nomem, nostack, preserves_flags));
    }
    // A Linux host has zero there for every thread, so its tests tell threads by their thread pointer.
    #[cfg(all(test, target_os = "linux"))]
    let id = {
        let pointer: u64;
        // SAFETY: as above.
        unsafe {
            core::arch::asm!("mrs {}, tpidr_el0", out(reg) pointer, options(nomem, nostack, preserves_flags));
        }
        id ^ pointer
    };
    #[cfg(test)]
    let id = id ^ TEST_FORK_CHILD_ID.load(Relaxed);
    id
}

// Host tests only. A host fork child's thread keeps its register value, where
// a Breenix fork child runs under the new ID the kernel gives it. A test sets
// this in a fork child to model that.
#[cfg(all(test, target_arch = "aarch64"))]
static TEST_FORK_CHILD_ID: AtomicU64 = AtomicU64::new(0);

fn batch(class: usize) -> usize {
    BATCHES[class]
}

// Under the central lock. Only the owner edits an AArch64 cache, so its fork
// child abandons, rather than recovers, the other threads' caches, and keeps
// no list of them.
#[cfg(target_arch = "aarch64")]
unsafe fn link_cache(cache: &ThreadCache) {
    cache.linked.store(true, Relaxed);
}

#[cfg(target_arch = "aarch64")]
unsafe fn unlink_cache(cache: &ThreadCache) {
    cache.linked.store(false, Relaxed);
}

#[cfg(not(target_arch = "aarch64"))]
unsafe fn link_cache(cache: &ThreadCache) {
    if !cache.linked.load(Relaxed) {
        cache.next.store(CACHES.load(Relaxed), Relaxed);
        CACHES.store(ptr::from_ref(cache).cast_mut(), Release);
        cache.linked.store(true, Relaxed);
    }
}

#[cfg(not(target_arch = "aarch64"))]
unsafe fn unlink_cache(cache: &ThreadCache) {
    let mut link = &CACHES;
    while !link.load(Relaxed).is_null() {
        let current = &*link.load(Relaxed);
        if ptr::eq(current, cache) {
            link.store(cache.next.load(Relaxed), Release);
            cache.linked.store(false, Relaxed);
            return;
        }
        link = &current.next;
    }
}

fn futex(op: u64, value: u32) {
    unsafe {
        raw::syscall6(
            nr::FUTEX,
            OWNER.as_ptr() as u64,
            FUTEX_PRIVATE | op,
            value.into(),
            0,
            0,
            0,
        );
    }
}

fn waiter_thread_id() -> u64 {
    #[cfg(target_arch = "aarch64")]
    return thread_id_register();
    #[cfg(not(target_arch = "aarch64"))]
    return u64::from(crate::fork_child_thread_id());
}

fn change_sleepers(epoch: u64, delta: i64) {
    let _ = SLEEPERS.fetch_update(SeqCst, Relaxed, |word| {
        (sleeper_epoch(word) == epoch).then(|| word.wrapping_add_signed(delta))
    });
}

fn change_thread_sleepers(cache: &ThreadCache, delta: i64) {
    // Update the private count first. If a handler forks between the two
    // updates, the child hook has already included this change in SLEEPERS.
    let local = cache.sleepers.fetch_add(delta as u64, Relaxed);
    change_sleepers(sleeper_epoch(local), delta);
}

fn reset_sleepers(survivor: Option<&ThreadCache>, parent_tid: u64) {
    let epoch = sleeper_epoch(SLEEPERS.load(Relaxed)).wrapping_add(SLEEPER_EPOCH);
    let mut count = 0;
    if let Some(cache) = survivor {
        if cache.owns_waiters(parent_tid) {
            count = u64::from(cache.sleepers.load(Relaxed) as u32);
        }
        cache.sleepers.store(epoch | count, Relaxed);
    }
    SLEEPERS.store(epoch | count, Relaxed);
}

pub(crate) struct Guard;

impl Guard {
    /// Waits for a held lock rather than taking it over. A thread that shares
    /// this memory, in this thread group or (with CLONE_VM) in another, can
    /// be a live owner, and from this side such an owner looks the same as
    /// one a fork left behind. The fork child hook, where the memory is a
    /// private copy, repairs the second case.
    ///
    /// The owner word holds only the owner's ID. A contender that is about to
    /// sleep first registers in SLEEPERS and stays registered until it holds
    /// the lock, and a release wakes only when SLEEPERS is not 0. The
    /// registration precedes the futex wait's compare of the owner word, and
    /// the release clears the word before it reads SLEEPERS, each sequentially
    /// consistent. So either the release reads the registration and wakes, or
    /// the clear precedes the compare and the wait returns at once; a wait
    /// that finds the word re-held is woken by that hold's release, which
    /// reads the registration. A registered thread is awake or in the futex
    /// queue, so no wakeup is lost, and a release with none registered makes
    /// no system call (claim-lint:ok: tests/libc_futex_wake_model.rs checks
    /// both).
    fn acquire() -> Option<Self> {
        let id = crate::malloc_thread_id();
        let Err(observed) = OWNER.compare_exchange(0, id, Acquire, Relaxed) else {
            return Some(Self::entered());
        };
        if observed == id {
            // Same-thread reentry from a signal handler cannot wait for
            // itself. A fork child whose thread was inside the allocator
            // when a handler forked is the same case: the interrupted call
            // resumes and releases the lock. A raw clone that shares this
            // thread's descriptor can also hold it under this ID; bypassing
            // the cache for that hold is safe, only slower.
            return None;
        }
        // From here this call does not hold the lock in an interrupted frame:
        // a handler that interrupts this loop releases what it takes before
        // it returns. So a later hold under this ID is a raw clone's, and
        // this call registers and waits for it like any other.
        //
        // Most holds are a short index edit, shorter than a system call, so
        // a contender first polls for a bounded time before it registers.
        for _ in 0..SPINS {
            core::hint::spin_loop();
            if OWNER.load(Relaxed) == 0 && OWNER.compare_exchange(0, id, Acquire, Relaxed).is_ok() {
                return Some(Self::entered());
            }
        }
        let cache = unsafe { crate::malloc_thread_cache().as_ref() }
            .filter(|cache| cache.owns_waiters(waiter_thread_id()));
        let mut anonymous_epoch = 0;
        if let Some(cache) = cache {
            change_thread_sleepers(cache, 1);
        } else {
            anonymous_epoch = sleeper_epoch(SLEEPERS.fetch_add(1, SeqCst));
        }
        loop {
            // Before startup or on a raw clone there is no private count
            // to carry across fork. Register in the child before waiting.
            if cache.is_none() && sleeper_epoch(SLEEPERS.load(Relaxed)) != anonymous_epoch {
                anonymous_epoch = sleeper_epoch(SLEEPERS.fetch_add(1, SeqCst));
            }
            let observed = OWNER.load(SeqCst);
            if observed == 0 {
                if OWNER.compare_exchange(0, id, Acquire, Relaxed).is_ok() {
                    break;
                }
            } else {
                futex(0, observed);
            }
        }
        if let Some(cache) = cache {
            change_thread_sleepers(cache, -1);
        } else {
            change_sleepers(anonymous_epoch, -1);
        }
        Some(Self::entered())
    }

    #[cfg(target_arch = "aarch64")]
    #[inline]
    fn entered() -> Self {
        Self
    }

    #[cfg(not(target_arch = "aarch64"))]
    fn entered() -> Self {
        if FORK_CACHES_PENDING.load(Relaxed) {
            FORK_CACHES_PENDING.store(false, Relaxed);
            // The interrupted owner in a fork child has now finished its
            // edit. Only the child has access to this inherited list.
            unsafe { recover_caches(FORK_SURVIVOR.load(Relaxed)) };
        }
        Self
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        OWNER.store(0, SeqCst);
        if SLEEPERS.load(SeqCst) as u32 != 0 {
            futex(1, 1);
        }
    }
}

/// libc fork's hold on the allocator across the fork syscall. The parent
/// drops it; the child forgets it, and `after_fork` releases the lock there.
pub(crate) struct ForkGuard {
    _held: Guard,
}

impl Drop for ForkGuard {
    fn drop(&mut self) {
        // Cleared while the lock is still held; the inner guard releases it.
        FORK_HELD.store(false, Relaxed);
    }
}

/// Returns no guard when a signal handler forks while this thread is in the
/// allocator; the child keeps the interrupted call's ownership.
pub(crate) fn before_fork() -> Option<ForkGuard> {
    let guard = Guard::acquire()?;
    FORK_HELD.store(true, Relaxed);
    Some(ForkGuard { _held: guard })
}

/// Called only in a fork child, by its surviving thread, from libc's fork
/// and libbreenix's fork before child atfork callbacks. The child's memory
/// is a private copy and the survivor is its only thread, so a lock that
/// names another thread has no live owner. A fork may have copied a
/// half-edited index. Each forward link of an arena list is published in one
/// store and stays valid during an edit, so the child rebuilds the back links
/// and the partial index from those links.
///
/// On AArch64 the cache the survivor's thread pointer reaches is bound to the
/// child's thread ID only if the survivor owned it in the parent, by the ID
/// libbreenix's fork recorded there. Otherwise it is left unbound: a raw
/// clone made without CLONE_SETTLS reaches its creator's cache, which the
/// creator may have been editing when the fork copied it. The other threads'
/// caches stay as the fork copied them, with their reservations abandoned:
/// each was edited only by its owner, with plain stores no other thread
/// orders against, so a copied bin can reflect part of an edit, and releasing
/// its entries could free a slot a different thread had already received. A
/// child made by the bare fork syscall skips this hook, so its survivor's
/// cache stays bound to the parent's thread ID and the child allocates from
/// the central heap.
#[cfg(target_arch = "aarch64")]
pub(crate) unsafe fn after_fork(pid: u32) {
    // libc's fork calls libbreenix's, so the hook can run twice.
    if PROCESS.load(Acquire) == pid {
        return;
    }
    let forked_by = crate::fork_parent_thread_id();
    let survivor = crate::malloc_thread_cache().as_ref();
    reset_sleepers(survivor, forked_by);
    if let Some(survivor) = survivor {
        // An owner that forked from a handler inside its own edit copied
        // BUSY; that edit resumes in the child and leaves IDLE behind.
        if forked_by != 0 && survivor.owner.load(Relaxed) == forked_by {
            survivor.bind_to_caller();
        } else {
            survivor.owner.store(UNBOUND, Relaxed);
        }
    }
    let owner = OWNER.load(Acquire);
    // The survivor's descriptor still holds its ID from before the fork.
    let id = crate::malloc_thread_id();
    if owner != 0 && owner == id {
        if FORK_HELD.swap(false, Relaxed) {
            // libc fork held the lock across the syscall: the indexes are
            // whole, and no thread waits in the child.
            OWNER.store(0, Release);
        } else {
            // A handler forked while this thread was inside the allocator.
            // That call still owns the indexes and releases them on return;
            // give its ownership this thread's ID in the child.
            OWNER.store(crate::fork_child_thread_id(), Relaxed);
        }
    } else if owner != 0 {
        // The direct fork syscall has no allocator prepare hook, so a thread
        // that died with the fork may have held the indexes mid-edit.
        rebuild_indexes();
        FORK_HELD.store(false, Relaxed);
        OWNER.store(0, Release);
    }
    PROCESS.store(pid, Release);
}

/// The x86-64 form of the hook above: with an acquire guard on each cache,
/// a fork that held the central lock also returns the reservations of the
/// other threads' idle caches.
#[cfg(not(target_arch = "aarch64"))]
pub(crate) unsafe fn after_fork(pid: u32) {
    // libc's fork calls libbreenix's, so the hook can run twice.
    if PROCESS.load(Acquire) == pid {
        return;
    }
    let owner = OWNER.load(Acquire);
    // The survivor's descriptor still holds its ID from before the fork.
    let id = crate::malloc_thread_id();
    let survivor = crate::malloc_thread_cache();
    reset_sleepers(survivor.as_ref(), crate::fork_parent_thread_id());
    if let Some(cache) = survivor.as_ref() {
        cache.bind_to_caller();
    }
    if owner != 0 && owner == id {
        if FORK_HELD.swap(false, Relaxed) {
            // libc fork held the lock across the syscall: the indexes are
            // whole, and no thread waits in the child.
            recover_caches(survivor);
            OWNER.store(0, Release);
        } else {
            // A handler forked while this thread was inside the allocator.
            // That call still owns the indexes and releases them on return;
            // give its ownership this thread's ID in the child.
            FORK_SURVIVOR.store(survivor.cast_mut(), Relaxed);
            FORK_CACHES_PENDING.store(true, Relaxed);
            OWNER.store(crate::fork_child_thread_id(), Relaxed);
        }
    } else {
        if owner != 0 {
            rebuild_indexes();
            FORK_HELD.store(false, Relaxed);
        }
        // The direct fork syscall has no allocator prepare hook. A cache
        // page and a span page may reflect different points in a transfer.
        // Abandon the other threads' reservations rather than release a
        // slot that a different thread might already have received.
        keep_fork_survivor(survivor);
        if owner != 0 {
            OWNER.store(0, Release);
        }
    }
    PROCESS.store(pid, Release);
}

#[cfg(not(target_arch = "aarch64"))]
unsafe fn recover_caches(survivor: *const ThreadCache) {
    let mut cache = CACHES.load(Relaxed);
    while let Some(current) = cache.as_ref() {
        cache = current.next.load(Acquire);
        if !ptr::eq(current, survivor) && current.state.load(Acquire) == IDLE {
            for class in 0..CLASSES {
                let mut bin = (*current.bins.get()).bin(class);
                while let Some(entry) = bin.pop_entry() {
                    return_entry(entry);
                }
            }
        }
    }
    keep_fork_survivor(survivor);
}

#[cfg(not(target_arch = "aarch64"))]
unsafe fn keep_fork_survivor(survivor: *const ThreadCache) {
    CACHES.store(null_mut(), Relaxed);
    if let Some(cache) = survivor.as_ref() {
        if cache.linked.load(Relaxed) {
            cache.next.store(null_mut(), Relaxed);
            CACHES.store(survivor.cast_mut(), Relaxed);
        }
    }
}

pub fn class(size: usize) -> Option<usize> {
    if size == 0 || size > capacity(CLASSES - 1) {
        return None;
    }
    Some(size.max(ALIGNMENT).next_power_of_two().trailing_zeros() as usize - 4)
}

pub fn capacity(class: usize) -> usize {
    ALIGNMENT << class
}

fn stride(class: usize) -> usize {
    HEADER + capacity(class)
}

fn slots(class: usize) -> usize {
    ((MAX_ARENA_BYTES - size_of::<Arena>()) / stride(class)).min(u64::BITS as usize)
}

fn length(class: usize) -> usize {
    size_of::<Arena>() + slots(class) * stride(class)
}

fn low_bits(n: usize) -> u64 {
    u64::MAX >> (u64::BITS as usize - n)
}

pub fn is_arena_tag(tag: usize) -> bool {
    tag & ARENA_TAG != 0
}

fn arena(tag: usize) -> *mut Arena {
    ptr::with_exposed_provenance_mut(tag & !(PAGE_SIZE - 1))
}

fn tag_class(tag: usize) -> usize {
    (tag >> 1) & CLASS_MASK
}

fn run_slots(class: usize, size: usize) -> usize {
    (size.max(1) + HEADER).div_ceil(stride(class))
}

pub unsafe fn block_capacity(tag: usize, requested: usize) -> usize {
    let class = tag_class(tag);
    run_slots(class, requested) * stride(class) - HEADER
}

fn all_links(p: *mut Arena) -> *mut Links {
    unsafe { &raw mut (*p).all }
}

fn partial_links(p: *mut Arena) -> *mut Links {
    unsafe { &raw mut (*p).partial }
}

unsafe fn push(head: &AtomicPtr<Arena>, arena: *mut Arena, links: fn(*mut Arena) -> *mut Links) {
    let next = head.load(Relaxed);
    (*links(arena)).next.store(next, Relaxed);
    (*links(arena)).prev = null_mut();
    head.store(arena, Release);
    if !next.is_null() {
        (*links(next)).prev = arena;
    }
}

unsafe fn remove(head: &AtomicPtr<Arena>, arena: *mut Arena, links: fn(*mut Arena) -> *mut Links) {
    let next = (*links(arena)).next.load(Relaxed);
    let prev = (*links(arena)).prev;
    if prev.is_null() {
        head.store(next, Release);
    } else {
        (*links(prev)).next.store(next, Release);
    }
    if !next.is_null() {
        (*links(next)).prev = prev;
    }
    *links(arena) = Links::default();
}

unsafe fn rebuild_indexes() {
    for class in 0..CLASSES {
        PARTIAL[class].store(null_mut(), Relaxed);
        EMPTY[class].store(null_mut(), Relaxed);
        let mut prev = null_mut();
        let mut arena = ALL[class].load(Acquire);
        while !arena.is_null() {
            (*arena).all.prev = prev;
            (*arena).partial = Links::default();
            let live = (*arena).live.load(Acquire);
            if live != low_bits(slots(class)) {
                push(&PARTIAL[class], arena, partial_links);
            }
            if live == 0 {
                EMPTY[class].store(arena, Relaxed);
            }
            prev = arena;
            arena = (*arena).all.next.load(Acquire);
        }
    }
}

unsafe fn apply_deferred() {
    // Acquire pairs with the deferring free's Release, so the masks it set
    // before raising the flag is visible below.
    if !DEFERRED.swap(false, Acquire) {
        return;
    }
    for head in &ALL {
        let mut arena = head.load(Relaxed);
        while !arena.is_null() {
            let mask = (*arena).deferred.swap(0, Relaxed);
            if mask != 0 {
                release_slots(arena, mask);
            }
            arena = (*arena).all.next.load(Acquire);
        }
    }
}

// The central-heap tests hold a refill in its mapping callback and make
// single-slot requests without consuming anything in the caller's cache.
#[cfg(test)]
pub unsafe fn take(class: usize, map: impl FnOnce(usize) -> *mut u8) -> Option<(*mut u8, usize)> {
    refill(class, None, map, 0)
}

#[inline]
pub unsafe fn take_cached(
    class: usize,
    map: impl FnOnce(usize) -> *mut u8,
    clear: usize,
) -> Option<(*mut u8, usize)> {
    let cache = crate::malloc_thread_cache().as_ref();
    if let Some(cache) = cache {
        if let Some(entry) = cache.pop(class) {
            return Some(entry.allocation(clear));
        }
    }
    refill(class, cache, map, clear)
}

#[cold]
#[inline(never)]
unsafe fn refill(
    class: usize,
    cache: Option<&ThreadCache>,
    map: impl FnOnce(usize) -> *mut u8,
    clear: usize,
) -> Option<(*mut u8, usize)> {
    count_central(TAKE, || central_reason(cache));
    let guard = Guard::acquire()?;
    if DEFERRED.load(Relaxed) {
        apply_deferred();
    }

    // Mapping is allowed to reenter on the same thread. Take the local hold
    // only after the mapping is ready, and do not wait for a local hold.
    let arena = find_or_map_arena(class, map)?;
    let free = !(*arena).live.load(Relaxed) & low_bits(slots(class));
    let first = free.trailing_zeros() as usize;
    let mut mask = 1 << first;
    let used = (*arena).used;
    let entry = entry_at(arena, class, first, used);
    if let Some((cache, _local)) = cache.and_then(|cache| Some((cache, cache.enter()?))) {
        link_cache(cache);
        let mut bin = (*cache.bins.get()).bin(class);
        let count = batch(class).saturating_sub(bin.len());
        let mut remaining = free & !mask;
        for _ in 1..count {
            if remaining == 0 {
                break;
            }
            let bit = remaining & remaining.wrapping_neg();
            mask |= bit;
            remaining ^= bit;
        }
        // Publish the reservation before any of its entries can leave the
        // cache. The first block goes directly back to the caller.
        let mut cached = mask & !(1 << first);
        claim_slots(arena, mask);
        while cached != 0 {
            let index = cached.ilog2() as usize;
            bin.push_entry(entry_at(arena, class, index, used));
            cached ^= 1 << index;
        }
    } else {
        claim_slots(arena, mask);
    }
    drop(guard);
    Some(entry.allocation(clear))
}

unsafe fn find_or_map_arena(
    class: usize,
    map: impl FnOnce(usize) -> *mut u8,
) -> Option<*mut Arena> {
    let head = &PARTIAL[class];
    let mut arena = head.load(Relaxed);
    if arena.is_null() {
        arena = map(length(class)).cast();
        if arena.is_null() {
            return None;
        }
        arena.write(Arena {
            all: Links::default(),
            partial: Links::default(),
            live: AtomicU64::new(0),
            touched: 0,
            used: 0,
            deferred: AtomicU64::new(0),
            class,
        });
        push(&ALL[class], arena, all_links);
        push(head, arena, partial_links);
    }
    if arena == EMPTY[class].load(Relaxed) {
        EMPTY[class].store(null_mut(), Relaxed);
    }
    Some(arena)
}

unsafe fn entry_at(arena: *mut Arena, class: usize, index: usize, used: u64) -> Entry {
    let block = arena
        .cast::<u8>()
        .add(size_of::<Arena>() + index * stride(class) + HEADER);
    let mut tag = arena.expose_provenance() | (class << 1) | ARENA_TAG;
    if used & (1 << index) == 0 {
        tag |= FRESH;
    }
    Entry { block, tag }
}

unsafe fn claim_slots(arena: *mut Arena, mask: u64) {
    let class = (*arena).class;
    (*arena).used |= mask;
    (*arena).touched |= mask;
    let live = (*arena).live.load(Relaxed) | mask;
    (*arena).live.store(live, Release);
    if live == low_bits(slots(class)) {
        remove(&PARTIAL[class], arena, partial_links);
    }
}

unsafe fn release_slots(arena: *mut Arena, mask: u64) {
    let class = (*arena).class;
    let previous = (*arena).live.load(Relaxed);
    (*arena).live.store(previous & !mask, Release);
    if previous == low_bits(slots(class)) {
        push(&PARTIAL[class], arena, partial_links);
    }
}

fn slot_index(arena: *mut Arena, block: *mut u8, class: usize) -> usize {
    (block.addr() - arena.addr() - size_of::<Arena>() - HEADER) / stride(class)
}

#[inline]
pub unsafe fn put_cached(
    tag: usize,
    block: *mut u8,
    size: usize,
    unmap: impl FnMut(*mut u8, usize) -> bool,
) {
    let class = tag_class(tag);
    let cache = crate::malloc_thread_cache().as_ref();
    let entry = Entry { block, tag };
    if size <= capacity(class) {
        if let Some(cache) = cache {
            if cache.push(class, entry) {
                return;
            }
        }
    } else if let Some(cache) = cache {
        if cache_run(cache, entry, size, class) {
            return;
        }
    }
    drain_or_put(cache, entry, size, class, unmap);
}

#[cold]
#[inline(never)]
unsafe fn drain_or_put(
    cache: Option<&ThreadCache>,
    entry: Entry,
    size: usize,
    class: usize,
    mut unmap: impl FnMut(*mut u8, usize) -> bool,
) {
    count_central(PUT, || if size <= capacity(class) { central_reason(cache) } else { OVERSIZE });
    let Some(_guard) = Guard::acquire() else {
        defer_run(entry, size, class);
        return;
    };
    if size <= capacity(class) {
        if let Some((cache, _local)) = cache.and_then(|cache| Some((cache, cache.enter()?))) {
            link_cache(cache);
            let mut bin = (*cache.bins.get()).bin(class);
            if bin.room() == 0 {
                // Remove each entry before centrally releasing its slot.
                for _ in 0..batch(class) {
                    let old = bin.pop_entry().unwrap();
                    let arena = return_entry(old);
                    keep_or_retire(arena, class, &mut unmap);
                }
            }
            bin.push_entry(entry);
            return;
        }
    }
    let arena = arena(entry.tag);
    release_slots(arena, run_mask(arena, class, entry.block, size));
    keep_or_retire(arena, class, unmap);
}

fn run_mask(arena: *mut Arena, class: usize, block: *mut u8, size: usize) -> u64 {
    low_bits(run_slots(class, size)) << slot_index(arena, block, class)
}

/// A free of a block grown over several slots: cache each slot as its own
/// entry when the bin has room for the whole run. The slots stay reserved.
#[cold]
#[inline(never)]
unsafe fn cache_run(cache: &ThreadCache, entry: Entry, size: usize, class: usize) -> bool {
    let Some(_local) = cache.enter() else {
        return false;
    };
    let mut bin = (*cache.bins.get()).bin(class);
    if !cache.linked.load(Relaxed) || bin.room() < run_slots(class, size) {
        return false;
    }
    let arena = arena(entry.tag);
    cache_slots(&mut bin, arena, class, run_mask(arena, class, entry.block, size));
    true
}

/// Push the slots `mask` names in `arena` as single-slot entries; the bin has
/// room for them. Each was part of a block, so each is marked used rather
/// than fresh. The lowest slot ends on top, as after a refill.
unsafe fn cache_slots(bin: &mut Bin<'_>, arena: *mut Arena, class: usize, mut mask: u64) {
    while mask != 0 {
        let index = mask.ilog2() as usize;
        bin.push_entry(entry_at(arena, class, index, u64::MAX));
        mask ^= 1 << index;
    }
}

unsafe fn defer_run(entry: Entry, size: usize, class: usize) {
    let arena = arena(entry.tag);
    (*arena)
        .deferred
        .fetch_or(run_mask(arena, class, entry.block, size), Relaxed);
    DEFERRED.store(true, Release);
}

unsafe fn return_entry(entry: Entry) -> *mut Arena {
    let arena = arena(entry.tag);
    let class = tag_class(entry.tag);
    let bit = 1 << slot_index(arena, entry.block, class);
    if entry.tag & FRESH != 0 {
        (*arena).used &= !bit;
    }
    release_slots(arena, bit);
    arena
}

#[cfg(test)]
pub unsafe fn put_run(
    tag: usize,
    block: *mut u8,
    size: usize,
    unmap: impl FnMut(*mut u8, usize) -> bool,
) {
    drain_or_put(None, Entry { block, tag }, size, tag_class(tag), unmap);
}

unsafe fn keep_or_retire(
    arena: *mut Arena,
    class: usize,
    unmap: impl FnOnce(*mut u8, usize) -> bool,
) {
    if (*arena).live.load(Relaxed) == 0 {
        if EMPTY[class].load(Relaxed).is_null() {
            EMPTY[class].store(arena, Relaxed);
        } else {
            retire(arena, class, unmap);
        }
    }
}

/// Grow or shrink an arena block in place, by whole slots of its class.
///
/// The thread's own bin is tried first, without the central lock: its
/// entries are slots already reserved for this thread. A block grows over
/// neighbors the bin holds, and a shrink caches the slots it gives up. Only
/// when the bin cannot serve the change does the call take the central lock,
/// return the bin's entries inside the change, and claim or release the rest.
pub unsafe fn resize(tag: usize, block: *mut u8, requested: *mut usize, size: usize) -> bool {
    let arena = arena(tag);
    let class = (*arena).class;
    let old_slots = run_slots(class, requested.read());
    let new_slots = run_slots(class, size);
    if old_slots == new_slots {
        requested.write(size);
        return true;
    }
    let index = slot_index(arena, block, class);
    if new_slots > slots(class) - index {
        return false;
    }
    let change = (low_bits(old_slots) ^ low_bits(new_slots)) << index;
    let cache = crate::malloc_thread_cache().as_ref();
    if let Some((cache, _local)) = cache.and_then(|cache| Some((cache, cache.enter()?))) {
        let mut bin = (*cache.bins.get()).bin(class);
        if new_slots > old_slots {
            if bin.holds(arena, class, change) == change {
                // The slots stay reserved, now as part of the block.
                bin.remove_slots(arena, class, change, |_| {});
                requested.write(size);
                return true;
            }
        } else if cache.linked.load(Relaxed) && bin.room() >= old_slots - new_slots {
            // As below, the header shrinks before the tail is cached.
            requested.write(size);
            cache_slots(&mut bin, arena, class, change);
            return true;
        }
    }
    let Some(_guard) = Guard::acquire() else {
        return false;
    };
    if new_slots > old_slots {
        if let Some((cache, _local)) = cache.and_then(|cache| Some((cache, cache.enter()?))) {
            // Return this thread's reservations inside the growth so realloc
            // can claim them. The realloc'd block itself keeps the arena live.
            let mut bin = (*cache.bins.get()).bin(class);
            bin.remove_slots(arena, class, change, |entry| {
                return_entry(entry);
            });
        }
    }
    if new_slots > old_slots {
        if (*arena).live.load(Relaxed) & change != 0 {
            return false;
        }
        claim_slots(arena, change);
        requested.write(size);
    } else {
        // The header shrinks before the slots are released, so a raw fork
        // between these stores can keep a reserved tail but not a header
        // that spans released slots.
        requested.write(size);
        release_slots(arena, change);
    }
    true
}

unsafe fn retire(
    arena: *mut Arena,
    class: usize,
    unmap: impl FnOnce(*mut u8, usize) -> bool,
) -> bool {
    if EMPTY[class].load(Relaxed) == arena {
        EMPTY[class].store(null_mut(), Relaxed);
    }
    remove(&PARTIAL[class], arena, partial_links);
    remove(&ALL[class], arena, all_links);
    if unmap(arena.cast(), length(class)) {
        true
    } else {
        push(&ALL[class], arena, all_links);
        push(&PARTIAL[class], arena, partial_links);
        false
    }
}

/// Close the cache after thread destructors. The reaper also calls this after
/// the kernel reports a thread has ended through a direct thread-exit syscall.
/// A reaper can take over an edit abandoned by its dead owner.
pub(crate) unsafe fn close_thread_cache(
    cache: &ThreadCache,
    reaping: bool,
    mut unmap: impl FnMut(*mut u8, usize) -> bool,
) -> bool {
    if cache.state.load(Acquire) == CLOSED {
        return true;
    }
    if !cache.linked.load(Acquire)
        && cache
            .state
            .compare_exchange(IDLE, CLOSED, Acquire, Relaxed)
            .is_ok()
    {
        return true;
    }
    let Some(_guard) = Guard::acquire() else {
        return false;
    };
    if reaping {
        cache.state.store(CLOSED, Release);
    } else if cache
        .state
        .compare_exchange(IDLE, CLOSED, Acquire, Relaxed)
        .is_err()
    {
        return false;
    }
    unlink_cache(cache);
    for class in 0..CLASSES {
        let mut bin = (*cache.bins.get()).bin(class);
        while let Some(entry) = bin.pop_entry() {
            let arena = return_entry(entry);
            keep_or_retire(arena, class, &mut unmap);
        }
    }
    true
}

/// Unmap empty arenas and discard pages that do not intersect a live slot.
pub unsafe fn drain(
    mut unmap: impl FnMut(*mut u8, usize) -> bool,
    mut discard: impl FnMut(*mut u8, usize) -> bool,
) -> usize {
    let Some(_guard) = Guard::acquire() else {
        return 0;
    };
    if DEFERRED.load(Relaxed) {
        apply_deferred();
    }
    // The calling thread can give up its reservations now. Other threads
    // return theirs in batches or when they exit.
    if let Some(cache) = crate::malloc_thread_cache().as_ref() {
        if let Some(_local) = cache.enter() {
            for class in 0..CLASSES {
                let mut bin = (*cache.bins.get()).bin(class);
                while let Some(entry) = bin.pop_entry() {
                    return_entry(entry);
                }
            }
        }
    }
    let mut count = 0;
    for (class, head) in ALL.iter().enumerate() {
        let mut arena = head.load(Relaxed);
        while !arena.is_null() {
            let next = (*arena).all.next.load(Acquire);
            let live = (*arena).live.load(Acquire);
            if live == 0 {
                count += usize::from(retire(arena, class, &mut unmap));
            } else if (*arena).touched & !live != 0
                && discard_unused_pages(arena, class, live, &mut discard)
            {
                (*arena).touched = live;
            }
            arena = next;
        }
    }
    count
}

unsafe fn discard_unused_pages(
    arena: *mut Arena,
    class: usize,
    mut live: u64,
    mut discard: impl FnMut(*mut u8, usize) -> bool,
) -> bool {
    let mut discard_gap = |from: usize, to: usize| {
        let first_page = from.next_multiple_of(PAGE_SIZE);
        let end = to & !(PAGE_SIZE - 1);
        first_page >= end || discard(arena.cast::<u8>().add(first_page), end - first_page)
    };
    let mut gap_start = size_of::<Arena>();
    let mut success = true;
    while live != 0 {
        let index = live.trailing_zeros() as usize;
        let slot_start = size_of::<Arena>() + index * stride(class);
        success &= discard_gap(gap_start, slot_start);
        gap_start = slot_start + stride(class);
        live &= live - 1;
    }
    success & discard_gap(gap_start, length(class).next_multiple_of(PAGE_SIZE))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{alloc, dealloc, Layout};

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    unsafe extern "C" {
        fn fork() -> i32;
        fn waitpid(pid: i32, status: *mut i32, flags: i32) -> i32;
        fn _exit(status: i32) -> !;
    }

    fn map(len: usize) -> *mut u8 {
        unsafe { alloc(Layout::from_size_align(len, 4096).unwrap()) }
    }

    fn unmap(ptr: *mut u8, len: usize) -> bool {
        unsafe { dealloc(ptr, Layout::from_size_align(len, 4096).unwrap()) };
        true
    }

    fn no_discard(_: *mut u8, _: usize) -> bool {
        true
    }

    fn no_mapping(_: usize) -> *mut u8 {
        ptr::null_mut()
    }

    unsafe fn put(tag: usize, block: *mut u8, unmap: impl FnMut(*mut u8, usize) -> bool) {
        put_run(tag, block, 1, unmap);
    }

    #[test]
    fn reuse_is_bounded_and_preserves_live_blocks() {
        let _test = TEST_LOCK.lock().unwrap();
        let class = class(47).unwrap();
        assert_eq!(capacity(class), 64);
        unsafe {
            let (live, live_tag) = take(class, map).unwrap();
            assert!(is_arena_tag(live_tag));
            assert_eq!(block_capacity(live_tag, 47), 64);
            live.add(16).write(0xa5);
            let blocks: Vec<_> = (1..slots(class))
                .map(|_| take(class, no_mapping).unwrap())
                .collect();
            let (overflow, overflow_tag) = take(class, map).unwrap();
            assert_ne!(overflow_tag, live_tag);
            put(overflow_tag, overflow, unmap);
            for &(ptr, tag) in &blocks {
                put(tag, ptr, unmap);
            }
            assert_eq!(drain(unmap, no_discard), 1);
            assert_eq!(live.add(16).read(), 0xa5);
            let reused = take(class, no_mapping).unwrap();
            assert_eq!(reused, blocks[0]);
            put(reused.1, reused.0, unmap);
            put(live_tag, live, unmap);
            assert_eq!(drain(unmap, no_discard), 1);
            assert!(take(class, no_mapping).is_none());
        }
    }

    #[test]
    fn concurrent_reuse_never_hands_out_a_live_block_twice() {
        let _test = TEST_LOCK.lock().unwrap();
        std::thread::scope(|scope| {
            for index in 0..8 {
                scope.spawn(move || {
                    for _ in 0..10000 {
                        let (ptr, arena) = loop {
                            if let Some(block) = unsafe { take(7, map) } {
                                break block;
                            }
                            std::thread::yield_now();
                        };
                        let tag = index + 1;
                        unsafe {
                            ptr.add(8).cast::<u64>().write(tag);
                            std::thread::yield_now();
                            assert_eq!(ptr.add(8).cast::<u64>().read(), tag);
                            put(arena, ptr, unmap);
                        }
                    }
                });
            }
        });
        unsafe { drain(unmap, no_discard) };
    }

    #[test]
    fn reentrant_cache_access_falls_back_without_spinning() {
        let _test = TEST_LOCK.lock().unwrap();
        unsafe {
            let (ptr, tag) = take(0, map).unwrap();
            let guard = Guard::acquire().unwrap();
            assert!(take(0, no_mapping).is_none());
            put(tag, ptr, unmap);
            drop(guard);
            assert_eq!(take(0, no_mapping), Some((ptr, tag)));
            put(tag, ptr, unmap);
            assert_eq!(drain(unmap, no_discard), 1);
        }
    }

    fn wait_for(pid: i32) -> i32 {
        assert!(pid > 0);
        let mut status = 0;
        assert_eq!(unsafe { waitpid(pid, &mut status, 0) }, pid);
        status
    }

    /// Hold the lock on another thread, inside a fresh arena's mapping, until
    /// `release` runs. Returns that thread's block and whether `release` saw a
    /// contender reach the futex wait first.
    fn hold_on_another_thread(
        class: usize,
        release: impl FnOnce() -> bool + Send + 'static,
    ) -> (
        std::thread::JoinHandle<(usize, usize, bool)>,
        std::sync::mpsc::Receiver<()>,
    ) {
        let (held, entered) = std::sync::mpsc::sync_channel(0);
        let holder = std::thread::spawn(move || unsafe {
            let mut waited = false;
            let (p, tag) = take(class, |len| {
                held.send(()).unwrap();
                waited = release();
                map(len)
            })
            .unwrap();
            (p.addr(), tag, waited)
        });
        (holder, entered)
    }

    #[test]
    fn fork_hook_recovers_a_lock_held_by_a_parent_thread() {
        let _test = TEST_LOCK.lock().unwrap();
        let (live, tag) = unsafe { take(0, map) }.unwrap();
        unsafe { live.write(0xa5) };
        let (go, wait) = std::sync::mpsc::sync_channel::<()>(0);
        let held = class(2048).unwrap();
        let (holder, entered) = hold_on_another_thread(held, move || wait.recv().is_err());
        entered.recv().unwrap();
        // The child's only thread did not hold the lock; its owner is gone.
        // libbreenix's fork, like libc's, runs the child hook first.
        let pid = unsafe { fork() };
        if pid == 0 {
            unsafe { after_fork(crate::getpid() as u32) };
            let valid = unsafe { take(0, no_mapping) }.is_some_and(|(other, other_tag)| {
                other != live && other_tag == tag && unsafe { live.read() } == 0xa5
            });
            unsafe { _exit(if valid { 0 } else { 1 }) };
        }
        assert_eq!(wait_for(pid), 0);
        drop(go);
        let (p, held_tag, _) = holder.join().unwrap();
        unsafe {
            put(held_tag, ptr::with_exposed_provenance_mut(p), unmap);
            put(tag, live, unmap);
            assert_eq!(drain(unmap, no_discard), 2);
        }
    }

    #[test]
    fn fork_from_a_handler_keeps_the_interrupted_owner() {
        let _test = TEST_LOCK.lock().unwrap();
        let (live, tag) = unsafe { take(0, map) }.unwrap();
        // A signal handler interrupted this thread's own allocator call, and forks.
        let frame = Guard::acquire().unwrap();
        let fork_guard = before_fork();
        assert!(fork_guard.is_none());
        let pid = unsafe { fork() };
        if pid == 0 {
            // A raw fork's first allocation, then libc's child hook. Neither may
            // enter while the interrupted call still owns the arenas.
            let raw_kept = unsafe { take(0, no_mapping) }.is_none();
            unsafe { after_fork(crate::getpid() as u32) };
            let hook_kept = unsafe { take(0, no_mapping) }.is_none();
            // The handler returns; the interrupted call finishes and releases.
            drop(frame);
            let resumed = unsafe { take(0, no_mapping) }.is_some();
            unsafe {
                _exit(i32::from(!raw_kept) | i32::from(!hook_kept) << 1 | i32::from(!resumed) << 2)
            };
        }
        drop(frame);
        assert_eq!(
            wait_for(pid),
            0,
            "child status: 1 raw fork, 2 hook, 4 release (<<8)"
        );
        unsafe {
            put(tag, live, unmap);
            assert_eq!(drain(unmap, no_discard), 1);
        }
    }

    #[test]
    fn fork_child_releases_the_guard_that_fork_held() {
        let _test = TEST_LOCK.lock().unwrap();
        let (live, tag) = unsafe { take(0, map) }.unwrap();
        let fork_guard = before_fork().unwrap();
        let pid = unsafe { fork() };
        if pid == 0 {
            core::mem::forget(fork_guard);
            unsafe { after_fork(crate::getpid() as u32) };
            let entered = unsafe { take(0, no_mapping) }.is_some();
            unsafe { _exit(if entered { 0 } else { 1 }) };
        }
        drop(fork_guard);
        assert_eq!(wait_for(pid), 0);
        unsafe {
            put(tag, live, unmap);
            assert_eq!(drain(unmap, no_discard), 1);
        }
    }

    #[test]
    fn fork_child_keeps_only_the_interrupted_waiter_registration() {
        let _test = TEST_LOCK.lock().unwrap();
        crate::malloc_thread_cache();
        #[cfg(target_arch = "aarch64")]
        let parent_tid = thread_id_register();
        #[cfg(not(target_arch = "aarch64"))]
        let parent_tid = u64::from(crate::fork_child_thread_id());
        let parent = std::process::id();
        let (notify, event) = std::sync::mpsc::sync_channel(0);
        let (holder, entered) = hold_on_another_thread(class(2048).unwrap(), move || {
            event.recv().unwrap()
        });
        entered.recv().unwrap();
        *crate::CONTENDED.lock().unwrap() = Some(notify);
        // A registration of a different parent thread, with no frame in the child.
        SLEEPERS.fetch_add(1, SeqCst);
        *crate::AFTER_WAKE.lock().unwrap() = Some(Box::new(move || {
            // A handler runs while the interrupted frame is still registered.
            let fork_guard = before_fork().unwrap();
            let child = unsafe { fork() };
            if child == 0 {
                core::mem::forget(fork_guard);
                crate::FORK_PARENT_THREAD.store(parent_tid, Relaxed);
                unsafe { after_fork(crate::getpid() as u32) };
                if SLEEPERS.load(Relaxed) as u32 != 1 {
                    unsafe { _exit(1) };
                }
            } else {
                drop(fork_guard);
                assert_eq!(wait_for(child), 0, "child waiter count or release");
            }
        }));
        let guard = Guard::acquire().unwrap();
        if std::process::id() != parent {
            let calls = crate::SYSCALLS.load(Relaxed);
            drop(guard);
            let quiet = SLEEPERS.load(Relaxed) as u32 == 0 && crate::SYSCALLS.load(Relaxed) == calls;
            unsafe { _exit(if quiet { 0 } else { 2 }) };
        }
        SLEEPERS.fetch_sub(1, Relaxed);
        drop(guard);
        let (p, tag, waited) = holder.join().unwrap();
        assert!(waited);
        unsafe {
            put(tag, ptr::with_exposed_provenance_mut(p), unmap);
            assert_eq!(drain(unmap, no_discard), 1);
        }
    }

    #[test]
    fn interrupted_bin_removal_leaves_the_last_entry_out_of_the_active_prefix() {
        let class = 0;
        let mapping = map(length(class));
        let arena_ptr = mapping.cast::<Arena>();
        let removed = unsafe { entry_at(arena_ptr, class, 0, u64::MAX) };
        let last = unsafe { entry_at(arena_ptr, class, 1, u64::MAX) };
        let mut bins = Bins::new();
        let mut bin = bins.bin(class);
        bin.push_entry(removed);
        bin.push_entry(last);
        bin.after_shorten = Some(|active| {
            // This is the prefix the reaper could see before the move.
            assert_eq!(active.len(), 1);
            let entry = active[0];
            assert_eq!(slot_index(arena(entry.tag), entry.block, 0), 0);
        });
        let mut returned = None;
        unsafe { bin.remove_slots(arena_ptr, class, 1, |entry| returned = Some(entry.block)) };
        assert_eq!(returned, Some(removed.block));
        assert_eq!(bin.pop_entry().unwrap().block, last.block);
        assert!(bin.pop_entry().is_none());
        unmap(mapping, length(class));
    }

    #[test]
    fn shared_memory_contention_waits_for_a_live_owner() {
        let _test = TEST_LOCK.lock().unwrap();
        // A CLONE_VM child outside the thread group shares the allocator and
        // has its own process ID, in which the owner thread does not exist.
        let current = std::process::id() as i32;
        crate::OWN_PROCESS.with(|own| own.set(Some(current ^ 0x4000_0000)));
        let (notify, event) = std::sync::mpsc::sync_channel(0);
        let held = class(2048).unwrap();
        let (holder, entered) = hold_on_another_thread(held, move || event.recv().unwrap());
        entered.recv().unwrap();
        *crate::CONTENDED.lock().unwrap() = Some(notify);
        let (p, tag) = unsafe {
            take(held, |len| {
                crate::report_contended(false);
                map(len)
            })
        }
        .unwrap();
        let (first, first_tag, waited) = holder.join().unwrap();
        crate::OWN_PROCESS.with(|own| own.set(None));
        assert!(
            waited,
            "contender entered while a live thread held the lock"
        );
        assert_eq!(tag, first_tag);
        unsafe {
            put(tag, p, unmap);
            put(first_tag, ptr::with_exposed_provenance_mut(first), unmap);
            assert_eq!(drain(unmap, no_discard), 1);
        }
    }

    /// The class's bin in `cache`: its length and the blocks it holds.
    unsafe fn bin_of(cache: *const ThreadCache, class: usize) -> Vec<usize> {
        let bin = (*(*cache).bins.get()).bin(class);
        bin.entries[..bin.len()].iter().map(|e| e.block.addr()).collect()
    }

    // x86-64 has no thread ID register, and its compare-exchange guard lets
    // a raw clone share its creator's cache safely.
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn a_raw_clone_never_uses_its_creators_cache() {
        let _test = TEST_LOCK.lock().unwrap();
        let class = class(64).unwrap();
        std::thread::spawn(move || unsafe {
            // The creating thread's cache, bound to it as libc binds a
            // thread's cache when the thread starts.
            let cache = crate::malloc_thread_cache();
            (*cache).bind_to_caller();
            let (warm, warm_tag) = take_cached(class, map, 0).unwrap();
            put_cached(warm_tag, warm, 64, unmap);
            let before = bin_of(cache, class);
            assert!(!before.is_empty());
            // A raw clone without CLONE_SETTLS reaches its creator's cache
            // through the shared thread pointer, and runs on its own stack.
            let shared = cache.expose_provenance();
            let clone_blocks = std::thread::spawn(move || {
                crate::CACHE_ALIAS.with(|alias| alias.set(Some(shared)));
                let blocks: Vec<usize> = (0..16)
                    .map(|_| {
                        let (p, tag) = take_cached(class, map, 0).unwrap();
                        p.write_bytes(0x77, 64);
                        put_cached(tag, p, 64, unmap);
                        p.addr()
                    })
                    .collect();
                crate::CACHE_ALIAS.with(|alias| alias.set(None));
                blocks
            })
            .join()
            .unwrap();
            assert!(
                clone_blocks.iter().all(|p| !before.contains(p)),
                "the clone took blocks cached for its creator: {clone_blocks:x?} from {before:x?}"
            );
            assert_eq!(bin_of(cache, class), before, "the clone edited its creator's cache");
            // The creator still owns its cache.
            let (p, tag) = take_cached(class, map, 0).unwrap();
            assert_eq!(p.addr(), *before.last().unwrap());
            put_cached(tag, p, 64, unmap);
            drain(unmap, no_discard);
        })
        .join()
        .unwrap();
        unsafe { drain(unmap, no_discard) };
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn a_raw_clone_on_a_stack_inside_its_creators_never_uses_its_creators_cache() {
        let lock = TEST_LOCK.lock().unwrap();
        let class = class(64).unwrap();
        let outcome = std::thread::spawn(move || unsafe {
            let cache = crate::malloc_thread_cache();
            let shared = cache.expose_provenance();
            // A raw clone without CLONE_SETTLS reaches its creator's cache
            // through the shared thread pointer. Its stack was carved from
            // inside the creator's own stack, which the kernel accepts, so its
            // stack pointer lies inside the range bound to the creator.
            let (sp_sent, clone_sp) = std::sync::mpsc::sync_channel(0);
            let (go, start) = std::sync::mpsc::sync_channel::<()>(0);
            let clone = std::thread::spawn(move || {
                let marker = 0u8;
                sp_sent.send((&raw const marker).addr()).unwrap();
                start.recv().unwrap();
                crate::CACHE_ALIAS.with(|alias| alias.set(Some(shared)));
                let blocks: Vec<usize> = (0..16)
                    .map(|_| {
                        let (p, tag) = take_cached(class, map, 0).unwrap();
                        p.write_bytes(0x77, 64);
                        put_cached(tag, p, 64, unmap);
                        p.addr()
                    })
                    .collect();
                crate::CACHE_ALIAS.with(|alias| alias.set(None));
                blocks
            });
            // Round 1 bound the creator's cache to a stack range covering
            // the clone's stack pointer. The owner check now reads the thread
            // ID the kernel installs, so the clone's stack does not matter.
            clone_sp.recv().unwrap();
            (*cache).bind_to_caller();
            let (warm, warm_tag) = take_cached(class, map, 0).unwrap();
            put_cached(warm_tag, warm, 64, unmap);
            let before = bin_of(cache, class);
            assert!(!before.is_empty());
            // The creator stays out of its cache while the clone runs, so the
            // clone entering it is the precondition for the race, not the
            // race itself: with a plain flag, a creator on another CPU could
            // load IDLE at the same moment, and both would pop the same entry.
            go.send(()).unwrap();
            let clone_blocks = clone.join().unwrap();
            let after = bin_of(cache, class);
            drain(unmap, no_discard);
            (clone_blocks, before, after)
        })
        .join()
        .unwrap();
        unsafe { drain(unmap, no_discard) };
        // Checked after the allocator is drained and the lock released, so a
        // failure here leaves the other checks' state and lock whole.
        drop(lock);
        let (clone_blocks, before, after) = outcome;
        assert!(
            clone_blocks.iter().all(|p| !before.contains(p)),
            "the clone took blocks cached for its creator: {clone_blocks:x?} from {before:x?}"
        );
        assert_eq!(after, before, "the clone edited its creator's cache");
    }

    /// What a call run on a stack segment reports back to its thread.
    #[cfg(target_arch = "aarch64")]
    struct SegmentRun {
        cache: *const ThreadCache,
        class: usize,
        pairs: usize,
        hits: usize,
    }

    /// Malloc/free pairs, as code a stack switcher moved onto a segment
    /// makes them. A pair that pops the thread's bin took the fast path.
    #[cfg(target_arch = "aarch64")]
    unsafe extern "C" fn pairs_on_segment(run: *mut SegmentRun) {
        let run = &mut *run;
        for _ in 0..16 {
            let len = (*(*run.cache).bins.get()).lens[run.class];
            // No unwrap: a panic cannot unwind through the stack switch.
            let Some((p, tag)) = take_cached(run.class, map, 0) else {
                continue;
            };
            run.pairs += 1;
            if (*(*run.cache).bins.get()).lens[run.class] < len {
                run.hits += 1;
            }
            p.write_bytes(0x5a, 64);
            put_cached(tag, p, 64, unmap);
        }
    }

    /// Run `f(arg)` with SP at `top`, a stack outside the thread's own, as
    /// rustc's stacker runs a query on a mapped segment, then switch back.
    #[cfg(target_arch = "aarch64")]
    unsafe fn on_segment(top: usize, f: unsafe extern "C" fn(*mut SegmentRun), arg: *mut SegmentRun) {
        core::arch::asm!(
            "mov x20, sp",
            "mov sp, {top}",
            "blr {f}",
            "mov sp, x20",
            top = in(reg) top,
            f = in(reg) f,
            in("x0") arg,
            out("x20") _,
            clobber_abi("C"),
        );
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn a_call_on_a_separately_mapped_stack_uses_its_threads_cache() {
        let lock = TEST_LOCK.lock().unwrap();
        let class = class(64).unwrap();
        let run = std::thread::spawn(move || unsafe {
            let cache = crate::malloc_thread_cache();
            // Bound as libc binds a thread's cache when the thread starts.
            (*cache).bind_to_caller();
            let (warm, warm_tag) = take_cached(class, map, 0).unwrap();
            put_cached(warm_tag, warm, 64, unmap);
            assert!(!bin_of(cache, class).is_empty());
            let layout = Layout::from_size_align(256 * 1024, 4096).unwrap();
            let segment = alloc(layout);
            assert!(!segment.is_null());
            let mut run = SegmentRun { cache, class, pairs: 0, hits: 0 };
            on_segment(segment.addr() + layout.size(), pairs_on_segment, &raw mut run);
            dealloc(segment, layout);
            drain(unmap, no_discard);
            (run.pairs, run.hits)
        })
        .join()
        .unwrap();
        unsafe { drain(unmap, no_discard) };
        drop(lock);
        let (pairs, hits) = run;
        assert_eq!(pairs, 16, "a pair on the segment found no block");
        assert_eq!(hits, 16, "{hits} of 16 pairs on the segment used the thread's cache");
    }

    // The thread holds the central lock throughout, so a resize that needed
    // it would fail: each success below is served by the thread's bin.
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn realloc_in_place_moves_slots_between_the_block_and_its_threads_bin() {
        let lock = TEST_LOCK.lock().unwrap();
        let class = class(64).unwrap();
        let outcome = std::thread::spawn(move || unsafe {
            let cache = crate::malloc_thread_cache();
            (*cache).bind_to_caller();
            // A refill reserves the block and its free neighbors in the bin.
            let (p, tag) = take_cached(class, map, 0).unwrap();
            let next = p.add(stride(class)).addr();
            let reserved = bin_of(cache, class).contains(&next);
            let mut requested = 64;
            let held = Guard::acquire().unwrap();
            let grown = resize(tag, p, &mut requested, 64 + stride(class));
            let absorbed = !bin_of(cache, class).contains(&next);
            let shrunk = resize(tag, p, &mut requested, 64);
            let returned = bin_of(cache, class).contains(&next);
            let regrown = resize(tag, p, &mut requested, 64 + stride(class));
            drop(held);
            // Freed whole, the two-slot run goes back to the bin as two entries.
            let before = bin_of(cache, class).len();
            put_cached(tag, p, requested, unmap);
            let cached_run = bin_of(cache, class).len() == before + 2;
            let retired = drain(unmap, no_discard);
            [reserved, grown, absorbed, shrunk, returned, regrown, cached_run, retired == 1]
        })
        .join()
        .unwrap();
        unsafe { drain(unmap, no_discard) };
        drop(lock);
        assert_eq!(
            outcome,
            [true; 8],
            "neighbor cached, grow, absorbed, shrink, returned, regrow, run cached, one arena retired"
        );
    }

    static HANDLER_BLOCKS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

    extern "C" fn allocating_handler(_: i32) {
        // What a handler's malloc and free reach: the fast entry points.
        let class = class(64).unwrap();
        unsafe {
            let (p, tag) = take_cached(class, map, 0).unwrap();
            p.write_bytes(0x3c, 64);
            HANDLER_BLOCKS.lock().unwrap().push(p.addr());
            put_cached(tag, p, 64, unmap);
        }
    }

    #[test]
    fn a_handler_that_allocates_inside_a_cache_edit_bypasses_the_cache() {
        let _test = TEST_LOCK.lock().unwrap();
        unsafe extern "C" {
            fn signal(signal: i32, handler: usize) -> usize;
            fn raise(signal: i32) -> i32;
        }
        const SIGUSR1: i32 = if cfg!(target_os = "macos") { 30 } else { 10 };
        let class = class(64).unwrap();
        std::thread::spawn(move || unsafe {
            let cache = crate::malloc_thread_cache();
            // Warm this thread's bin for the class.
            let (warm, warm_tag) = take_cached(class, map, 0).unwrap();
            put_cached(warm_tag, warm, 64, unmap);
            let before = bin_of(cache, class);
            assert!(!before.is_empty());
            HANDLER_BLOCKS.lock().unwrap().clear();
            let previous = signal(SIGUSR1, allocating_handler as usize);
            // The thread is inside a cache edit, as malloc's pop or free's push
            // would be, when the signal arrives.
            let hold = (*cache).enter().expect("the owner enters its idle cache");
            assert_eq!(raise(SIGUSR1), 0);
            assert_eq!(raise(SIGUSR1), 0);
            assert_eq!(bin_of(cache, class), before, "a handler edited a held cache");
            drop(hold);
            signal(SIGUSR1, previous);
            let handled = std::mem::take(&mut *HANDLER_BLOCKS.lock().unwrap());
            assert_eq!(handled.len(), 2);
            assert!(handled.iter().all(|p| !before.contains(p)), "a handler took a cached block");
            // The interrupted edit resumes on a whole cache.
            let (p, tag) = take_cached(class, map, 0).unwrap();
            assert_eq!(p.addr(), *before.last().unwrap());
            put_cached(tag, p, 64, unmap);
            assert_eq!(bin_of(cache, class), before);
            drain(unmap, no_discard);
        })
        .join()
        .unwrap();
        unsafe { drain(unmap, no_discard) };
    }

    /// The fork syscall as libbreenix's fork makes it. In the child, the
    /// survivor runs under a new thread ID (on AArch64, as the kernel installs
    /// one), and the hook can learn the ID its thread had in the parent.
    unsafe fn fork_as_libbreenix() -> i32 {
        #[cfg(target_arch = "aarch64")]
        let forked_by = thread_id_register();
        let pid = fork();
        #[cfg(target_arch = "aarch64")]
        {
            if pid == 0 {
                TEST_FORK_CHILD_ID.store(1 << 62, Relaxed);
                crate::FORK_PARENT_THREAD.store(forked_by, Relaxed);
            }
        }
        pid
    }

    #[test]
    fn a_fork_child_owns_and_uses_its_survivors_cache() {
        let _test = TEST_LOCK.lock().unwrap();
        let class = class(64).unwrap();
        std::thread::spawn(move || unsafe {
            let cache = crate::malloc_thread_cache();
            let (warm, warm_tag) = take_cached(class, map, 0).unwrap();
            put_cached(warm_tag, warm, 64, unmap);
            let cached = bin_of(cache, class);
            for through_libc_fork in [true, false] {
                let fork_guard = if through_libc_fork { before_fork() } else { None };
                let pid = fork_as_libbreenix();
                if pid == 0 {
                    core::mem::forget(fork_guard);
                    after_fork(crate::getpid() as u32);
                    // Each pair reuses the survivor's cached block without a
                    // system call: the child's thread owns the cache.
                    crate::SYSCALLS.store(0, Relaxed);
                    let mut reused = true;
                    for _ in 0..64 {
                        let (p, tag) = take_cached(class, no_mapping, 0).unwrap();
                        reused &= p.addr() == *cached.last().unwrap();
                        p.write_bytes(0x5a, 64);
                        put_cached(tag, p, 64, unmap);
                    }
                    let quiet = crate::SYSCALLS.load(Relaxed) == 0;
                    let whole = bin_of(cache, class) == cached;
                    _exit(i32::from(!reused) | i32::from(!quiet) << 1 | i32::from(!whole) << 2);
                }
                drop(fork_guard);
                assert_eq!(
                    wait_for(pid),
                    0,
                    "libc fork {through_libc_fork}: child status 1 reuse, 2 syscalls, 4 bin (<<8)"
                );
            }
            drain(unmap, no_discard);
        })
        .join()
        .unwrap();
        unsafe { drain(unmap, no_discard) };
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn a_bare_fork_child_takes_the_central_heap() {
        let _test = TEST_LOCK.lock().unwrap();
        let class = class(64).unwrap();
        std::thread::spawn(move || unsafe {
            let cache = crate::malloc_thread_cache();
            let (warm, warm_tag) = take_cached(class, map, 0).unwrap();
            put_cached(warm_tag, warm, 64, unmap);
            let cached = bin_of(cache, class);
            assert!(!cached.is_empty());
            // The fork syscall made directly: no libc or libbreenix wrapper,
            // so no child hook. The kernel gives the survivor a new ID.
            let pid = fork();
            if pid == 0 {
                TEST_FORK_CHILD_ID.store(1 << 62, Relaxed);
                let mut central = true;
                for _ in 0..16 {
                    let (p, tag) = take_cached(class, map, 0).unwrap();
                    central &= !cached.contains(&p.addr());
                    p.write_bytes(0x5a, 64);
                    put_cached(tag, p, 64, unmap);
                }
                let whole = bin_of(cache, class) == cached;
                _exit(i32::from(!central) | i32::from(!whole) << 1);
            }
            assert_eq!(wait_for(pid), 0, "child status: 1 took a cached block, 2 edited the bin (<<8)");
            drain(unmap, no_discard);
        })
        .join()
        .unwrap();
        unsafe { drain(unmap, no_discard) };
    }

    // A raw clone without CLONE_SETTLS reaches its creator's cache. When it
    // forks, the child's survivor must not take that cache over, whether its
    // creator was between edits or inside one (BUSY).
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn a_raw_clones_fork_child_never_adopts_its_creators_cache() {
        let lock = TEST_LOCK.lock().unwrap();
        let class = class(64).unwrap();
        let statuses = [false, true].map(|creator_busy| {
            let status = std::thread::spawn(move || unsafe {
                let cache = crate::malloc_thread_cache();
                (*cache).bind_to_caller();
                let (warm, warm_tag) = take_cached(class, map, 0).unwrap();
                put_cached(warm_tag, warm, 64, unmap);
                let before = bin_of(cache, class);
                assert!(!before.is_empty());
                let hold = if creator_busy { (*cache).enter() } else { None };
                assert_eq!(hold.is_some(), creator_busy);
                let shared = cache.expose_provenance();
                let status = std::thread::spawn(move || {
                    crate::CACHE_ALIAS.with(|alias| alias.set(Some(shared)));
                    let cache: *const ThreadCache = ptr::with_exposed_provenance(shared);
                    let pid = fork_as_libbreenix();
                    if pid == 0 {
                        after_fork(crate::getpid() as u32);
                        let adopted = (*cache).owner.load(Relaxed) == thread_id_register();
                        let mut central = true;
                        for _ in 0..16 {
                            let (p, tag) = take_cached(class, map, 0).unwrap();
                            central &= !before.contains(&p.addr());
                            p.write_bytes(0x77, 64);
                            put_cached(tag, p, 64, unmap);
                        }
                        let whole = bin_of(cache, class) == before;
                        _exit(i32::from(adopted) | i32::from(!central) << 1 | i32::from(!whole) << 2);
                    }
                    crate::CACHE_ALIAS.with(|alias| alias.set(None));
                    wait_for(pid)
                })
                .join()
                .unwrap();
                drop(hold);
                drain(unmap, no_discard);
                status
            })
            .join()
            .unwrap();
            (creator_busy, status)
        });
        unsafe { drain(unmap, no_discard) };
        // Checked after the allocator is drained and the lock released, so a
        // failure here leaves the other checks' state and lock whole.
        drop(lock);
        assert_eq!(
            statuses,
            [(false, 0), (true, 0)],
            "(creator busy, child status): 1 adopted, 2 took a cached block, 4 edited the bin (<<8)"
        );
    }

    /// Each column's change from `from` to `to`, for one operation.
    #[cfg(target_arch = "aarch64")]
    fn central_delta(from: [[u64; 6]; 2], to: [[u64; 6]; 2], operation: usize) -> [u64; 6] {
        core::array::from_fn(|reason| to[operation][reason] - from[operation][reason])
    }

    // What a guest run's BREENIX_MALLOC_STATS line reports: a pair on an
    // unbound cache, and a pair from a raw clone on its creator's cache, each
    // counted under its own reason and not as a bin refill or drain.
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn the_central_heap_counts_why_a_call_left_its_cache() {
        let lock = TEST_LOCK.lock().unwrap();
        let class = class(64).unwrap();
        let readings = std::thread::spawn(move || unsafe {
            let cache = crate::malloc_thread_cache();
            let (warm, warm_tag) = take_cached(class, map, 0).unwrap();
            put_cached(warm_tag, warm, 64, unmap);
            // As libc's startup does when BREENIX_MALLOC_STATS is set.
            count_central_entries();
            let start = central_entries();
            // As a thread's cache is before it binds, and a fork child's
            // survivor's when its thread did not own it.
            (*cache).owner.store(UNBOUND, Relaxed);
            let (p, tag) = take_cached(class, map, 0).unwrap();
            put_cached(tag, p, 64, unmap);
            let unbound = central_entries();
            (*cache).bind_to_caller();
            let shared = cache.expose_provenance();
            std::thread::spawn(move || {
                crate::CACHE_ALIAS.with(|alias| alias.set(Some(shared)));
                let (p, tag) = take_cached(class, map, 0).unwrap();
                put_cached(tag, p, 64, unmap);
                crate::CACHE_ALIAS.with(|alias| alias.set(None));
            })
            .join()
            .unwrap();
            let mismatch = central_entries();
            // The owner's warm pair stays on its cache and adds 0 to each column.
            let (p, tag) = take_cached(class, map, 0).unwrap();
            put_cached(tag, p, 64, unmap);
            let owner = central_entries();
            drain(unmap, no_discard);
            (start, unbound, mismatch, owner)
        })
        .join()
        .unwrap();
        unsafe { drain(unmap, no_discard) };
        drop(lock);
        let (start, unbound, mismatch, owner) = readings;
        let only = |reason: usize| core::array::from_fn::<u64, 6, _>(|r| u64::from(r == reason));
        for operation in [TAKE, PUT] {
            assert_eq!(central_delta(start, unbound, operation), only(UNBOUND_CACHE), "unbound, {operation}");
            assert_eq!(central_delta(unbound, mismatch, operation), only(ID_MISMATCH), "clone, {operation}");
            assert_eq!(central_delta(mismatch, owner, operation), [0; 6], "owner, {operation}");
        }
    }

    #[test]
    fn a_woken_waiter_waits_for_a_clone_that_holds_its_id() {
        let _test = TEST_LOCK.lock().unwrap();
        // A raw clone without CLONE_SETTLS shares this thread's descriptor,
        // and so takes the lock under this thread's ID.
        let id = crate::malloc_thread_id();
        let (notify, event) = std::sync::mpsc::sync_channel(0);
        let held = class(2048).unwrap();
        let (holder, entered) = hold_on_another_thread(held, move || event.recv().unwrap());
        entered.recv().unwrap();
        *crate::CONTENDED.lock().unwrap() = Some(notify);
        // The holder's release wakes this thread. Before it looks at the lock
        // again, the clone takes the lock on its fast path, with no waiter bit.
        let (clone_sent, clone_handle) = std::sync::mpsc::channel();
        *crate::AFTER_WAKE.lock().unwrap() = Some(Box::new(move || {
            let (held, entered) = std::sync::mpsc::sync_channel(0);
            let (notify, event) = std::sync::mpsc::sync_channel(0);
            let clone = std::thread::spawn(move || unsafe {
                crate::ALIAS.with(|alias| alias.set(Some(id)));
                let (p, tag) = take(class(8192).unwrap(), |len| {
                    held.send(()).unwrap();
                    // Released by this thread's next futex wait, or when the
                    // test stops waiting for one.
                    let _ = event.recv();
                    map(len)
                })
                .unwrap();
                (p.addr(), tag)
            });
            entered.recv().unwrap();
            *crate::CONTENDED.lock().unwrap() = Some(notify);
            clone_sent.send(clone).unwrap();
        }));
        let taken = unsafe { take(held, no_mapping) };
        crate::CONTENDED.lock().unwrap().take();
        let (clone_block, clone_tag) = clone_handle.recv().unwrap().join().unwrap();
        let (first, first_tag, _) = holder.join().unwrap();
        unsafe {
            put(
                clone_tag,
                ptr::with_exposed_provenance_mut(clone_block),
                unmap,
            );
            put(first_tag, ptr::with_exposed_provenance_mut(first), unmap);
        }
        // Bypassing here leaves the waiter bit unset under the clone's hold,
        // so the clone's release would wake no other sleeper.
        let (p, tag) = taken.expect("the woken waiter took the clone's hold for its own");
        assert_eq!(tag, first_tag);
        unsafe {
            put(tag, p, unmap);
            assert_eq!(drain(unmap, no_discard), 2);
        }
    }
}
