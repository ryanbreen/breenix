//! openat2(2): openat(2) that refuses what it does not know, and that can say how its
//! pathname is walked. `fs::namei` keeps to that.
use super::errno::{E2BIG, EAGAIN, EINVAL};
use super::fs::{O_CREAT, O_DIRECTORY, O_NOFOLLOW};
use super::SyscallResult;
use crate::fs::permissions::resolve;
use crate::ipc::fd_flags::{O_CLOEXEC, O_PATH};

/// struct open_how, the same on both architectures.
#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}
const _: () = assert!(size_of::<OpenHow>() == 24 && core::mem::offset_of!(OpenHow, resolve) == 16);

/// The flags of open(2) that Linux knows. The two architectures give the same bits
/// to four of them in another order.
const KNOWN: u64 = 0x7f_ffc3;
const O_TMPFILE: u64 = 0x40_0000;
const PAGE: u64 = 4096;

pub fn sys_openat2(dirfd: i32, pathname: u64, how: u64, size: u64) -> SyscallResult {
    match read(how, size) {
        Ok((flags, mode, resolve)) => super::fs::sys_open_from(dirfd, pathname, flags, mode, resolve),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn read(at: u64, size: u64) -> Result<(u32, u32, u32), u64> {
    let mut words = [0u64; 3];
    let known = size_of::<OpenHow>() as u64;
    if size < known {
        return Err(EINVAL as u64);
    }
    if size > PAGE {
        return Err(E2BIG as u64);
    }
    super::clone::read_extensible(&mut words, at, known as usize, (size - known) as usize)?;
    let [flags, mode, resolve] = words;
    let path_only = u64::from(O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    let makes = flags & (u64::from(O_CREAT) | O_TMPFILE) != 0;
    let confined = u64::from(resolve::BENEATH | resolve::IN_ROOT);
    if flags & !KNOWN != 0
        || flags & u64::from(O_PATH) != 0 && flags & !path_only != 0
        || mode & !if makes { 0o7777 } else { 0 } != 0
        || resolve & !0x3f != 0
        || resolve & confined == confined
    {
        return Err(EINVAL as u64);
    }
    // Nobody here knows whether a walk would wait for the disk.
    if resolve & u64::from(resolve::CACHED) != 0 {
        return Err(EAGAIN as u64);
    }
    Ok((flags as u32, mode as u32, resolve as u32))
}
