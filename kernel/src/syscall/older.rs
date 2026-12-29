//! Calls that x86-64 kept when newer ones took their place. ARM64 never had
//! them. Programs built for older C libraries, and some that call by number,
//! still make them. Each is an entry to the newer call.

use super::at_path::AT_FDCWD;
use super::errno::{EFAULT, EINVAL};
use super::fs::{self, UtimeTimespec, O_CREAT, O_TRUNC, O_WRONLY};
use super::userptr::{copy_cstr_from_user, copy_from_user, copy_to_user, read_user_bytes, write_user_bytes};
use super::{older_layout, SyscallResult};
use alloc::vec::Vec;

const GETDENTS: u64 = 78;
const CREAT: u64 = 85;
const GETPGRP: u64 = 111;
const UTIME: u64 = 132;
const USTAT: u64 = 136;
const SYSFS: u64 = 139;
const EPOLL_CREATE: u64 = 213;
const UTIMES: u64 = 235;
const FUTIMESAT: u64 = 261;

/// What the call `number` answers, or None for a number that is not one of them.
pub(super) fn dispatch(number: u64, a: [u64; 6]) -> Option<SyscallResult> {
    Some(match number {
        GETDENTS => match fs::sys_getdents64(a[0] as i32, a[1], u64::from(a[2] as u32)) {
            SyscallResult::Ok(bytes) => result(dirents(a[1], bytes as usize)),
            error => error,
        },
        CREAT => fs::sys_open(a[0], O_CREAT | O_WRONLY | O_TRUNC, a[1] as u32),
        GETPGRP => super::session::sys_getpgid(0),
        UTIME => set_times(AT_FDCWD, a[0], utimbuf(a[1])),
        USTAT => result(ustat(a[0], a[1])),
        SYSFS => result(sysfs(a[0] as i32, a[1], a[2])),
        // epoll_create(2): size "must still be greater than zero", and is not used.
        EPOLL_CREATE if a[0] as i32 <= 0 => SyscallResult::Err(EINVAL as u64),
        EPOLL_CREATE => super::epoll::sys_epoll_create1(0),
        UTIMES => set_times(AT_FDCWD, a[0], timevals(a[1])),
        // Without a pathname, futimesat(2) is of the file that dirfd is open on.
        FUTIMESAT if a[1] == 0 => match timevals(a[2]) {
            Ok(times) => fs::set_times(a[0] as i32, 0, times, 0),
            Err(errno) => SyscallResult::Err(errno),
        },
        FUTIMESAT => set_times(a[0] as i32, a[1], timevals(a[2])),
        _ => return None,
    })
}

fn result(result: Result<u64, u64>) -> SyscallResult {
    super::iovec::transfer_result(result)
}

/// Rewrite the `length` bytes of records that getdents64(2) has just put at `buffer`.
fn dirents(buffer: u64, length: usize) -> Result<u64, u64> {
    let mut records = Vec::new();
    records.try_reserve_exact(length).map_err(|_| super::errno::ENOMEM as u64)?;
    records.resize(length, 0);
    read_user_bytes(records.as_mut_ptr(), buffer, length)?;
    // Another thread can have written there since.
    if !older_layout::dirents(&mut records) {
        return Err(EFAULT as u64);
    }
    write_user_bytes(buffer, records.as_ptr(), length)?;
    Ok(length as u64)
}

type Times = Option<[UtimeTimespec; 2]>;

fn set_times(dirfd: i32, path: u64, times: Result<Times, u64>) -> SyscallResult {
    match times {
        Ok(_) if path == 0 => SyscallResult::Err(EFAULT as u64),
        Ok(times) => fs::set_times(dirfd, path, times, 0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// utime(2): `struct utimbuf`, two counts of seconds.
fn utimbuf(address: u64) -> Result<Times, u64> {
    if address == 0 {
        return Ok(None);
    }
    let seconds: [i64; 2] = copy_from_user(address as *const [i64; 2])?;
    Ok(Some(seconds.map(|tv_sec| UtimeTimespec { tv_sec, tv_nsec: 0 })))
}

fn timevals(address: u64) -> Result<Times, u64> {
    if address == 0 {
        return Ok(None);
    }
    let pairs = older_layout::times(copy_from_user(address as *const [[i64; 2]; 2])?).ok_or(EINVAL as u64)?;
    Ok(Some(pairs.map(|[tv_sec, tv_nsec]| UtimeTimespec { tv_sec, tv_nsec })))
}

/// ustat(2): the free blocks and inodes of the mounted filesystem whose files
/// have `st_dev` equal to `device`. EINVAL when there is none.
fn ustat(device: u64, buffer: u64) -> Result<u64, u64> {
    let space = crate::fs::permissions::Credentials::current(false)?.space;
    let fs = crate::fs::vfs::mount::of_device(space, device).ok_or(EINVAL as u64)?;
    let stats = fs.statfs().map_err(u64::from)?;
    let bytes = older_layout::ustat(stats.free_blocks, stats.free_inodes);
    write_user_bytes(buffer, bytes.as_ptr(), bytes.len())?;
    Ok(0)
}

/// sysfs(2): the kinds of filesystem by name and by number, in the order of
/// /proc/filesystems.
fn sysfs(option: i32, first: u64, buffer: u64) -> Result<u64, u64> {
    let kinds = || crate::fs::procfs::filesystem_kinds();
    match option {
        1 => {
            let name = copy_cstr_from_user(first)?;
            kinds().position(|kind| kind == name).map(|at| at as u64).ok_or(EINVAL as u64)
        }
        2 => {
            let name = kinds().nth(u64::from(first as u32) as usize).ok_or(EINVAL as u64)?;
            write_user_bytes(buffer, name.as_ptr(), name.len())?;
            copy_to_user((buffer + name.len() as u64) as *mut u8, &0)?;
            Ok(0)
        }
        3 => Ok(kinds().count() as u64),
        _ => Err(EINVAL as u64),
    }
}
