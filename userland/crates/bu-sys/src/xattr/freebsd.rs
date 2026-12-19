//! FreeBSD extattr(3) and extattr_get_fd(2). Only the user namespace
//! travels as user.*. Check-only until archive_attributes runs natively.
//! Std has no extended attribute API.
use std::{
    ffi::{c_char, CString},
    fs::File,
    io::{self, Write},
    os::fd::AsRawFd,
};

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

fn count(n: isize) -> io::Result<usize> {
    usize::try_from(n).map_err(|_| io::Error::last_os_error())
}

fn user() -> io::Result<i32> {
    let mut ns = 0;
    // SAFETY: the call reads a static NUL-terminated name and writes one
    // i32 to ns. Std has no attribute namespaces.
    count(unsafe { extattr_string_to_namespace(c"user".as_ptr(), &mut ns) } as isize)?;
    Ok(ns)
}

fn local(name: &[u8]) -> io::Result<CString> {
    let suffix = name
        .strip_prefix(b"user.")
        .ok_or(io::ErrorKind::Unsupported)?;
    Ok(CString::new(suffix)?)
}

/// Write the names into `names` and return their total length.
pub fn list(file: &File, names: &mut [u8]) -> io::Result<usize> {
    // FreeBSD prefixes each name with a byte count. The caller expects
    // terminated names, including the namespace. Refuse partial results.
    let mut buf = vec![0; names.len() + 1];
    let ns = user()?;
    // SAFETY: the call writes at most buf.len() bytes to that private
    // buffer. Std cannot list attributes.
    let n = count(unsafe { extattr_list_fd(file.as_raw_fd(), ns, buf.as_mut_ptr(), buf.len()) })?;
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

/// Read one value into `value` and return its length.
pub fn get(file: &File, name: &[u8], value: &mut [u8]) -> io::Result<usize> {
    let name = local(name)?;
    let ns = user()?;
    let mut buf = vec![0; value.len() + 1];
    // SAFETY: name is NUL-terminated and outlives the call, which writes at
    // most buf.len() bytes to that private buffer. Std cannot read one.
    let n = count(unsafe {
        extattr_get_fd(
            file.as_raw_fd(),
            ns,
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

/// Create or replace one value.
pub fn set(file: &File, name: &[u8], value: &[u8]) -> io::Result<()> {
    let name = local(name)?;
    let ns = user()?;
    // SAFETY: name is NUL-terminated, and the call only reads it and
    // value.len() bytes of value. Std cannot set an attribute.
    let n = count(unsafe {
        extattr_set_fd(
            file.as_raw_fd(),
            ns,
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

pub fn remove(file: &File, name: &[u8]) -> io::Result<()> {
    let name = local(name)?;
    let ns = user()?;
    // SAFETY: the call only reads the NUL-terminated name, which outlives
    // it. Std cannot remove an attribute.
    count(unsafe { extattr_delete_fd(file.as_raw_fd(), ns, name.as_ptr()) } as isize)?;
    Ok(())
}
