//! Breenix integration commands also used on Linux.
use bu_sys::Timespec;
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

mod ipc;
pub mod klog;
mod mounts;
pub mod process;
mod sched;
pub mod timex;
pub mod vt;

#[cfg(target_arch = "x86_64")]
pub use bu_sys::cpu::cpuid;
pub use mounts::mounts_at;

fn result(raw: u64) -> io::Result<u64> {
    libbreenix::error::Error::from_syscall(raw as i64).map_err(os_error)
}

fn os_error(libbreenix::error::Error::Os(errno): libbreenix::error::Error) -> io::Error {
    io::Error::from_raw_os_error(errno as i32)
}

fn descriptor(fd: BorrowedFd<'_>) -> libbreenix::Fd {
    libbreenix::Fd::from_raw(fd.as_raw_fd() as u64)
}

fn timestamp(ts: libbreenix::types::Timespec) -> Timespec {
    Timespec {
        tv_sec: ts.tv_sec,
        tv_nsec: ts.tv_nsec,
    }
}
