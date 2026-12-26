//! TTY Subsystem for Breenix
//!
//! Provides POSIX-compliant terminal semantics including:
//! - Line discipline (canonical vs raw mode)
//! - Signal generation (SIGINT, SIGTSTP, etc.)
//! - Terminal attributes (termios)
//! - Echo and line editing

pub mod ctty;
pub mod driver;
mod echo_ring;
pub mod ioctl;
mod input_activity;
pub mod input_clock;
pub mod input_source;
pub mod jobctl;
pub mod line_discipline;
pub mod pty;
pub mod revoke;
pub mod slave_read;
pub mod termios;
pub mod times;
pub mod vt_ioctl;

// Re-export for external use
// Allow unused - these are public API re-exports for Phase 4+ syscalls and ioctls
#[allow(unused_imports)]
pub use line_discipline::LineDiscipline;
#[allow(unused_imports)]
pub use termios::Termios;

pub use input_source::InputSource;

// Re-export driver functions for external use
// Allow unused - these are public API re-exports for keyboard interrupt integration
#[allow(unused_imports)]
pub use driver::{console, push_char, push_char_nonblock, push_char_from, push_char_nonblock_from, write_output, TtyDevice};

/// EFAULT unless the `n` bytes at user address `ptr` are in user space. A read
/// asks before it takes `n` bytes from a queue, so that a bad address loses no
/// input (`docs/console/contract.md` 1.1).
pub(crate) fn check_read_range(ptr: u64, n: usize) -> Result<(), i32> {
    if n == 0 {
        return Ok(());
    }
    crate::syscall::userptr::validate_user_buffer(ptr as *const u8, n).map_err(|_| crate::syscall::errno::EFAULT)
}

/// Copy the bytes a read took from a queue to user address `ptr`. Returns how
/// many went before a fault, or EFAULT when none did. Called with no lock held:
/// the caller sleeps while a page of the buffer is brought in, and whoever spun
/// on its lock meanwhile could keep it from running again.
pub(crate) fn copy_read(ptr: u64, bytes: &[u8]) -> Result<usize, i32> {
    match crate::syscall::userptr::write_user_prefix(ptr, bytes.as_ptr(), bytes.len()) {
        0 if !bytes.is_empty() => Err(crate::syscall::errno::EFAULT),
        copied => Ok(copied),
    }
}

/// Initialize the TTY subsystem
///
/// This creates the console TTY device (TTY 0) and sets up
/// the infrastructure for terminal I/O.
pub fn init() {
    if let Err(error) = driver::init_console() {
        log::warn!("Console TTY initialization refused: errno {}", error);
    }
    pty::init();
    log::info!("TTY subsystem initialized");
}

mod keyboard_input;
