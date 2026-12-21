//! Path operations also work on symlinks and objects we cannot open for reading.
//! Linux uses distinct l* calls. Darwin uses XATTR_NOFOLLOW (1).
use super::{c_char, count, io, CString};
use std::{os::unix::ffi::OsStrExt, path::Path};

extern "C" {
    fn listxattr(
        path: *const c_char,
        buf: *mut u8,
        size: usize,
        #[cfg(target_os = "macos")] options: i32,
    ) -> isize;
    fn getxattr(
        path: *const c_char,
        name: *const c_char,
        buf: *mut u8,
        size: usize,
        #[cfg(target_os = "macos")] position: u32,
        #[cfg(target_os = "macos")] options: i32,
    ) -> isize;
    fn setxattr(
        path: *const c_char,
        name: *const c_char,
        buf: *const u8,
        size: usize,
        #[cfg(target_os = "macos")] position: u32,
        flags: i32,
    ) -> i32;
    fn removexattr(
        path: *const c_char,
        name: *const c_char,
        #[cfg(target_os = "macos")] options: i32,
    ) -> i32;
    #[cfg(target_os = "linux")]
    fn llistxattr(path: *const c_char, buf: *mut u8, size: usize) -> isize;
    #[cfg(target_os = "linux")]
    fn lgetxattr(path: *const c_char, name: *const c_char, buf: *mut u8, size: usize) -> isize;
    #[cfg(target_os = "linux")]
    fn lsetxattr(
        path: *const c_char,
        name: *const c_char,
        buf: *const u8,
        size: usize,
        flags: i32,
    ) -> i32;
    #[cfg(target_os = "linux")]
    fn lremovexattr(path: *const c_char, name: *const c_char) -> i32;
}

pub fn list(path: &Path, no_follow: bool, buf: &mut [u8]) -> io::Result<usize> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let listxattr = if no_follow { llistxattr } else { listxattr };
    // SAFETY: the terminated path stays live. The kernel writes at most buf.len() bytes.
    count(unsafe {
        listxattr(
            path.as_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            #[cfg(target_os = "macos")]
            no_follow.into(),
        )
    })
}
pub fn get(path: &Path, no_follow: bool, name: &[u8], buf: &mut [u8]) -> io::Result<usize> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let name = CString::new(name)?;
    #[cfg(target_os = "linux")]
    let getxattr = if no_follow { lgetxattr } else { getxattr };
    // SAFETY: both terminated strings stay live. The kernel writes at most buf.len() bytes.
    count(unsafe {
        getxattr(
            path.as_ptr(),
            name.as_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            #[cfg(target_os = "macos")]
            0,
            #[cfg(target_os = "macos")]
            no_follow.into(),
        )
    })
}
pub fn set(path: &Path, no_follow: bool, name: &[u8], buf: &[u8]) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let name = CString::new(name)?;
    #[cfg(target_os = "linux")]
    let setxattr = if no_follow { lsetxattr } else { setxattr };
    // SAFETY: both terminated strings and the value slice remain readable throughout.
    crate::os::posix::checked(unsafe {
        setxattr(
            path.as_ptr(),
            name.as_ptr(),
            buf.as_ptr(),
            buf.len(),
            #[cfg(target_os = "macos")]
            0,
            #[cfg(target_os = "macos")]
            no_follow.into(),
            #[cfg(target_os = "linux")]
            0,
        )
    })
}
pub fn remove(path: &Path, no_follow: bool, name: &[u8]) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let name = CString::new(name)?;
    #[cfg(target_os = "linux")]
    let removexattr = if no_follow { lremovexattr } else { removexattr };
    // SAFETY: both terminated strings remain readable throughout.
    crate::os::posix::checked(unsafe {
        removexattr(
            path.as_ptr(),
            name.as_ptr(),
            #[cfg(target_os = "macos")]
            no_follow.into(),
        )
    })
}
