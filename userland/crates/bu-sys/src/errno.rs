//! Host errno values for cases where std::io::ErrorKind loses information.
use std::io;

#[cfg(target_os = "linux")]
pub use crate::os::abi::EIDRM;
#[cfg(target_os = "macos")]
pub use crate::os::abi::ENOTSUP;
#[cfg(not(target_os = "breenix"))]
pub use crate::os::abi::{EBADF, EIO, ELOOP, EMFILE, ENODEV, ENOTTY, ENXIO, EPERM, ESRCH};

#[cfg(target_os = "breenix")]
pub use guest::*;
#[cfg(target_os = "breenix")]
mod guest {
    use libbreenix::Errno;
    pub const EBADF: i32 = Errno::EBADF as i32;
    pub const EIO: i32 = Errno::EIO as i32;
    pub const EIDRM: i32 = 43;
    // Breenix file_error and realpath use the kernel number. The
    // libbreenix enum has no ELOOP and maps unknown values to EINVAL.
    pub const ELOOP: i32 = 40;
    pub const EMFILE: i32 = Errno::EMFILE as i32;
    pub const ENODEV: i32 = Errno::ENODEV as i32;
    pub const ENOTTY: i32 = Errno::ENOTTY as i32;
    pub const ENXIO: i32 = Errno::ENXIO as i32;
    pub const EPERM: i32 = Errno::EPERM as i32;
    pub const ESRCH: i32 = Errno::ESRCH as i32;
}

/// Clear errno before a call that reports failure only through it.
pub(crate) fn clear() {
    extern "C" {
        #[cfg_attr(
            any(target_os = "breenix", target_os = "linux"),
            link_name = "__errno_location"
        )]
        #[cfg_attr(any(target_os = "macos", target_os = "freebsd"), link_name = "__error")]
        fn slot() -> *mut i32;
    }
    // SAFETY: the C library returns the calling thread's own aligned errno,
    // which lives as long as the thread and which no reference covers. Std
    // can read errno but not clear it.
    unsafe { *slot() = 0 }
}

pub fn directory_not_empty(error: &io::Error) -> bool {
    #[cfg(target_os = "breenix")]
    if error.raw_os_error() == Some(libbreenix::Errno::ENOTEMPTY as i32) {
        return true;
    }
    error.kind() == io::ErrorKind::DirectoryNotEmpty
}

pub fn argument_list_too_long(error: &io::Error) -> bool {
    #[cfg(target_os = "breenix")]
    {
        error.raw_os_error() == Some(libbreenix::Errno::E2BIG as i32)
    }
    #[cfg(not(target_os = "breenix"))]
    {
        error.kind() == io::ErrorKind::ArgumentListTooLong
    }
}
