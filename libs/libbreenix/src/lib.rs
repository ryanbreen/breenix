//! Breenix Userspace System Call Library
//!
//! This library provides safe(r) wrappers around Breenix kernel syscalls,
//! allowing userspace programs to interact with the kernel without writing
//! raw inline assembly.
//!
//! # Stages of Development
//!
//! This library is being developed in stages toward full POSIX libc compatibility:
//!
//! - **Stage 1 (Current)**: Raw syscall wrappers for Rust programs
//! - **Stage 2**: Higher-level abstractions (File, Process types)
//! - **Stage 3**: Memory allocator (malloc/free equivalent)
//! - **Stage 4**: C-compatible ABI for libc
//! - **Stage 5**: Full POSIX C library (libbreenix-libc, Breenix's own clean-room libc)
//!
//! # Usage
//!
//! This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
//!
//! ```rust,no_run
//! use libbreenix::io::stdout;
//! use libbreenix::process::exit;
//!
//! fn main() {
//!     stdout().write(b"Hello from Breenix!\n");
//!     exit(0);
//! }
//! ```

#![cfg_attr(not(feature = "std"), no_std)]

// Re-export all public APIs
pub use errno::Errno;
pub use syscall::raw;
pub use types::*;

#[cfg(feature = "std")]
pub mod atomic_file;
pub mod accounts;
pub mod argv;
pub mod audio;
#[cfg(feature = "std")]
pub mod compositor;
pub mod crypto;
pub mod dns;
#[cfg(feature = "std")]
pub mod evidence_reference;
pub mod errno;
pub mod error;
pub mod fs;
pub mod gpu;
pub mod graphics;
pub mod http;
pub mod image;
pub mod io;
#[cfg(feature = "std")]
pub mod layout;
#[cfg(feature = "std")]
pub mod etc_reconcile;
pub mod memory;
pub mod process;
pub mod pty;
#[cfg(feature = "runtime")]
pub mod runtime;
#[cfg(feature = "std")]
pub mod services;
#[cfg(feature = "std")]
pub mod service_logs;
pub mod auxv;
#[cfg(target_os = "breenix")]
mod clock_page;
#[cfg(target_os = "breenix")]
mod clock_slew;
pub mod signal;
pub mod socket;
pub mod synth;
pub mod syscall;
pub mod termios;
pub mod kd;
pub mod netdev;
pub mod console_font;
pub mod console_ioctl;
pub mod test_control;
#[cfg(feature = "std")]
pub mod ssh;
#[cfg(feature = "std")]
pub mod tls;
pub mod time;
#[cfg(feature = "std")]
pub mod ui_clock;
pub mod types;
pub mod window;
#[cfg(feature = "std")]
pub mod x509;

// Re-export commonly used signal functions
pub use signal::{
    alarm, getitimer, kill, setitimer, sigaction, sigaltstack, sigpending, sigprocmask,
    sigsuspend, Itimerval, Sigaction, StackT, Timeval,
};

pub mod input;
pub mod seat;
