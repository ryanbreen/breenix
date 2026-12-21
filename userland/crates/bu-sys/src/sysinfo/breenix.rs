//! Breenix backend. Its System V IPC calls take Linux's operation numbers.
use super::Ipc;
use libbreenix::syscall::{
    nr,
    raw::{syscall3, syscall4},
};
use std::io::{Error, Result};

fn result(raw: u64) -> Result<u64> {
    libbreenix::error::Error::from_syscall(raw as i64)
        .map_err(|libbreenix::error::Error::Os(errno)| Error::from_raw_os_error(errno as i32))
}

pub fn control(kind: Ipc, id: i32, op: i32, record: &mut [u64; 16]) -> Result<u64> {
    let call = match kind {
        Ipc::Queue => nr::MSGCTL,
        Ipc::Semaphore => nr::SEMCTL,
        Ipc::Memory => nr::SHMCTL,
    };
    let (op, ptr) = (op as u64, record.as_mut_ptr() as u64);
    // SAFETY: the exclusive 128-byte record is larger than the largest output record.
    // semctl has a leading semaphore index after the identifier.
    result(unsafe {
        if call == nr::SEMCTL {
            syscall4(call, id as u64, 0, op, ptr)
        } else {
            syscall3(call, id as u64, op, ptr)
        }
    })
}

pub fn create(kind: Ipc, size: u64, mode: u32) -> Result<i32> {
    const IPC_PRIVATE: u64 = 0;
    let mode = u64::from(mode);
    // SAFETY: these calls take scalar arguments only.
    let id = result(unsafe {
        match kind {
            Ipc::Queue => syscall3(nr::MSGGET, IPC_PRIVATE, mode, 0),
            Ipc::Semaphore => syscall3(nr::SEMGET, IPC_PRIVATE, size, mode),
            Ipc::Memory => syscall3(nr::SHMGET, IPC_PRIVATE, size, mode),
        }
    })?;
    Ok(id as i32)
}

pub fn semaphore(id: i32, index: u64, op: i32) -> Result<u64> {
    // SAFETY: GETVAL, GETNCNT, GETZCNT, and GETPID take scalar arguments only.
    result(unsafe { syscall4(nr::SEMCTL, id as u64, index, op as u64, 0) })
}

pub fn missing(error: &Error) -> bool {
    error.raw_os_error() == Some(libbreenix::Errno::EINVAL as i32)
        || error.raw_os_error() == Some(crate::errno::EIDRM)
}

// Breenix syscall numbers for sched_setaffinity(2) and sched_getaffinity(2).
#[cfg(target_arch = "aarch64")]
const SETAFFINITY: u64 = 122;
#[cfg(target_arch = "x86_64")]
const SETAFFINITY: u64 = 203;
const GETAFFINITY: u64 = SETAFFINITY + 1;

/// sched_getaffinity(2) for the calling thread. Return the bytes written.
pub fn cpu_affinity(mask: &mut [u8]) -> Result<usize> {
    // SAFETY: the kernel writes at most mask.len() bytes into the slice.
    result(unsafe { syscall3(GETAFFINITY, 0, mask.len() as u64, mask.as_mut_ptr() as u64) })
        .map(|n| n as usize)
}

/// sched_setaffinity(2) for the calling thread.
pub fn set_cpu_affinity(mask: &[u8]) -> Result<()> {
    // SAFETY: the kernel reads exactly mask.len() bytes from the slice.
    result(unsafe { syscall3(SETAFFINITY, 0, mask.len() as u64, mask.as_ptr() as u64) })
        .map(|_| ())
}
