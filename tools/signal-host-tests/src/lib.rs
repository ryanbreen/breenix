//! Host model of a row's signal state (`kernel/src/signal/types.rs`).
//!
//! `constants` and `types` are the production files, compiled here unchanged.
//! The kernel items `types` names are stand-ins in `stubs`: a handler table
//! boxed on the host heap, unarmed POSIX timers, a clock held at its epoch. The
//! tests drive `SignalState` through generation, mask changes and the
//! return-to-user hint the syscall and interrupt returns read.

#![feature(allocator_api)]

extern crate alloc;

pub mod signal;
mod stubs;

pub use stubs::{ipc, memory, task, time};

#[cfg(test)]
mod tests;
