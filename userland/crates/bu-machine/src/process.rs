//! Linux and Breenix process, scheduler, IPC, and clock calls.
use libbreenix::{
    error::Error,
    syscall::{nr, raw::*},
};
use std::{
    io::Result,
    os::fd::{AsRawFd, BorrowedFd},
};

fn result(raw: u64) -> Result<u64> {
    Error::from_syscall(raw as i64).map_err(super::os_error)
}

/// ioprio_get(2) for a query, ioprio_set(2) for a packed priority.
pub fn ioprio(which: u32, who: u32, priority: Option<u32>) -> Result<u32> {
    // SAFETY: both calls take only scalar arguments.
    let raw = unsafe {
        match priority {
            Some(value) => syscall3(nr::IOPRIO_SET, which.into(), who.into(), value.into()),
            None => syscall2(nr::IOPRIO_GET, which.into(), who.into()),
        }
    };
    result(raw).map(|value| value as u32)
}

pub fn sched_getscheduler(pid: u32) -> Result<u32> {
    // SAFETY: scalar pid.
    result(unsafe { syscall1(nr::SCHED_GETSCHEDULER, pid.into()) }).map(|v| v as u32)
}
pub fn sched_getparam(pid: u32) -> Result<i32> {
    let mut priority = 0i32;
    // SAFETY: sched_param is a single writable int (sched_setparam(2)).
    result(unsafe {
        syscall2(
            nr::SCHED_GETPARAM,
            pid.into(),
            &mut priority as *mut _ as u64,
        )
    })?;
    Ok(priority)
}
pub fn sched_setparam(pid: u32, priority: i32) -> Result<()> {
    // SAFETY: the sched_param int remains live until return.
    result(unsafe { syscall2(nr::SCHED_SETPARAM, pid.into(), &priority as *const _ as u64) })?;
    Ok(())
}
pub fn sched_setscheduler(pid: u32, policy: u32, priority: i32) -> Result<()> {
    // SAFETY: sched_setscheduler(2) reads the live sched_param int.
    result(unsafe {
        syscall3(
            nr::SCHED_SETSCHEDULER,
            pid.into(),
            policy.into(),
            &priority as *const _ as u64,
        )
    })?;
    Ok(())
}
pub fn sched_priority_range(policy: u32) -> Result<(i32, i32)> {
    // SAFETY: both queries take only the policy number.
    unsafe {
        Ok((
            result(syscall1(nr::SCHED_GET_PRIORITY_MIN, policy.into()))? as i32,
            result(syscall1(nr::SCHED_GET_PRIORITY_MAX, policy.into()))? as i32,
        ))
    }
}
pub fn sched_rr_get_interval(pid: u32) -> Result<super::Timespec> {
    let mut ts = libbreenix::types::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the kernel writes one C-layout timespec.
    result(unsafe {
        syscall2(
            nr::SCHED_RR_GET_INTERVAL,
            pid.into(),
            &mut ts as *mut _ as u64,
        )
    })?;
    Ok(super::timestamp(ts))
}
// Breenix syscall numbers for sched_setaffinity(2) and sched_getaffinity(2).
#[cfg(target_arch = "aarch64")]
const SETAFFINITY: u64 = 122;
#[cfg(target_arch = "x86_64")]
const SETAFFINITY: u64 = 203;
const GETAFFINITY: u64 = SETAFFINITY + 1;

pub fn sched_getaffinity(pid: u32, mask: &mut [u8]) -> Result<usize> {
    // SAFETY: exact writable byte count as in sched_getaffinity(2).
    result(unsafe {
        syscall3(
            GETAFFINITY,
            pid.into(),
            mask.len() as u64,
            mask.as_mut_ptr() as u64,
        )
    })
    .map(|v| v as usize)
}
pub fn sched_setaffinity(pid: u32, mask: &[u8]) -> Result<()> {
    // SAFETY: exact readable byte count.
    result(unsafe {
        syscall3(
            SETAFFINITY,
            pid.into(),
            mask.len() as u64,
            mask.as_ptr() as u64,
        )
    })?;
    Ok(())
}
/// sigqueue(3), rt_sigqueueinfo(2). Same ABI as suite_signals::sigqueue.
pub fn sigqueue(pid: i32, signal: i32, value: i32) -> Result<()> {
    // Breenix syscall::mod native rt_sigqueueinfo numbers.
    #[cfg(target_arch = "aarch64")]
    const RT_SIGQUEUEINFO: u64 = 138;
    #[cfg(target_arch = "x86_64")]
    const RT_SIGQUEUEINFO: u64 = 129;
    // Breenix LinuxSigInfo: signo/errno, code/pad, pid/uid, and sigval.
    const SI_QUEUE: i32 = -1; // suite_signals, sigaction(2)
    let mut info = [0u64; 16];
    info[0] = signal as u32 as u64;
    info[1] = SI_QUEUE as u32 as u64;
    info[2] = u64::from(std::process::id()) | (u64::from(super::user_ids().0) << 32);
    info[3] = value as u32 as u64;
    // SAFETY: the initialized siginfo buffer lives through the synchronous copy.
    result(unsafe {
        syscall3(
            RT_SIGQUEUEINFO,
            pid as u64,
            signal as u64,
            info.as_ptr() as u64,
        )
    })?;
    Ok(())
}

/// Probe for a POSIX write lock using a read request (fcntl_locking(2)).
pub fn record_locked(fd: BorrowedFd<'_>) -> Result<bool> {
    Ok(record_lock_owner(fd)?.is_some())
}

/// PID from F_GETLK for a conflicting write lock, if present.
pub fn record_lock_owner(fd: BorrowedFd<'_>) -> Result<Option<i32>> {
    // fcntl_locking(2), Breenix handlers::Flock, and suite_files_io.
    // record_lock_reports_the_child checks the request, kind, and PID.
    #[repr(C)]
    struct Lock {
        kind: i16,
        whence: i16,
        start: i64,
        len: i64,
        pid: i32,
    }
    const GETLK: u64 = 5;
    const RDLCK: i16 = 0;
    const UNLCK: i16 = 2;
    let mut lock = Lock {
        kind: RDLCK,
        whence: 0,
        start: 0,
        len: 0,
        pid: 0,
    };
    // SAFETY: borrowed descriptor, writable struct flock for the entire call.
    result(unsafe {
        syscall3(
            nr::FCNTL,
            fd.as_raw_fd() as u64,
            GETLK,
            &mut lock as *mut _ as u64,
        )
    })?;
    Ok((lock.kind != UNLCK).then_some(lock.pid))
}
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
    // SAFETY: all three calls take scalar arguments only.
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

/// rtc(4) struct rtc_time, seconds through daylight-saving flag.
pub type RtcTime = [i32; 9];
pub fn rtc_read(fd: BorrowedFd<'_>) -> Result<RtcTime> {
    let mut t = [0; 9];
    // SAFETY: rtc(4) RTC_RD_TIME writes nine consecutive ints.
    result(unsafe {
        syscall3(
            nr::IOCTL,
            fd.as_raw_fd() as u64,
            0x80247009,
            t.as_mut_ptr() as u64,
        )
    })?;
    Ok(t)
}
pub fn rtc_set(fd: BorrowedFd<'_>, t: &RtcTime) -> Result<()> {
    // SAFETY: rtc(4) RTC_SET_TIME reads nine live ints.
    result(unsafe {
        syscall3(
            nr::IOCTL,
            fd.as_raw_fd() as u64,
            0x4024700a,
            t.as_ptr() as u64,
        )
    })?;
    Ok(())
}
