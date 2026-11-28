//! The spinning lock types: `SpinLock<T>` and `IrqSpinLock<T>` (E2.6a,
//! docs/plans/e2-sleepable-contexts.md §4.1).
//!
//! Our own design, from the E2 plan and the lock chapters of Arpaci-Dusseau,
//! *Operating Systems: Three Easy Pieces* ("Locks"). This file has no kernel
//! dependencies: the kernel binds [`LockCpu`] to the per-CPU preemption count
//! and the interrupt mask in `sync`, and `tools/sync-host-tests` drives this
//! same code against a model CPU.
//!
//! # What each acquisition does
//!
//! | Type | Acquire | Release |
//! |---|---|---|
//! | [`SpinLock`] | raise the depth, then spin | unlock, then lower the depth |
//! | [`IrqSpinLock`] | mask, raise the depth, then spin | unlock, lower, then restore the mask |
//!
//! Raising the depth keeps the holder on its CPU, so a contender on the same
//! CPU cannot spin against a preempted holder (#1394's class). The
//! `IrqSpinLock` release unlocks before it restores the interrupt state, as
//! `IrqSafeMutex` did, so a release cannot be interrupted with the lock still
//! held.
//!
//! # Before per-CPU state exists (§8, E2.6)
//!
//! Some locks are taken before this CPU's per-CPU area is installed, where
//! there is one CPU, no scheduler and no depth to raise. A guard then masks as
//! usual but leaves the depth alone ([`LockCpu::depth_ready`]). Each guard
//! records whether it raised the depth, and its release lowers it only if it
//! did, so a lock taken before per-CPU init and released after it cannot
//! underflow the count.

use super::validator::Kind;
use core::{
    cell::UnsafeCell,
    hint::spin_loop,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    panic::Location,
    sync::atomic::{AtomicBool, AtomicU16, Ordering},
};

/// A lock's validator class: the site that constructed it, so a static is its
/// own class and a field of a type is one class shared by its instances
/// (§4.2).
pub struct Class {
    site: &'static Location<'static>,
    /// The validator's index for this class, once registered; 0 before.
    id: AtomicU16,
}

impl Class {
    /// The class of the lock constructed at the caller.
    #[track_caller]
    pub const fn here() -> Self {
        Self { site: Location::caller(), id: AtomicU16::new(0) }
    }

    pub fn site(&self) -> &'static Location<'static> {
        self.site
    }

    pub(super) fn cached_id(&self) -> u16 {
        self.id.load(Ordering::Relaxed)
    }

    pub(super) fn cache_id(&self, id: u16) {
        self.id.store(id, Ordering::Relaxed);
    }
}

/// The CPU facts the spinning locks need, bound by the kernel and by the host
/// model. Each is about the current CPU.
pub trait LockCpu {
    /// The saved interrupt state an `IrqSpinLock` restores.
    type Mask;
    /// This CPU's per-CPU state is installed, so its depth can be raised.
    fn depth_ready() -> bool;
    /// Take one preemption level.
    fn raise();
    /// Release one level after a [`SpinLock`] section, completing whatever
    /// work the raised depth deferred.
    fn lower();
    /// Release one level after an [`IrqSpinLock`] section. The section ran
    /// with interrupts masked, so no interrupt deferred work inside it.
    fn lower_masked();
    /// Save the local interrupt state and mask local interrupts.
    #[track_caller]
    fn mask() -> Self::Mask;
    /// Restore the interrupt state `mask` saved.
    fn restore(mask: &Self::Mask);
    /// Check a guard's saved state before restoring it after release.
    #[inline(always)]
    fn check_irq_restore(_class: &Class, _mask: &Self::Mask) {}
    /// The validator: `class` was acquired at `site` (§4.2). A no-op where
    /// the validator does not run.
    fn acquired(class: &Class, kind: Kind, site: &'static Location<'static>);
    /// The validator: `class` is about to be released.
    fn released(class: &Class, kind: Kind);
}

/// The exclusion both spinning types share.
struct RawSpin(AtomicBool);

impl RawSpin {
    const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    fn try_lock(&self) -> bool {
        self.0.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok()
    }

    fn lock(&self) {
        while self.0.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            while self.0.load(Ordering::Relaxed) {
                spin_loop();
            }
        }
    }

    fn unlock(&self) {
        self.0.store(false, Ordering::Release);
    }

    fn is_locked(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Raise the depth if this CPU has one; the guard remembers whether it did.
fn raise<C: LockCpu>() -> bool {
    let ready = C::depth_ready();
    if ready {
        C::raise();
    }
    ready
}

/// A guard stays on the CPU that took it: its release lowers that CPU's depth
/// and restores that CPU's mask. This marker keeps guards from being sent.
pub(super) type NotSend = PhantomData<*const ()>;

// ------------------------------------------------------------------ SpinLock

/// A spin lock that raises the preemption depth while held. For short
/// sections not taken in hard IRQ.
pub struct SpinLock<T, C: LockCpu> {
    raw: RawSpin,
    class: Class,
    value: UnsafeCell<T>,
    cpu: PhantomData<fn() -> C>,
}

// One guard at a time has the value.
unsafe impl<T: Send, C: LockCpu> Sync for SpinLock<T, C> {}
unsafe impl<T: Send, C: LockCpu> Send for SpinLock<T, C> {}

impl<T, C: LockCpu> SpinLock<T, C> {
    #[track_caller]
    pub const fn new(value: T) -> Self {
        Self { raw: RawSpin::new(), class: Class::here(), value: UnsafeCell::new(value), cpu: PhantomData }
    }

    #[track_caller]
    pub fn lock(&self) -> SpinLockGuard<'_, T, C> {
        let raised = raise::<C>();
        self.raw.lock();
        C::acquired(&self.class, Kind::Spin, Location::caller());
        SpinLockGuard { lock: self, raised, not_send: PhantomData }
    }

    #[track_caller]
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T, C>> {
        let raised = raise::<C>();
        if !self.raw.try_lock() {
            if raised {
                C::lower();
            }
            return None;
        }
        C::acquired(&self.class, Kind::Spin, Location::caller());
        Some(SpinLockGuard { lock: self, raised, not_send: PhantomData })
    }

    pub fn is_locked(&self) -> bool {
        self.raw.is_locked()
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }

    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }

    pub fn class(&self) -> &Class {
        &self.class
    }
}

#[must_use]
pub struct SpinLockGuard<'a, T, C: LockCpu> {
    lock: &'a SpinLock<T, C>,
    raised: bool,
    not_send: NotSend,
}

unsafe impl<T: Sync, C: LockCpu> Sync for SpinLockGuard<'_, T, C> {}

impl<T, C: LockCpu> Deref for SpinLockGuard<'_, T, C> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: a live guard is the lock's only holder.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T, C: LockCpu> DerefMut for SpinLockGuard<'_, T, C> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: a live guard is the lock's only holder.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T, C: LockCpu> Drop for SpinLockGuard<'_, T, C> {
    fn drop(&mut self) {
        C::released(&self.lock.class, Kind::Spin);
        self.lock.raw.unlock();
        if self.raised {
            C::lower();
        }
    }
}

// --------------------------------------------------------------- IrqSpinLock

/// A spin lock that masks local interrupts and raises the preemption depth
/// while held. For sections shared with hard IRQ.
pub struct IrqSpinLock<T, C: LockCpu> {
    raw: RawSpin,
    class: Class,
    value: UnsafeCell<T>,
    cpu: PhantomData<fn() -> C>,
}

unsafe impl<T: Send, C: LockCpu> Sync for IrqSpinLock<T, C> {}
unsafe impl<T: Send, C: LockCpu> Send for IrqSpinLock<T, C> {}

impl<T, C: LockCpu> IrqSpinLock<T, C> {
    #[track_caller]
    pub const fn new(value: T) -> Self {
        Self { raw: RawSpin::new(), class: Class::here(), value: UnsafeCell::new(value), cpu: PhantomData }
    }

    #[inline(always)]
    #[track_caller]
    pub fn lock(&self) -> IrqSpinLockGuard<'_, T, C> {
        let mask = C::mask();
        let raised = raise::<C>();
        self.raw.lock();
        C::acquired(&self.class, Kind::IrqSpin, Location::caller());
        IrqSpinLockGuard { lock: self, mask, raised, not_send: PhantomData }
    }

    #[inline(always)]
    #[track_caller]
    pub fn try_lock(&self) -> Option<IrqSpinLockGuard<'_, T, C>> {
        let mask = C::mask();
        let raised = raise::<C>();
        if !self.raw.try_lock() {
            if raised {
                C::lower_masked();
            }
            C::restore(&mask);
            return None;
        }
        C::acquired(&self.class, Kind::IrqSpin, Location::caller());
        Some(IrqSpinLockGuard { lock: self, mask, raised, not_send: PhantomData })
    }

    pub fn is_locked(&self) -> bool {
        self.raw.is_locked()
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }

    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }

    pub fn class(&self) -> &Class {
        &self.class
    }
}

/// Releases the lock, then the depth, then restores the interrupt state.
#[must_use]
pub struct IrqSpinLockGuard<'a, T, C: LockCpu> {
    lock: &'a IrqSpinLock<T, C>,
    mask: C::Mask,
    raised: bool,
    not_send: NotSend,
}

unsafe impl<T: Sync, C: LockCpu> Sync for IrqSpinLockGuard<'_, T, C> where C::Mask: Sync {}

impl<T, C: LockCpu> Deref for IrqSpinLockGuard<'_, T, C> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: a live guard is the lock's only holder.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T, C: LockCpu> DerefMut for IrqSpinLockGuard<'_, T, C> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: a live guard is the lock's only holder.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T, C: LockCpu> Drop for IrqSpinLockGuard<'_, T, C> {
    fn drop(&mut self) {
        C::released(&self.lock.class, Kind::IrqSpin);
        self.lock.raw.unlock();
        if self.raised {
            C::lower_masked();
        }
        C::check_irq_restore(&self.lock.class, &self.mask);
        C::restore(&self.mask);
    }
}
