//! umount2(2) accepts a NUL-terminated pathname, including non-UTF-8 bytes.
use std::{
    ffi::{CString, OsStr},
    io,
    os::unix::ffi::OsStrExt,
};
pub fn unmount(path: &OsStr, flags: u32) -> io::Result<()> {
    let name = CString::new(path.as_bytes())?;
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::syscall::{nr, raw};
        // SAFETY: the pathname stays alive and terminated through the syscall.
        let result =
            unsafe { raw::syscall2(nr::UMOUNT2, name.as_ptr() as u64, u64::from(flags)) } as i64;
        if result < 0 {
            return Err(io::Error::from_raw_os_error(-result as i32));
        }
    }
    #[cfg(target_os = "linux")]
    {
        extern "C" {
            fn umount2(path: *const std::ffi::c_char, flags: i32) -> i32;
        }
        // SAFETY: umount2 borrows the terminated name only during this call.
        if unsafe { umount2(name.as_ptr(), flags as i32) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
