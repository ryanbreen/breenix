//! System V message queues, semaphore sets, and shared memory.
use super::result;
use libbreenix::syscall::{
    nr,
    raw::{syscall3, syscall4},
};
use std::io::Result;

#[derive(Clone, Copy)]
pub enum Ipc {
    Queue,
    Semaphore,
    Memory,
}
pub enum Query {
    Limits,
    Usage,
    ByIndex,
    ById,
    Remove,
}
/// msgctl(2), semctl(2), and shmctl(2). Return the highest index or object
/// identifier and the native ABI record. No caller-supplied pointer or opcode.
pub fn ipc_ctl(kind: Ipc, id: i32, query: Query) -> Result<(u64, [u64; 16])> {
    // msgctl(2), semctl(2), and shmctl(2) INFO and STAT_ANY requests.
    let (call, info, stat) = match kind {
        Ipc::Queue => (nr::MSGCTL, 12, 13),
        Ipc::Semaphore => (nr::SEMCTL, 19, 20),
        Ipc::Memory => (nr::SHMCTL, 14, 15),
    };
    // Breenix IPC_INFO, IPC_STAT, and IPC_RMID.
    let op = match query {
        Query::Limits => 3,
        Query::Usage => info,
        Query::ByIndex => stat,
        Query::ById => 2,
        Query::Remove => 0,
    };
    let mut record = [0u64; 16];
    let ptr = record.as_mut_ptr() as u64;
    // SAFETY: aligned storage covers the output records (largest is msqid_ds,
    // 120 bytes on both ABIs). semctl has a leading semaphore index after id.
    let value = unsafe {
        if call == nr::SEMCTL {
            syscall4(call, id as u64, 0, op, ptr)
        } else {
            syscall3(call, id as u64, op, ptr)
        }
    };
    Ok((result(value)?, record))
}
/// shmget(2), msgget(2), or semget(2) with IPC_PRIVATE. The size is in bytes
/// for a segment, the number of semaphores for a set, and unused for a queue.
pub fn ipc_create(kind: Ipc, size: u64, mode: u32) -> Result<i32> {
    const IPC_PRIVATE: u64 = 0;
    let mode = u64::from(mode & 0o777);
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
/// semctl(2) GETVAL, GETNCNT, GETZCNT, and GETPID for one semaphore.
pub fn semaphore_status(id: i32, index: u64) -> Result<[u64; 4]> {
    let get = |op| {
        // SAFETY: these four queries take scalar arguments only.
        result(unsafe { syscall4(nr::SEMCTL, id as u64, index, op, 0) })
    };
    Ok([get(12)?, get(14)?, get(15)?, get(11)?])
}

/// A vacant slot or a concurrent removal during an IPC scan.
pub fn ipc_missing(error: &std::io::Error) -> bool {
    // msgctl(2), semctl(2), and shmctl(2). Breenix and Linux are the
    // only providers of this raw IPC interface.
    #[cfg(target_os = "breenix")]
    {
        error.raw_os_error() == Some(libbreenix::Errno::EINVAL as i32)
            || error.raw_os_error() == Some(bu_sys::errno::EIDRM)
    }
    #[cfg(not(target_os = "breenix"))]
    {
        #[cfg(target_os = "linux")]
        if error.raw_os_error() == Some(bu_sys::errno::EIDRM) {
            return true;
        }
        error.raw_os_error().is_some() && error.kind() == std::io::ErrorKind::InvalidInput
    }
}

/// msgctl(2), shmctl(2), and semctl(2). Return identifiers with sequence
/// numbers so a reused slot cannot redirect a later IPC_RMID.
pub fn ipc_entries(kind: Ipc) -> Result<Vec<(i32, [u64; 16])>> {
    let (last, _) = ipc_ctl(kind, 0, Query::Limits)?;
    let mut rows = Vec::new();
    for index in 0..=last as i32 {
        match ipc_ctl(kind, index, Query::ByIndex) {
            Ok((id, r)) => rows.push((id as i32, r)),
            // msgctl(2), semctl(2), and shmctl(2) EINVAL and EIDRM mean a vacant slot or concurrent removal.
            Err(e) if ipc_missing(&e) => (),
            Err(e) => return Err(e),
        }
    }
    Ok(rows)
}
