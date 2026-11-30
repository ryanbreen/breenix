//! The address-space object (E2.8, docs/plans/e2-sleepable-contexts.md §5.1).
//!
//! An address space is shared by the rows and threads that run on it (the
//! CLONE_VM siblings), each through an `Arc`. It carries:
//!
//! * the **mapping lock**, a `SleepRwLock` over the VMA set and the mapping
//!   metadata (`brk`, mmap placement, memory locks). Faults take it shared;
//!   mmap, munmap, mprotect, brk, madvise, mlock, the exec teardown and the
//!   fork copy take it exclusive;
//! * the **page-table lock**, a `SpinLock` over installing and changing the
//!   page-table entries, so shared-mode faults on different pages proceed in
//!   parallel and each rechecks its entry under it;
//! * the count of rows that run on it. The last row to leave retires it.
//!
//! Lock order: filesystem locks, the mapping lock, the page-table lock, the
//! VNode table, `MapState`, the frame ledger and allocator. PROCESS_MANAGER
//! is not acquired while the mapping lock is held, nor held while sleeping to
//! acquire it; it may be held while taking the page-table lock, and while
//! spinning on `try_write` (`AddressSpace::retire_tables`). A release wakes
//! its parked contenders through the scheduler, which comes before
//! PROCESS_MANAGER, so `try_write`'s guard releases with a deferred wake.
//!
//! E2.8 does not let a fault sleep. A fault tries the mapping lock a bounded
//! number of times and does not park; on contention it keeps today's
//! behaviour, a refault. E2.9 replaces that with a park. Until then each
//! holder of the mapping lock, shared or exclusive, runs at a raised
//! preemption depth from acquisition to release: a fault taken with
//! interrupts masked polls for the lock, so its holder may not be
//! switched out on that CPU. Acquiring it may still park (`read`, `write`).
//!
//! A writer that is only waiting has parked and is not running. A user-mode
//! fault stands aside for it (`fault_mapping_or_yield`): its refault returns
//! to user mode, where the CPU can switch to the writer. A kernel-mode fault
//! may run where the CPU cannot switch (a syscall's user copy runs with
//! preemption held), so a waiting writer does not hold it off
//! (`fault_mapping`); only a holder does, and a holder runs until it
//! releases.
//!
//! Host builds compile this file unchanged (`tools/pagetable-host-tests`).

use crate::sync::lock_core::{LockCpu, SpinLock, SpinLockGuard};
use crate::sync::sleep_lock::{SleepReadGuard, SleepRwLock, SleepWriteGuard};
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// How many times a fault tries the mapping lock before it refaults.
pub const FAULT_LOCK_TRIES: u32 = 64;

/// An address space: its mapping metadata `M` under the mapping lock and its
/// page tables `T` under the page-table lock, with `C` the CPU the spinning
/// lock and the depth guards run on.
pub struct AddressSpaceCore<M, T, C: LockCpu> {
    id: u64,
    /// The page-table root, readable without a lock (0 until installed).
    root: AtomicU64,
    rows: AtomicUsize,
    mapping: SleepRwLock<M>,
    tables: SpinLock<T, C>,
}

/// Raise the preemption depth if this CPU has one; returns whether it did.
fn raise<C: LockCpu>() -> bool {
    if C::depth_ready() {
        C::raise();
        true
    } else {
        false
    }
}

/// The mapping lock held shared, at a raised preemption depth.
#[must_use]
pub struct MappingRead<'a, M, C: LockCpu> {
    guard: Option<SleepReadGuard<'a, M>>,
    raised: bool,
    cpu: PhantomData<fn() -> C>,
}

/// The mapping lock held exclusive, at a raised preemption depth.
#[must_use]
pub struct MappingWrite<'a, M, C: LockCpu> {
    guard: Option<SleepWriteGuard<'a, M>>,
    raised: bool,
    /// Release with a deferred wake (`try_write`, taken under PROCESS_MANAGER).
    deferred: bool,
    cpu: PhantomData<fn() -> C>,
}

impl<M, C: LockCpu> Deref for MappingRead<'_, M, C> {
    type Target = M;
    fn deref(&self) -> &M {
        self.guard.as_ref().expect("held until drop")
    }
}

impl<M, C: LockCpu> Drop for MappingRead<'_, M, C> {
    fn drop(&mut self) {
        // Release the lock, then the depth: the holder stays on this CPU
        // until no fault here can be waiting for it.
        drop(self.guard.take());
        if self.raised {
            C::lower();
        }
    }
}

impl<M, C: LockCpu> Deref for MappingWrite<'_, M, C> {
    type Target = M;
    fn deref(&self) -> &M {
        self.guard.as_ref().expect("held until drop")
    }
}

impl<M, C: LockCpu> DerefMut for MappingWrite<'_, M, C> {
    fn deref_mut(&mut self) -> &mut M {
        self.guard.as_mut().expect("held until drop")
    }
}

impl<M, C: LockCpu> Drop for MappingWrite<'_, M, C> {
    fn drop(&mut self) {
        if let Some(guard) = self.guard.take() {
            if self.deferred {
                guard.release_deferred();
            } else {
                drop(guard);
            }
        }
        if self.raised {
            C::lower();
        }
    }
}

impl<M, T, C: LockCpu> AddressSpaceCore<M, T, C> {
    /// A new address space with one row, identified by `id`.
    #[track_caller]
    pub fn new(id: u64, mapping: M, tables: T) -> Self {
        Self {
            id,
            root: AtomicU64::new(0),
            rows: AtomicUsize::new(1),
            mapping: SleepRwLock::new(mapping),
            tables: SpinLock::new(tables),
        }
    }

    /// The space's identity, not reused by a later space.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The page-table root, 0 before one is installed.
    pub fn root(&self) -> u64 {
        self.root.load(Ordering::Acquire)
    }

    /// Record the page-table root, once the table is installed.
    pub fn set_root(&self, root: u64) {
        self.root.store(root, Ordering::Release);
    }

    /// Another row (a CLONE_VM sibling) runs on this space.
    pub fn add_row(&self) {
        self.rows.fetch_add(1, Ordering::AcqRel);
    }

    /// A row stops running on this space. Returns true for the last row,
    /// which retires the space's tables.
    pub fn leave_row(&self) -> bool {
        let before = self.rows.fetch_sub(1, Ordering::AcqRel);
        assert!(before > 0, "a row left an address space it never joined");
        before == 1
    }

    /// The rows that run on this space.
    pub fn rows(&self) -> usize {
        self.rows.load(Ordering::Acquire)
    }

    /// The mapping lock shared, for a fault that may not be able to yield its
    /// CPU (a kernel-mode access): tried at most `FAULT_LOCK_TRIES` times and
    /// not parked, and held off only by a writer that holds the lock, not by
    /// one that waits. No guard means the fault refaults (or, for a nofault
    /// copy, takes its fixup).
    pub fn fault_mapping(&self) -> Option<MappingRead<'_, M, C>> {
        self.fault_try(true)
    }

    /// The mapping lock shared, for a user-mode fault: tried at most
    /// `FAULT_LOCK_TRIES` times and not parked, and held off by a waiting
    /// writer as well, which the refault lets this CPU run.
    pub fn fault_mapping_or_yield(&self) -> Option<MappingRead<'_, M, C>> {
        self.fault_try(false)
    }

    fn fault_try(&self, ahead_of_waiters: bool) -> Option<MappingRead<'_, M, C>> {
        let raised = raise::<C>();
        for _ in 0..FAULT_LOCK_TRIES {
            let guard = if ahead_of_waiters {
                self.mapping.try_read_ahead_of_waiters()
            } else {
                self.mapping.try_read()
            };
            if let Some(guard) = guard {
                return Some(MappingRead { guard: Some(guard), raised, cpu: PhantomData });
            }
            core::hint::spin_loop();
        }
        if raised {
            C::lower();
        }
        None
    }

    /// The mapping lock shared, for a reader that may park (/proc).
    #[track_caller]
    pub fn read(&self) -> MappingRead<'_, M, C> {
        let guard = self.mapping.read();
        let raised = raise::<C>();
        MappingRead { guard: Some(guard), raised, cpu: PhantomData }
    }

    /// The mapping lock exclusive, for a mapping change. May park to acquire;
    /// the section it guards does not sleep.
    #[track_caller]
    pub fn write(&self) -> MappingWrite<'_, M, C> {
        let guard = self.mapping.write();
        let raised = raise::<C>();
        MappingWrite { guard: Some(guard), raised, deferred: false, cpu: PhantomData }
    }

    /// The mapping lock exclusive if it is free now, for a holder of
    /// PROCESS_MANAGER, which may not sleep for it. Its release wakes parked
    /// contenders through the lock-free wake inbox, not the scheduler lock.
    #[track_caller]
    pub fn try_write(&self) -> Option<MappingWrite<'_, M, C>> {
        let raised = raise::<C>();
        match self.mapping.try_write() {
            Some(guard) => Some(MappingWrite { guard: Some(guard), raised, deferred: true, cpu: PhantomData }),
            None => {
                if raised {
                    C::lower();
                }
                None
            }
        }
    }

    /// The page-table lock.
    #[track_caller]
    pub fn tables(&self) -> SpinLockGuard<'_, T, C> {
        self.tables.lock()
    }

    /// The mapping metadata of a space no other thread can reach yet (one
    /// being built by exec or fork, before it is published).
    pub fn mapping_mut(&mut self) -> &mut M {
        self.mapping.get_mut()
    }

    /// The page tables of a space no other thread can reach yet.
    pub fn tables_mut(&mut self) -> &mut T {
        self.tables.get_mut()
    }

    /// Host checks: contended mapping acquisitions that parked.
    #[cfg(test)]
    pub fn mapping_parks(&self) -> u64 {
        self.mapping.parks()
    }

    /// Host checks: mapping-lock releases that woke contenders directly.
    #[cfg(test)]
    pub fn mapping_direct_wakes(&self) -> u64 {
        self.mapping.direct_wakes()
    }

    /// Host checks: mapping-lock releases that woke contenders deferred.
    #[cfg(test)]
    pub fn mapping_deferred_wakes(&self) -> u64 {
        self.mapping.deferred_wakes()
    }
}

/// A page table a fault installs into: whether a page is mapped, and an
/// install that hands the frame back on failure.
pub trait PageInstall {
    type Frame;
    fn mapped(&self, address: u64) -> bool;
    fn install(&mut self, address: u64, frame: Self::Frame) -> Result<(), Self::Frame>;
}

/// What `install_absent` did with the fault's frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Installed<F> {
    /// The frame now backs the page.
    Installed,
    /// Another fault installed the page first; the frame is the caller's to free.
    AlreadyMapped(F),
    /// The install failed (no memory for a table); the frame is the caller's.
    Failed(F),
}

/// Install `frame` at `address` under the page-table lock, unless another
/// fault on the same page did so after this one looked: shared-mode faults
/// prepare their frames outside the lock, so each rechecks the entry here.
pub fn install_absent<P: PageInstall>(table: &mut P, address: u64, frame: P::Frame) -> Installed<P::Frame> {
    if table.mapped(address) {
        return Installed::AlreadyMapped(frame);
    }
    match table.install(address, frame) {
        Ok(()) => Installed::Installed,
        Err(frame) => Installed::Failed(frame),
    }
}
