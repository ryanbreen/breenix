//! The dirty limit the mounts share (docs/plans/e3-page-cache.md 11.4, 11.5).
//!
//! One count of the frames dirty data holds, against `limit` and `background`
//! from `memory::dirty_limit`, the queue throttled writers wait in, and the
//! channel a release of a charge wakes. Each mount's charge ([`DirtyMount`])
//! is moved only under that mount's exclusion: an admission charges a part's
//! pages before they become dirty, and each change of the mount's dirty,
//! frozen or installed pages settles the charge to the frames they hold.
use super::super::commit_signal::{CommitSignal, WakeSignal};
use crate::fs::errno::Errno;
use crate::memory::dirty_limit::{ArrivalQueue, DirtyCount, Limits, MountCharge, StoreCharge};
use crate::syscall::errno::ENOMEM;
use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
// The registry's sections are a few pointer reads, not taken in hard IRQ.
#[cfg(not(test))]
use crate::sync::SpinLock as Mutex;
/// Host checks: the kernel's SpinLock raises the preemption depth, which the
/// host does not model; the registry takes a host mutex instead.
#[cfg(test)]
struct Mutex<T>(std::sync::Mutex<T>);
#[cfg(test)]
impl<T> Mutex<T> {
    const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap()
    }
}

pub(super) struct DirtyPool {
    pub(super) count: DirtyCount,
    pub(super) queue: ArrivalQueue,
    /// Woken by each release of a charge and each departure from the
    /// queue: what a throttled writer waits on.
    pub(super) progress: WakeSignal,
    /// Each mount's charge, so a throttled writer can ask each mount that
    /// holds dirty pages to freeze, and a mount can learn its share of
    /// `background`.
    mounts: Mutex<Vec<Weak<DirtyMount>>>,
    throttle_waits: AtomicU64,
    /// Host checks: the most frames charged at once.
    #[cfg(test)]
    peak: AtomicU64,
    #[cfg(not(test))]
    limits: CachedLimits,
    /// Host checks: the frames that could hold dirty data, fixed by the
    /// check, so `limit` and `background` are constants of the fixture.
    #[cfg(test)]
    dirtyable: AtomicU64,
}

/// The kernel's pool, shared by the kernel's mounts.
#[cfg(not(test))]
static POOL: DirtyPool = DirtyPool::new();

/// Host checks: 40 MiB of dirtyable frames, so `limit` is 8 MiB and
/// `background` 4 MiB, the fixed budget these checks were written against.
#[cfg(test)]
pub(super) const HOST_DIRTYABLE: u64 = 10_240;

impl DirtyPool {
    const fn new() -> DirtyPool {
        DirtyPool {
            count: DirtyCount::new(),
            queue: ArrivalQueue::new(),
            progress: WakeSignal::new(),
            mounts: Mutex::new(Vec::new()),
            throttle_waits: AtomicU64::new(0),
            #[cfg(test)]
            peak: AtomicU64::new(0),
            #[cfg(not(test))]
            limits: CachedLimits::new(),
            #[cfg(test)]
            dirtyable: AtomicU64::new(HOST_DIRTYABLE),
        }
    }

    /// The pool a new mount charges.
    #[cfg(not(test))]
    pub(super) fn for_mount() -> Result<&'static DirtyPool, Errno> {
        Ok(&POOL)
    }

    /// The pool the kernel's mounts charge.
    #[cfg(not(test))]
    pub(super) fn kernel() -> &'static DirtyPool {
        &POOL
    }

    /// Host checks: each mount has a pool of its own unless a check shares
    /// one between mounts (`measurement::share_dirty_pool`).
    #[cfg(test)]
    pub(super) fn for_mount() -> Result<&'static DirtyPool, Errno> {
        let pool = alloc::boxed::Box::try_new(DirtyPool::new()).map_err(|_| Errno(ENOMEM))?;
        Ok(alloc::boxed::Box::leak(pool))
    }

    /// `limit` and `background` for the frames that could hold dirty data now.
    #[cfg(not(test))]
    pub(super) fn limits(&self) -> Limits {
        self.limits.get(&self.count)
    }

    #[cfg(test)]
    pub(super) fn limits(&self) -> Limits {
        Limits::from_dirtyable(self.dirtyable.load(Ordering::Acquire), 0)
    }

    #[cfg(test)]
    pub(super) fn fix_dirtyable(&self, frames: u64) {
        self.dirtyable.store(frames, Ordering::Release);
    }

    /// A writer parked because its charge did not fit.
    pub(super) fn note_throttle(&self) {
        self.throttle_waits.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn throttle_waits(&self) -> u64 {
        self.throttle_waits.load(Ordering::Relaxed)
    }

    /// Charge `pages` of `mount` against `limit` (11.5).
    pub(super) fn try_charge(&self, mount: &DirtyMount, pages: u64, limit: u64) -> bool {
        let charged = self.count.try_charge(&mount.charge, pages, limit).is_ok();
        #[cfg(test)]
        self.peak.fetch_max(self.count.charged(), Ordering::AcqRel);
        charged
    }

    /// Charge `pages` of `mount` without the check: a mapped admission, whose
    /// progress is what releases the charges of the pages it stages (E3-8b).
    pub(super) fn charge_unchecked(&self, mount: &DirtyMount, pages: u64) {
        self.count.charge_unchecked(&mount.charge, pages);
        #[cfg(test)]
        self.peak.fetch_max(self.count.charged(), Ordering::AcqRel);
    }

    #[cfg(test)]
    pub(super) fn peak(&self) -> u64 {
        self.peak.load(Ordering::Acquire)
    }

    /// How many mounts hold dirty pages, at least 1: `background` is shared
    /// between them.
    pub(super) fn writers(&self) -> u64 {
        let mounts = self.mounts.lock();
        let writers = mounts
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|mount| mount.charge.charged() != 0)
            .count() as u64;
        writers.max(1)
    }

    /// A throttled writer asks each mount that holds dirty pages to freeze
    /// (the page daemon's request of 11.4): its worker freezes the open
    /// generation if it holds any.
    pub(super) fn ask_all(&self) {
        let mounts = self.mounts.lock();
        for mount in mounts.iter().filter_map(Weak::upgrade) {
            if mount.charge.charged() != 0 {
                mount.asked.store(true, Ordering::Release);
                mount.signal.worker.wake();
            }
        }
    }
}

/// A throttled writer's place in the pool's queue. Dropped before its charge
/// fit (the writer was killed, or its mount refused it), it leaves the queue,
/// so the writers behind it are not held.
pub(super) struct QueueTicket {
    pool: &'static DirtyPool,
    ticket: u64,
}

impl QueueTicket {
    /// Queue behind the writers already waiting; no ticket while the queue is full.
    pub(super) fn enter(pool: &'static DirtyPool) -> Option<QueueTicket> {
        pool.queue.enter().map(|ticket| QueueTicket { pool, ticket })
    }

    /// Whether this writer is the head, the one that may charge.
    pub(super) fn turn(&self) -> bool {
        self.pool.queue.turn(self.ticket)
    }

    /// The head's charge fit: the next writer becomes the head.
    pub(super) fn depart(self) {
        self.pool.queue.depart(self.ticket);
        self.pool.progress.wake();
        core::mem::forget(self);
    }
}

impl Drop for QueueTicket {
    fn drop(&mut self) {
        self.pool.queue.leave(self.ticket);
        self.pool.progress.wake();
    }
}

/// One mount's share of the pool.
pub(super) struct DirtyMount {
    pub(super) charge: MountCharge,
    pool: &'static DirtyPool,
    signal: Arc<CommitSignal>,
    /// A throttled writer asked this mount to freeze; its worker takes it.
    asked: AtomicBool,
    /// The mount's cache frames that hold stores through shared writable
    /// mappings (`StoreCharge`, docs/plans/e3-page-cache.md 11.5, E3-8b).
    mapped: AtomicU64,
    /// The mount latched read-only: its pages leave the count (11.5), so a
    /// store fault no longer charges.
    latched: AtomicBool,
    /// The mount's last mapped admission was refused for space: until one
    /// reserves space again, its mapped frames leave the count, since no
    /// release can come from an admission the volume refuses (E3-8b).
    refused: AtomicBool,
}

impl DirtyMount {
    pub(super) fn new(pool: &'static DirtyPool, signal: Arc<CommitSignal>) -> Result<Arc<DirtyMount>, Errno> {
        let mount = Arc::try_new(DirtyMount {
            charge: MountCharge::new(),
            pool,
            signal,
            asked: AtomicBool::new(false),
            mapped: AtomicU64::new(0),
            latched: AtomicBool::new(false),
            refused: AtomicBool::new(false),
        })
        .map_err(|_| Errno(ENOMEM))?;
        let mut mounts = pool.mounts.lock();
        mounts.retain(|entry| entry.strong_count() != 0);
        mounts.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        mounts.push(Arc::downgrade(&mount));
        Ok(mount)
    }

    pub(super) fn pool(&self) -> &'static DirtyPool {
        self.pool
    }

    /// Move this mount's charge to `held` frames. The caller holds the
    /// mount's exclusion. A release wakes the throttled writers.
    pub(super) fn settle(&self, held: u64) {
        if self.pool.count.settle(&self.charge, held) {
            self.pool.progress.wake();
        }
        #[cfg(test)]
        self.pool.peak.fetch_max(self.pool.count.charged(), Ordering::AcqRel);
    }

    /// Whether a throttled writer asked this mount to freeze; clears it.
    pub(super) fn take_ask(&self) -> bool {
        self.asked.swap(false, Ordering::AcqRel)
    }

    /// Whether a throttled writer asked this mount to freeze, leaving the
    /// ask for the freeze to take.
    pub(super) fn asked(&self) -> bool {
        self.asked.load(Ordering::Acquire)
    }

    /// The mount's cache frames that hold mapped stores (E3-8b).
    pub(super) fn mapped(&self) -> u64 {
        self.mapped.load(Ordering::Acquire)
    }

    /// The mapped frames the mount's charge holds: 0 while it is latched or
    /// its mapped admission stands refused for space (E3-8b).
    pub(super) fn mapped_charged(&self) -> u64 {
        if self.charges_stores() { self.mapped() } else { 0 }
    }

    fn charges_stores(&self) -> bool {
        !self.latched.load(Ordering::Acquire) && !self.refused.load(Ordering::Acquire)
    }

    /// The mount latched read-only: store faults stop charging (11.5).
    pub(super) fn latch(&self) {
        self.latched.store(true, Ordering::Release);
    }

    /// A mapped admission was refused for space (`true`), or reserved space
    /// again (`false`). The caller settles under the mount's exclusion.
    pub(super) fn refuse_mapped(&self, refused: bool) {
        self.refused.store(refused, Ordering::Release);
    }

    /// Keep an ask a refused pass took, for the pass that retries it.
    pub(super) fn ask(&self) {
        self.asked.store(true, Ordering::Release);
    }
}

/// A store fault charges its frame at once, without the check, and the
/// mount's settle keeps that charge while the frame holds the store
/// (docs/plans/e3-page-cache.md 11.5, E3-8b). A cleaned frame's charge goes
/// at the next settle, which runs under the mount's exclusion: releasing it
/// here could race that settle under its count. A latched mount's frames are not
/// charged, nor are a mount's while its mapped admission stands refused for space.
impl StoreCharge for DirtyMount {
    fn stored(&self, pages: u64) {
        self.mapped.fetch_add(pages, Ordering::AcqRel);
        if self.charges_stores() {
            self.pool.count.charge_unchecked(&self.charge, pages);
            #[cfg(test)]
            self.pool.peak.fetch_max(self.pool.count.charged(), Ordering::AcqRel);
        }
    }

    fn cleaned(&self, pages: u64) {
        let _ = self.mapped.fetch_update(Ordering::AcqRel, Ordering::Acquire, |held| Some(held.saturating_sub(pages)));
    }
}

impl Drop for DirtyMount {
    fn drop(&mut self) {
        // A mount that leaves keeps no charge.
        self.settle(0);
    }
}

/// The kernel's limits, recomputed at most once a millisecond: an admission
/// runs for each write(), and the free count reads each CPU's frame cache.
#[cfg(not(test))]
struct CachedLimits {
    limit: AtomicU64,
    background: AtomicU64,
    at_ns: AtomicU64,
}

#[cfg(not(test))]
impl CachedLimits {
    const REFRESH_NS: u64 = 1_000_000;

    const fn new() -> CachedLimits {
        CachedLimits {
            limit: AtomicU64::new(0),
            background: AtomicU64::new(0),
            at_ns: AtomicU64::new(0),
        }
    }

    fn get(&self, count: &DirtyCount) -> Limits {
        let now = super::super::commit_signal::monotonic_ns();
        let at = self.at_ns.load(Ordering::Acquire);
        if at != 0 && now.saturating_sub(at) < Self::REFRESH_NS {
            return Limits {
                limit: self.limit.load(Ordering::Relaxed),
                background: self.background.load(Ordering::Relaxed),
            };
        }
        // dirtyable = free frames + clean cache frames (11.4). The LRU lists
        // hold the resident cache pages, dirty ones too, so the frames
        // dirty data holds are taken off them.
        let free: u64 = crate::memory::frame_allocator::zone_stats()
            .iter()
            .map(|zone| zone.free + zone.cached)
            .sum();
        let cached: u64 = crate::memory::file_map::lru_lengths()
            .iter()
            .flatten()
            .map(|&pages| pages as u64)
            .sum();
        let limits = Limits::from_dirtyable(free, cached.saturating_sub(count.charged()));
        self.limit.store(limits.limit, Ordering::Relaxed);
        self.background.store(limits.background, Ordering::Relaxed);
        self.at_ns.store(now.max(1), Ordering::Release);
        limits
    }
}
