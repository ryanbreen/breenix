//! Extended attributes of a file: listxattr(2), getxattr(2),
//! setxattr(2), and removexattr(2). Std has no extended attribute API.
//! A list holds each name followed by a NUL.
pub mod path;
use std::{
    ffi::{c_char, CString},
    fs::File,
    io,
    os::fd::AsRawFd,
};

// Darwin's xattr(2) interfaces add options and a resource fork position.
extern "C" {
    fn flistxattr(
        fd: i32,
        buf: *mut u8,
        size: usize,
        #[cfg(target_os = "macos")] options: i32,
    ) -> isize;
    fn fgetxattr(
        fd: i32,
        name: *const c_char,
        buf: *mut u8,
        size: usize,
        #[cfg(target_os = "macos")] position: u32,
        #[cfg(target_os = "macos")] options: i32,
    ) -> isize;
    fn fsetxattr(
        fd: i32,
        name: *const c_char,
        buf: *const u8,
        size: usize,
        #[cfg(target_os = "macos")] position: u32,
        flags: i32,
    ) -> i32;
    fn fremovexattr(fd: i32, name: *const c_char, #[cfg(target_os = "macos")] options: i32) -> i32;
}

fn count(n: isize) -> io::Result<usize> {
    usize::try_from(n).map_err(|_| io::Error::last_os_error())
}

/// Write the names into `names` and return their total length.
pub fn list(file: &File, names: &mut [u8]) -> io::Result<usize> {
    // SAFETY: the call writes at most names.len() bytes to that exclusive
    // slice. Std cannot list attributes.
    count(unsafe {
        flistxattr(
            file.as_raw_fd(),
            names.as_mut_ptr(),
            names.len(),
            #[cfg(target_os = "macos")]
            0,
        )
    })
}

/// Read one value into `value` and return its length.
pub fn get(file: &File, name: &[u8], value: &mut [u8]) -> io::Result<usize> {
    let name = CString::new(name)?;
    // SAFETY: name is NUL-terminated and outlives the call, which writes at
    // most value.len() bytes to that exclusive slice. Std cannot read one.
    count(unsafe {
        fgetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            value.as_mut_ptr(),
            value.len(),
            #[cfg(target_os = "macos")]
            0,
            #[cfg(target_os = "macos")]
            0,
        )
    })
}

/// Create or replace one value.
pub fn set(file: &File, name: &[u8], value: &[u8]) -> io::Result<()> {
    let name = CString::new(name)?;
    // SAFETY: name is NUL-terminated, and the call only reads it and
    // value.len() bytes of value. The flag word 0 creates or replaces.
    // Std cannot set an attribute.
    super::os::posix::checked(unsafe {
        fsetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            value.as_ptr(),
            value.len(),
            #[cfg(target_os = "macos")]
            0,
            0,
        )
    })
}

pub fn remove(file: &File, name: &[u8]) -> io::Result<()> {
    let name = CString::new(name)?;
    // SAFETY: the call only reads the NUL-terminated name, which outlives
    // it. Std cannot remove an attribute.
    super::os::posix::checked(unsafe {
        fremovexattr(
            file.as_raw_fd(),
            name.as_ptr(),
            #[cfg(target_os = "macos")]
            0,
        )
    })
}
