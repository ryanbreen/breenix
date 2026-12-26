//! A rename that never replaces a file, for Files and Gus Kit.
use std::{io, path::Path};
#[cfg(not(target_os = "breenix"))]
use std::fs;
#[cfg(target_os = "breenix")]
use std::os::unix::ffi::OsStrExt;

/// renameat2(2) with RENAME_NOREPLACE: the file system checks and renames in one step.
#[cfg(target_os = "breenix")]
pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use libbreenix::syscall::{nr, raw};
    const AT_FDCWD: u64 = -100i64 as u64;
    const RENAME_NOREPLACE: u64 = 1;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both strings end in a null and outlive the call, which only reads them.
    let result = unsafe {
        raw::syscall5(nr::RENAMEAT2, AT_FDCWD, from.as_ptr() as u64, AT_FDCWD, to.as_ptr() as u64, RENAME_NOREPLACE)
    } as i64;
    if result < 0 { Err(io::Error::from_raw_os_error(-result as i32)) } else { Ok(()) }
}

/// The host tests' stand-in, a check and then a rename; those tests write from one thread.
#[cfg(not(target_os = "breenix"))]
pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    if to.symlink_metadata().is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}
