//! Breenix backend: ioctl(2) on the console's descriptor (console contract
//! section 4), and the GPU's MODES and SET_MODE (docs/gui/gpu-abi.md).
use super::{Arg, Display, Mode};
use libbreenix::{
    error::Error as OsError,
    gpu,
    syscall::{nr, raw},
};
use std::io::{Error, Result};
use std::{fs::File, os::fd::AsRawFd};

pub const O_NOCTTY: i32 = libbreenix::pty::O_NOCTTY;

/// mod.rs passes only the requests it names, each with a scalar or with a
/// record at least as large as the structure the request reads or writes.
pub fn ioctl(fd: &File, request: u64, arg: Arg<'_>) -> Result<i32> {
    let arg = match arg {
        Arg::Value(n) => n,
        Arg::Record(record) => record.as_mut_ptr() as u64,
    };
    // SAFETY: a scalar is not dereferenced. A record is exclusive and
    // writable, at least as large as the request's structure, and outlives
    // this synchronous call; any pointer inside it names a buffer that mod.rs
    // keeps alive too.
    let rc = unsafe { raw::syscall3(nr::IOCTL, fd.as_raw_fd() as u64, request, arg) };
    OsError::from_syscall(rc as i64)
        .map(|n| n as i32)
        .map_err(|OsError::Os(e)| Error::from_raw_os_error(e as i32))
}

pub fn display() -> Result<Display> {
    // The first CAPS starts the native GPU. MODES alone returns ENODEV
    // before admission (gpu::op_caps and docs/gui/gpu-abi.md).
    let (rc, caps) = gpu::caps();
    if rc != 0 || caps.status != gpu::abi::status::ADMITTED {
        return Err(Error::other(format!(
            "GPU admission failed (result {rc}, status {})",
            caps.status
        )));
    }
    let (rc, list) = gpu::modes();
    if rc != 0 || list.current_mode().is_none() {
        return Err(Error::other("cannot read display modes"));
    }
    Ok(Display {
        modes: list
            .mode_list()
            .map(|(_, m)| Mode {
                width: m.width,
                height: m.height,
                scale: m.scale,
            })
            .collect(),
        current: list.current as usize,
        max_width: list.max_width,
        max_height: list.max_height,
    })
}

pub fn set_display_mode(index: u32) -> Result<()> {
    match gpu::set_mode(index) {
        0 => Ok(()),
        rc => Err(Error::other(format!(
            "cannot set display mode (errno {})",
            -rc
        ))),
    }
}
