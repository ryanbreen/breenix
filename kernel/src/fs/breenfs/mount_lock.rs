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

pub struct MountLock<T> {
    inner: SleepLock<T>,
    // Host checks: whether the I7 guard counts this lock's holders. The
    // device's PublishToken (vfs.rs) is built on this lock and is not one.
    #[cfg(test)]
    counted: bool,
}

#[must_use]
pub struct MountGuard<'a, T> {
    // Dropped first: the exclusion is released before the custody below.
    inner: SleepGuard<'a, T>,
    #[cfg(test)]
    lock: &'a MountLock<T>,
    #[cfg(not(test))]
    io_custody: Option<crate::task::thread::KillCustody>,
}

impl<T> MountGuard<'_, T> {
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
            #[cfg(test)]
            counted: false,
        }
    }

    pub fn lock(&self) -> MountGuard<'_, T> {
        #[cfg(test)]
        self.observe_attempt();
        let inner = self.inner.lock();
        self.guard(inner)
    }

    /// Use only before taking on work that needs to reacquire this lock to finish.
    pub fn lock_interruptible(&self) -> Result<MountGuard<'_, T>, Errno> {
        #[cfg(test)]
        self.observe_attempt();
        let inner = self.inner.lock_interruptible().map_err(|_| Errno(EINTR))?;
        Ok(self.guard(inner))
    }

    pub fn try_lock(&self) -> Option<MountGuard<'_, T>> {
        #[cfg(test)]
        self.observe_attempt();
        let inner = self.inner.try_lock()?;
        Some(self.guard(inner))
    }

    #[cfg(test)]
    fn observe_attempt(&self) {
        super::preempt::context::observe(
            super::preempt::context::Event::MountAttempt(self as *const Self as usize),
        );
    }

    fn guard<'a>(&'a self, inner: SleepGuard<'a, T>) -> MountGuard<'a, T> {
        #[cfg(test)]
        if self.counted {
            HELD.with(|held| held.set(held.get() + 1));
        }
        #[cfg(test)]
        super::preempt::context::observe(super::preempt::context::Event::Acquire(self as *const Self as usize));
        MountGuard {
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
