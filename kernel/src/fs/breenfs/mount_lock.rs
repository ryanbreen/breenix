//! Mount exclusion that sleeps when contended (E24 coordinator ledger 309, C1).
//!
//! A mount's holder reads nodes and data through the buffer cache. Under a
//! spin lock its contenders would keep their CPUs with preemption disabled
//! while the holder waits for a device (ext2's #728), so contenders park
//! instead. Since E2.6a (docs/plans/e2-sleepable-contexts.md §8) the
//! exclusion is a `sync::SleepLock`, which parks through `park::wait` and
//! spins only where the context cannot sleep. Holding it changes no
//! preemption count. What stays here is BreenFS's own: the kill custody an
//! admitted edit takes, and the host checks' I7 guard instrumentation.
use crate::sync::{SleepGuard, SleepLock};
use crate::{fs::errno::Errno, syscall::errno::EINTR};
use core::ops::{Deref, DerefMut};

#[cfg(all(not(test), feature = "profile"))]
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[cfg(all(not(test), feature = "profile"))]
struct Profile {
    worker: AtomicUsize,
    owner: AtomicUsize,
    totals: [(AtomicU64, AtomicU64); 5],
}

#[cfg(all(not(test), feature = "profile"))]
impl Profile {
    fn new() -> Self {
        Self {
            worker: AtomicUsize::new(0),
            owner: AtomicUsize::new(0),
            totals: [const { (AtomicU64::new(0), AtomicU64::new(0)) }; 5],
        }
    }
}

#[cfg(all(not(test), feature = "profile"))]
struct ProfileOwner<'a>(&'a AtomicUsize);

#[cfg(all(not(test), feature = "profile"))]
impl Drop for ProfileOwner<'_> {
    fn drop(&mut self) {
        self.0.store(0, Ordering::Release);
    }
}


pub struct MountLock<T> {
    inner: SleepLock<T>,
    #[cfg(all(not(test), feature = "profile"))]
    profile: Profile,
    // Host checks: whether the I7 guard counts this lock's holders. The
    // device's PublishToken (vfs.rs) is built on this lock and is not one.
    #[cfg(test)]
    counted: bool,
}

#[must_use]
pub struct MountGuard<'a, T> {
    // Dropped first: the exclusion is released before the custody below.
    #[cfg(all(not(test), feature = "profile"))]
    owner: ProfileOwner<'a>,
    inner: SleepGuard<'a, T>,
    #[cfg(test)]
    lock: &'a MountLock<T>,
    #[cfg(not(test))]
    io_custody: Option<crate::task::thread::KillCustody>,
}

impl<T> MountGuard<'_, T> {
    #[cfg(all(not(test), feature = "profile"))]
    pub(super) fn profile_materialize(&self) -> usize {
        self.owner.0.swap(3, Ordering::AcqRel)
    }

    #[cfg(all(not(test), feature = "profile"))]
    pub(super) fn profile_restore(&self, previous: usize) {
        self.owner.0.store(previous, Ordering::Release);
    }

    /// An admitted edit can need another metadata read after its first change.
    /// Let the edit finish before a pending kill unwinds the syscall.
    pub(super) fn protect_edit(&mut self) -> Result<(), Errno> {
        #[cfg(not(test))]
        {
            if crate::task::thread::current_wait_must_unwind() {
                return Err(Errno(EINTR));
            }
            self.io_custody = Some(crate::task::thread::KillCustody::try_enter().ok_or(Errno(EINTR))?);
        }
        Ok(())
    }
}

impl<T> MountLock<T> {
    /// A mount's state lock. The mount locks share one validator class, this
    /// constructor's call site.
    pub fn new(value: T) -> Self {
        Self {
            inner: SleepLock::new(value),
            #[cfg(all(not(test), feature = "profile"))]
            profile: Profile::new(),
            #[cfg(test)]
            counted: true,
        }
    }

    /// The same sleeping exclusion for a lock that is not a mount lock (the
    /// device's PublishToken, E2 design 7.3a): the host I7 guard does not
    /// count its holders, and the validator gives it a class of its own.
    pub fn uncounted(value: T) -> Self {
        Self {
            inner: SleepLock::new(value),
            #[cfg(all(not(test), feature = "profile"))]
            profile: Profile::new(),
            #[cfg(test)]
            counted: false,
        }
    }

    pub fn lock(&self) -> MountGuard<'_, T> {
        let inner = self.inner.lock();
        self.guard(inner)
    }

    /// Use only before taking on work that needs to reacquire this lock to finish.
    pub fn lock_interruptible(&self) -> Result<MountGuard<'_, T>, Errno> {
        let inner = self.inner.lock_interruptible().map_err(|_| Errno(EINTR))?;
        Ok(self.guard(inner))
    }

    #[cfg(all(not(test), feature = "profile"))]
    pub(super) fn profile_worker(&self, thread: usize) {
        self.profile.worker.store(thread, Ordering::Release);
    }

    #[cfg(all(not(test), feature = "profile"))]
    pub(super) fn profile_foreground(&self) -> Result<MountGuard<'_, T>, Errno> {
        let start = super::commit_signal::monotonic_ns();
        let owner = self.profile.owner.load(Ordering::Acquire);
        let class = if owner != 0 {
            owner
        } else {
            usize::from(self.inner.is_locked()) * 4
        };
        let result = self.lock_interruptible();
        let elapsed = super::commit_signal::monotonic_ns().saturating_sub(start);
        let (count, ns) = &self.profile.totals[class];
        count.fetch_add(1, Ordering::Relaxed);
        ns.fetch_add(elapsed, Ordering::Relaxed);
        result
    }

    #[cfg(all(not(test), feature = "profile"))]
    pub(super) fn profile_report(&self, mount: usize, text: &mut impl core::fmt::Write) -> core::fmt::Result {
        for (name, (count, ns)) in ["initially-free", "foreground", "commit-worker", "materialize", "transition"]
            .into_iter().zip(&self.profile.totals)
        {
            writeln!(text, "mount_lock mount={mount} holder={name} count={} total_ns={}",
                count.load(Ordering::Relaxed), ns.load(Ordering::Relaxed))?;
        }
        Ok(())
    }

    pub fn try_lock(&self) -> Option<MountGuard<'_, T>> {
        let inner = self.inner.try_lock()?;
        Some(self.guard(inner))
    }

    fn guard<'a>(&'a self, inner: SleepGuard<'a, T>) -> MountGuard<'a, T> {
        #[cfg(test)]
        if self.counted {
            HELD.with(|held| held.set(held.get() + 1));
        }
        #[cfg(test)]
        super::preempt::context::observe(super::preempt::context::Event::Acquire(self as *const Self as usize));
        #[cfg(all(not(test), feature = "profile"))]
        let owner = {
            let worker = self.profile.worker.load(Ordering::Acquire);
            let class = if worker != 0 && worker == super::node_cache::thread_token() { 2 } else { 1 };
            self.profile.owner.store(class, Ordering::Release);
            ProfileOwner(&self.profile.owner)
        };
        MountGuard {
            #[cfg(all(not(test), feature = "profile"))]
            owner,
            inner,
            #[cfg(test)]
            lock: self,
            #[cfg(not(test))]
            io_custody: None,
        }
    }

    /// Host checks: contended acquisitions that parked.
    #[cfg(test)]
    pub fn parks(&self) -> u64 {
        self.inner.parks()
    }
}

// Host checks: the MountLock guards this thread holds, counted where the
// Acquire and Release events are observed (the I7 guard, design §8 E2.5).
#[cfg(test)]
std::thread_local! {
    static HELD: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}

/// Host checks: how many MountLock guards the current thread holds.
#[cfg(test)]
pub fn held_by_current_thread() -> u32 {
    HELD.with(core::cell::Cell::get)
}

impl<T> Deref for MountGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        #[cfg(test)]
        super::preempt::context::observe(super::preempt::context::Event::Access(self.lock as *const MountLock<T> as usize));
        &self.inner
    }
}

impl<T> DerefMut for MountGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        #[cfg(test)]
        super::preempt::context::observe(super::preempt::context::Event::Access(self.lock as *const MountLock<T> as usize));
        &mut self.inner
    }
}

// Host checks: the guard leaves the I7 count before the exclusion is
// released, the order the Release event had before E2.6a.
#[cfg(test)]
impl<T> Drop for MountGuard<'_, T> {
    fn drop(&mut self) {
        super::preempt::context::observe(super::preempt::context::Event::Release(self.lock as *const MountLock<T> as usize));
        if self.lock.counted {
            HELD.with(|held| held.set(held.get() - 1));
        }
    }
}
