//! The syscall class table (E2.10a, docs/plans/e2-sleepable-contexts.md
//! §4.4).
//!
//! Each syscall is `Braked`, holding one preemption level from entry to its
//! return path, as each syscall did before E2.10, or `Preemptible`, running
//! at depth 0 between its entry and its return path. The table gives each
//! `SyscallNumber` one of the design's groups, a to f, in the order they
//! convert; a group is preemptible once it is in [`CONVERTED`]. A number with
//! no `SyscallNumber` (the numbered dispatch, `dispatch_numbered`) stays
//! braked until it is given one.
//!
//! A group converts when its handlers reach only `sync::` locks or locks that
//! keep their holder from being preempted, read per-CPU state only inside an
//! interrupt-masked section, copy to and from user memory in sleepable
//! context, and hold no `SpinLock` across a park (§4.4).
//! `tests/syscall_class_structure.rs` checks the table, the modules a
//! converted arm reaches, and that each dispatch arm has a class.
//!
//! E2.10a converts group a. Its handlers:
//! - getpid, gettid and getppid read the current thread, and getppid the
//!   process table, inside `arch_without_interrupts` or the process manager's
//!   guard, which raises the depth on x86 and masks interrupts on ARM64, so no
//!   per-CPU read or lock hold can migrate or be preempted;
//! - the clock and time reads use the global clock bases and atomics; the
//!   thread and process CPU-time clocks read the current thread inside an
//!   interrupt-masked section (`task::thread::current_thread_cpu_split_ns`,
//!   `task::scheduler::process_cpu_ns`);
//! - each writes its result with `copy_to_user`, which at depth 0 may take a
//!   fault that parks (E2.9).
//!
//! Groups b-f are as the design lists them, with each arm it does not name in
//! f. Each later PR reads its group's handlers again before it converts it.

use super::SyscallNumber;

/// The design's groups (§4.4), in conversion order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// Leaf syscalls that cannot wait for any argument.
    A,
    /// File and pipe I/O.
    B,
    /// Waits: sockets, poll and select, epoll, futex, sleeps, IPC, TTY and
    /// PTY, getrandom.
    C,
    /// Memory: the mapping syscalls and brk.
    D,
    /// Process: fork, clone, exec, exit, wait, kill and signals.
    E,
    /// The rest, read one by one last.
    F,
}

/// Whether a syscall holds the syscall brake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyscallClass {
    /// One preemption level from entry to the return path.
    Braked,
    /// Depth 0 between entry and the return path.
    Preemptible,
}

impl SyscallClass {
    /// The preemption levels the syscall holds while it runs: its park
    /// baseline (design §3.2).
    pub const fn baseline(self) -> u32 {
        match self {
            SyscallClass::Braked => 1,
            SyscallClass::Preemptible => 0,
        }
    }
}

/// The groups that run preemptible.
pub const CONVERTED: &[Group] = &[Group::A];

/// The group of `number` (§4.4). An arm whose blocking depends on its
/// arguments is classed by the most blocking form it can take.
pub const fn group(number: SyscallNumber) -> Group {
    use SyscallNumber::*;
    match number {
        GetPid | GetTid | Getppid | GetTime | ClockGetTime | ClockGetRes | Gettimeofday | Time | Uname => Group::A,
        Read | Write | Pread64 | Pwrite64 | Lseek | Readv | Writev | Fsync | Fdatasync | Getdents64 | Fstat
        | Newfstatat | Open | Openat | Close | Pipe | Pipe2 => Group::B,
        Socket | Connect | Accept | SendTo | RecvFrom | Shutdown | Bind | Listen | Socketpair | Getsockname
        | Getpeername | Setsockopt | Getsockopt | Poll | Ppoll | Select | Pselect6 | EpollCreate1 | EpollCtl
        | EpollWait | EpollPwait | Futex | Nanosleep | ClockNanosleep | PosixOpenpt | Grantpt | Unlockpt
        | Ptsname | GetRandom => Group::C,
        Mmap | Munmap | Mprotect | Mremap | Madvise | Brk => Group::D,
        Fork | Clone | Exec | Spawn | Exit | ExitGroup | Wait4 | Waitid | Kill | Sigaction | Sigprocmask
        | Sigreturn | Sigpending | Sigsuspend | Sigaltstack | Pause | Alarm | Getitimer | Setitimer
        | SetTidAddress | SetRobustList => Group::E,
        #[cfg(target_arch = "aarch64")]
        Sigtimedwait => Group::E,
        Yield | Ioctl | Dup | Dup2 | Dup3 | Fcntl | ArchPrctl | SetPgid | SetSid | GetPgid | GetSid
        | ClockSetTime | Access | Faccessat | Getcwd | Chdir | Fchdir | Rename | Renameat | Mkdir | Mkdirat
        | Rmdir | Link | Linkat | Unlink | Unlinkat | Symlink | Symlinkat | Readlink | Readlinkat | Mknod
        | Mknodat | Chmod | Fchmod | Fchmodat | Chown | Fchown | Lchown | Fchownat | Fstatfs | Statfs | Sync
        | Mount | Umount2 | Truncate | Ftruncate | Utimensat | Umask | GetMousePos | AudioInit | AudioWrite
        | TakeOverDisplay | GiveBackDisplay | CowStats | SimulateOom | Getrlimit | Prlimit64 | Getuid
        | Geteuid | Getgid | Getegid | Setuid | Setgid | Setreuid | Setregid | Setgroups | Getgroups
        | Getpriority | Setpriority | Getrusage | Times => Group::F,
        #[cfg(target_arch = "x86_64")]
        FbInfo | FbDraw | FbMmap => Group::F,
    }
}

const fn converted(set: &[Group], group: Group) -> bool {
    let mut i = 0;
    while i < set.len() {
        if set[i] as u8 == group as u8 {
            return true;
        }
        i += 1;
    }
    false
}

/// The class of a syscall, from its decoded number.
#[inline]
pub const fn of(number: Option<SyscallNumber>) -> SyscallClass {
    match number {
        None => SyscallClass::Braked,
        Some(number) => {
            if converted(CONVERTED, group(number)) {
                SyscallClass::Preemptible
            } else {
                SyscallClass::Braked
            }
        }
    }
}
