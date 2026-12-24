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

/// Move up to `n` queued bytes to user address `ptr`, in the pieces and with
/// the results of `docs/console/contract.md` 1.1. `take` fills a buffer from the
/// queue and returns how many bytes it took. Returns the bytes taken and, apart
/// from them, the bytes delivered or an errno: a range outside user space takes
/// nothing, and a fault later loses the piece it fell in.
pub(crate) fn read_to_user(ptr: u64, n: usize, mut take: impl FnMut(&mut [u8]) -> usize) -> (usize, Result<usize, i32>) {
    use crate::syscall::{errno::EFAULT, userptr};
    if n == 0 {
        return (0, Ok(0));
    }
    if userptr::validate_user_buffer(ptr as *const u8, n).is_err() {
        return (0, Err(EFAULT));
    }
    let mut piece = [0; 64];
    let (mut taken, mut delivered) = (0, 0);
    while taken < n {
        let wanted = piece.len().min(n - taken);
        let got = take(&mut piece[..wanted]);
        if got == 0 {
            break;
        }
        taken += got;
        let copied = userptr::write_user_prefix(ptr + delivered as u64, piece.as_ptr(), got);
        delivered += copied;
        if copied < got {
            return (taken, if delivered == 0 { Err(EFAULT) } else { Ok(delivered) });
        }
    }
    (taken, Ok(delivered))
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
