//! Counted NIS names. Darwin and FreeBSD keep these outside uname.
use std::io;
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn get() -> io::Result<Vec<u8>> {
    Ok(crate::system_fields()?[5].as_encoded_bytes().to_vec())
}
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub fn get() -> io::Result<Vec<u8>> {
    // SAFETY: macOS and FreeBSD declare getdomainname(3) with a buffer and its
    // int length, and it writes at most that many bytes.
    unsafe extern "C" {
        fn getdomainname(buf: *mut u8, len: i32) -> i32;
    }
    let mut b = [0; 256];
    // SAFETY: the exclusive array is writable for the indicated length.
    if unsafe { getdomainname(b.as_mut_ptr(), b.len() as i32) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(b.split(|x| *x == 0).next().unwrap_or_default().to_vec())
}
pub fn set(name: &[u8]) -> io::Result<()> {
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::syscall::{nr, raw};
        // SAFETY: the kernel reads the counted bytes only during this call.
        let rc =
            unsafe { raw::syscall2(nr::SETDOMAINNAME, name.as_ptr() as u64, name.len() as u64) }
                as i64;
        if rc < 0 {
            return Err(io::Error::from_raw_os_error(-rc as i32));
        }
    }
    #[cfg(not(target_os = "breenix"))]
    {
        #[cfg(target_os = "linux")]
        type Length = usize;
        #[cfg(not(target_os = "linux"))]
        type Length = i32;
        // SAFETY: setdomainname(2) reads len bytes of name; Linux takes the
        // length as size_t, macOS and FreeBSD as int.
        unsafe extern "C" {
            fn setdomainname(name: *const u8, len: Length) -> i32;
        }
        #[cfg(target_os = "linux")]
        let len = name.len();
        #[cfg(not(target_os = "linux"))]
        let len = Length::try_from(name.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: name is readable for exactly len bytes.
        if unsafe { setdomainname(name.as_ptr(), len) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
