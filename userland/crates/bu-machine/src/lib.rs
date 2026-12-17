//! Breenix integration commands also used on Linux.
use bu_sys::{user_ids, Mount, Timespec};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
    path::Path,
};

pub mod klog;
pub mod process;
pub mod timex;
pub mod vt;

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

/// Read the selected process's mount file.
pub fn mounts_at(path: &Path) -> io::Result<Vec<Mount>> {
    Mount::parse(&std::fs::read(path)?)
}

/// Intel SDM volume 2A, CPUID. The caller selects a supported leaf and subleaf.
#[cfg(target_arch = "x86_64")]
pub fn cpuid(leaf: u32, index: u32) -> std::arch::x86_64::CpuidResult {
    // SAFETY: CPUID is available at user privilege on Breenix x86-64.
    unsafe { std::arch::x86_64::__cpuid_count(leaf, index) }
}
