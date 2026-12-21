//! File operations a file server applies by path for a client, which std
//! has no call for: a checked close, truncation and time setting by name,
//! and a rename that refuses to replace its target.
use std::ffi::{c_char, CString};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::IntoRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

extern "C" {
    fn close(fd: i32) -> i32;
    fn truncate(path: *const c_char, length: i64) -> i32;
    fn utime(path: *const c_char, times: *const [i64; 2]) -> i32;
}

fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| ErrorKind::InvalidInput.into())
}

/// Close `file` and report the error close(2) returns, which dropping it
/// discards.
pub fn close_checked(file: File) -> io::Result<()> {
    // SAFETY: into_raw_fd consumes the File that owned the descriptor, so
    // the descriptor has no other owner to use or close it after this call.
    checked(unsafe { close(file.into_raw_fd()) })
}

/// truncate(2): set the length of the file at `path` without opening it.
pub fn truncate_path(path: &Path, length: u64) -> io::Result<()> {
    let length = i64::try_from(length).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    let path = c_path(path)?;
    // SAFETY: path is a terminated name that outlives the call, which only
    // reads it.
    checked(unsafe { truncate(path.as_ptr(), length) })
}

/// utime(2): set the access and modification times of `path`, in whole
/// seconds, without opening it.
pub fn set_path_times(path: &Path, accessed: i64, modified: i64) -> io::Result<()> {
    let path = c_path(path)?;
    let times = [accessed, modified];
    // SAFETY: the name and the two time_t values outlive the call, which
    // only reads them.
    checked(unsafe { utime(path.as_ptr(), &times) })
}

/// Rename `old` to `new`, refusing with an error when `new` exists. On a
/// system without such a rename it returns Unsupported instead of replacing.
pub fn rename_exclusive(old: &Path, new: &Path) -> io::Result<()> {
    rename_no_replace(&c_path(old)?, &c_path(new)?)
}

#[cfg(target_os = "breenix")]
fn rename_no_replace(old: &CString, new: &CString) -> io::Result<()> {
    use libbreenix::syscall::{nr, raw::syscall5};
    const AT_FDCWD: u64 = -100i64 as u64;
    const RENAME_NOREPLACE: u64 = 1;
    // SAFETY: both terminated names outlive the call, which only reads them.
    let result = unsafe {
        syscall5(
            nr::RENAMEAT2,
            AT_FDCWD,
            old.as_ptr() as u64,
            AT_FDCWD,
            new.as_ptr() as u64,
            RENAME_NOREPLACE,
        )
    } as i64;
    if result < 0 {
        let errno = -result as i32;
        if errno == libbreenix::errno::Errno::ENOSYS as i32 {
            // An older kernel provides only replacing rename. Fail closed.
            return Err(ErrorKind::Unsupported.into());
        }
        return Err(io::Error::from_raw_os_error(errno));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn rename_no_replace(old: &CString, new: &CString) -> io::Result<()> {
    extern "C" {
        fn renamex_np(old: *const c_char, new: *const c_char, flags: u32) -> i32;
    }
    const RENAME_EXCL: u32 = 4;
    // SAFETY: both terminated names outlive the call, which only reads them.
    checked(unsafe { renamex_np(old.as_ptr(), new.as_ptr(), RENAME_EXCL) })
}

#[cfg(not(any(target_os = "breenix", target_os = "macos")))]
fn rename_no_replace(_old: &CString, _new: &CString) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn path_operations_reach_the_file() {
        let dir = std::env::temp_dir().join(format!("bu-sys-server-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        fs::write(&file, b"0123456789").unwrap();
        truncate_path(&file, 4).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"0123");
        set_path_times(&file, 1_000_000, 2_000_000).unwrap();
        let meta = fs::metadata(&file).unwrap();
        assert_eq!((meta.atime(), meta.mtime()), (1_000_000, 2_000_000));
        close_checked(File::open(&file).unwrap()).unwrap();
        let other = dir.join("other");
        fs::write(&other, b"x").unwrap();
        if cfg!(target_os = "macos") {
            assert!(rename_exclusive(&file, &other).is_err());
            assert_eq!(fs::read(&other).unwrap(), b"x");
            fs::remove_file(&other).unwrap();
            rename_exclusive(&file, &other).unwrap();
            assert_eq!(fs::read(&other).unwrap(), b"0123");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
