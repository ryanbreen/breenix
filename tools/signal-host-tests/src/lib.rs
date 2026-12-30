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

#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod syscall {
    pub use crate::errno;
    #[cfg(test)]
    include!(concat!(env!("OUT_DIR"), "/syscall.rs"));
}
#[allow(dead_code)]
#[path = "../../../kernel/src/process/capability.rs"]
pub mod capability;
// The signal state carries the thread's entry hook. The filters' own tests are
// in tools/process-needs-host-tests.
#[allow(dead_code)]
#[path = "../../../kernel/src/process/seccomp.rs"]
pub mod seccomp;
// It carries the addresses that a debugger watches too, whose tests are there as well.
#[allow(dead_code)]
#[path = "../../../kernel/src/process/ptrace.rs"]
pub mod ptrace;
pub mod process {
    pub use crate::{capability, ptrace, seccomp};
    #[cfg(test)]
    pub use crate::restartable_wait::manager;
}

#[cfg(test)]
mod restartable_wait;
#[cfg(test)]
mod takers;
#[cfg(test)]
mod timer_groups_check;
#[cfg(test)]
use restartable_wait::arch_without_interrupts;
#[cfg(all(test, target_arch = "x86_64"))]
use restartable_wait::per_cpu;
#[cfg(all(test, target_arch = "aarch64"))]
use restartable_wait::per_cpu as per_cpu_aarch64;
#[cfg(test)]
mod tests;
