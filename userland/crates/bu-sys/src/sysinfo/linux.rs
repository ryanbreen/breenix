//! Linux backend, through the C library's System V IPC calls.
use super::Ipc;
use std::io::{Error, ErrorKind, Result};

extern "C" {
    fn msgctl(id: i32, op: i32, record: *mut u64) -> i32;
    fn semctl(id: i32, index: i32, op: i32, ...) -> i32;
    fn shmctl(id: i32, op: i32, record: *mut u64) -> i32;
    fn msgget(key: i32, flags: i32) -> i32;
    fn semget(key: i32, count: i32, flags: i32) -> i32;
    fn shmget(key: i32, size: usize, flags: i32) -> i32;
}

fn result(value: i32) -> Result<u64> {
    if value < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(value as u64)
    }
}

pub fn control(kind: Ipc, id: i32, op: i32, record: &mut [u64; 16]) -> Result<u64> {
    let record = record.as_mut_ptr();
    // SAFETY: the exclusive 128-byte record is larger than the output record of each of
    // these operations (msqid_ds is the largest, 120 bytes). semctl's fourth
    // argument is the union semun, here its pointer member.
    result(unsafe {
        match kind {
            Ipc::Queue => msgctl(id, op, record),
            Ipc::Semaphore => semctl(id, 0, op, record),
            Ipc::Memory => shmctl(id, op, record),
        }
    })
}

pub fn create(kind: Ipc, size: u64, mode: u32) -> Result<i32> {
    const IPC_PRIVATE: i32 = 0;
    let mode = mode as i32;
    let invalid = || Error::from(ErrorKind::InvalidInput);
    // SAFETY: these calls take scalar arguments only.
    let id = result(unsafe {
        match kind {
            Ipc::Queue => msgget(IPC_PRIVATE, mode),
            Ipc::Semaphore => semget(IPC_PRIVATE, size.try_into().map_err(|_| invalid())?, mode),
            Ipc::Memory => shmget(IPC_PRIVATE, size.try_into().map_err(|_| invalid())?, mode),
        }
    })?;
    Ok(id as i32)
}

pub fn semaphore(id: i32, index: u64, op: i32) -> Result<u64> {
    let index = index
        .try_into()
        .map_err(|_| Error::from(ErrorKind::InvalidInput))?;
    // SAFETY: GETVAL, GETNCNT, GETZCNT, and GETPID take no fourth argument.
    result(unsafe { semctl(id, index, op) })
}

pub fn missing(error: &Error) -> bool {
    error.raw_os_error() == Some(crate::errno::EIDRM)
        || error.raw_os_error().is_some() && error.kind() == ErrorKind::InvalidInput
}
