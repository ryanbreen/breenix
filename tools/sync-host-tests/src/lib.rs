//! Host checks of the kernel's lock types and lock validator (E2.6a,
//! docs/plans/e2-sleepable-contexts.md §4.1-§4.2, §8).
//!
//! `lock_core`, `validator` and `sleep_lock` are the production files,
//! compiled here unchanged. `model` is a CPU behind `lock_core::LockCpu`: a
//! preemption depth, an interrupt mask, a per-CPU-ready flag and an event log,
//! with the validator hooks routed into a real `Validator`.

#[path = "../../../kernel/src/sync/line.rs"]
pub mod line;
#[path = "../../../kernel/src/sync/lock_core.rs"]
pub mod lock_core;

#[path = "../../../kernel/src/sync/validator.rs"]
pub mod validator;

#[path = "../../../kernel/src/sync/sleep_lock.rs"]
pub mod sleep_lock;

/// The names `first_use` has its lock by.
pub mod sync {
    pub use crate::sleep_lock::SleepLock;
}
#[path = "../../../kernel/src/task/first_use.rs"]
pub mod first_use;

pub mod model;

#[cfg(test)]
mod tests;
