//! `IrqSafeMutex` is `sync::IrqSpinLock` under its earlier name (E2.6a,
//! docs/plans/e2-sleepable-contexts.md §4.1).
//!
//! An acquisition masks local interrupts, and since E2.6a it also
//! raises the preemption depth while held. The guard still releases the lock
//! before it restores the prior interrupt state, so a `Drop` body cannot
//! orphan the lock by being preempted.
//! claim-lint:ok: tools/sync-host-tests/src/tests.rs an_irq_spin_lock_masks_raises_and_unlocks_before_restoring checks the order.

pub use crate::sync::{IrqSpinLock as IrqSafeMutex, IrqSpinLockGuard as IrqSafeMutexGuard};

pub(crate) use crate::sync::IrqState;
