//! The public keys are stable across targets. Only native selectors cross the ABI.
#[cfg(not(target_os = "breenix"))]
use crate::os::config::{self, CS, PC, SC};
use std::{ffi::CString, io, os::unix::ffi::OsStrExt, path::Path};

extern "C" {
    fn sysconf(name: i32) -> i64;
    fn pathconf(path: *const u8, name: i32) -> i64;
    fn confstr(name: i32, buf: *mut u8, len: usize) -> usize;
    #[cfg(target_os = "breenix")]
    fn __errno_location() -> *mut i32;
}

#[cfg(not(target_os = "breenix"))]
fn selector(rows: &[config::Row], key: i32) -> io::Result<Option<i32>> {
    rows.iter()
        .find(|row| row.1 == key)
        .map(|row| row.2)
        .ok_or_else(|| io::ErrorKind::InvalidInput.into())
}

// A sentinel with unchanged errno means the limit is indeterminate.
fn query<T: PartialEq>(sentinel: T, call: impl FnOnce() -> T) -> io::Result<Option<T>> {
    #[cfg(target_os = "breenix")]
    // SAFETY: Breenix exposes a writable errno slot for the current thread.
    unsafe {
        *__errno_location() = 0
    };
    #[cfg(target_os = "breenix")]
    let unchanged = 0;
    #[cfg(not(target_os = "breenix"))]
    let unchanged = {
        // fcntl(2) sets EBADF for an invalid descriptor. That distinguishes
        // unchanged errno from the documented scalar and pathname errors.
        // SAFETY: F_GETFD takes no third argument and -1 cannot name a file.
        unsafe { crate::fcntl(-1, crate::os::F_GETFD) };
        crate::os::EBADF
    };
    let value = call();
    if value != sentinel {
        return Ok(Some(value));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(unchanged) {
        Ok(None)
    } else {
        Err(error)
    }
}

pub fn system(key: i32) -> io::Result<Option<i64>> {
    // Under a cpuset, musl's _SC_NPROCESSORS_CONF follows affinity.
    // Prefer the system-wide processor records (proc_cpuinfo(5)).
    #[cfg(all(target_os = "linux", target_env = "musl"))]
    if key == 83 {
        let count = crate::system::cpuinfo_count();
        if count > 0 {
            return Ok(Some(count as i64));
        }
    }
    #[cfg(not(target_os = "breenix"))]
    let Some(key) = selector(SC, key)?
    else {
        return Ok(None);
    };
    // SAFETY: the argument is a scalar query number.
    query(-1, || unsafe { sysconf(key) })
}

#[cfg(not(target_os = "breenix"))]
fn positive(key: i32) -> io::Result<usize> {
    match system(key)? {
        Some(n @ 1..) => Ok(n as usize),
        _ => Err(io::ErrorKind::Unsupported.into()),
    }
}

// Stable configuration keys for _PHYS_PAGES and PAGESIZE in os/config.rs.
#[cfg(not(target_os = "breenix"))]
pub fn page_size() -> io::Result<usize> {
    positive(30)
}

/// Physical memory in bytes for percentage-based command limits.
#[cfg(not(target_os = "breenix"))]
pub fn physical_memory() -> io::Result<usize> {
    positive(85)?
        .checked_mul(page_size()?)
        .ok_or_else(|| io::Error::other("physical memory size overflow"))
}

pub fn path(key: i32, file: &Path) -> io::Result<Option<i64>> {
    let path = CString::new(file.as_os_str().as_bytes())?;
    #[cfg(all(target_os = "linux", target_env = "musl"))]
    // Some fixed limits succeed even for missing paths on this runtime.
    std::fs::metadata(file)?;
    #[cfg(not(target_os = "breenix"))]
    let Some(native) = selector(PC, key)?
    else {
        return Ok(None);
    };
    #[cfg(target_os = "breenix")]
    let native = key;
    // SAFETY: the terminated path lives through the query.
    let result = query(-1, || unsafe { pathconf(path.as_ptr().cast(), native) });
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    // MAX_CANON, MAX_INPUT, and VDISABLE apply only to terminals.
    // getconf -a reports these as undefined for a directory.
    if matches!(key, 1 | 2 | 8)
        && result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::InvalidInput)
    {
        return Ok(None);
    }
    result
}

pub fn string(key: i32) -> io::Result<Option<bu_bytes::ByteString>> {
    #[cfg(not(target_os = "breenix"))]
    let Some(key) = selector(CS, key)?
    else {
        return Ok(None);
    };
    // SAFETY: a zero capacity requests only the required size.
    let Some(len) = query(0, || unsafe { confstr(key, std::ptr::null_mut(), 0) })? else {
        return Ok(None);
    };
    let mut bytes = vec![0; len];
    // SAFETY: the allocation has len writable bytes including the terminator.
    let Some(actual) = query(0, || unsafe { confstr(key, bytes.as_mut_ptr(), len) })? else {
        return Ok(None);
    };
    if actual > len {
        return Err(io::Error::other("configuration string changed"));
    }
    bytes.truncate(actual - 1);
    Ok(Some(bu_bytes::ByteString(bytes)))
}
