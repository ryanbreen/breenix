//! macOS and other hosts: no virtual consoles and no frame buffer device,
//! so no descriptor takes a console request. Each reports ENOTTY, as
//! ioctl(2) does for a request the device does not know.
use super::{Arg, Display};
use std::fs::File;
use std::io::{Error, ErrorKind, Result};

pub const O_NOCTTY: i32 = crate::os::abi::O_NOCTTY;

pub fn ioctl(_: &File, _: u64, _: Arg<'_>) -> Result<i32> {
    Err(Error::from_raw_os_error(crate::errno::ENOTTY))
}

pub fn display() -> Result<Display> {
    Err(ErrorKind::Unsupported.into())
}

pub fn set_display_mode(_: u32) -> Result<()> {
    Err(ErrorKind::Unsupported.into())
}
