//! FreeBSD extattr(3) and extattr_get_fd(2). Only the user namespace
//! travels as user.*. Check-only until archive_attributes runs natively.
use super::*;
use std::ffi::{c_char, CString};

#[link(name = "util")]
extern "C" {
    fn extattr_string_to_namespace(name: *const c_char, out: *mut i32) -> i32;
}

extern "C" {
    fn extattr_list_fd(fd: i32, ns: i32, buf: *mut u8, size: usize) -> isize;
    fn extattr_get_fd(fd: i32, ns: i32, name: *const c_char, buf: *mut u8, size: usize) -> isize;
    fn extattr_set_fd(fd: i32, ns: i32, name: *const c_char, buf: *const u8, size: usize) -> isize;
    fn extattr_delete_fd(fd: i32, ns: i32, name: *const c_char) -> i32;
}

fn count(n: isize) -> Result<usize> {
    usize::try_from(n).map_err(|_| io::Error::last_os_error())
}

fn user() -> Result<i32> {
    let mut ns = 0;
    // SAFETY: the namespace is terminated, and the output slot is live.
    count(unsafe { extattr_string_to_namespace(c"user".as_ptr(), &mut ns) } as isize)?;
    Ok(ns)
}

fn local(name: &[u8]) -> Result<CString> {
    let suffix = name
        .strip_prefix(b"user.")
        .ok_or(io::ErrorKind::Unsupported)?;
    Ok(CString::new(suffix)?)
}

pub fn list(file: &File, names: &mut [u8]) -> Result<usize> {
    // FreeBSD prefixes each name with a byte count. The archive expects
    // terminated names, including the namespace. Refuse partial results.
    let mut buf = vec![0; names.len() + 1];
    // SAFETY: the live descriptor and writable buffer span the call.
    let n =
        count(unsafe { extattr_list_fd(file.as_raw_fd(), user()?, buf.as_mut_ptr(), buf.len()) })?;
    let mut input = &buf[..n];
    let mut out = &mut *names;
    let capacity = out.len();
    while let Some((&len, rest)) = input.split_first() {
        let (name, next) = rest
            .split_at_checked(len.into())
            .ok_or(io::ErrorKind::InvalidData)?;
        out.write_all(b"user.")?;
        out.write_all(name)?;
        out.write_all(&[0])?;
        input = next;
    }
    Ok(capacity - out.len())
}

pub fn get(file: &File, name: &[u8], value: &mut [u8]) -> Result<usize> {
    let name = local(name)?;
    let mut buf = vec![0; value.len() + 1];
    // SAFETY: the terminated name and output buffer remain live.
    let n = count(unsafe {
        extattr_get_fd(
            file.as_raw_fd(),
            user()?,
            name.as_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
        )
    })?;
    value
        .get_mut(..n)
        .ok_or(io::ErrorKind::InvalidData)?
        .copy_from_slice(&buf[..n]);
    Ok(n)
}

pub fn set(file: &File, name: &[u8], value: &[u8]) -> Result<()> {
    let name = local(name)?;
    // SAFETY: both inputs are borrowed for the duration of the write.
    let n = count(unsafe {
        extattr_set_fd(
            file.as_raw_fd(),
            user()?,
            name.as_ptr(),
            value.as_ptr(),
            value.len(),
        )
    })?;
    if n != value.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

pub fn remove(file: &File, name: &[u8]) -> Result<()> {
    let name = local(name)?;
    // SAFETY: the descriptor and terminated name remain live.
    count(unsafe { extattr_delete_fd(file.as_raw_fd(), user()?, name.as_ptr()) } as isize)?;
    Ok(())
}
