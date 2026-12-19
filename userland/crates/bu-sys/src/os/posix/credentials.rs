//! The command changes credentials in a single-threaded child.
use super::checked;
use std::{
    ffi::{CStr, OsStr},
    io,
    os::unix::ffi::OsStrExt,
};

pub fn chroot(path: &CStr) -> io::Result<()> {
    std::os::unix::fs::chroot(OsStr::from_bytes(path.to_bytes()))
}

pub fn setgroups(groups: &[u32]) -> io::Result<()> {
    extern "C" {
        // setgroups(2) uses size_t on Linux and int on the other hosts.
        #[cfg(target_os = "linux")]
        fn setgroups(count: usize, groups: *const u32) -> i32;
        #[cfg(not(target_os = "linux"))]
        fn setgroups(count: i32, groups: *const u32) -> i32;
    }
    #[cfg(target_os = "linux")]
    let count = groups.len();
    #[cfg(not(target_os = "linux"))]
    let count = groups
        .len()
        .try_into()
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: setgroups(2) only reads count IDs, the length of the live
    // slice. Std has only an unstable equivalent.
    checked(unsafe { setgroups(count, groups.as_ptr()) })
}

pub fn setuid(id: u32) -> io::Result<()> {
    extern "C" {
        fn setuid(id: u32) -> i32;
    }
    // SAFETY: setuid(2) takes one integer. Std cannot change the IDs of the
    // running process.
    checked(unsafe { setuid(id) })
}
pub fn setgid(id: u32) -> io::Result<()> {
    extern "C" {
        fn setgid(id: u32) -> i32;
    }
    // SAFETY: setgid(2) takes one integer. Std cannot change the IDs of the
    // running process.
    checked(unsafe { setgid(id) })
}

#[cfg(not(target_os = "macos"))]
pub fn setresuid(real: u32, effective: u32, saved: u32) -> io::Result<()> {
    extern "C" {
        fn setresuid(r: u32, e: u32, s: u32) -> i32;
    }
    // SAFETY: setresuid(2) takes three integers. Std cannot change the IDs
    // of the running process.
    checked(unsafe { setresuid(real, effective, saved) })
}
#[cfg(not(target_os = "macos"))]
pub fn setresgid(real: u32, effective: u32, saved: u32) -> io::Result<()> {
    extern "C" {
        fn setresgid(r: u32, e: u32, s: u32) -> i32;
    }
    // SAFETY: setresgid(2) takes three integers. Std cannot change the IDs
    // of the running process.
    checked(unsafe { setresgid(real, effective, saved) })
}
#[cfg(target_os = "macos")]
pub fn setresuid(_: u32, _: u32, _: u32) -> io::Result<()> {
    super::unsupported()
}
#[cfg(target_os = "macos")]
pub fn setresgid(_: u32, _: u32, _: u32) -> io::Result<()> {
    super::unsupported()
}
