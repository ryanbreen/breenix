//! The public keys are stable across targets. Only native selectors cross the ABI.
#[cfg(not(target_os = "breenix"))]
use crate::os::config::{self, CS, PC, SC};
use std::{ffi::CString, io, os::unix::ffi::OsStrExt, path::Path};

extern "C" {
    fn sysconf(name: i32) -> i64;
    fn pathconf(path: *const u8, name: i32) -> i64;
    fn confstr(name: i32, buf: *mut u8, len: usize) -> usize;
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
    crate::errno::clear();
    let value = call();
    if value != sentinel {
        return Ok(Some(value));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(0) {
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
    // SAFETY: sysconf(3) takes one integer. Std has no system limits.
    query(-1, || unsafe { sysconf(key) })
}

/// Utility syntax follows the host's _SC_2_VERSION unless explicitly overridden.
pub fn posix2_version() -> i64 {
    std::env::var("_POSIX2_VERSION")
        .ok()
        .and_then(|s| s.parse().ok())
        .or_else(|| system(46).ok().flatten())
        .unwrap_or(200112)
}

/// Physical memory in bytes for percentage-based command limits.
#[cfg(not(target_os = "breenix"))]
pub fn physical_memory() -> io::Result<usize> {
    // Stable configuration keys for _PHYS_PAGES and PAGESIZE in os/config.rs.
    let positive = |key| match system(key)? {
        Some(n @ 1..) => Ok(n as usize),
        _ => Err(io::Error::from(io::ErrorKind::Unsupported)),
    };
    positive(85)?
        .checked_mul(positive(30)?)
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
    // SAFETY: pathconf(2) only reads the terminated path, which outlives the
    // call. Std has no path limits.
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

/// Copy as much of a string as fits and return its size with the terminator.
fn copy_string(key: i32, buf: &mut [u8]) -> io::Result<Option<usize>> {
    let out = if buf.is_empty() {
        std::ptr::null_mut()
    } else {
        buf.as_mut_ptr()
    };
    // SAFETY: confstr(3) writes at most buf.len() bytes to the exclusive slice,
    // and skips a null pointer. Std has no configuration strings.
    query(0, || unsafe { confstr(key, out, buf.len()) })
}

pub fn string(key: i32) -> io::Result<Option<bu_bytes::ByteString>> {
    #[cfg(not(target_os = "breenix"))]
    let Some(key) = selector(CS, key)?
    else {
        return Ok(None);
    };
    let Some(len) = copy_string(key, &mut [])? else {
        return Ok(None);
    };
    let mut bytes = vec![0; len];
    let Some(actual) = copy_string(key, &mut bytes)? else {
        return Ok(None);
    };
    if actual > len {
        return Err(io::Error::other("configuration string changed"));
    }
    bytes.truncate(actual - 1);
    Ok(Some(bu_bytes::ByteString(bytes)))
}
