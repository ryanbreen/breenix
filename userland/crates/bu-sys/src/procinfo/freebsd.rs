//! FreeBSD backend: queued signals and record locks.
use std::{io, os::fd::BorrowedFd};

pub fn sigqueue(pid: i32, signal: i32, value: i32) -> io::Result<()> {
    super::queue(pid, signal, value)
}

pub fn record_lock_owner(fd: BorrowedFd<'_>) -> io::Result<Option<i32>> {
    // fcntl(2), struct flock: start, length, PID, type, whence, system ID.
    #[repr(C)]
    struct Lock {
        start: i64,
        len: i64,
        pid: i32,
        kind: i16,
        whence: i16,
        system: i32,
    }
    const F_GETLK: i32 = 11;
    const F_RDLCK: i16 = 1;
    const F_UNLCK: i16 = 2;
    let mut lock = Lock {
        start: 0,
        len: 0,
        pid: 0,
        kind: F_RDLCK,
        whence: 0,
        system: 0,
    };
    super::query_lock(fd, F_GETLK, &mut lock)?;
    Ok((lock.kind != F_UNLCK).then_some(lock.pid))
}
