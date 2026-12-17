//! Directory entries addressed by descriptor. A rename, or a link put in the
//! place of a path component, cannot redirect an operation on such an entry.
use libbreenix::fs::{Stat, AT_SYMLINK_NOFOLLOW, O_DIRECTORY, W_OK};
use libbreenix::syscall::{nr, raw};
use std::{
    ffi::{CString, OsStr, OsString},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

const AT_FDCWD: i32 = -100;
const AT_REMOVEDIR: u64 = 0x200;
const O_CLOEXEC: u32 = 0x80000;
#[cfg(target_arch = "x86_64")]
const O_NOFOLLOW: u32 = 0x20000;
#[cfg(target_arch = "aarch64")]
const O_NOFOLLOW: u32 = 0x8000;

/// A path relative to an open directory, or to the current one. No call
/// except `is_writable` and `pin_directory` follows a final symbolic link.
#[derive(Clone, Copy)]
pub struct Entry<'a> {
    pub parent: Option<&'a File>,
    pub name: &'a Path,
}

impl Entry<'_> {
    fn call(&self, call: impl FnOnce(u64, u64) -> u64) -> io::Result<u64> {
        let name = CString::new(self.name.as_os_str().as_bytes())?;
        let parent = self.parent.map_or(AT_FDCWD, |dir| dir.as_raw_fd());
        result(call(parent as i64 as u64, name.as_ptr() as u64))
    }

    pub fn status(&self) -> io::Result<Stat> {
        let mut status = Stat::new();
        let out = &mut status as *mut Stat as u64;
        // SAFETY: the name is NUL-terminated and status is writable for the call.
        self.call(|dir, name| unsafe {
            raw::syscall4(nr::NEWFSTATAT, dir, name, out, AT_SYMLINK_NOFOLLOW.into())
        })?;
        Ok(status)
    }

    /// Open a directory for reading its entries and addressing them.
    pub fn open_directory(&self) -> io::Result<File> {
        self.open_dir(O_NOFOLLOW)
    }

    /// Resolve a supplied pathname normally, without requesting read access.
    pub fn pin_directory(&self) -> io::Result<File> {
        self.open_dir(libbreenix::fs::O_PATH)
    }

    /// Pin a directory component without reading it or following a link.
    pub fn pin_directory_nofollow(&self) -> io::Result<File> {
        self.open_dir(libbreenix::fs::O_PATH | O_NOFOLLOW)
    }

    fn open_dir(&self, mode: u32) -> io::Result<File> {
        let flags = O_DIRECTORY | mode | O_CLOEXEC;
        // SAFETY: the name is NUL-terminated for the call.
        let fd = self
            .call(|dir, name| unsafe { raw::syscall4(nr::OPENAT, dir, name, flags.into(), 0) })?;
        // SAFETY: the call returned a new descriptor for this File to own.
        Ok(unsafe { File::from_raw_fd(fd as i32) })
    }

    pub fn is_writable(&self) -> bool {
        // SAFETY: the name is NUL-terminated for the call.
        self.call(|dir, name| unsafe { raw::syscall4(nr::FACCESSAT, dir, name, W_OK.into(), 0) })
            .is_ok()
    }

    /// Remove an empty directory, or any other kind of entry.
    pub fn remove(&self, directory: bool) -> io::Result<()> {
        let flags = if directory { AT_REMOVEDIR } else { 0 };
        // SAFETY: the name is NUL-terminated for the call.
        self.call(|dir, name| unsafe { raw::syscall3(nr::UNLINKAT, dir, name, flags) })?;
        Ok(())
    }
}

fn result(value: u64) -> io::Result<u64> {
    match value as i64 {
        error @ ..=-1 => Err(io::Error::from_raw_os_error(-error as i32)),
        _ => Ok(value),
    }
}

/// The remaining names in an open directory, without dot and dot-dot.
pub fn directory_names(dir: &File) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    let mut buffer = vec![0u8; 32768];
    loop {
        // SAFETY: buffer is writable for its length during the call.
        let len = result(unsafe {
            raw::syscall3(
                nr::GETDENTS64,
                dir.as_raw_fd() as u64,
                buffer.as_mut_ptr() as u64,
                buffer.len() as u64,
            )
        })?;
        if len == 0 {
            return Ok(names);
        }
        let mut records = &buffer[..len as usize];
        while !records.is_empty() {
            let (name, rest) = record(records).ok_or(io::ErrorKind::InvalidData)?;
            if name != b"." && name != b".." {
                names.push(OsStr::from_bytes(name).to_owned());
            }
            records = rest;
        }
    }
}

/// Split one linux_dirent64: two u64s, a u16 record length, a type byte and
/// the NUL-terminated name.
fn record(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let len = u16::from_ne_bytes([*bytes.get(16)?, *bytes.get(17)?]) as usize;
    let field = bytes.get(19..len)?;
    let end = field.iter().position(|&b| b == 0)?;
    Some((&field[..end], &bytes[len..]))
}
