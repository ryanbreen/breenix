//! The lckpwdf(3) lock on `etc/.pwd.lock`: a POSIX record lock over the whole
//! file, through EOF and any later extension, held until it is released or the
//! descriptor closes. fcntl(2) F_SETLKW waits for a conflicting holder.
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

/// Take (`lock`) or release a write lock on the whole file, waiting for a
/// conflicting holder and retrying a wait that a signal interrupts.
pub fn lock_whole_file(fd: BorrowedFd<'_>, lock: bool) -> io::Result<()> {
    loop {
        match set_lock(fd.as_raw_fd(), lock) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

/// Linux and Breenix share the LP64 struct flock: type, whence, start,
/// length, PID.
#[cfg(any(target_os = "linux", target_os = "breenix"))]
#[repr(C)]
struct Flock {
    kind: i16,
    whence: i16,
    start: i64,
    len: i64,
    pid: i32,
}
#[cfg(any(target_os = "linux", target_os = "breenix"))]
const SETLKW: i32 = 7;
#[cfg(any(target_os = "linux", target_os = "breenix"))]
const WRLCK: i16 = 1;

/// macOS's sys/fcntl.h struct flock: start, length, PID, type, whence.
#[cfg(target_os = "macos")]
#[repr(C)]
struct Flock {
    start: i64,
    len: i64,
    pid: i32,
    kind: i16,
    whence: i16,
}
#[cfg(target_os = "macos")]
const SETLKW: i32 = 9;
#[cfg(target_os = "macos")]
const WRLCK: i16 = 3;

/// FreeBSD's struct flock: start, length, PID, type, whence, system ID.
#[cfg(target_os = "freebsd")]
#[repr(C)]
struct Flock {
    start: i64,
    len: i64,
    pid: i32,
    kind: i16,
    whence: i16,
    system: i32,
}
#[cfg(target_os = "freebsd")]
const SETLKW: i32 = 13;
#[cfg(target_os = "freebsd")]
const WRLCK: i16 = 3;

const UNLCK: i16 = 2;

fn whole_file(lock: bool) -> Flock {
    Flock {
        kind: if lock { WRLCK } else { UNLCK },
        whence: 0,
        start: 0,
        len: 0,
        pid: 0,
        #[cfg(target_os = "freebsd")]
        system: 0,
    }
}

#[cfg(target_os = "breenix")]
fn set_lock(fd: i32, lock: bool) -> io::Result<()> {
    use libbreenix::syscall::{nr, raw::syscall3};
    let mut record = whole_file(lock);
    // SAFETY: the descriptor is borrowed by the caller for the call, and
    // F_SETLKW reads the struct flock, which outlives the system call.
    let ret = unsafe {
        syscall3(
            nr::FCNTL,
            fd as u64,
            SETLKW as u64,
            &mut record as *mut Flock as u64,
        )
    } as i64;
    if ret < 0 {
        return Err(io::Error::from_raw_os_error(-ret as i32));
    }
    Ok(())
}

#[cfg(not(target_os = "breenix"))]
fn set_lock(fd: i32, lock: bool) -> io::Result<()> {
    extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
    }
    let mut record = whole_file(lock);
    // SAFETY: the descriptor is borrowed by the caller for the call, and
    // F_SETLKW reads the host's struct flock behind the exclusive borrow.
    // Std has no record locks.
    if unsafe { fcntl(fd, SETLKW, &mut record as *mut Flock) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
