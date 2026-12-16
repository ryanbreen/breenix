//! Process control. Syscall numbers (including libbreenix nr) follow the
//! libc crate's Linux SYS_* constants for each target ABI.
use libbreenix::{
    error::Error,
    syscall::{nr, raw::*},
};
use std::{
    ffi::CStr,
    fs::File,
    io::Result,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd},
};

#[cfg(target_arch = "aarch64")]
const CALLS: [u64; 6] = [141, 140, 123, 122, 51, 144];
#[cfg(target_arch = "x86_64")]
const CALLS: [u64; 6] = [140, 141, 204, 203, 161, 106];
const GETPRIORITY: u64 = CALLS[0];
const SETPRIORITY: u64 = CALLS[1];
const GETAFFINITY: u64 = CALLS[2];
const SETAFFINITY: u64 = CALLS[3];
const CHROOT: u64 = CALLS[4];
const SETGID: u64 = CALLS[5];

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

// getpriority(2), libc crate PRIO_*.
#[derive(Clone, Copy)]
pub enum Scope {
    Process = 0,
    Group = 1,
    User = 2,
}
pub fn getpriority(scope: Scope, id: u32) -> Result<i32> {
    // SAFETY: scalar selector and id. The raw result is 20 minus niceness.
    let n = result(unsafe { syscall2(GETPRIORITY, scope as u64, id.into()) })?;
    Ok(20 - n as i32)
}
pub fn setpriority(scope: Scope, id: u32, nice: i32) -> Result<()> {
    // SAFETY: only integer arguments.
    result(unsafe { syscall3(SETPRIORITY, scope as u64, id.into(), nice as u64) })?;
    Ok(())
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
    let mut ts = super::Timespec {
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
    Ok(ts)
}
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
pub fn setsid() -> Result<u64> {
    // SAFETY: setsid(2) takes no arguments.
    result(unsafe { syscall0(nr::SETSID) })
}
pub fn flock(fd: BorrowedFd<'_>, operation: i32) -> Result<()> {
    // SAFETY: live borrowed descriptor and scalar flock(2) operation.
    result(unsafe { syscall2(nr::FLOCK, fd.as_raw_fd() as u64, operation as u64) })?;
    Ok(())
}
pub fn kill(pid: i32, signal: i32) -> Result<()> {
    // SAFETY: kill(2) takes a signed process selector and signal by value.
    super::signals::kill(pid, signal).map_err(super::os_error)
}

/// sigqueue(3), rt_sigqueueinfo(2). Same ABI as suite_signals::sigqueue.
pub fn sigqueue(pid: i32, signal: i32, value: i32) -> Result<()> {
    // Breenix syscall::mod native rt_sigqueueinfo numbers.
    #[cfg(target_arch = "aarch64")]
    const RT_SIGQUEUEINFO: u64 = 138;
    #[cfg(target_arch = "x86_64")]
    const RT_SIGQUEUEINFO: u64 = 129;
    // Breenix LinuxSigInfo: signo/errno, code/pad, pid/uid, sigval.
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
    // Breenix handlers::Flock, fcntl_cmd::F_GETLK, fs::locks and SEEK_SET.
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
    Ok(lock.kind != UNLCK)
}
pub fn chroot(path: &CStr) -> Result<()> {
    // SAFETY: NUL-terminated string lives through chroot(2).
    result(unsafe { syscall1(CHROOT, path.as_ptr() as u64) })?;
    Ok(())
}
pub fn setgroups(groups: &[u32]) -> Result<()> {
    // SAFETY: count matches the live gid_t array.
    result(unsafe { syscall2(nr::SETGROUPS, groups.len() as u64, groups.as_ptr() as u64) })?;
    Ok(())
}
pub fn setuid(id: u32) -> Result<()> {
    // SAFETY: scalar id as in setuid(2).
    result(unsafe { syscall1(nr::SETUID, id.into()) })?;
    Ok(())
}
pub fn setresuid(real: u32, effective: u32, saved: u32) -> Result<()> {
    // SAFETY: three scalar ids as in setresuid(2).
    result(unsafe { syscall3(nr::SETRESUID, real.into(), effective.into(), saved.into()) })?;
    Ok(())
}
pub fn setgid(id: u32) -> Result<()> {
    // SAFETY: scalar id as in setgid(2).
    result(unsafe { syscall1(SETGID, id.into()) })?;
    Ok(())
}
pub fn setresgid(real: u32, effective: u32, saved: u32) -> Result<()> {
    // SAFETY: three scalar ids as in setresgid(2).
    result(unsafe { syscall3(nr::SETRESGID, real.into(), effective.into(), saved.into()) })?;
    Ok(())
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
/// msgctl(2), semctl(2), shmctl(2). Return the highest index or object
/// identifier and the native ABI record. No caller-supplied pointer or opcode.
pub fn ipc_ctl(kind: Ipc, id: i32, query: Query) -> Result<(u64, [u64; 16])> {
    // libc crate MSG_INFO, MSG_STAT_ANY, SEM_INFO, SEM_STAT_ANY, SHM_INFO, SHM_STAT_ANY.
    let (call, info, stat) = match kind {
        Ipc::Queue => (nr::MSGCTL, 12, 13),
        Ipc::Semaphore => (nr::SEMCTL, 19, 20),
        Ipc::Memory => (nr::SHMCTL, 14, 15),
    };
    // libc crate IPC_INFO, IPC_STAT, IPC_RMID.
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
/// semctl(2) GETVAL, GETNCNT, GETZCNT and GETPID for one semaphore.
pub fn semaphore_status(id: i32, index: u64) -> Result<[u64; 4]> {
    let get = |op| {
        // SAFETY: these four queries take scalar arguments only.
        result(unsafe { syscall4(nr::SEMCTL, id as u64, index, op, 0) })
    };
    Ok([get(12)?, get(14)?, get(15)?, get(11)?])
}

/// msgctl(2), shmctl(2), semctl(2). Return identifiers with sequence
/// numbers so a reused slot cannot redirect a later IPC_RMID.
pub fn ipc_entries(kind: Ipc) -> Result<Vec<(i32, [u64; 16])>> {
    let (last, _) = ipc_ctl(kind, 0, Query::Limits)?;
    let mut rows = Vec::new();
    for index in 0..=last as i32 {
        match ipc_ctl(kind, index, Query::ByIndex) {
            Ok((id, r)) => rows.push((id as i32, r)),
            // libc crate EINVAL and EIDRM: vacant slot or concurrent removal.
            Err(e) if matches!(e.raw_os_error(), Some(22 | 43)) => (),
            Err(e) => return Err(e),
        }
    }
    Ok(rows)
}

/// rtc(4) struct rtc_time, seconds through daylight-saving flag.
pub type RtcTime = [i32; 9];
pub fn rtc_read(fd: BorrowedFd<'_>) -> Result<RtcTime> {
    let mut t = [0; 9];
    // SAFETY: libc crate RTC_RD_TIME writes nine consecutive ints.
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
    // SAFETY: libc crate RTC_SET_TIME reads nine live ints.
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
#[cfg(target_os = "linux")]
pub fn terminal_pair() -> Result<(File, File)> {
    // Linux has no posix_openpt syscall. Use the public openpty(3) ABI.
    use super::termios::Winsize;
    extern "C" {
        fn openpty(
            master: *mut i32,
            slave: *mut i32,
            name: *mut u8,
            attrs: *const (),
            size: *const Winsize,
        ) -> i32;
    }
    let mut master = -1;
    let mut slave = -1;
    let size = Winsize {
        ws_row: 24,
        ws_col: 80,
        ..Winsize::default()
    };
    // SAFETY: live output slots, no name or attrs, both fresh fds on success.
    let pair = unsafe {
        if openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &size,
        ) < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        (File::from_raw_fd(master), File::from_raw_fd(slave))
    };
    super::launch::inherit(master, true)?;
    super::launch::inherit(slave, true)?;
    Ok(pair)
}

#[cfg(not(target_os = "linux"))]
pub fn terminal_pair() -> Result<(File, File)> {
    use libbreenix::pty;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let fd =
        pty::posix_openpt(pty::O_RDWR | pty::O_NOCTTY | pty::O_CLOEXEC).map_err(super::os_error)?;
    // SAFETY: posix_openpt(3) returned a new descriptor owned by this call.
    let master = unsafe { File::from_raw_fd(fd.raw() as i32) };
    pty::grantpt(fd).map_err(super::os_error)?;
    pty::unlockpt(fd).map_err(super::os_error)?;
    let mut path = [0; 32];
    let n = pty::ptsname(fd, &mut path).map_err(super::os_error)?;
    let slave = open_slave(OsStr::from_bytes(&path[..n]))?;
    super::termios::set_winsize(
        fd,
        &super::termios::Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .map_err(super::os_error)?;
    Ok((master, slave))
}

#[cfg(any(not(target_os = "linux"), test))]
fn open_slave(path: &std::ffi::OsStr) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // open(2) O_NOCTTY applies separately to the slave. Leave it unowned
    // for the child's setsid(2) and TIOCSCTTY, even for a detached caller.
    File::options()
        .read(true)
        .write(true)
        .custom_flags(libbreenix::pty::O_NOCTTY)
        .open(path)
}

// On Linux terminal_pair uses openpty. Exercise the named open used on
// Breenix from a session leader without a controlling terminal, like
// script with redirected standard input under the case supervisor.
#[cfg(all(test, target_os = "linux"))]
#[test]
fn slave_is_available_to_child_session() {
    use std::process::Command;
    let mut child = Command::new(std::env::current_exe().unwrap());
    crate::launch::new_session(&mut child, false);
    if let Some(path) = std::env::var_os("TEST_SLAVE_PATH") {
        child.arg("--list").stdout(open_slave(&path).unwrap());
        crate::launch::controlling_stdout(&mut child);
        assert!(child.status().unwrap().success());
    } else {
        let (_master, slave) = terminal_pair().unwrap();
        let path = std::fs::read_link(format!("/proc/self/fd/{}", slave.as_raw_fd())).unwrap();
        child.env("TEST_SLAVE_PATH", path).args([
            "--exact",
            "process::slave_is_available_to_child_session",
            "--nocapture",
        ]);
        assert!(child.status().unwrap().success());
    }
}
