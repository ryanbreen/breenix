//! What becomes of a system call that the kernel had no memory for.
//!
//! The dispatchers make a whole call again, after a wait for memory
//! (`memory::oom::call_again`), only when it is known to have changed nothing.
//! This table is that knowledge. A call that nobody has looked at in full is
//! [`Answer::Once`]: it answers ENOMEM or ENOBUFS. A call that is made again on one
//! path and not on another says so at that place (`memory::oom::only_once`).
//!
//! The match over `SyscallNumber` has no wildcard, so a new call does not compile
//! without an answer. `tests/syscall_again_structure.rs` checks the same for the
//! calls that have only a number, and that no other place makes a call again.

use super::clone::CLONE3;
use super::numbers::*;
use super::*;

/// What becomes of a call that failed for want of memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Made again: it changes nothing that another call can see.
    ChangesNothing,
    /// Made again: each of its requests for memory comes before its first change, or
    /// the change is undone when a later one fails.
    AllocatesFirst,
    /// It waits itself, at the place of each request that comes before it has moved
    /// anything (`memory::oom::with_memory`). After that it answers with what it has
    /// moved. What it answers in the end stands.
    WaitsInside,
    /// Its answer stands: it may have changed something, or was not looked at.
    Once,
}

/// The answer for a call that `SyscallNumber` names.
pub const fn named(number: SyscallNumber) -> Answer {
    use SyscallNumber::*;
    match number {
        // Files, names, and directories. These only look.
        Access | Faccessat | Fstat | Newfstatat | Statfs | Fstatfs | Readlink | Readlinkat | Getcwd => {
            Answer::ChangesNothing
        }
        // An open takes its descriptor and its slot first. A filesystem that may have
        // changed something when it refuses, a name that is there now, a truncation,
        // and an open that others can see (a FIFO, a terminal, an input device) say
        // `only_once`.
        Open | Openat => Answer::AllocatesFirst,
        // The directory's position moves last.
        Getdents64 => Answer::AllocatesFirst,
        // The same filesystems as for an open say `only_once`.
        Unlink | Unlinkat => Answer::AllocatesFirst,
        // Descriptors. The slots are held, or the first one is given back.
        Pipe | Pipe2 | Dup | Dup2 | Dup3 | Socket | Socketpair | EpollCreate1 => Answer::AllocatesFirst,
        // Processes. A child that cannot be finished is taken down before anyone
        // sees it, and an exec replaces its program last.
        Fork | Clone | Exec => Answer::AllocatesFirst,
        // Memory. The mapping changes once its records are there; `map_file` says
        // `only_once` when it takes set-ID bits from the file.
        Mmap | Munmap => Answer::AllocatesFirst,
        // Data: moved once, and a wait whose time goes on.
        Read | Write | Readv | Writev | Pread64 | Pwrite64 => Answer::WaitsInside,
        Connect | Accept | SendTo | RecvFrom | Bind | Listen => Answer::WaitsInside,
        Poll | Ppoll | Select | Pselect6 | EpollWait | EpollPwait => Answer::WaitsInside,
        // Files: the filesystems do not all promise that a refusal changed nothing.
        Lseek | Fsync | Fdatasync | Sync | Close | Chdir | Fchdir | Rename | Renameat | Mkdir | Mkdirat | Rmdir
        | Link | Linkat | Symlink | Symlinkat | Mknod | Mknodat | Chmod | Fchmod | Fchmodat | Chown | Fchown
        | Lchown | Fchownat | Truncate | Ftruncate | Utimensat | Umask | Fcntl | Ioctl => Answer::Once,
        Mount | Umount2 => Answer::Once,
        // Sockets and events.
        Shutdown | Getsockname | Getpeername | Setsockopt | Getsockopt | EpollCtl => Answer::Once,
        // Processes and signals. Most need no memory, and wait4 and waitid have none
        // left to ask for once they have a child.
        Exit | ExitGroup | Spawn | Wait4 | Waitid | Kill | Sigaction | Sigprocmask | Sigreturn | Sigpending
        | Sigsuspend | Sigaltstack | Pause | Alarm | Getitimer | Setitimer | SetTidAddress | SetRobustList | Yield
        | ArchPrctl | SetPgid | SetSid | GetPgid | GetSid | Getrlimit | Prlimit64 | Getuid | Geteuid | Getgid
        | Getegid | Setuid | Setgid | Setreuid | Setregid | Setgroups | Getgroups | Getpriority | Setpriority
        | Getrusage | Times | GetPid | GetTid | Getppid | Uname => Answer::Once,
        #[cfg(target_arch = "aarch64")]
        Sigtimedwait => Answer::Once,
        // Memory: a part of the range may have changed.
        Mprotect | Mremap | Madvise | Brk => Answer::Once,
        // Waits and the time.
        Futex | Nanosleep | ClockNanosleep | GetTime | ClockGetTime | ClockGetRes | ClockSetTime | Gettimeofday | Time
        | GetRandom => Answer::Once,
        // Terminals and the display.
        PosixOpenpt | Grantpt | Unlockpt | Ptsname | GetMousePos | TakeOverDisplay | GiveBackDisplay => Answer::Once,
        #[cfg(target_arch = "x86_64")]
        FbInfo | FbDraw | FbMmap => Answer::Once,
        CowStats | SimulateOom => Answer::Once,
    }
}

/// The answer for a call that has only a number: those that are made again or wait.
/// The others are listed in [`ONCE`].
pub const fn numbered(number: u64) -> Answer {
    match number {
        // Files: these only look. 439 is faccessat2.
        STATX_SYSCALL_NUMBER | 439 => Answer::ChangesNothing,
        xattr_nr::GETXATTR..=xattr_nr::FLISTXATTR => Answer::ChangesNothing,
        // The old stat and lstat.
        #[cfg(target_arch = "x86_64")]
        4 | 6 => Answer::ChangesNothing,
        // As Openat.
        OPENAT2_SYSCALL_NUMBER => Answer::AllocatesFirst,
        // Processes, as Clone and Exec.
        CLONE3 | EXECVEAT_SYSCALL_NUMBER => Answer::AllocatesFirst,
        #[cfg(target_arch = "x86_64")]
        VFORK_SYSCALL_NUMBER => Answer::AllocatesFirst,
        // The older creat and epoll_create, as Open and EpollCreate1.
        #[cfg(target_arch = "x86_64")]
        85 | 213 => Answer::AllocatesFirst,
        // Descriptors: the object is made first and installed last. The set of a
        // signalfd that is there already changes with no request after it.
        mount_api::OPEN_TREE | mount_api::FSOPEN | mount_api::FSPICK | EVENTFD2_SYSCALL_NUMBER | TIMERFD_CREATE_SYSCALL_NUMBER
        | INOTIFY_INIT1_SYSCALL_NUMBER | SIGNALFD4_SYSCALL_NUMBER | MEMFD_CREATE_SYSCALL_NUMBER => Answer::AllocatesFirst,
        #[cfg(target_arch = "x86_64")]
        EVENTFD_SYSCALL_NUMBER | INOTIFY_INIT_SYSCALL_NUMBER | SIGNALFD_SYSCALL_NUMBER => Answer::AllocatesFirst,
        // Data.
        PREADV_SYSCALL_NUMBER | PWRITEV_SYSCALL_NUMBER | SENDFILE_SYSCALL_NUMBER => Answer::WaitsInside,
        PREADV2_SYSCALL_NUMBER | PWRITEV2_SYSCALL_NUMBER | COPY_FILE_RANGE_SYSCALL_NUMBER | SPLICE_SYSCALL_NUMBER
        | TEE_SYSCALL_NUMBER | VMSPLICE_SYSCALL_NUMBER => Answer::WaitsInside,
        // A wait, as EpollPwait.
        EPOLL_PWAIT2_SYSCALL_NUMBER => Answer::WaitsInside,
        IO_GETEVENTS_SYSCALL_NUMBER | IO_PGETEVENTS_SYSCALL_NUMBER => Answer::WaitsInside,
        SENDMSG_SYSCALL_NUMBER | RECVMSG_SYSCALL_NUMBER | SENDMMSG_SYSCALL_NUMBER | RECVMMSG_SYSCALL_NUMBER
        | ACCEPT4_SYSCALL_NUMBER => Answer::WaitsInside,
        // It gathers its text before it takes it from the log, and has no time limit.
        SYSLOG_SYSCALL_NUMBER => Answer::AllocatesFirst,
        _ => Answer::Once,
    }
}

/// The calls that have only a number and whose answer stands. Nothing reads this at
/// run time: with `numbered` it is the whole list, which the test holds against the
/// dispatchers, so that nobody adds a call without a look at this file.
#[allow(dead_code)]
pub const ONCE: &[u64] = &[
    // Files: attributes, space, locks, and what is on the disk. 436 is close_range,
    // 451 is cachestat, and 452 is fchmodat2.
    436,
    451,
    452,
    // The older calls of x86-64 (`older`): getdents, which asks for memory after the
    // directory's position has moved, and getpgrp, utime, ustat, sysfs, utimes, and
    // futimesat.
    78,
    111,
    132,
    136,
    139,
    235,
    261,
    RENAMEAT2_SYSCALL_NUMBER,
    FADVISE_SYSCALL_NUMBER,
    FALLOCATE_SYSCALL_NUMBER,
    SYNCFS_SYSCALL_NUMBER,
    SYNC_FILE_RANGE_SYSCALL_NUMBER,
    // Asynchronous I/O. The reads and writes of io_submit wait for memory themselves.
    IO_SETUP_SYSCALL_NUMBER,
    IO_DESTROY_SYSCALL_NUMBER,
    IO_SUBMIT_SYSCALL_NUMBER,
    IO_CANCEL_SYSCALL_NUMBER,
    FLOCK_SYSCALL_NUMBER,
    INOTIFY_ADD_WATCH_SYSCALL_NUMBER,
    INOTIFY_RM_WATCH_SYSCALL_NUMBER,
    xattr_nr::SETXATTR,
    xattr_nr::FREMOVEXATTR,
    // Names of the whole system.
    CHROOT_SYSCALL_NUMBER,
    PIVOT_ROOT_SYSCALL_NUMBER,
    mount_api::MOVE_MOUNT,
    mount_api::FSCONFIG,
    mount_api::FSMOUNT,
    mount_api::MOUNT_SETATTR,
    SETNS_SYSCALL_NUMBER,
    UNSHARE_SYSCALL_NUMBER,
    SETHOSTNAME_SYSCALL_NUMBER,
    SETDOMAINNAME_SYSCALL_NUMBER,
    ACCT_SYSCALL_NUMBER,
    REBOOT_SYSCALL_NUMBER,
    SYSINFO_SYSCALL_NUMBER,
    // Memory.
    MSYNC_SYSCALL_NUMBER,
    MLOCK_SYSCALL_NUMBER,
    MLOCK2_SYSCALL_NUMBER,
    MUNLOCK_SYSCALL_NUMBER,
    MLOCKALL_SYSCALL_NUMBER,
    MUNLOCKALL_SYSCALL_NUMBER,
    MINCORE_SYSCALL_NUMBER,
    SWAPON_SYSCALL_NUMBER,
    SWAPOFF_SYSCALL_NUMBER,
    MEMBARRIER_SYSCALL_NUMBER,
    // IPC: messages, semaphores, and shared memory.
    MQ_OPEN_SYSCALL_NUMBER,
    MQ_UNLINK_SYSCALL_NUMBER,
    MQ_TIMEDSEND_SYSCALL_NUMBER,
    MQ_TIMEDRECEIVE_SYSCALL_NUMBER,
    MQ_NOTIFY_SYSCALL_NUMBER,
    MQ_GETSETATTR_SYSCALL_NUMBER,
    MSGGET_SYSCALL_NUMBER,
    MSGSND_SYSCALL_NUMBER,
    MSGRCV_SYSCALL_NUMBER,
    MSGCTL_SYSCALL_NUMBER,
    SEMGET_SYSCALL_NUMBER,
    SEMOP_SYSCALL_NUMBER,
    SEMCTL_SYSCALL_NUMBER,
    SEMTIMEDOP_SYSCALL_NUMBER,
    SHMGET_SYSCALL_NUMBER,
    SHMAT_SYSCALL_NUMBER,
    SHMDT_SYSCALL_NUMBER,
    SHMCTL_SYSCALL_NUMBER,
    // Signals. 128 is rt_sigtimedwait of x86-64.
    128,
    RT_SIGQUEUEINFO_SYSCALL_NUMBER,
    TKILL_SYSCALL_NUMBER,
    TGKILL_SYSCALL_NUMBER,
    PIDFD_SEND_SIGNAL_SYSCALL_NUMBER,
    // Processes and threads.
    SETRLIMIT_SYSCALL_NUMBER,
    PRCTL_SYSCALL_NUMBER,
    CAPGET_SYSCALL_NUMBER,
    CAPSET_SYSCALL_NUMBER,
    SECCOMP_SYSCALL_NUMBER,
    PTRACE_SYSCALL_NUMBER,
    PROCESS_VM_READV_SYSCALL_NUMBER,
    PROCESS_VM_WRITEV_SYSCALL_NUMBER,
    PERSONALITY_SYSCALL_NUMBER,
    PIDFD_OPEN_SYSCALL_NUMBER,
    PIDFD_GETFD_SYSCALL_NUMBER,
    KCMP_SYSCALL_NUMBER,
    GET_ROBUST_LIST_SYSCALL_NUMBER,
    RSEQ_SYSCALL_NUMBER,
    IOPRIO_SET_SYSCALL_NUMBER,
    IOPRIO_GET_SYSCALL_NUMBER,
    SETRESUID_SYSCALL_NUMBER,
    SETFSUID_SYSCALL_NUMBER,
    SETFSGID_SYSCALL_NUMBER,
    GETRESUID_SYSCALL_NUMBER,
    SETRESGID_SYSCALL_NUMBER,
    GETRESGID_SYSCALL_NUMBER,
    VHANGUP_SYSCALL_NUMBER,
    // The scheduler.
    SCHED_SETATTR_SYSCALL_NUMBER,
    SCHED_GETATTR_SYSCALL_NUMBER,
    SCHED_SETAFFINITY_SYSCALL_NUMBER,
    SCHED_GETAFFINITY_SYSCALL_NUMBER,
    GETCPU_SYSCALL_NUMBER,
    SCHED_SETPARAM_SYSCALL_NUMBER,
    SCHED_GETPARAM_SYSCALL_NUMBER,
    SCHED_SETSCHEDULER_SYSCALL_NUMBER,
    SCHED_GETSCHEDULER_SYSCALL_NUMBER,
    SCHED_GET_PRIORITY_MAX_SYSCALL_NUMBER,
    SCHED_GET_PRIORITY_MIN_SYSCALL_NUMBER,
    SCHED_RR_GET_INTERVAL_SYSCALL_NUMBER,
    BREENIX_PRIO_CEILING_SYSCALL_NUMBER,
    // The time.
    ADJTIMEX_SYSCALL_NUMBER,
    CLOCK_ADJTIME_SYSCALL_NUMBER,
    SETTIMEOFDAY_SYSCALL_NUMBER,
    TIMERFD_SETTIME_SYSCALL_NUMBER,
    TIMERFD_GETTIME_SYSCALL_NUMBER,
    TIMER_CREATE_SYSCALL_NUMBER,
    TIMER_SETTIME_SYSCALL_NUMBER,
    TIMER_GETTIME_SYSCALL_NUMBER,
    TIMER_GETOVERRUN_SYSCALL_NUMBER,
    TIMER_DELETE_SYSCALL_NUMBER,
    // Breenix's own calls: windows, the GPU, and the tests' controls.
    breengel_abi::SYS_WINDOW,
    gpu_abi::SYS_GPU,
    gpu_abi::SYS_TEST_CONTROL,
];

/// Whether the dispatchers may make a call again: `number` is its name, if it has
/// one, and `raw` its number.
#[cold]
fn may_repeat(number: Option<SyscallNumber>, raw: u64) -> bool {
    let answer = match number {
        Some(number) => named(number),
        None => numbered(raw),
    };
    matches!(answer, Answer::ChangesNothing | Answer::AllocatesFirst)
}

/// Whether `errno` says that there was no memory. Sockets say ENOBUFS.
pub(crate) fn no_memory(errno: u64) -> bool {
    errno == errno::ENOMEM as u64 || errno == errno::ENOBUFS as u64
}

/// What becomes of the call that failed with `errno`: None when it is made again, and
/// otherwise the error that it answers with, which is another one when a signal ended
/// the wait for memory. The dispatchers ask, with nothing held.
#[inline]
#[track_caller]
pub(crate) fn refused(number: Option<SyscallNumber>, raw: u64, errno: u64) -> Option<u64> {
    if no_memory(errno) { answer(number, raw, errno) } else { Some(errno) }
}

#[cold]
#[inline(never)]
#[track_caller]
fn answer(number: Option<SyscallNumber>, raw: u64, errno: u64) -> Option<u64> {
    use crate::memory::refused_call::Then;
    if !may_repeat(number, raw) {
        return Some(errno);
    }
    match crate::memory::oom::call_again() {
        Then::Again => None,
        Then::Fails => Some(errno),
        Then::Interrupted(error) => Some(error as u64),
    }
}
