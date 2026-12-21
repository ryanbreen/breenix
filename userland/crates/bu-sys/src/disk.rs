//! Linux LP64 mount(2) and blockdev(8) requests on both supported architectures.
//! macOS and FreeBSD take neither Linux's mount flags and option string nor
//! its block-device requests, so there both refuse as unsupported.
#[cfg(target_os = "breenix")]
use libbreenix::syscall::{nr, raw};
#[cfg(any(target_os = "breenix", target_os = "linux"))]
use std::{
    ffi::CString,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
};
use std::{ffi::OsStr, io, os::fd::BorrowedFd};

#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
pub fn attach(_: &OsStr, _: &OsStr, _: &OsStr, _: u64, _: &OsStr) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "breenix")]
fn result(ret: u64) -> io::Result<()> {
    if (ret as i64) < 0 {
        Err(io::Error::from_raw_os_error(-(ret as i32)))
    } else {
        Ok(())
    }
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn attach(
    source: &OsStr,
    target: &OsStr,
    kind: &OsStr,
    flags: u64,
    data: &OsStr,
) -> io::Result<()> {
    let s = CString::new(source.as_bytes())?;
    let t = CString::new(target.as_bytes())?;
    let k = CString::new(kind.as_bytes())?;
    let d = CString::new(data.as_bytes())?;
    let ptr = if data.is_empty() {
        std::ptr::null()
    } else {
        d.as_ptr()
    };
    #[cfg(target_os = "breenix")]
    {
        // The UFS mount ABI takes a descriptor pointer, never a string.
        if kind == "ufs" && !ptr.is_null() {
            return Err(io::Error::other("ufs requires a filesystem daemon"));
        }
        // SAFETY: all C strings and the optional string data live across the call.
        result(unsafe {
            raw::syscall5(
                nr::MOUNT,
                s.as_ptr() as u64,
                t.as_ptr() as u64,
                k.as_ptr() as u64,
                flags,
                ptr as u64,
            )
        })
    }
    #[cfg(target_os = "linux")]
    {
        use std::ffi::c_char;
        extern "C" {
            fn mount(
                s: *const c_char,
                t: *const c_char,
                k: *const c_char,
                f: u64,
                d: *const c_char,
            ) -> i32;
        }
        // SAFETY: mount borrows the terminated strings only for the duration of the call.
        if unsafe { mount(s.as_ptr(), t.as_ptr(), k.as_ptr(), flags, ptr) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Block {
    SetReadOnly = 0x125d,
    ReadOnly = 0x125e,
    Reread = 0x125f,
    ReadAhead = 0x1263,
    Sector = 0x1268,
    BlockSize = 0x80081270,
    Size = 0x80081272,
}
impl Block {
    #[cfg(not(any(target_os = "breenix", target_os = "linux")))]
    pub fn apply(self, _: BorrowedFd<'_>) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }
    #[cfg(any(target_os = "breenix", target_os = "linux"))]
    pub fn apply(self, file: BorrowedFd<'_>) -> io::Result<u64> {
        // The supported requests transfer a native int, unsigned long, or u64.
        // Both Breenix targets and their Linux counterparts are little-endian.
        let mut word = u64::from(matches!(self, Self::SetReadOnly));
        let fd = file.as_raw_fd();
        let arg = if matches!(self, Self::Reread) {
            std::ptr::null_mut()
        } else {
            &mut word as *mut u64
        };
        #[cfg(target_os = "breenix")]
        // SAFETY: only the fixed requests above can be sent. Each fits the aligned word.
        result(unsafe { raw::syscall3(nr::IOCTL, fd as u64, self as u64, arg as u64) })?;
        #[cfg(target_os = "linux")]
        {
            extern "C" {
                fn ioctl(fd: i32, request: usize, ...) -> i32;
            }
            // SAFETY: the closed request list limits transfers to the live word or no data.
            if unsafe { ioctl(fd, self as usize, arg) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(word)
    }
}
