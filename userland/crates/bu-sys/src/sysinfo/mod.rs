//! System information: System V IPC tables, and on macOS the memory
//! counters and boot time that Linux and Breenix publish in proc(5).

#[cfg(target_os = "breenix")]
mod breenix;
#[cfg(target_os = "linux")]
mod linux;
// The XSI removal calls are the same on FreeBSD. Only the memory and
// boot-time readers are macOS's own.
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
mod macos;

#[cfg(target_os = "breenix")]
use breenix as backend;
#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
use macos as backend;
#[cfg(target_os = "breenix")]
pub use breenix::{cpu_affinity, set_cpu_affinity};
#[cfg(target_os = "macos")]
pub use macos::{boot_time, memory};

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

/// The msgctl(2), semctl(2), or shmctl(2) operation for a query. IPC_RMID,
/// IPC_STAT, and IPC_INFO are 0, 2, and 3. The INFO and STAT_ANY requests
/// are Linux's numbers, which Breenix shares.
fn operation(kind: Ipc, query: &Query) -> i32 {
    let (info, stat) = match kind {
        Ipc::Queue => (12, 13),
        Ipc::Semaphore => (19, 20),
        Ipc::Memory => (14, 15),
    };
    match query {
        Query::Limits => 3,
        Query::Usage => info,
        Query::ByIndex => stat,
        Query::ById => 2,
        Query::Remove => 0,
    }
}

/// msgctl(2), semctl(2), and shmctl(2). Return the highest index or object
/// identifier and the native ABI record. No caller-supplied pointer or opcode.
/// macOS and FreeBSD have no index scan, so they answer only `Remove`.
pub fn ipc_ctl(kind: Ipc, id: i32, query: Query) -> Result<(u64, [u64; 16])> {
    // Aligned storage covers the output records (the largest is msqid_ds,
    // 120 bytes on Linux and Breenix).
    let mut record = [0u64; 16];
    let value = backend::control(kind, id, operation(kind, &query), &mut record)?;
    Ok((value, record))
}

/// shmget(2), msgget(2), or semget(2) with IPC_PRIVATE. The size is in bytes
/// for a segment, the number of semaphores for a set, and unused for a queue.
pub fn ipc_create(kind: Ipc, size: u64, mode: u32) -> Result<i32> {
    backend::create(kind, size, mode & 0o777)
}

/// semctl(2) GETVAL, GETNCNT, GETZCNT, and GETPID for one semaphore.
pub fn semaphore_status(id: i32, index: u64) -> Result<[u64; 4]> {
    let get = |op| backend::semaphore(id, index, op);
    Ok([get(12)?, get(14)?, get(15)?, get(11)?])
}

/// A vacant slot or a concurrent removal during an IPC scan.
pub fn ipc_missing(error: &std::io::Error) -> bool {
    // msgctl(2), semctl(2), and shmctl(2) report EINVAL, or EIDRM on Linux
    // and Breenix.
    backend::missing(error)
}

/// msgctl(2), shmctl(2), and semctl(2). Return identifiers with sequence
/// numbers so a reused slot cannot redirect a later IPC_RMID.
pub fn ipc_entries(kind: Ipc) -> Result<Vec<(i32, [u64; 16])>> {
    let (last, _) = ipc_ctl(kind, 0, Query::Limits)?;
    let mut rows = Vec::new();
    for index in 0..=last as i32 {
        match ipc_ctl(kind, index, Query::ByIndex) {
            Ok((id, r)) => rows.push((id as i32, r)),
            Err(e) if ipc_missing(&e) => (),
            Err(e) => return Err(e),
        }
    }
    Ok(rows)
}
