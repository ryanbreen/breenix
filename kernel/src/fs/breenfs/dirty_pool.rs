//! The dirty limit the mounts share (docs/plans/e3-page-cache.md 11.4, 11.5).
//!
//! One count of the frames dirty data holds, against `limit` and `background`
//! from `memory::dirty_limit`, and the line throttled writers wait in
//! (`sync::line`). A release of a charge wakes the oldest there, which wakes the
//! next one as it leaves. Each mount's charge ([`DirtyMount`])
//! is moved only under that mount's exclusion: an admission charges a part's
//! pages before they become dirty, and each change of the mount's dirty,
//! frozen or installed pages settles the charge to the frames they hold.
use super::super::commit_signal::{CommitSignal, WakeSignal};
use crate::fs::errno::Errno;
use crate::memory::dirty_limit::{DirtyCount, Limits, MountCharge};
use crate::sync::line::{Line, Place};
use crate::syscall::errno::ENOMEM;
use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};
use core::pin::Pin;
use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};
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
    line: Mutex<Line<Part>>,
    /// Whether a writer is in the line, for those that need no look at it.
    pub(super) waited_for: AtomicBool,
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
    /// Host checks: whether the frames charged come off `dirtyable`.
    #[cfg(test)]
    follow_charge: AtomicBool,
    /// Frames owned by a simulated checkpoint's private data copies.
    #[cfg(test)]
    checkpoint_frames: std::sync::OnceLock<Arc<AtomicU64>>,
    #[cfg(test)]
    limit_factors: std::sync::OnceLock<(u64, u64)>,
}

/// The kernel's pool, shared by the kernel's mounts.
#[cfg(not(test))]
static POOL: DirtyPool = DirtyPool::new();

#[cfg(not(test))]
type DirtyPoolRef = &'static DirtyPool;
#[cfg(test)]
type DirtyPoolRef = Arc<DirtyPool>;

/// Host checks: 40 MiB of dirtyable frames, so `limit` is 8 MiB and
/// `background` 4 MiB, the fixed budget these checks were written against.
#[cfg(test)]
pub(super) const HOST_DIRTYABLE: u64 = 10_240;

impl DirtyPool {
    const fn new() -> DirtyPool {
        DirtyPool {
            count: DirtyCount::new(),
            line: Mutex::new(Line::new()),
            waited_for: AtomicBool::new(false),
            mounts: Mutex::new(Vec::new()),
            throttle_waits: AtomicU64::new(0),
            #[cfg(test)]
            peak: AtomicU64::new(0),
            #[cfg(not(test))]
            limits: CachedLimits::new(),
            #[cfg(test)]
            dirtyable: AtomicU64::new(HOST_DIRTYABLE),
            #[cfg(test)]
            follow_charge: AtomicBool::new(false),
            #[cfg(test)]
            checkpoint_frames: std::sync::OnceLock::new(),
            #[cfg(test)]
            limit_factors: std::sync::OnceLock::new(),
        }
    }

    /// The pool a new mount charges.
    #[cfg(not(test))]
    pub(super) fn for_mount() -> Result<DirtyPoolRef, Errno> {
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
    pub(super) fn for_mount() -> Result<DirtyPoolRef, Errno> {
        Arc::try_new(DirtyPool::new()).map_err(|_| Errno(ENOMEM))
    }

    /// `limit` and `background` for the frames that could hold dirty data now.
    #[cfg(not(test))]
    pub(super) fn limits(&self) -> Limits {
        self.limits.get(&self.count)
    }

    /// Host checks: the fixed frames, less the frames charged now when the
    /// check asked to follow the charge as the kernel's `CachedLimits` does
    /// (dirty pages hold frames that are neither free nor clean cache).
    #[cfg(test)]
    pub(super) fn limits(&self) -> Limits {
        let base = self.dirtyable.load(Ordering::Acquire);
        let held = if self.follow_charge.load(Ordering::Acquire) { self.count.charged() } else { 0 };
        let copies = self.checkpoint_frames.get().map_or(0, |frames| frames.load(Ordering::Acquire));
        let mut limits = Limits::from_dirtyable(base.saturating_sub(held).saturating_sub(copies), 0);
        if let Some(&(limit_multiplier, background_divisor)) = self.limit_factors.get() {
            limits.limit = limits.limit.saturating_mul(limit_multiplier);
            limits.background /= background_divisor;
        }
        limits
    }

    #[cfg(test)]
    pub(super) fn set_limit_factors(&self, limit_multiplier: u64, background_divisor: u64) {
        assert!(limit_multiplier != 0 && background_divisor != 0);
        self.limit_factors.set((limit_multiplier, background_divisor)).unwrap();
    }

    #[cfg(test)]
    pub(super) fn fix_dirtyable(&self, frames: u64) {
        self.dirtyable.store(frames, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn follow_charge(&self, follow: bool) {
        self.follow_charge.store(follow, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn follow_checkpoint_frames(&self, frames: Arc<AtomicU64>) {
        self.checkpoint_frames.set(frames).unwrap();
    }

    /// A writer parked because its charge did not fit.
    pub(super) fn note_throttle(&self) {
        self.throttle_waits.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn throttle_waits(&self) -> u64 {
        self.throttle_waits.load(Ordering::Relaxed)
    }

    /// Charge `pages` of `mount` against `limit` (11.5), without a look at the line.
    pub(super) fn try_charge(&self, mount: &DirtyMount, pages: u64, limit: u64) -> bool {
        let charged = self.count.try_charge(&mount.charge, pages, limit).is_ok();
        #[cfg(test)]
        self.peak.fetch_max(self.count.charged(), Ordering::AcqRel);
        charged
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

    /// A writer whose charge of `pages` did not fit asks each mount that holds
    /// dirty pages to freeze (the page daemon's request of 11.4): its worker
    /// freezes the open generation if it holds any and the charge still does
    /// not fit.
    pub(super) fn ask_all(&self, pages: u64) {
        let mounts = self.mounts.lock();
        for mount in mounts.iter().filter_map(Weak::upgrade) {
            if mount.charge.charged() != 0 {
                mount.ask(pages);
                mount.signal.worker.wake();
            }
        }
    }

    /// Charge as `try_charge` does, in the order in which the writers came: one
    /// that finds others in the line charges only what fits beside what they
    /// want. A writer whose charge does not fit is in the line from then on, and
    /// leaves it by its [`Turn`].
    pub(super) fn charge(&self, mount: &DirtyMount, pages: u64, limit: u64, place: Pin<&Place<Part>>) -> bool {
        if !self.waited_for.load(Ordering::SeqCst) && self.try_charge(mount, pages, limit) {
            return true;
        }
        let mut line = self.line.lock();
        line.join(place);
        self.waited_for.store(true, Ordering::SeqCst);
        // Either a release sees this writer, or the charge sees the release.
        fence(Ordering::SeqCst);
        let ahead: u64 = line.older(&place).map(|part| part.pages).sum();
        let charged = (ahead == 0 || self.count.charged().saturating_add(pages).saturating_add(ahead) <= limit)
            && self.try_charge(mount, pages, limit);
        drop(line);
        if charged {
            self.leave(&place);
        }
        charged
    }

    /// The writer waits no longer. The next one looks whether it fits.
    fn leave(&self, place: &Place<Part>) {
        let mut line = self.line.lock();
        if line.leave(place) {
            self.wake_oldest(&line);
        }
    }

    /// A charge was released.
    fn released(&self) {
        fence(Ordering::SeqCst);
        if self.waited_for.load(Ordering::SeqCst) {
            self.wake_oldest(&self.line.lock());
        }
    }

    fn wake_oldest(&self, line: &Line<Part>) {
        match line.iter().next() {
            Some(oldest) => oldest.room.wake(),
            None => self.waited_for.store(false, Ordering::SeqCst),
        }
    }
}

/// What a writer asks for, and where it sleeps until it is its turn.
pub(super) struct Part {
    pages: u64,
    pub(super) room: WakeSignal,
}

impl Part {
    pub(super) fn new(pages: u64) -> Part {
        Part { pages, room: WakeSignal::new() }
    }
}

/// A writer's stay in the line, however it ends: a killed writer, or one whose
/// mount refused it, does not hold those behind it.
pub(super) struct Turn<'a> {
    pool: DirtyPoolRef,
    place: Pin<&'a Place<Part>>,
}

impl<'a> Turn<'a> {
    pub(super) fn new(pool: &DirtyPoolRef, place: Pin<&'a Place<Part>>) -> Turn<'a> {
        Turn { pool: DirtyPoolRef::clone(pool), place }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.pool.leave(&self.place);
    }
}

/// One mount's share of the pool.
pub(super) struct DirtyMount {
    pub(super) charge: MountCharge,
    pool: DirtyPoolRef,
    signal: Arc<CommitSignal>,
    /// The most frames for which a throttled writer asked this mount to
    /// freeze, or 0; its worker takes it.
    asked: AtomicU64,
}

impl DirtyMount {
    pub(super) fn new(pool: DirtyPoolRef, signal: Arc<CommitSignal>) -> Result<Arc<DirtyMount>, Errno> {
        let mount = Arc::try_new(DirtyMount {
            charge: MountCharge::new(),
            pool,
            signal,
            asked: AtomicU64::new(0),
        })
        .map_err(|_| Errno(ENOMEM))?;
        let mut mounts = mount.pool.mounts.lock();
        mounts.retain(|entry| entry.strong_count() != 0);
        mounts.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        mounts.push(Arc::downgrade(&mount));
        drop(mounts);
        Ok(mount)
    }

    pub(super) fn pool(&self) -> &DirtyPoolRef {
        &self.pool
    }

    /// Move this mount's charge to `held` frames. The caller holds the
    /// mount's exclusion. A release wakes the throttled writer that is next.
    pub(super) fn settle(&self, held: u64) {
        if self.pool.count.settle(&self.charge, held) {
            self.pool.released();
        }
        #[cfg(test)]
        self.pool.peak.fetch_max(self.pool.count.charged(), Ordering::AcqRel);
    }

    /// Take a throttled writer's ask: the frames it wants, or 0 when none
    /// asked or they fit by now. The release that made the room woke the
    /// writer, and a freeze for it would put a few pages on the disk with the
    /// flushes of a whole generation.
    pub(super) fn take_ask(&self) -> u64 {
        match self.asked.swap(0, Ordering::AcqRel) {
            pages if self.pool.count.charged().saturating_add(pages) > self.pool.limits().limit => pages,
            _ => 0,
        }
    }

    /// Ask this mount to freeze for `pages`: a throttled writer, or a pass
    /// that was refused, for the one that retries it.
    pub(super) fn ask(&self, pages: u64) {
        self.asked.fetch_max(pages, Ordering::AcqRel);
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
