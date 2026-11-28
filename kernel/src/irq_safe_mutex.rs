//! `IrqSafeMutex` is `sync::IrqSpinLock` under its earlier name (E2.6a,
//! docs/plans/e2-sleepable-contexts.md §4.1).
//!
//! It masks local interrupts for every acquisition, and since E2.6a it also
//! raises the preemption depth while held. The guard still releases the lock
//! before it restores the prior interrupt state, so a `Drop` body can never
//! orphan the lock by being preempted.

pub use crate::sync::{IrqSpinLock as IrqSafeMutex, IrqSpinLockGuard as IrqSafeMutexGuard};

pub(crate) use crate::sync::IrqState;
