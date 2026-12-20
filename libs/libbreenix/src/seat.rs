//! The console seat, `/dev/seat0` (`docs/users/design.md`, section 2).
//!
//! The display, the first mode set, the compositor claim, the input event
//! reader and sound admit root and the seat's owner. Root assigns the seat;
//! an assignment takes back everything a non-root process held through it.
use crate::{
    error::Error,
    fs, io,
    syscall::{nr, raw},
    types::{Fd, OwnedFd},
};
pub use input_abi::seat::{Assign, ASSIGN, PATH};

/// An open `/dev/seat0`.
pub struct Seat(OwnedFd);

impl Seat {
    /// Open the seat for reading and writing, which its owner and mode decide.
    pub fn open() -> Result<Self, Error> {
        fs::open(PATH, fs::O_RDWR | io::status_flags::O_CLOEXEC as u32)
            .map(OwnedFd::new)
            .map(Self)
    }

    pub fn fd(&self) -> Fd {
        self.0.fd()
    }

    /// Give the seat to `uid` and `gid` at mode 0600 (root only). Every right
    /// a non-root process held through the seat is taken back first.
    pub fn assign(&self, uid: u32, gid: u32) -> Result<(), Error> {
        let assign = Assign { uid, gid };
        // SAFETY: the kernel reads one `Assign` from a live local.
        let ret = unsafe { raw::syscall3(nr::IOCTL, self.fd().raw(), ASSIGN, &assign as *const Assign as u64) };
        Error::from_syscall(ret as i64).map(|_| ())
    }
}
