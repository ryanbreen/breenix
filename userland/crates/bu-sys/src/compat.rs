//! Remove these names in PU2-5.
use crate::{Access, OpenFlags};

#[deprecated(note = "use Status")]
pub type Stat = crate::Status;
#[deprecated(note = "use FsStatus")]
pub type Statfs = crate::FsStatus;
#[deprecated(note = "use OpenFlags::DIRECTORY")]
pub const O_DIRECTORY: u32 = OpenFlags::DIRECTORY;
#[deprecated(note = "use OpenFlags::NOFOLLOW")]
pub const O_NOFOLLOW: u32 = OpenFlags::NOFOLLOW;
#[deprecated(note = "use OpenFlags::NONBLOCK")]
pub const O_NONBLOCK: u32 = OpenFlags::NONBLOCK;
#[deprecated(note = "use Access::READ")]
pub const R_OK: u32 = Access::READ;
#[deprecated(note = "use Access::WRITE")]
pub const W_OK: u32 = Access::WRITE;
#[deprecated(note = "use Access::EXECUTE")]
pub const X_OK: u32 = Access::EXECUTE;
#[deprecated(note = "use random_bytes")]
pub fn getrandom_bytes(buf: &mut [u8]) -> Result<usize, i64> {
    libbreenix::crypto::rand::getrandom_bytes(buf)
}
#[cfg(feature = "bench")]
#[deprecated(note = "use bbench::bench")]
pub mod bench {
    pub use bbench::bench::*;
}

// These three paths formerly exposed whole backend modules. Keep even
// their low-level names available to branches that still use them.
#[deprecated(note = "use bu_sys::identity for command account lookups")]
pub mod accounts {
    pub use libbreenix::accounts::*;
}
#[deprecated(note = "use bu_sys::signal")]
pub mod signals {
    pub use libbreenix::signal::*;
}
#[deprecated(note = "use bu_sys::terminal and borrowed descriptors")]
pub mod termios {
    pub use libbreenix::termios::*;
    // Top-level tcgetattr now returns the owned record.
    pub use crate::terminal::{cfmakeraw, Termios};
    pub fn tcgetattr(fd: libbreenix::Fd, t: &mut Termios) -> Result<(), libbreenix::error::Error> {
        let mut native = libbreenix::termios::Termios::default();
        libbreenix::termios::tcgetattr(fd, &mut native)?;
        *t = crate::os::attributes(native);
        Ok(())
    }
    pub fn tcsetattr(
        fd: libbreenix::Fd,
        action: i32,
        t: &Termios,
    ) -> Result<(), libbreenix::error::Error> {
        libbreenix::termios::tcsetattr(fd, action, &crate::os::native_attributes(t))
    }
}
