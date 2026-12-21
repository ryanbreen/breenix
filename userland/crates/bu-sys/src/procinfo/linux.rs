//! Linux backend. The process table is proc(5), which bu-proc reads.
use std::{io, os::fd::BorrowedFd};

pub fn sigqueue(pid: i32, signal: i32, value: i32) -> io::Result<()> {
    super::queue(pid, signal, value)
}

pub fn record_lock_owner(fd: BorrowedFd<'_>) -> io::Result<Option<i32>> {
    // fcntl(2), LP64 struct flock: type, whence, start, length, PID.
    #[repr(C)]
    struct Lock {
        kind: i16,
        whence: i16,
        start: i64,
        len: i64,
        pid: i32,
    }
    const F_GETLK: i32 = 5;
    const F_RDLCK: i16 = 0;
    const F_UNLCK: i16 = 2;
    let mut lock = Lock {
        kind: F_RDLCK,
        whence: 0,
        start: 0,
        len: 0,
        pid: 0,
    };
    super::query_lock(fd, F_GETLK, &mut lock)?;
    Ok((lock.kind != F_UNLCK).then_some(lock.pid))
}
