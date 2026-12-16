//! Typed access to Breenix's unistd configuration queries.
use std::{ffi::CString, io, os::unix::ffi::OsStrExt, path::Path};

extern "C" {
    fn sysconf(name: i32) -> i64;
    fn pathconf(path: *const u8, name: i32) -> i64;
    fn confstr(name: i32, buf: *mut u8, len: usize) -> usize;
    fn __errno_location() -> *mut i32;
}

// A sentinel with unchanged errno means the limit is indeterminate.
fn query<T: PartialEq>(sentinel: T, call: impl FnOnce() -> T) -> io::Result<Option<T>> {
    // SAFETY: Breenix exposes a writable errno slot for the current thread.
    unsafe { *__errno_location() = 0 };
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
    // SAFETY: the argument is a scalar query number.
    query(-1, || unsafe { sysconf(key) })
}

pub fn path(key: i32, file: &Path) -> io::Result<Option<i64>> {
    let path = CString::new(file.as_os_str().as_bytes())?;
    // SAFETY: the terminated path lives through the query.
    query(-1, || unsafe { pathconf(path.as_ptr().cast(), key) })
}

pub fn string(key: i32) -> io::Result<Option<String>> {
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
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
