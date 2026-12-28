//! Inter-Process Communication (IPC) module
//!
//! This module provides IPC primitives for Breenix:
//! - File descriptors (fd.rs) - Per-process file descriptor tables
//! - Pipes (pipe.rs) - Unidirectional byte streams
//! - FIFOs (fifo.rs) - Named pipes for filesystem-based IPC
//! - Stdin (stdin.rs) - Kernel stdin ring buffer for keyboard input
//! - Poll (poll.rs) - Poll file descriptors for I/O readiness

pub mod fd;
pub(crate) mod fd_flags;
pub mod fifo;
pub mod pipe;
pub mod poll;
pub(crate) mod sleep_mutex;
pub mod stdin;
pub mod user_ledger;

// Re-export public API - some of these are not used yet but are part of the public API
pub use fd::{FdKind, FdTable, MAX_FDS};
pub use pipe::create_pipe;

pub mod object;
pub mod wait;
pub mod mqueue;
pub mod namespace;
pub mod shmem;
pub mod sysv;
