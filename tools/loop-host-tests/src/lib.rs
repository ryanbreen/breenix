//! Host tests for kernel wave 2b, loop devices (K40): the request numbers,
//! structures, and rules of `kernel/src/block/loop_abi.rs`, and the devices of
//! `kernel/src/block/loops.rs`, each with its worker on a thread of its own.
#![cfg(test)]
#![feature(allocator_api)]
extern crate alloc;

pub mod block;
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod sync;
pub mod task;

pub mod fs {
    pub mod vfs {
        pub mod held_names {
            /// The name of an open file.
            pub struct HeldName(pub &'static str);
        }
    }
}

pub mod syscall {
    pub use crate::errno;
}

pub mod irq_safe_mutex {
    pub use crate::sync::SpinLock as IrqSafeMutex;
}

mod abi;
mod devices;
