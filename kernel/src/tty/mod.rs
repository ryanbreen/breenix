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

pub(crate) fn read_to_user(ptr: u64, n: usize, take: impl FnMut(&mut [u8]) -> usize) -> (usize, Result<usize, i32>) {
    todo!()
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
