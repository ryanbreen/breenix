//! Linux backend: ioctl(2) on the console's descriptor.
use super::{Arg, Display};
use std::io::{Error, ErrorKind, Result};
use std::{fs::File, os::fd::AsRawFd};

pub const O_NOCTTY: i32 = crate::os::abi::O_NOCTTY;

extern "C" {
    #[link_name = "ioctl"]
    fn c_ioctl(fd: i32, request: usize, ...) -> i32;
}

/// mod.rs passes only the requests it names, each with a scalar or with a
/// record at least as large as the structure the request reads or writes.
pub fn ioctl(fd: &File, request: u64, arg: Arg<'_>) -> Result<i32> {
    let fd = fd.as_raw_fd();
    let rc = match arg {
        // SAFETY: the request takes a scalar, not a pointer.
        Arg::Value(n) => unsafe { c_ioctl(fd, request as usize, n as usize) },
        // SAFETY: the record is exclusive and writable, at least as large as
        // the request's structure, and outlives this synchronous call. Any
        // pointer inside it names a buffer that mod.rs keeps alive too.
        Arg::Record(record) => unsafe { c_ioctl(fd, request as usize, record.as_mut_ptr()) },
    };
    if rc < 0 {
        return Err(Error::last_os_error());
    }
    Ok(rc)
}

pub fn display() -> Result<Display> {
    Err(ErrorKind::Unsupported.into())
}

pub fn set_display_mode(_: u32) -> Result<()> {
    Err(ErrorKind::Unsupported.into())
}
