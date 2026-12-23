//! The execution domain and personality flags of personality(2), for setarch,
//! and the filesystem freeze of FIFREEZE and FITHAW, for fsfreeze.
//!
//! personality(2) on Linux is the C library's wrapper, whose declaration the
//! rust-lang libc crate gives. Breenix takes the same call (Breenix PR #4413)
//! under the system call numbers the libc crate gives for Linux:
//! `SYS_personality` is 135 on x86_64 and 92 on aarch64. Other hosts have no
//! such call and answer ENOSYS.
//!
//! FIFREEZE and FITHAW are `_IOWR('X', 119, int)` and `_IOWR('X', 120, int)`,
//! 0xc0045877 and 0xc0045878, the published ABI header's numbers, which
//! fsfreeze(8) names and Breenix PR #4422 takes; the libc crate lacks them.
//! Both take the directory of a mounted filesystem and pass an int that the
//! kernel ignores. Hosts other than Linux and Breenix answer ENOTTY, as Linux
//! does for a file whose filesystem lacks the request.
use std::{fs::File, io, os::fd::AsRawFd};

// intro(2) on macOS and FreeBSD: ENOTTY is 25 and ENOSYS 78.
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
const ENOTTY: i32 = 25;
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
const ENOSYS: i32 = 78;

/// personality(2): set the persona and return the previous one. The value
/// 0xffffffff only reads the current persona.
#[cfg(target_os = "linux")]
pub fn personality(persona: u32) -> io::Result<u32> {
    extern "C" {
        fn personality(persona: std::ffi::c_ulong) -> i32;
    }
    // SAFETY: the call takes an integer by value and touches no memory of
    // ours. Std has no wrapper for it.
    let previous = unsafe { personality(persona.into()) };
    if previous < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(previous as u32)
}

#[cfg(target_os = "breenix")]
pub fn personality(persona: u32) -> io::Result<u32> {
    use libbreenix::syscall::raw;
    #[cfg(target_arch = "x86_64")]
    const PERSONALITY: u64 = 135;
    #[cfg(target_arch = "aarch64")]
    const PERSONALITY: u64 = 92;
    // SAFETY: the call takes an integer by value and touches no memory of
    // ours. libbreenix has no wrapper for it.
    let ret = unsafe { raw::syscall1(PERSONALITY, persona.into()) } as i64;
    if ret < 0 {
        return Err(io::Error::from_raw_os_error(-ret as i32));
    }
    Ok(ret as u32)
}

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
pub fn personality(_: u32) -> io::Result<u32> {
    Err(io::Error::from_raw_os_error(ENOSYS))
}

const FIFREEZE: u64 = 0xc004_5877;
const FITHAW: u64 = 0xc004_5878;

/// FIFREEZE (`freeze`) or FITHAW on the filesystem whose directory is open.
pub fn freeze(directory: &File, freeze: bool) -> io::Result<()> {
    let request = if freeze { FIFREEZE } else { FITHAW };
    let mut ignored: i32 = 0;
    control(directory, request, &mut ignored)
}

#[cfg(target_os = "linux")]
fn control(file: &File, request: u64, arg: &mut i32) -> io::Result<()> {
    extern "C" {
        fn ioctl(fd: i32, request: usize, ...) -> i32;
    }
    // SAFETY: both requests take a pointer to an int, which is live and
    // exclusive for the synchronous call.
    if unsafe { ioctl(file.as_raw_fd(), request as usize, arg as *mut i32) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "breenix")]
fn control(file: &File, request: u64, arg: &mut i32) -> io::Result<()> {
    use libbreenix::syscall::{nr, raw};
    // SAFETY: as above; the int outlives the synchronous call.
    let ret = unsafe { raw::syscall3(nr::IOCTL, file.as_raw_fd() as u64, request, arg as *mut i32 as u64) } as i64;
    if ret < 0 {
        return Err(io::Error::from_raw_os_error(-ret as i32));
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
fn control(file: &File, _: u64, _: &mut i32) -> io::Result<()> {
    let _ = file.as_raw_fd();
    Err(io::Error::from_raw_os_error(ENOTTY))
}
