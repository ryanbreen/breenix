//! Extended attributes. Paths and names are bytes. Empty get and list
//! buffers query the required size, including NUL separators for lists.
use super::{nr, raw, Error, Fd};
use crate::Errno;

// setxattr(2), Rust libc Linux XATTR_CREATE and XATTR_REPLACE.
pub const XATTR_CREATE: u32 = 1;
pub const XATTR_REPLACE: u32 = 2;

fn string<const N: usize>(bytes: &[u8], overflow: Errno) -> Result<[u8; N], Error> {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if bytes.len() >= N {
        return Err(overflow.into());
    }
    if bytes.contains(&0) {
        return Err(Errno::EINVAL.into());
    }
    let mut out = [0; N];
    out[..bytes.len()].copy_from_slice(bytes);
    Ok(out)
}

// Breenix userptr::MAX_PATH_LEN and xattr(7)'s 255 bytes plus the NUL.
const PATH: usize = 4096;
const NAME: usize = 256;

pub fn setxattr(
    path: impl AsRef<[u8]>,
    name: impl AsRef<[u8]>,
    value: &[u8],
    flags: u32,
) -> Result<(), Error> {
    let path = string::<PATH>(path.as_ref(), Errno::ENAMETOOLONG)?;
    let name = string::<NAME>(name.as_ref(), Errno::E2BIG)?;
    let ret = unsafe {
        raw::syscall5(
            nr::SETXATTR,
            path.as_ptr() as u64,
            name.as_ptr() as u64,
            value.as_ptr() as u64,
            value.len() as u64,
            flags as u64,
        )
    };
    Error::from_syscall(ret as i64).map(|_| ())
}

pub fn lsetxattr(
    path: impl AsRef<[u8]>,
    name: impl AsRef<[u8]>,
    value: &[u8],
    flags: u32,
) -> Result<(), Error> {
    let path = string::<PATH>(path.as_ref(), Errno::ENAMETOOLONG)?;
    let name = string::<NAME>(name.as_ref(), Errno::E2BIG)?;
    let ret = unsafe {
        raw::syscall5(
            nr::LSETXATTR,
            path.as_ptr() as u64,
            name.as_ptr() as u64,
            value.as_ptr() as u64,
            value.len() as u64,
            flags as u64,
        )
    };
    Error::from_syscall(ret as i64).map(|_| ())
}

pub fn fsetxattr(fd: Fd, name: impl AsRef<[u8]>, value: &[u8], flags: u32) -> Result<(), Error> {
    let name = string::<NAME>(name.as_ref(), Errno::E2BIG)?;
    let ret = unsafe {
        raw::syscall5(
            nr::FSETXATTR,
            fd.raw(),
            name.as_ptr() as u64,
            value.as_ptr() as u64,
            value.len() as u64,
            flags as u64,
        )
    };
    Error::from_syscall(ret as i64).map(|_| ())
}

pub fn getxattr(
    path: impl AsRef<[u8]>,
    name: impl AsRef<[u8]>,
    value: &mut [u8],
) -> Result<usize, Error> {
    let path = string::<PATH>(path.as_ref(), Errno::ENAMETOOLONG)?;
    let name = string::<NAME>(name.as_ref(), Errno::E2BIG)?;
    let ret = unsafe {
        raw::syscall4(
            nr::GETXATTR,
            path.as_ptr() as u64,
            name.as_ptr() as u64,
            value.as_mut_ptr() as u64,
            value.len() as u64,
        )
    };
    Error::from_syscall(ret as i64).map(|n| n as usize)
}

pub fn lgetxattr(
    path: impl AsRef<[u8]>,
    name: impl AsRef<[u8]>,
    value: &mut [u8],
) -> Result<usize, Error> {
    let path = string::<PATH>(path.as_ref(), Errno::ENAMETOOLONG)?;
    let name = string::<NAME>(name.as_ref(), Errno::E2BIG)?;
    let ret = unsafe {
        raw::syscall4(
            nr::LGETXATTR,
            path.as_ptr() as u64,
            name.as_ptr() as u64,
            value.as_mut_ptr() as u64,
            value.len() as u64,
        )
    };
    Error::from_syscall(ret as i64).map(|n| n as usize)
}

pub fn fgetxattr(fd: Fd, name: impl AsRef<[u8]>, value: &mut [u8]) -> Result<usize, Error> {
    let name = string::<NAME>(name.as_ref(), Errno::E2BIG)?;
    let ret = unsafe {
        raw::syscall4(
            nr::FGETXATTR,
            fd.raw(),
            name.as_ptr() as u64,
            value.as_mut_ptr() as u64,
            value.len() as u64,
        )
    };
    Error::from_syscall(ret as i64).map(|n| n as usize)
}

pub fn listxattr(path: impl AsRef<[u8]>, names: &mut [u8]) -> Result<usize, Error> {
    let path = string::<PATH>(path.as_ref(), Errno::ENAMETOOLONG)?;
    let ret = unsafe {
        raw::syscall3(
            nr::LISTXATTR,
            path.as_ptr() as u64,
            names.as_mut_ptr() as u64,
            names.len() as u64,
        )
    };
    Error::from_syscall(ret as i64).map(|n| n as usize)
}

pub fn llistxattr(path: impl AsRef<[u8]>, names: &mut [u8]) -> Result<usize, Error> {
    let path = string::<PATH>(path.as_ref(), Errno::ENAMETOOLONG)?;
    let ret = unsafe {
        raw::syscall3(
            nr::LLISTXATTR,
            path.as_ptr() as u64,
            names.as_mut_ptr() as u64,
            names.len() as u64,
        )
    };
    Error::from_syscall(ret as i64).map(|n| n as usize)
}

pub fn flistxattr(fd: Fd, names: &mut [u8]) -> Result<usize, Error> {
    let ret = unsafe {
        raw::syscall3(
            nr::FLISTXATTR,
            fd.raw(),
            names.as_mut_ptr() as u64,
            names.len() as u64,
        )
    };
    Error::from_syscall(ret as i64).map(|n| n as usize)
}

pub fn removexattr(path: impl AsRef<[u8]>, name: impl AsRef<[u8]>) -> Result<(), Error> {
    let path = string::<PATH>(path.as_ref(), Errno::ENAMETOOLONG)?;
    let name = string::<NAME>(name.as_ref(), Errno::E2BIG)?;
    let ret = unsafe { raw::syscall2(nr::REMOVEXATTR, path.as_ptr() as u64, name.as_ptr() as u64) };
    Error::from_syscall(ret as i64).map(|_| ())
}

pub fn lremovexattr(path: impl AsRef<[u8]>, name: impl AsRef<[u8]>) -> Result<(), Error> {
    let path = string::<PATH>(path.as_ref(), Errno::ENAMETOOLONG)?;
    let name = string::<NAME>(name.as_ref(), Errno::E2BIG)?;
    let ret =
        unsafe { raw::syscall2(nr::LREMOVEXATTR, path.as_ptr() as u64, name.as_ptr() as u64) };
    Error::from_syscall(ret as i64).map(|_| ())
}

pub fn fremovexattr(fd: Fd, name: impl AsRef<[u8]>) -> Result<(), Error> {
    let name = string::<NAME>(name.as_ref(), Errno::E2BIG)?;
    let ret = unsafe { raw::syscall2(nr::FREMOVEXATTR, fd.raw(), name.as_ptr() as u64) };
    Error::from_syscall(ret as i64).map(|_| ())
}
