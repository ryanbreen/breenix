//! System call infrastructure for Breenix
//!
//! This module implements the system call interface:
//! - x86_64: Uses SYSCALL (Linux AMD64 ABI), with INT 0x80 compatibility
//! - ARM64: Uses SVC instruction
//!
//! Architecture-independent syscall implementations are shared between both
//! architectures, with only the entry/exit code being architecture-specific.

// Architecture-independent modules (compile for both x86_64 and ARM64)
pub mod errno;
pub(crate) mod display;
mod device_io;
pub(crate) mod direct_io;
pub(crate) mod synced;
#[cfg(target_arch = "x86_64")]
mod older;
#[cfg(target_arch = "x86_64")]
mod older_layout;
pub(crate) mod exec;
pub(crate) mod exec_point;
pub mod memory;
pub mod memory_advice;
pub mod memory_common;
pub mod mmap;
pub mod mremap;
pub mod time;
pub mod clocks;
pub mod again;
pub mod class;
pub mod leaf;
pub mod sleep;
mod user_bytes;
pub mod user_path;
pub mod userptr;
// Syscall handler - the main dispatcher
// x86_64: Full handler with signal delivery and process management
// ARM64: Handler is in arch_impl/aarch64/syscall_entry.rs
#[cfg(target_arch = "x86_64")]
pub mod handler;

// Syscall implementations
// - dispatcher is x86_64-only (ARM64 dispatch is in arch_impl/aarch64/syscall_entry.rs)
// - handlers is shared across architectures (arch-specific parts are cfg-gated internally)
pub mod affinity;
pub mod aio;
pub mod capability;
pub mod personality;
pub mod sched;
pub mod sched_attr;
pub mod seccomp;
pub(crate) mod blocking_io;
#[cfg(feature = "boot_tests")]
pub mod blocking_io_oracle;
pub mod chroot;
pub mod clone;
pub mod clone_rules;
pub mod epoll;
pub mod eventfd;
pub mod eventfd_rules;
pub mod inotify;
pub mod signalfd;
pub mod signalfd_rules;
pub mod timerfd;
pub mod timerfd_rules;
pub mod fifo;
pub(crate) mod fifo_policy;
pub mod fs;
pub mod futex;
#[cfg(feature = "boot_tests")]
pub mod futex_oracle;
pub mod futex_timeout_record;
#[cfg(target_arch = "x86_64")]
pub mod graphics;
pub mod pointer;
pub mod window;
pub mod handlers;
pub mod resource;
pub mod robust;
pub(crate) mod thread_end;
pub mod ioctl;
mod net_ioctl;
mod file_ioctl;
pub(crate) mod cachestat;
pub mod iovec;
mod iovec_range;
pub mod metadata;
pub mod namespace;
pub mod namespace_rules;
mod mount_api;
pub(crate) mod at_path;
pub(crate) mod held_open;
mod open_directory;
pub(crate) mod openat2;
pub(crate) mod multiplex;
pub mod pidfd;
pub mod pidfd_rules;
pub mod pipe;
mod close_range;
pub mod priority;
mod ioprio;
mod kcmp;
mod numbers;
mod xattr;
pub(crate) mod plain_data;
pub mod prctl;
pub mod ptrace;
pub mod pty;
pub mod random;
pub mod reboot;
pub mod rusage;
mod sendfile;
mod splice;
pub mod session;
pub mod signal;
pub mod socket;
mod staging;
mod swap;
pub mod sysinfo;
pub mod timers;
pub mod wait;

/// System call numbers - semantic names only.
///
/// The numeric mapping is architecture-specific and handled by `from_u64()`.
/// x86_64 uses Linux x86_64 ABI numbers for musl libc compatibility.
/// ARM64 uses Linux ARM64 (asm-generic) numbers for musl libc compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum SyscallNumber {
    // Core syscalls
    Exit,
    Write,
    Read,
    Yield,
    GetTime, // Legacy: ARM64 only (x86_64 uses ClockGetTime)
    Fork,
    Close,
    Poll,
    Mmap,
    Mprotect,
    Munmap,
    Brk,
    Sigaction,
    Sigprocmask,
    Sigreturn,
    Ioctl,
    Readv,  // Vectored read (musl stdio)
    Writev, // Vectored write (musl stdio)
    Pipe,
    Select,
    Mremap,
    Madvise, // Stub: returns 0 (advisory)
    Dup,
    Dup2,
    Pause,
    Nanosleep,
    Getitimer,
    Alarm,
    Setitimer,
    Fcntl,
    GetPid,
    Socket,
    Connect,
    Accept,
    SendTo,
    RecvFrom,
    Shutdown,
    Bind,
    Listen,
    Socketpair,
    Exec,
    Wait4,
    Waitid,
    Kill,
    Getsockname,
    Getpeername,
    Setsockopt,
    Clone,
    Getsockopt,
    SetPgid,
    Getppid,
    SetSid,
    GetPgid,
    GetSid,
    Sigpending,
    #[cfg(target_arch = "aarch64")]
    Sigtimedwait,
    Sigsuspend,
    Sigaltstack,
    ArchPrctl, // x86_64 TLS setup (FS/GS base)
    GetTid,
    Futex,
    SetTidAddress,
    ClockGetTime,
    ClockSetTime,
    ClockGetRes,
    ClockNanosleep,
    Gettimeofday,
    Time,
    ExitGroup,
    Ppoll,         // Stub: returns -ENOSYS
    SetRobustList,
    Pipe2,
    GetRandom,
    // Filesystem syscalls
    Access,
    Getcwd,
    Chdir,
    Fchdir,
    Rename,
    Mkdir,
    Rmdir,
    Link,
    Unlink,
    Symlink,
    Readlink,
    Mknod,
    Chmod,
    Fchmod,
    Fchmodat,
    Chown,
    Fchown,
    Lchown,
    Fchownat,
    Open,
    Lseek,
    Fstat,
    Fstatfs,
    Getdents64,
    Newfstatat, // Path-based file stat (AT_FDCWD support)
    Fsync,
    Fdatasync,
    Sync,
    Statfs,
    Mount,
    Umount2,
    Truncate,
    Ftruncate,
    // *at variants (Linux ARM64 has these instead of legacy syscalls)
    Openat,     // openat(dirfd, path, flags, mode) - replacement for open
    Dup3,       // dup3(oldfd, newfd, flags) - replacement for dup2
    Faccessat,  // faccessat(dirfd, path, mode, flags)
    Mkdirat,    // mkdirat(dirfd, path, mode)
    Mknodat,    // mknodat(dirfd, path, mode, dev)
    Unlinkat,   // unlinkat(dirfd, path, flags) - replaces unlink + rmdir
    Symlinkat,  // symlinkat(target, dirfd, linkpath)
    Linkat,     // linkat(olddirfd, oldpath, newdirfd, newpath, flags)
    Renameat,   // renameat(olddirfd, oldpath, newdirfd, newpath)
    Readlinkat, // readlinkat(dirfd, path, buf, bufsiz)
    Pselect6,   // pselect6(nfds, readfds, writefds, exceptfds, timeout, sigmask)
    // PTY syscalls (Breenix-specific numbers)
    PosixOpenpt,
    Grantpt,
    Unlockpt,
    Ptsname,
    // Graphics syscalls (Breenix-specific)
    #[cfg(target_arch = "x86_64")]
    FbInfo,
    #[cfg(target_arch = "x86_64")]
    FbDraw,
    #[cfg(target_arch = "x86_64")]
    FbMmap,
    GetMousePos,
    // Display takeover (Breenix-specific)
    TakeOverDisplay,
    GiveBackDisplay,
    // Testing (Breenix-specific)
    CowStats,
    SimulateOom,
    // Resource limits and system info
    Getrlimit,
    Prlimit64,
    Uname,
    // epoll
    EpollCreate1,
    EpollCtl,
    EpollWait,
    EpollPwait,
    // Process identity
    Getuid,
    Geteuid,
    Getgid,
    Getegid,
    Setuid,
    Setgid,
    Setreuid,
    Setregid,
    Setgroups,
    Getgroups,
    // Priorities and CPU usage
    Getpriority,
    Setpriority,
    Getrusage,
    Times,
    // File creation mask
    Umask,
    // Timestamps
    Utimensat,
    // Positional I/O
    Pread64,
    Pwrite64,
    // Process spawning (Breenix-specific) — avoids fork+exec overhead
    Spawn,
}

#[allow(dead_code)]
impl SyscallNumber {
    /// Try to convert a raw syscall number to a SyscallNumber.
    ///
    /// x86_64: Uses Linux x86_64 ABI numbers for musl libc compatibility.
    /// ARM64: Uses legacy Breenix numbers (ARM64 Linux renumbering is future work).
    #[cfg(target_arch = "x86_64")]
    pub fn from_u64(value: u64) -> Option<Self> {
        match value {
            // Linux x86_64 ABI numbers
            0 => Some(Self::Read), // was Breenix Exit=0
            1 => Some(Self::Write),
            2 => Some(Self::Open),  // Linux x86_64 open
            3 => Some(Self::Close), // was Breenix Yield=3
            5 => Some(Self::Fstat), // was Breenix Fork=5
            7 => Some(Self::Poll),
            8 => Some(Self::Lseek), // was Breenix 258
            9 => Some(Self::Mmap),
            10 => Some(Self::Mprotect),
            11 => Some(Self::Munmap),
            12 => Some(Self::Brk),
            13 => Some(Self::Sigaction),
            14 => Some(Self::Sigprocmask),
            15 => Some(Self::Sigreturn),
            16 => Some(Self::Ioctl),
            19 => Some(Self::Readv),  // NEW
            20 => Some(Self::Writev), // NEW
            21 => Some(Self::Access),
            22 => Some(Self::Pipe),
            23 => Some(Self::Select),
            24 => Some(Self::Yield),   // was Breenix 3
            25 => Some(Self::Mremap),
            28 => Some(Self::Madvise), // NEW stub
            32 => Some(Self::Dup),
            33 => Some(Self::Dup2),
            34 => Some(Self::Pause),
            35 => Some(Self::Nanosleep),
            36 => Some(Self::Getitimer),
            37 => Some(Self::Alarm),
            38 => Some(Self::Setitimer),
            39 => Some(Self::GetPid),
            41 => Some(Self::Socket),
            42 => Some(Self::Connect),
            43 => Some(Self::Accept),
            44 => Some(Self::SendTo),
            45 => Some(Self::RecvFrom),
            48 => Some(Self::Shutdown),
            49 => Some(Self::Bind),
            50 => Some(Self::Listen),
            51 => Some(Self::Getsockname),
            52 => Some(Self::Getpeername),
            53 => Some(Self::Socketpair),
            54 => Some(Self::Setsockopt),
            55 => Some(Self::Getsockopt),
            56 => Some(Self::Clone),
            57 => Some(Self::Fork), // was Breenix 5
            59 => Some(Self::Exec),
            60 => Some(Self::Exit), // was Breenix 0
            61 => Some(Self::Wait4),
            247 => Some(Self::Waitid),
            62 => Some(Self::Kill),
            63 => Some(Self::Uname),
            72 => Some(Self::Fcntl),
            162 => Some(Self::Sync),
            137 => Some(Self::Statfs),
            165 => Some(Self::Mount),
            166 => Some(Self::Umount2),
            74 => Some(Self::Fsync),
            75 => Some(Self::Fdatasync),
            76 => Some(Self::Truncate),
            77 => Some(Self::Ftruncate),
            79 => Some(Self::Getcwd),
            80 => Some(Self::Chdir),
            81 => Some(Self::Fchdir),
            82 => Some(Self::Rename),
            83 => Some(Self::Mkdir),
            84 => Some(Self::Rmdir),
            86 => Some(Self::Link),
            87 => Some(Self::Unlink),
            88 => Some(Self::Symlink),
            89 => Some(Self::Readlink),
            97 => Some(Self::Getrlimit),
            109 => Some(Self::SetPgid),
            110 => Some(Self::Getppid),
            112 => Some(Self::SetSid),
            121 => Some(Self::GetPgid),
            124 => Some(Self::GetSid),
            127 => Some(Self::Sigpending),
            130 => Some(Self::Sigsuspend),
            131 => Some(Self::Sigaltstack),
            133 => Some(Self::Mknod),
            138 => Some(Self::Fstatfs),
            158 => Some(Self::ArchPrctl), // NEW
            186 => Some(Self::GetTid),
            202 => Some(Self::Futex),
            217 => Some(Self::Getdents64), // was Breenix 260
            218 => Some(Self::SetTidAddress),
            227 => Some(Self::ClockSetTime),
            228 => Some(Self::ClockGetTime),
            229 => Some(Self::ClockGetRes),
            230 => Some(Self::ClockNanosleep),
            96 => Some(Self::Gettimeofday),
            201 => Some(Self::Time),
            231 => Some(Self::ExitGroup),
            257 => Some(Self::Openat), // Linux x86_64 openat (was Breenix Open)
            258 => Some(Self::Mkdirat),
            259 => Some(Self::Mknodat),
            262 => Some(Self::Newfstatat), // NEW
            263 => Some(Self::Unlinkat),
            264 => Some(Self::Renameat),
            265 => Some(Self::Linkat),
            266 => Some(Self::Symlinkat),
            267 => Some(Self::Readlinkat),
            268 => Some(Self::Fchmodat),
            260 => Some(Self::Fchownat),
            90 => Some(Self::Chmod),
            91 => Some(Self::Fchmod),
            92 => Some(Self::Chown),
            93 => Some(Self::Fchown),
            94 => Some(Self::Lchown),
            116 => Some(Self::Setgroups),
            115 => Some(Self::Getgroups),
            269 => Some(Self::Faccessat),
            270 => Some(Self::Pselect6),
            271 => Some(Self::Ppoll),         // NEW stub
            273 => Some(Self::SetRobustList),
            292 => Some(Self::Dup3),
            293 => Some(Self::Pipe2),
            232 => Some(Self::EpollWait),
            233 => Some(Self::EpollCtl),
            281 => Some(Self::EpollPwait),
            291 => Some(Self::EpollCreate1),
            302 => Some(Self::Prlimit64),
            95 => Some(Self::Umask),
            102 => Some(Self::Getuid),
            104 => Some(Self::Getgid),
            105 => Some(Self::Setuid),
            106 => Some(Self::Setgid),
            113 => Some(Self::Setreuid),
            114 => Some(Self::Setregid),
            98 => Some(Self::Getrusage),
            100 => Some(Self::Times),
            140 => Some(Self::Getpriority),
            141 => Some(Self::Setpriority),
            107 => Some(Self::Geteuid),
            108 => Some(Self::Getegid),
            17 => Some(Self::Pread64),
            18 => Some(Self::Pwrite64),
            280 => Some(Self::Utimensat),
            318 => Some(Self::GetRandom),
            // PTY syscalls (Breenix-specific, same on both archs)
            400 => Some(Self::PosixOpenpt),
            401 => Some(Self::Grantpt),
            402 => Some(Self::Unlockpt),
            403 => Some(Self::Ptsname),
            // Graphics syscalls (Breenix-specific)
            410 => Some(Self::FbInfo),
            411 => Some(Self::FbDraw),
            412 => Some(Self::FbMmap),
            413 => Some(Self::GetMousePos),
            502 => Some(Self::TakeOverDisplay),
            503 => Some(Self::GiveBackDisplay),
            // Process spawning (Breenix-specific)
            440 => Some(Self::Spawn),
            500 => Some(Self::CowStats),
            501 => Some(Self::SimulateOom),
            _ => None,
        }
    }

    /// ARM64: Uses Linux ARM64 (asm-generic/unistd.h) numbers for musl compatibility.
    #[cfg(target_arch = "aarch64")]
    pub fn from_u64(value: u64) -> Option<Self> {
        match value {
            // Linux ARM64 generic syscall numbers (from asm-generic/unistd.h)
            // epoll
            20 => Some(Self::EpollCreate1),
            21 => Some(Self::EpollCtl),
            22 => Some(Self::EpollPwait),
            // I/O
            17 => Some(Self::Getcwd),
            23 => Some(Self::Dup),
            24 => Some(Self::Dup3),
            25 => Some(Self::Fcntl),
            29 => Some(Self::Ioctl),
            // Filesystem *at variants (ARM64 has no legacy open/mkdir/etc.)
            33 => Some(Self::Mknodat),
            34 => Some(Self::Mkdirat),
            35 => Some(Self::Unlinkat),
            36 => Some(Self::Symlinkat),
            37 => Some(Self::Linkat),
            38 => Some(Self::Renameat),
            44 => Some(Self::Fstatfs),
            45 => Some(Self::Truncate),
            46 => Some(Self::Ftruncate),
            48 => Some(Self::Faccessat),
            52 => Some(Self::Fchmod),
            53 => Some(Self::Fchmodat),
            54 => Some(Self::Fchownat),
            55 => Some(Self::Fchown),
            159 => Some(Self::Setgroups),
            158 => Some(Self::Getgroups),
            49 => Some(Self::Chdir),
            50 => Some(Self::Fchdir),
            56 => Some(Self::Openat),
            57 => Some(Self::Close),
            59 => Some(Self::Pipe2),
            61 => Some(Self::Getdents64),
            62 => Some(Self::Lseek),
            63 => Some(Self::Read),
            64 => Some(Self::Write),
            65 => Some(Self::Readv),
            66 => Some(Self::Writev),
            // I/O multiplexing
            72 => Some(Self::Pselect6),
            73 => Some(Self::Ppoll),
            78 => Some(Self::Readlinkat),
            79 => Some(Self::Newfstatat),
            80 => Some(Self::Fstat),
            81 => Some(Self::Sync),
            43 => Some(Self::Statfs),
            40 => Some(Self::Mount),
            39 => Some(Self::Umount2),
            82 => Some(Self::Fsync),
            83 => Some(Self::Fdatasync),
            // Process management
            93 => Some(Self::Exit),
            94 => Some(Self::ExitGroup),
            96 => Some(Self::SetTidAddress),
            98 => Some(Self::Futex),
            99 => Some(Self::SetRobustList),
            // Timers
            101 => Some(Self::Nanosleep),
            102 => Some(Self::Getitimer),
            103 => Some(Self::Setitimer),
            112 => Some(Self::ClockSetTime),
            113 => Some(Self::ClockGetTime),
            114 => Some(Self::ClockGetRes),
            115 => Some(Self::ClockNanosleep),
            169 => Some(Self::Gettimeofday),
            // Scheduling
            124 => Some(Self::Yield),
            // Signals
            129 => Some(Self::Kill),
            132 => Some(Self::Sigaltstack),
            133 => Some(Self::Sigsuspend),
            134 => Some(Self::Sigaction),
            135 => Some(Self::Sigprocmask),
            136 => Some(Self::Sigpending),
            137 => Some(Self::Sigtimedwait),
            139 => Some(Self::Sigreturn),
            // Session/process group
            154 => Some(Self::SetPgid),
            155 => Some(Self::GetPgid),
            156 => Some(Self::GetSid),
            157 => Some(Self::SetSid),
            160 => Some(Self::Uname),
            163 => Some(Self::Getrlimit),
            // Process info
            172 => Some(Self::GetPid),
            173 => Some(Self::Getppid),
            178 => Some(Self::GetTid),
            // Socket
            198 => Some(Self::Socket),
            199 => Some(Self::Socketpair),
            200 => Some(Self::Bind),
            201 => Some(Self::Listen),
            202 => Some(Self::Accept),
            203 => Some(Self::Connect),
            204 => Some(Self::Getsockname),
            205 => Some(Self::Getpeername),
            206 => Some(Self::SendTo),
            207 => Some(Self::RecvFrom),
            208 => Some(Self::Setsockopt),
            209 => Some(Self::Getsockopt),
            210 => Some(Self::Shutdown),
            // Memory
            214 => Some(Self::Brk),
            215 => Some(Self::Munmap),
            216 => Some(Self::Mremap),
            220 => Some(Self::Clone),
            221 => Some(Self::Exec),
            222 => Some(Self::Mmap),
            226 => Some(Self::Mprotect),
            233 => Some(Self::Madvise),
            // Wait
            260 => Some(Self::Wait4),
            95 => Some(Self::Waitid),
            261 => Some(Self::Prlimit64),
            // Positional I/O
            67 => Some(Self::Pread64),
            68 => Some(Self::Pwrite64),
            // Timestamps
            88 => Some(Self::Utimensat),
            // Process identity
            143 => Some(Self::Setregid),
            144 => Some(Self::Setgid),
            145 => Some(Self::Setreuid),
            146 => Some(Self::Setuid),
            140 => Some(Self::Setpriority),
            141 => Some(Self::Getpriority),
            153 => Some(Self::Times),
            165 => Some(Self::Getrusage),
            166 => Some(Self::Umask),
            174 => Some(Self::Getuid),
            175 => Some(Self::Geteuid),
            176 => Some(Self::Getgid),
            177 => Some(Self::Getegid),
            // Random
            278 => Some(Self::GetRandom),
            // PTY syscalls (Breenix-specific, same on both archs)
            400 => Some(Self::PosixOpenpt),
            401 => Some(Self::Grantpt),
            402 => Some(Self::Unlockpt),
            403 => Some(Self::Ptsname),
            // Graphics syscalls (Breenix-specific)
            413 => Some(Self::GetMousePos),
            502 => Some(Self::TakeOverDisplay),
            503 => Some(Self::GiveBackDisplay),
            // Process spawning (Breenix-specific)
            440 => Some(Self::Spawn),
            500 => Some(Self::CowStats),
            501 => Some(Self::SimulateOom),
            _ => None,
        }
    }
}

/// System call error codes (Linux conventions)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
#[allow(dead_code)]
pub enum ErrorCode {
    /// Operation not permitted
    PermissionDenied = 1, // EPERM
    /// No such process
    NoSuchProcess = 3, // ESRCH
    /// I/O error
    IoError = 5, // EIO
    /// Resource temporarily unavailable
    TryAgain = 11, // EAGAIN
    /// Cannot allocate memory
    OutOfMemory = 12, // ENOMEM
    /// Bad address
    Fault = 14, // EFAULT
    /// Device or resource busy
    Busy = 16, // EBUSY
    /// Invalid argument
    InvalidArgument = 22, // EINVAL
    /// Function not implemented
    NoSys = 38, // ENOSYS
}

/// System call result type
#[derive(Debug, PartialEq)]
pub enum SyscallResult {
    Ok(u64),
    Err(u64),
}

/// A quiet wait has no signal, stop or CPU-limit work to serialize with
/// PROCESS_MANAGER. Publishers set the return-to-user admission hint. Some
/// waits reopen preemption, so protect the current-thread read briefly.
fn signal_wait_thread() -> Option<u64> {
    crate::arch_without_interrupts(|| {
        #[cfg(target_arch = "x86_64")]
        let thread = crate::per_cpu::current_thread();
        #[cfg(target_arch = "aarch64")]
        let thread = crate::per_cpu_aarch64::current_thread();
        let thread = thread?;
        thread.needs_user_return_check().then_some(thread.id)
    })
}

/// Check if current thread has pending signals that should interrupt a syscall.
/// Returns Some(EINTR) if syscall should be interrupted, None otherwise.
///
/// This should be called in the blocking wait loop of syscalls like read, recvfrom,
/// accept, connect, and waitpid. If it returns Some(EINTR), the syscall should:
/// 1. Clean up any waiter registrations
/// 2. Return -EINTR to userspace
/// 3. The signal will be delivered when the syscall returns
///
/// It reads the copies of the row's signal state the thread carries
/// (`ThreadSignals::mirror`), not the row, so a wait that a deadline or a
/// signal ends does not first wait for PROCESS_MANAGER: a CPU that stopped
/// while holding that lock used to hold every such wait past its deadline.
pub fn check_signals_for_eintr() -> Option<i32> {
    let signals = signal_wait_signals()?;
    signals.mirror.interrupting(&signals).then_some(errno::EINTR)
}

/// Whether the current thread has a pending SIGKILL, without taking the process manager lock.
pub fn fatal_signal_pending() -> bool {
    signal_wait_signals().is_some_and(|signals| {
        signals.mirror.pending() & crate::signal::constants::sig_mask(crate::signal::constants::SIGKILL) != 0
            // kill/tgkill can publish directly to the thread before the row
            // collects it. Do not require PROCESS_MANAGER to notice that kill.
            || signals.sent.load(core::sync::atomic::Ordering::Acquire)
                & crate::signal::constants::sig_mask(crate::signal::constants::SIGKILL) != 0
    })
}

/// Whether a signal that ends the current thread's process is pending: a SIGKILL, or
/// one that the process does not catch. For a wait that other signals do not end.
/// Takes the process manager's lock when a signal is pending.
pub fn ending_signal_pending() -> bool {
    if fatal_signal_pending() {
        return true;
    }
    if !signal_wait_signals().is_some_and(|signals| signals.mirror.interrupting(&signals)) {
        return false;
    }
    let Some(tid) = signal_wait_thread() else { return false };
    let mut guard = crate::process::manager();
    let row = guard.as_mut().and_then(|manager| manager.find_process_by_thread_mut(tid));
    row.is_some_and(|(_, row)| {
        row.signals.collect_timer_signals(&row.itimers);
        crate::signal::delivery::fatal_default_signal(row).is_some()
    })
}

/// The current thread's signal state, when its return-work hint says a
/// signal or a stop may be waiting for it (`signal_wait_thread`).
fn signal_wait_signals() -> Option<alloc::sync::Arc<crate::signal::ThreadSignals>> {
    crate::arch_without_interrupts(|| {
        #[cfg(target_arch = "x86_64")]
        let thread = crate::per_cpu::current_thread();
        #[cfg(target_arch = "aarch64")]
        let thread = crate::per_cpu_aarch64::current_thread();
        let thread = thread?;
        thread.needs_user_return_check().then(|| thread.signals.clone())
    })
}

/// Handle job-control stops without completing an interruptible wait. Only
/// caught or fatal signals end the wait; SIGCONT resumes its existing deadline
/// and temporary mask. Called with syscall preemption disabled and no PM guard.
pub fn check_signals_for_wait() -> Option<i32> {
    // With no stop to take, the thread's copies of its row's signal state
    // decide it without PROCESS_MANAGER, unless the signal is one the row
    // must consume or its disposition is being rewritten.
    let signals = signal_wait_signals()?;
    if signals.mirror.traced() {
        // A stop for its tracer comes on the return to user mode, and may be
        // for a signal that is ignored: the wait ends (`interrupted`).
        return signals.mirror.interrupting(&signals).then_some(errno::EINTR);
    }
    if !signals.mirror.stop_possible() {
        let sig = signals.mirror.next_deliverable(&signals)?;
        if signals.mirror.action(sig).is_some_and(|action| action.is_handler())
            || crate::signal::delivery::fatal_exit_code(sig).is_some()
        {
            return Some(errno::EINTR);
        }
    }
    let tid = signal_wait_thread()?;
    loop {
        let mut guard = crate::process::manager();
        let (_, p) = guard.as_mut()?.find_process_by_thread_mut(tid)?;
        p.signals.collect_timer_signals(&p.itimers);
        if crate::signal::delivery::stop_pending_or_in_force(p) {
            drop(guard);
            crate::signal::delivery::hold_stopped_thread_on_syscall_return();
            continue;
        }
        let sig = p.signals.next_deliverable_signal()?;
        let action = p.signals.get_handler(sig);
        if action.is_handler() || crate::signal::delivery::fatal_exit_code(sig).is_some() {
            return Some(errno::EINTR);
        }
        p.signals.take(sig);
    }
}

/// How a wait that a caught signal may restart goes on, for the current thread:
/// None to keep waiting, or RESTART_CALL for a stop or a signal to act on. The
/// return path then runs the handler, holds the stopped thread until SIGCONT,
/// or ends the process, and a thread that is left makes the call again. User
/// mode sees EINTR instead when the first handler that runs was installed
/// without SA_RESTART (`signal::types::FailedCall`). Its action can
/// change until then, so it is not looked at here (POSIX.1-2024 sigaction,
/// SA_RESTART; signal(7), "Interruption of system calls and library functions
/// by signal handlers").
///
/// The caller has published its blocked state, so a stop is left to the return
/// path instead of held here as in `check_signals_for_wait`. The thread's
/// copies say whether there may be anything to act on, and only then is
/// PROCESS_MANAGER taken, for the row.
pub fn check_signals_for_restartable_wait() -> Option<i32> {
    let signals = signal_wait_signals()?;
    if !signals.mirror.job_stopped() && !signals.mirror.interrupting(&signals) {
        return None;
    }
    let tid = signal_wait_thread()?;
    let guard = crate::process::manager();
    let (_, p) = guard.as_ref()?.find_process_by_thread(tid)?;
    if !p.held_by_stop() && !p.signals.has_deliverable_signals() {
        return None;
    }
    p.signals.thread.set_again(crate::signal::types::Again::Restart);
    Some(errno::RESTART_CALL)
}

/// The error of a wait that `check_signals_for_eintr` or `check_signals_for_wait`
/// ended, for the current thread: EINTR, because a handler runs or the thread
/// ends. A traced thread's wait also ends for what only its tracer sees, and is
/// made once more, as `again` says, if no handler runs. `time` is kept for that
/// (`kept_time`).
pub fn interrupted(again: crate::signal::types::Again, time: Option<u64>) -> u64 {
    let Some(thread) = crate::task::thread::current_thread_signals().filter(|thread| thread.mirror.traced()) else {
        return errno::EINTR as u64;
    };
    thread.set_again(again);
    if let Some(time) = time {
        thread.keep_time(time);
    }
    errno::RESTART_CALL as u64
}

/// `frame`, of which the compiler prepares nothing before the loop of a dispatcher
/// begins: almost every call goes through that once, and would pay for all of it.
#[inline(always)]
pub(crate) fn read_afresh<T>(frame: &mut T) -> &mut T {
    let mut at: *mut T = frame;
    // SAFETY: no instruction is in here, and `at` stays as it is: it is the borrow
    // of `frame`, which this function gives back.
    unsafe {
        core::arch::asm!("/* {0} */", inout(reg) at, options(nomem, nostack, preserves_flags));
        &mut *at
    }
}

/// The time that `interrupted` kept, in the call made once more.
pub fn kept_time() -> Option<u64> {
    crate::arch_without_interrupts(|| {
        #[cfg(target_arch = "x86_64")]
        let thread = crate::per_cpu::current_thread();
        #[cfg(target_arch = "aarch64")]
        let thread = crate::per_cpu_aarch64::current_thread();
        thread?.signals.kept_time()
    })
}

/// Have the current thread make the system call that ends at `end` once more:
/// the address it resumes at. The call's registers still hold its number and
/// arguments, because its result is not stored. Called on the return path,
/// before the signal check that settles it (`ThreadSignals::send_back`).
pub fn send_back(end: u64) -> u64 {
    crate::task::thread::current_thread_signals()
        .map_or(end - crate::signal::types::CALL_BYTES, |thread| thread.send_back(end))
}

/// The address of an entry path in every process's page tables. The loader puts
/// the kernel in entries of the top-level table that each process's table copies.
/// One that it left at its linked address in low memory is reached by its alias.
#[cfg(target_arch = "x86_64")]
pub(crate) fn entry_address(address: u64) -> u64 {
    if (0x100000..=0x40000000).contains(&address) {
        crate::memory::layout::high_alias_from_low(address)
    } else {
        address
    }
}

/// Initialize the system call infrastructure.
#[cfg(target_arch = "x86_64")]
pub fn init() {
    log::info!("Initializing system call infrastructure");

    // MSRs are CPU-local. Every online x86 CPU must run this initialization
    // before entering userspace (currently x86 brings up only the BSP).
    use x86_64::registers::{
        model_specific::{Efer, EferFlags, LStar, SFMask, Star},
        rflags::RFlags,
    };
    extern "C" {
        fn syscall_instruction_entry();
    }
    unsafe {
        // GDT: kernel CS/SS = 0x08/0x10, user SS/CS = 0x2b/0x33.
        Star::write_raw(0x23, 0x08);
        LStar::write(x86_64::VirtAddr::new(entry_address(
            syscall_instruction_entry as u64,
        )));
        SFMask::write(
            RFlags::INTERRUPT_FLAG
                | RFlags::DIRECTION_FLAG
                | RFlags::TRAP_FLAG
                | RFlags::ALIGNMENT_CHECK
                | RFlags::NESTED_TASK,
        );
        // boot: set the syscall extension in EFER, a register bitset.
        Efer::update(|flags| *flags |= EferFlags::SYSTEM_CALL_EXTENSIONS);
    }

    log::info!("System call infrastructure initialized");
}

/// msync has a guarded dispatch arm rather than an enum variant, allowing
/// the x86 Tier 1 dispatcher change to be committed independently.
#[cfg(target_arch = "x86_64")]
pub const MSYNC_SYSCALL_NUMBER: u64 = 26;
#[cfg(target_arch = "aarch64")]
pub const MSYNC_SYSCALL_NUMBER: u64 = 227;

/// Native Linux setrlimit number, dispatched alongside msync without an enum variant.
#[cfg(target_arch = "x86_64")]
pub const SETRLIMIT_SYSCALL_NUMBER: u64 = 160;
#[cfg(target_arch = "aarch64")]
pub const SETRLIMIT_SYSCALL_NUMBER: u64 = 164;

/// Native Linux rt_sigqueueinfo, tkill and tgkill numbers, dispatched like
/// msync without enum variants.
#[cfg(target_arch = "x86_64")]
pub const RT_SIGQUEUEINFO_SYSCALL_NUMBER: u64 = 129;
#[cfg(target_arch = "aarch64")]
pub const RT_SIGQUEUEINFO_SYSCALL_NUMBER: u64 = 138;
#[cfg(target_arch = "x86_64")]
pub const TKILL_SYSCALL_NUMBER: u64 = 200;
#[cfg(target_arch = "aarch64")]
pub const TKILL_SYSCALL_NUMBER: u64 = 130;
#[cfg(target_arch = "x86_64")]
pub const TGKILL_SYSCALL_NUMBER: u64 = 234;
#[cfg(target_arch = "aarch64")]
pub const TGKILL_SYSCALL_NUMBER: u64 = 131;

/// Native Linux numbers of the POSIX timer calls, sched_setaffinity,
/// sched_getaffinity and getcpu, dispatched like msync without enum variants.
#[cfg(target_arch = "x86_64")]
pub const TIMER_CREATE_SYSCALL_NUMBER: u64 = 222;
#[cfg(target_arch = "aarch64")]
pub const TIMER_CREATE_SYSCALL_NUMBER: u64 = 107;
#[cfg(target_arch = "x86_64")]
pub const TIMER_SETTIME_SYSCALL_NUMBER: u64 = 223;
#[cfg(target_arch = "aarch64")]
pub const TIMER_SETTIME_SYSCALL_NUMBER: u64 = 110;
#[cfg(target_arch = "x86_64")]
pub const TIMER_GETTIME_SYSCALL_NUMBER: u64 = 224;
#[cfg(target_arch = "aarch64")]
pub const TIMER_GETTIME_SYSCALL_NUMBER: u64 = 108;
#[cfg(target_arch = "x86_64")]
pub const TIMER_GETOVERRUN_SYSCALL_NUMBER: u64 = 225;
#[cfg(target_arch = "aarch64")]
pub const TIMER_GETOVERRUN_SYSCALL_NUMBER: u64 = 109;
#[cfg(target_arch = "x86_64")]
pub const TIMER_DELETE_SYSCALL_NUMBER: u64 = 226;
#[cfg(target_arch = "aarch64")]
pub const TIMER_DELETE_SYSCALL_NUMBER: u64 = 111;
#[cfg(target_arch = "x86_64")]
pub const SCHED_SETAFFINITY_SYSCALL_NUMBER: u64 = 203;
#[cfg(target_arch = "aarch64")]
pub const SCHED_SETAFFINITY_SYSCALL_NUMBER: u64 = 122;
#[cfg(target_arch = "x86_64")]
pub const SCHED_GETAFFINITY_SYSCALL_NUMBER: u64 = 204;
#[cfg(target_arch = "aarch64")]
pub const SCHED_GETAFFINITY_SYSCALL_NUMBER: u64 = 123;
#[cfg(target_arch = "x86_64")]
pub const GETCPU_SYSCALL_NUMBER: u64 = 309;
#[cfg(target_arch = "aarch64")]
pub const GETCPU_SYSCALL_NUMBER: u64 = 168;

#[cfg(target_arch = "x86_64")]
pub const SCHED_SETPARAM_SYSCALL_NUMBER: u64 = 142;
#[cfg(target_arch = "aarch64")]
pub const SCHED_SETPARAM_SYSCALL_NUMBER: u64 = 118;
#[cfg(target_arch = "x86_64")]
pub const SCHED_GETPARAM_SYSCALL_NUMBER: u64 = 143;
#[cfg(target_arch = "aarch64")]
pub const SCHED_GETPARAM_SYSCALL_NUMBER: u64 = 121;
#[cfg(target_arch = "x86_64")]
pub const SCHED_SETSCHEDULER_SYSCALL_NUMBER: u64 = 144;
#[cfg(target_arch = "aarch64")]
pub const SCHED_SETSCHEDULER_SYSCALL_NUMBER: u64 = 119;
#[cfg(target_arch = "x86_64")]
pub const SCHED_GETSCHEDULER_SYSCALL_NUMBER: u64 = 145;
#[cfg(target_arch = "aarch64")]
pub const SCHED_GETSCHEDULER_SYSCALL_NUMBER: u64 = 120;
#[cfg(target_arch = "x86_64")]
pub const SCHED_GET_PRIORITY_MAX_SYSCALL_NUMBER: u64 = 146;
#[cfg(target_arch = "aarch64")]
pub const SCHED_GET_PRIORITY_MAX_SYSCALL_NUMBER: u64 = 125;
#[cfg(target_arch = "x86_64")]
pub const SCHED_GET_PRIORITY_MIN_SYSCALL_NUMBER: u64 = 147;
#[cfg(target_arch = "aarch64")]
pub const SCHED_GET_PRIORITY_MIN_SYSCALL_NUMBER: u64 = 126;
#[cfg(target_arch = "x86_64")]
pub const SCHED_RR_GET_INTERVAL_SYSCALL_NUMBER: u64 = 148;
#[cfg(target_arch = "aarch64")]
pub const SCHED_RR_GET_INTERVAL_SYSCALL_NUMBER: u64 = 127;

/// Breenix's priority-protect call (`sched::sys_breenix_prio_ceiling`), the
/// same number on both architectures.
pub const BREENIX_PRIO_CEILING_SYSCALL_NUMBER: u64 = 510;

#[cfg(target_arch = "x86_64")]
pub const MLOCK_SYSCALL_NUMBER: u64 = 149;
#[cfg(target_arch = "aarch64")]
pub const MLOCK_SYSCALL_NUMBER: u64 = 228;
#[cfg(target_arch = "x86_64")]
pub const MUNLOCK_SYSCALL_NUMBER: u64 = 150;
#[cfg(target_arch = "aarch64")]
pub const MUNLOCK_SYSCALL_NUMBER: u64 = 229;
#[cfg(target_arch = "x86_64")]
pub const MLOCKALL_SYSCALL_NUMBER: u64 = 151;
#[cfg(target_arch = "aarch64")]
pub const MLOCKALL_SYSCALL_NUMBER: u64 = 230;
#[cfg(target_arch = "x86_64")]
pub const MUNLOCKALL_SYSCALL_NUMBER: u64 = 152;
#[cfg(target_arch = "aarch64")]
pub const MUNLOCKALL_SYSCALL_NUMBER: u64 = 231;
#[cfg(target_arch = "x86_64")]
pub const CHROOT_SYSCALL_NUMBER: u64 = 161;
#[cfg(target_arch = "aarch64")]
pub const CHROOT_SYSCALL_NUMBER: u64 = 51;
#[cfg(target_arch = "x86_64")]
pub const SYSINFO_SYSCALL_NUMBER: u64 = 99;
#[cfg(target_arch = "aarch64")]
pub const SYSINFO_SYSCALL_NUMBER: u64 = 179;
#[cfg(target_arch = "x86_64")]
pub const SETRESUID_SYSCALL_NUMBER: u64 = 117;
#[cfg(target_arch = "aarch64")]
pub const SETRESUID_SYSCALL_NUMBER: u64 = 147;
#[cfg(target_arch = "x86_64")]
pub const GETRESUID_SYSCALL_NUMBER: u64 = 118;
#[cfg(target_arch = "aarch64")]
pub const GETRESUID_SYSCALL_NUMBER: u64 = 148;
#[cfg(target_arch = "x86_64")]
pub const SETRESGID_SYSCALL_NUMBER: u64 = 119;
#[cfg(target_arch = "aarch64")]
pub const SETRESGID_SYSCALL_NUMBER: u64 = 149;
#[cfg(target_arch = "x86_64")]
pub const GETRESGID_SYSCALL_NUMBER: u64 = 120;
#[cfg(target_arch = "aarch64")]
pub const GETRESGID_SYSCALL_NUMBER: u64 = 150;
/// setfsuid(2) and setfsgid(2).
#[cfg(target_arch = "x86_64")]
pub const SETFSUID_SYSCALL_NUMBER: u64 = 122;
#[cfg(target_arch = "aarch64")]
pub const SETFSUID_SYSCALL_NUMBER: u64 = 151;
#[cfg(target_arch = "x86_64")]
pub const SETFSGID_SYSCALL_NUMBER: u64 = 123;
#[cfg(target_arch = "aarch64")]
pub const SETFSGID_SYSCALL_NUMBER: u64 = 152;
/// vfork(2), which ARM64 has only as a clone (rust-lang libc crate, SYS_vfork).
#[cfg(target_arch = "x86_64")]
pub const VFORK_SYSCALL_NUMBER: u64 = 58;
#[cfg(target_arch = "x86_64")]
pub const VHANGUP_SYSCALL_NUMBER: u64 = 153;
#[cfg(target_arch = "aarch64")]
pub const VHANGUP_SYSCALL_NUMBER: u64 = 58;
#[cfg(target_arch = "x86_64")]
pub const MINCORE_SYSCALL_NUMBER: u64 = 27;
#[cfg(target_arch = "aarch64")]
pub const MINCORE_SYSCALL_NUMBER: u64 = 232;

#[cfg(target_arch = "x86_64")]
pub const ADJTIMEX_SYSCALL_NUMBER: u64 = 159;
#[cfg(target_arch = "aarch64")]
pub const ADJTIMEX_SYSCALL_NUMBER: u64 = 171;

/// The calls dispatched by number above that are not dispatched by enum, on
/// both architectures: None for any other number.
#[cfg(target_arch = "x86_64")]
pub const REBOOT_SYSCALL_NUMBER: u64 = 169;
#[cfg(target_arch = "aarch64")]
pub const REBOOT_SYSCALL_NUMBER: u64 = 142;

/// pidfd_send_signal(2) and pidfd_open(2): the same number on both
/// architectures (rust-lang libc crate, SYS_pidfd_send_signal and
/// SYS_pidfd_open).
pub const PIDFD_SEND_SIGNAL_SYSCALL_NUMBER: u64 = 424;
pub const PIDFD_OPEN_SYSCALL_NUMBER: u64 = 434;

/// get_robust_list(2), membarrier(2), and rseq (rust-lang libc crate).
#[cfg(target_arch = "x86_64")]
pub const GET_ROBUST_LIST_SYSCALL_NUMBER: u64 = 274;
#[cfg(target_arch = "aarch64")]
pub const GET_ROBUST_LIST_SYSCALL_NUMBER: u64 = 100;
#[cfg(target_arch = "x86_64")]
pub const MEMBARRIER_SYSCALL_NUMBER: u64 = 324;
#[cfg(target_arch = "aarch64")]
pub const MEMBARRIER_SYSCALL_NUMBER: u64 = 283;
#[cfg(target_arch = "x86_64")]
pub const RSEQ_SYSCALL_NUMBER: u64 = 334;
#[cfg(target_arch = "aarch64")]
pub const RSEQ_SYSCALL_NUMBER: u64 = 293;

/// eventfd2(2), the older eventfd(2), and memfd_create(2) (rust-lang libc crate).
#[cfg(target_arch = "x86_64")]
pub const EVENTFD2_SYSCALL_NUMBER: u64 = 290;
#[cfg(target_arch = "aarch64")]
pub const EVENTFD2_SYSCALL_NUMBER: u64 = 19;
#[cfg(target_arch = "x86_64")]
pub const EVENTFD_SYSCALL_NUMBER: u64 = 284;
/// timerfd_create(2) and its companions, and signalfd(2), of which x86-64 has the
/// older one too (rust-lang libc crate).
#[cfg(target_arch = "x86_64")]
pub const TIMERFD_CREATE_SYSCALL_NUMBER: u64 = 283;
#[cfg(target_arch = "aarch64")]
pub const TIMERFD_CREATE_SYSCALL_NUMBER: u64 = 85;
#[cfg(target_arch = "x86_64")]
pub const TIMERFD_SETTIME_SYSCALL_NUMBER: u64 = 286;
#[cfg(target_arch = "aarch64")]
pub const TIMERFD_SETTIME_SYSCALL_NUMBER: u64 = 86;
#[cfg(target_arch = "x86_64")]
pub const TIMERFD_GETTIME_SYSCALL_NUMBER: u64 = 287;
#[cfg(target_arch = "aarch64")]
pub const TIMERFD_GETTIME_SYSCALL_NUMBER: u64 = 87;
#[cfg(target_arch = "x86_64")]
pub const INOTIFY_INIT_SYSCALL_NUMBER: u64 = 253;
#[cfg(target_arch = "x86_64")]
pub const INOTIFY_ADD_WATCH_SYSCALL_NUMBER: u64 = 254;
#[cfg(target_arch = "aarch64")]
pub const INOTIFY_ADD_WATCH_SYSCALL_NUMBER: u64 = 27;
#[cfg(target_arch = "x86_64")]
pub const INOTIFY_RM_WATCH_SYSCALL_NUMBER: u64 = 255;
#[cfg(target_arch = "aarch64")]
pub const INOTIFY_RM_WATCH_SYSCALL_NUMBER: u64 = 28;
#[cfg(target_arch = "x86_64")]
pub const INOTIFY_INIT1_SYSCALL_NUMBER: u64 = 294;
#[cfg(target_arch = "aarch64")]
pub const INOTIFY_INIT1_SYSCALL_NUMBER: u64 = 26;
#[cfg(target_arch = "x86_64")]
pub const SIGNALFD4_SYSCALL_NUMBER: u64 = 289;
#[cfg(target_arch = "aarch64")]
pub const SIGNALFD4_SYSCALL_NUMBER: u64 = 74;
#[cfg(target_arch = "x86_64")]
pub const SIGNALFD_SYSCALL_NUMBER: u64 = 282;
#[cfg(target_arch = "x86_64")]
pub const MEMFD_CREATE_SYSCALL_NUMBER: u64 = 319;
#[cfg(target_arch = "aarch64")]
pub const MEMFD_CREATE_SYSCALL_NUMBER: u64 = 279;

/// setns(2) (rust-lang libc crate, SYS_setns).
#[cfg(target_arch = "x86_64")]
pub const SETNS_SYSCALL_NUMBER: u64 = 308;
#[cfg(target_arch = "aarch64")]
pub const SETNS_SYSCALL_NUMBER: u64 = 268;

/// unshare(2) and pivot_root(2) (rust-lang libc crate, SYS_unshare and
/// SYS_pivot_root).
#[cfg(target_arch = "x86_64")]
pub const UNSHARE_SYSCALL_NUMBER: u64 = 272;
#[cfg(target_arch = "aarch64")]
pub const UNSHARE_SYSCALL_NUMBER: u64 = 97;
#[cfg(target_arch = "x86_64")]
pub const PIVOT_ROOT_SYSCALL_NUMBER: u64 = 155;
#[cfg(target_arch = "aarch64")]
pub const PIVOT_ROOT_SYSCALL_NUMBER: u64 = 41;

/// acct(2) (rust-lang libc crate, SYS_acct).
#[cfg(target_arch = "x86_64")]
pub const ACCT_SYSCALL_NUMBER: u64 = 163;
#[cfg(target_arch = "aarch64")]
pub const ACCT_SYSCALL_NUMBER: u64 = 89;

#[cfg(target_arch = "x86_64")]
pub const PRCTL_SYSCALL_NUMBER: u64 = 157;
#[cfg(target_arch = "aarch64")]
pub const PRCTL_SYSCALL_NUMBER: u64 = 167;

/// capget(2) and capset(2) (rust-lang libc crate, SYS_capget and SYS_capset).
#[cfg(target_arch = "x86_64")]
pub const CAPGET_SYSCALL_NUMBER: u64 = 125;
#[cfg(target_arch = "x86_64")]
pub const CAPSET_SYSCALL_NUMBER: u64 = 126;
#[cfg(target_arch = "aarch64")]
pub const CAPGET_SYSCALL_NUMBER: u64 = 90;
#[cfg(target_arch = "aarch64")]
pub const CAPSET_SYSCALL_NUMBER: u64 = 91;

/// seccomp(2) (rust-lang libc crate, SYS_seccomp).
#[cfg(target_arch = "x86_64")]
pub const PTRACE_SYSCALL_NUMBER: u64 = 101;
#[cfg(target_arch = "aarch64")]
pub const PTRACE_SYSCALL_NUMBER: u64 = 117;
#[cfg(target_arch = "x86_64")]
pub const PROCESS_VM_READV_SYSCALL_NUMBER: u64 = 310;
#[cfg(target_arch = "aarch64")]
pub const PROCESS_VM_READV_SYSCALL_NUMBER: u64 = 270;
#[cfg(target_arch = "x86_64")]
pub const PROCESS_VM_WRITEV_SYSCALL_NUMBER: u64 = 311;
#[cfg(target_arch = "aarch64")]
pub const PROCESS_VM_WRITEV_SYSCALL_NUMBER: u64 = 271;
#[cfg(target_arch = "x86_64")]
pub const SECCOMP_SYSCALL_NUMBER: u64 = 317;
#[cfg(target_arch = "aarch64")]
pub const SECCOMP_SYSCALL_NUMBER: u64 = 277;

/// personality(2) (rust-lang libc crate, SYS_personality).
#[cfg(target_arch = "x86_64")]
pub const PERSONALITY_SYSCALL_NUMBER: u64 = 135;
#[cfg(target_arch = "aarch64")]
pub const PERSONALITY_SYSCALL_NUMBER: u64 = 92;

/// sched_setattr(2) and sched_getattr(2) (rust-lang libc crate,
/// SYS_sched_setattr and SYS_sched_getattr).
#[cfg(target_arch = "x86_64")]
pub const SCHED_SETATTR_SYSCALL_NUMBER: u64 = 314;
#[cfg(target_arch = "x86_64")]
pub const SCHED_GETATTR_SYSCALL_NUMBER: u64 = 315;
#[cfg(target_arch = "aarch64")]
pub const SCHED_SETATTR_SYSCALL_NUMBER: u64 = 274;
#[cfg(target_arch = "aarch64")]
pub const SCHED_GETATTR_SYSCALL_NUMBER: u64 = 275;

#[cfg(target_arch = "x86_64")]
const FLOCK_SYSCALL_NUMBER: u64 = 73;
#[cfg(target_arch = "aarch64")]
const FLOCK_SYSCALL_NUMBER: u64 = 32;

#[cfg(target_arch = "x86_64")]
const FADVISE_SYSCALL_NUMBER: u64 = 221;
#[cfg(target_arch = "aarch64")]
const FADVISE_SYSCALL_NUMBER: u64 = 223;
#[cfg(target_arch = "x86_64")]
const FALLOCATE_SYSCALL_NUMBER: u64 = 285;
#[cfg(target_arch = "aarch64")]
const FALLOCATE_SYSCALL_NUMBER: u64 = 47;
#[cfg(target_arch = "x86_64")]
const SYNCFS_SYSCALL_NUMBER: u64 = 306;
#[cfg(target_arch = "aarch64")]
const SYNCFS_SYSCALL_NUMBER: u64 = 267;
#[cfg(target_arch = "x86_64")]
const PREADV_SYSCALL_NUMBER: u64 = 295;
#[cfg(target_arch = "aarch64")]
const PREADV_SYSCALL_NUMBER: u64 = 69;
#[cfg(target_arch = "x86_64")]
const SENDFILE_SYSCALL_NUMBER: u64 = 40;
#[cfg(target_arch = "aarch64")]
const SENDFILE_SYSCALL_NUMBER: u64 = 71;
#[cfg(target_arch = "x86_64")]
const PWRITEV_SYSCALL_NUMBER: u64 = 296;
#[cfg(target_arch = "aarch64")]
const PWRITEV_SYSCALL_NUMBER: u64 = 70;

#[cfg(target_arch = "x86_64")]
const RENAMEAT2_SYSCALL_NUMBER: u64 = 316;
#[cfg(target_arch = "aarch64")]
const RENAMEAT2_SYSCALL_NUMBER: u64 = 276;

#[cfg(target_arch = "x86_64")]
const STATX_SYSCALL_NUMBER: u64 = 332;
#[cfg(target_arch = "aarch64")]
const STATX_SYSCALL_NUMBER: u64 = 291;

// Rust libc 0.2.191, Linux SYS_sethostname, SYS_setdomainname and SYS_syslog.
#[cfg(target_arch = "x86_64")]
const SETHOSTNAME_SYSCALL_NUMBER: u64 = 170;
#[cfg(target_arch = "aarch64")]
const SETHOSTNAME_SYSCALL_NUMBER: u64 = 161;
#[cfg(target_arch = "x86_64")]
const SETDOMAINNAME_SYSCALL_NUMBER: u64 = 171;
#[cfg(target_arch = "aarch64")]
const SETDOMAINNAME_SYSCALL_NUMBER: u64 = 162;
#[cfg(target_arch = "x86_64")]
const SYSLOG_SYSCALL_NUMBER: u64 = 103;
#[cfg(target_arch = "aarch64")]
const SYSLOG_SYSCALL_NUMBER: u64 = 116;
// Rust libc 0.2.191 Linux SYS_swapon / SYS_swapoff.
#[cfg(target_arch = "x86_64")]
const SWAPON_SYSCALL_NUMBER: u64 = 167;
#[cfg(target_arch = "aarch64")]
const SWAPON_SYSCALL_NUMBER: u64 = 224;
#[cfg(target_arch = "x86_64")]
const SWAPOFF_SYSCALL_NUMBER: u64 = 168;
#[cfg(target_arch = "aarch64")]
const SWAPOFF_SYSCALL_NUMBER: u64 = 225;
// Rust libc 0.2.191 Linux SYS_ioprio_set / SYS_ioprio_get.
#[cfg(target_arch = "x86_64")]
const IOPRIO_SET_SYSCALL_NUMBER: u64 = 251;
#[cfg(target_arch = "x86_64")]
const IOPRIO_GET_SYSCALL_NUMBER: u64 = 252;
#[cfg(target_arch = "aarch64")]
const IOPRIO_SET_SYSCALL_NUMBER: u64 = 30;
#[cfg(target_arch = "aarch64")]
const IOPRIO_GET_SYSCALL_NUMBER: u64 = 31;

// Rust libc 0.2.191 Linux SYS_*xattr numbers. Keep the ABI tables
// separate from the shared path, link, and descriptor implementations.
#[cfg(target_arch = "x86_64")]
mod xattr_nr {
    pub const SETXATTR: u64 = 188;
    pub const LSETXATTR: u64 = 189;
    pub const FSETXATTR: u64 = 190;
    pub const GETXATTR: u64 = 191;
    pub const LGETXATTR: u64 = 192;
    pub const FGETXATTR: u64 = 193;
    pub const LISTXATTR: u64 = 194;
    pub const LLISTXATTR: u64 = 195;
    pub const FLISTXATTR: u64 = 196;
    pub const REMOVEXATTR: u64 = 197;
    pub const LREMOVEXATTR: u64 = 198;
    pub const FREMOVEXATTR: u64 = 199;
}
#[cfg(target_arch = "aarch64")]
mod xattr_nr {
    pub const SETXATTR: u64 = 5;
    pub const LSETXATTR: u64 = 6;
    pub const FSETXATTR: u64 = 7;
    pub const GETXATTR: u64 = 8;
    pub const LGETXATTR: u64 = 9;
    pub const FGETXATTR: u64 = 10;
    pub const LISTXATTR: u64 = 11;
    pub const LLISTXATTR: u64 = 12;
    pub const FLISTXATTR: u64 = 13;
    pub const REMOVEXATTR: u64 = 14;
    pub const LREMOVEXATTR: u64 = 15;
    pub const FREMOVEXATTR: u64 = 16;
}

/// A call that the kernel does not have, which is ENOSYS: name each number once
/// in a boot, as a program that asks for it can ask all day. Those past the
/// table share its last bit.
#[cold]
pub fn unknown_number(number: u64) {
    use core::sync::atomic::{AtomicU64, Ordering};
    static NAMED: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
    let place = number.min(NAMED.len() as u64 * 64 - 1);
    let bit = 1 << (place % 64);
    if NAMED[place as usize / 64].fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        crate::serial_println!("[syscall] Unknown syscall {} - returning ENOSYS", number);
    }
}

/// memfd_create(2): a memory object with no name but the one that /proc shows,
/// at most 249 bytes long, which no seal can be added to without
/// MFD_ALLOW_SEALING. Breenix has no huge pages (EINVAL).
fn memfd_create(name: u64, flags: u32) -> SyscallResult {
    use crate::ipc::shmem::{seal, ShmFile};
    const MFD_CLOEXEC: u32 = 1;
    const MFD_ALLOW_SEALING: u32 = 2;
    /// No program: it has no execute bits, and gets none.
    const MFD_NOEXEC_SEAL: u32 = 8;
    const MFD_EXEC: u32 = 0x10;
    let open = || {
        if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING | MFD_NOEXEC_SEAL | MFD_EXEC) != 0
            || flags & (MFD_NOEXEC_SEAL | MFD_EXEC) == MFD_NOEXEC_SEAL | MFD_EXEC
        {
            return Err(errno::EINVAL as u64);
        }
        let name = userptr::copy_memfd_name(name)?;
        let (mode, seals) = if flags & MFD_NOEXEC_SEAL != 0 {
            (0o666, seal::EXEC)
        } else {
            (0o777, if flags & MFD_ALLOW_SEALING != 0 { 0 } else { seal::SEAL })
        };
        let file = alloc::sync::Arc::try_new(ShmFile::memfd(name, mode, seals)?)
            .map_err(|_| errno::ENOMEM as u64)?;
        use crate::ipc::fd::status_flags::{O_CLOEXEC, O_RDWR};
        pidfd::install(file, if flags & MFD_CLOEXEC != 0 { O_RDWR | O_CLOEXEC } else { O_RDWR })
            .map_err(|errno| errno as u64)
    };
    match open() {
        Ok(fd) => SyscallResult::Ok(fd as u64),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// membarrier(2), of which Breenix has no command: MEMBARRIER_CMD_QUERY (0)
/// says so with an empty mask, and each other is the page's EINVAL for one that
/// the kernel does not support.
fn membarrier(command: i32, flags: u32) -> SyscallResult {
    if (command, flags) == (0, 0) {
        SyscallResult::Ok(0)
    } else {
        SyscallResult::Err(errno::EINVAL as u64)
    }
}

/// execveat(2), which the dispatchers run themselves, as execve(2): it changes
/// the frame.
#[cfg(target_arch = "aarch64")]
pub const EXECVEAT_SYSCALL_NUMBER: u64 = 281;
#[cfg(target_arch = "x86_64")]
pub const EXECVEAT_SYSCALL_NUMBER: u64 = 322;

use numbers::*;

pub fn dispatch_numbered(number: u64, a: [u64; 6]) -> Option<SyscallResult> {
    if let Some(r) = ipc::dispatch(number, a) {
        return Some(r);
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(r) = older::dispatch(number, a) {
        return Some(r);
    }
    #[cfg(all(target_arch = "aarch64", feature = "gpu_fault_acceptance"))]
    if number == crate::gpu_fault_acceptance::SYSCALL {
        return Some(crate::gpu_fault_acceptance::dispatch(a[0]));
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    if number == crate::profile::SYSCALL {
        return Some(crate::profile::sys_profile(a));
    }
    Some(match number {
        COPY_FILE_RANGE_SYSCALL_NUMBER => {
            splice::sys_copy_file_range(a[0] as i32, a[1], a[2] as i32, a[3], a[4], a[5] as u32)
        }
        SPLICE_SYSCALL_NUMBER => splice::sys_splice(a[0] as i32, a[1], a[2] as i32, a[3], a[4], a[5] as u32),
        TEE_SYSCALL_NUMBER => splice::sys_tee(a[0] as i32, a[1] as i32, a[2], a[3] as u32),
        VMSPLICE_SYSCALL_NUMBER => splice::sys_vmsplice(a[0] as i32, a[1], a[2], a[3] as u32),
        PREADV2_SYSCALL_NUMBER | PWRITEV2_SYSCALL_NUMBER => iovec::sys_transfer2(
            a[0] as i32, a[1], a[2] as u32, a[3] as i64, a[5] as u32, number == PWRITEV2_SYSCALL_NUMBER,
        ),
        SYNC_FILE_RANGE_SYSCALL_NUMBER => {
            fs::sys_sync_file_range(a[0] as i32, a[1] as i64, a[2] as i64, a[3] as u32)
        }
        EPOLL_PWAIT2_SYSCALL_NUMBER => {
            epoll::sys_epoll_pwait2(a[0] as i32, a[1], a[2] as i32, a[3], a[4], a[5])
        }
        OPENAT2_SYSCALL_NUMBER => openat2::sys_openat2(a[0] as i32, a[1], a[2], a[3]),
        PIDFD_GETFD_SYSCALL_NUMBER => pidfd::sys_pidfd_getfd(a[0] as i32, a[1] as i32, a[2] as u32),
        KCMP_SYSCALL_NUMBER => kcmp::sys_kcmp([a[0] as i32, a[1] as i32], a[2] as i32, [a[3], a[4]]),
        MLOCK2_SYSCALL_NUMBER => memory_advice::sys_mlock2(a[0], a[1], a[2] as u32),
        SETTIMEOFDAY_SYSCALL_NUMBER => clocks::sys_settimeofday(a[0], a[1]),
        CLOCK_ADJTIME_SYSCALL_NUMBER => clocks::sys_clock_adjtime(a[0] as i32, a[1]),
        IO_SETUP_SYSCALL_NUMBER => aio::sys_io_setup(a[0] as u32, a[1]),
        IO_DESTROY_SYSCALL_NUMBER => aio::sys_io_destroy(a[0]),
        IO_SUBMIT_SYSCALL_NUMBER => aio::sys_io_submit(a[0], a[1] as i64, a[2]),
        IO_CANCEL_SYSCALL_NUMBER => aio::sys_io_cancel(a[0], a[1]),
        IO_GETEVENTS_SYSCALL_NUMBER => aio::sys_io_getevents(a[0], a[1] as i64, a[2] as i64, a[3], a[4]),
        IO_PGETEVENTS_SYSCALL_NUMBER => {
            aio::sys_io_pgetevents(a[0], a[1] as i64, a[2] as i64, a[3], a[4], a[5])
        }
        STATX_SYSCALL_NUMBER => fs::sys_statx(a[0] as i32, a[1], a[2] as u32, a[3] as u32, a[4]),
        436 => close_range::sys_close_range(a[0] as u32, a[1] as u32, a[2] as u32),
        // The older faccessat numbers have no flags argument. Hosted libc's
        // faccessat uses this entry so AT_EACCESS reaches the credential check.
        439 => fs::sys_faccessat(a[0] as i32, a[1], a[2] as u32, a[3] as u32),
        451 => cachestat::sys_cachestat(a[0] as i32, a[1], a[2], a[3] as u32),
        // fchmodat2(2): fchmodat with a flags argument.
        452 => metadata::sys_fchmodat2(a[0] as i32, a[1], a[2] as u32, a[3] as u32),
        RENAMEAT2_SYSCALL_NUMBER => fs::sys_renameat2(a[0] as i32, a[1], a[2] as i32, a[3], a[4] as u32),
        FADVISE_SYSCALL_NUMBER => fs::sys_fadvise(a[0] as i32, a[1] as i64, a[2] as i64, a[3] as i32),
        FALLOCATE_SYSCALL_NUMBER => fs::sys_fallocate(a[0] as i32, a[1] as u32, a[2] as i64, a[3] as i64),
        SYNCFS_SYSCALL_NUMBER => fs::sys_syncfs(a[0] as i32),
        SENDFILE_SYSCALL_NUMBER => sendfile::sys_sendfile(a[0] as i32, a[1] as i32, a[2], a[3]),
        PREADV_SYSCALL_NUMBER => iovec::sys_preadv(a[0] as i32, a[1], a[2] as i32, a[3] as i64),
        PWRITEV_SYSCALL_NUMBER => iovec::sys_pwritev(a[0] as i32, a[1], a[2] as i32, a[3] as i64),
        PRCTL_SYSCALL_NUMBER => prctl::sys_prctl(a[0], a[1], a[2], a[3], a[4]),
        CAPGET_SYSCALL_NUMBER => capability::sys_capget(a[0], a[1]),
        CAPSET_SYSCALL_NUMBER => capability::sys_capset(a[0], a[1]),
        SECCOMP_SYSCALL_NUMBER => seccomp::sys_seccomp(a[0], a[1], a[2]),
        PTRACE_SYSCALL_NUMBER => ptrace::sys_ptrace(a[0], a[1], a[2], a[3]),
        PROCESS_VM_READV_SYSCALL_NUMBER | PROCESS_VM_WRITEV_SYSCALL_NUMBER => ptrace::sys_process_vm(
            ptrace::Transfer { pid: a[0], local: (a[1], a[2]), remote: (a[3], a[4]), flags: a[5] },
            number == PROCESS_VM_WRITEV_SYSCALL_NUMBER,
        ),
        PERSONALITY_SYSCALL_NUMBER => personality::sys_personality(a[0]),
        SCHED_SETATTR_SYSCALL_NUMBER => sched::sys_sched_setattr(a[0], a[1], a[2]),
        SCHED_GETATTR_SYSCALL_NUMBER => sched::sys_sched_getattr(a[0], a[1], a[2], a[3]),
        FLOCK_SYSCALL_NUMBER => crate::fs::flock::sys_flock(a[0] as i32, a[1] as i32),
        REBOOT_SYSCALL_NUMBER => reboot::sys_reboot(a[0], a[1], a[2]),
        PIDFD_SEND_SIGNAL_SYSCALL_NUMBER => {
            signal::sys_pidfd_send_signal(a[0] as i32, a[1] as i32, a[2], a[3] as u32)
        }
        PIDFD_OPEN_SYSCALL_NUMBER => pidfd::sys_pidfd_open(a[0], a[1]),
        EVENTFD2_SYSCALL_NUMBER => eventfd::sys_eventfd2(a[0] as u32, a[1] as u32),
        #[cfg(target_arch = "x86_64")]
        EVENTFD_SYSCALL_NUMBER => eventfd::sys_eventfd2(a[0] as u32, 0),
        TIMERFD_CREATE_SYSCALL_NUMBER => timerfd::sys_timerfd_create(a[0] as i32, a[1] as u32),
        TIMERFD_SETTIME_SYSCALL_NUMBER => timerfd::sys_timerfd_settime(a[0] as i32, a[1] as u32, a[2], a[3]),
        TIMERFD_GETTIME_SYSCALL_NUMBER => timerfd::sys_timerfd_gettime(a[0] as i32, a[1]),
        INOTIFY_INIT1_SYSCALL_NUMBER => inotify::sys_inotify_init1(a[0] as u32),
        #[cfg(target_arch = "x86_64")]
        INOTIFY_INIT_SYSCALL_NUMBER => inotify::sys_inotify_init1(0),
        INOTIFY_ADD_WATCH_SYSCALL_NUMBER => inotify::sys_inotify_add_watch(a[0] as i32, a[1], a[2] as u32),
        INOTIFY_RM_WATCH_SYSCALL_NUMBER => inotify::sys_inotify_rm_watch(a[0] as i32, a[1] as i32),
        SIGNALFD4_SYSCALL_NUMBER => signalfd::sys_signalfd4(a[0] as i32, a[1], a[2], a[3] as u32),
        #[cfg(target_arch = "x86_64")]
        SIGNALFD_SYSCALL_NUMBER => signalfd::sys_signalfd4(a[0] as i32, a[1], a[2], 0),
        MEMFD_CREATE_SYSCALL_NUMBER => memfd_create(a[0], a[1] as u32),
        GET_ROBUST_LIST_SYSCALL_NUMBER => thread_end::sys_get_robust_list(a[0] as i32, a[1], a[2]),
        MEMBARRIER_SYSCALL_NUMBER => membarrier(a[0] as i32, a[1] as u32),
        // rseq(2): a C library does without it when the kernel has none.
        RSEQ_SYSCALL_NUMBER => SyscallResult::Err(ErrorCode::NoSys as u64),
        SETNS_SYSCALL_NUMBER => namespace::sys_setns(a[0] as i32, a[1] as u32),
        UNSHARE_SYSCALL_NUMBER => namespace::sys_unshare(a[0]),
        PIVOT_ROOT_SYSCALL_NUMBER => namespace::sys_pivot_root(a[0], a[1]),
        mount_api::OPEN_TREE => mount_api::sys_open_tree(a[0] as i32, a[1], a[2] as u32),
        mount_api::MOVE_MOUNT => mount_api::sys_move_mount(a[0] as i32, a[1], a[2] as i32, a[3], a[4] as u32),
        mount_api::FSOPEN => mount_api::sys_fsopen(a[0], a[1] as u32),
        mount_api::FSCONFIG => mount_api::sys_fsconfig(a[0] as i32, a[1] as u32, a[2], a[3], a[4] as i32),
        mount_api::FSMOUNT => mount_api::sys_fsmount(a[0] as i32, a[1] as u32, a[2] as u32),
        mount_api::FSPICK => mount_api::sys_fspick(a[0] as i32, a[1], a[2] as u32),
        mount_api::MOUNT_SETATTR => mount_api::sys_mount_setattr(a[0] as i32, a[1], a[2] as u32, a[3], a[4]),
        ACCT_SYSCALL_NUMBER => crate::process::acct::sys_acct(a[0]),
        ADJTIMEX_SYSCALL_NUMBER => clocks::sys_adjtimex(a[0]),
        #[cfg(target_arch = "aarch64")]
        410..=412 => SyscallResult::Err(ErrorCode::NoSys as u64),
        MLOCK_SYSCALL_NUMBER => memory_advice::sys_mlock2(a[0], a[1], 0),
        MUNLOCK_SYSCALL_NUMBER => memory_advice::sys_munlock(a[0], a[1]),
        MLOCKALL_SYSCALL_NUMBER => memory_advice::sys_mlockall(a[0]),
        MUNLOCKALL_SYSCALL_NUMBER => memory_advice::sys_munlockall(),
        MINCORE_SYSCALL_NUMBER => memory_advice::sys_mincore(a[0], a[1], a[2]),
        TIMER_CREATE_SYSCALL_NUMBER => timers::sys_timer_create(a[0] as i32, a[1], a[2]),
        TIMER_SETTIME_SYSCALL_NUMBER => timers::sys_timer_settime(a[0] as i32, a[1], a[2], a[3]),
        TIMER_GETTIME_SYSCALL_NUMBER => timers::sys_timer_gettime(a[0] as i32, a[1]),
        TIMER_GETOVERRUN_SYSCALL_NUMBER => timers::sys_timer_getoverrun(a[0] as i32),
        TIMER_DELETE_SYSCALL_NUMBER => timers::sys_timer_delete(a[0] as i32),
        SCHED_SETAFFINITY_SYSCALL_NUMBER => affinity::sys_sched_setaffinity(a[0] as i32 as i64, a[1], a[2]),
        SCHED_GETAFFINITY_SYSCALL_NUMBER => affinity::sys_sched_getaffinity(a[0] as i32 as i64, a[1], a[2]),
        GETCPU_SYSCALL_NUMBER => affinity::sys_getcpu(a[0], a[1], a[2]),
        SCHED_SETPARAM_SYSCALL_NUMBER => sched::sys_sched_setparam(a[0], a[1]),
        SCHED_GETPARAM_SYSCALL_NUMBER => sched::sys_sched_getparam(a[0], a[1]),
        SCHED_SETSCHEDULER_SYSCALL_NUMBER => sched::sys_sched_setscheduler(a[0], a[1], a[2]),
        SCHED_GETSCHEDULER_SYSCALL_NUMBER => sched::sys_sched_getscheduler(a[0]),
        SCHED_GET_PRIORITY_MAX_SYSCALL_NUMBER => sched::sys_sched_get_priority_max(a[0]),
        SCHED_GET_PRIORITY_MIN_SYSCALL_NUMBER => sched::sys_sched_get_priority_min(a[0]),
        SCHED_RR_GET_INTERVAL_SYSCALL_NUMBER => sched::sys_sched_rr_get_interval(a[0], a[1]),
        BREENIX_PRIO_CEILING_SYSCALL_NUMBER => sched::sys_breenix_prio_ceiling(a[0], a[1]),
        SENDMSG_SYSCALL_NUMBER => socket::sys_sendmsg(a[0], a[1], a[2]),
        RECVMSG_SYSCALL_NUMBER => socket::sys_recvmsg(a[0], a[1], a[2]),
        SENDMMSG_SYSCALL_NUMBER => socket::sys_sendmmsg(a[0], a[1], a[2], a[3]),
        RECVMMSG_SYSCALL_NUMBER => socket::sys_recvmmsg(a[0], a[1], a[2], a[3], a[4]),
        ACCEPT4_SYSCALL_NUMBER => socket::sys_accept4(a[0], a[1], a[2], a[3]),
        CHROOT_SYSCALL_NUMBER => chroot::sys_chroot(a[0]),
        SETHOSTNAME_SYSCALL_NUMBER => sysinfo::sys_sethostname(a[0], a[1]),
        SETDOMAINNAME_SYSCALL_NUMBER => sysinfo::sys_setdomainname(a[0], a[1]),
        SYSLOG_SYSCALL_NUMBER => crate::log_buffer::sys_syslog(a[0], a[1], a[2]),
        SWAPON_SYSCALL_NUMBER => swap::sys_swapon(a[0], a[1] as u32),
        SWAPOFF_SYSCALL_NUMBER => swap::sys_swapoff(a[0]),
        xattr_nr::SETXATTR..=xattr_nr::FREMOVEXATTR => xattr::dispatch(number, a),
        IOPRIO_SET_SYSCALL_NUMBER => ioprio::sys_ioprio_set(a[0], a[1], a[2]),
        IOPRIO_GET_SYSCALL_NUMBER => ioprio::sys_ioprio_get(a[0], a[1]),
        SYSINFO_SYSCALL_NUMBER => sysinfo::sys_sysinfo(a[0]),
        SETRESUID_SYSCALL_NUMBER => handlers::sys_setresuid(a[0] as u32, a[1] as u32, a[2] as u32),
        SETFSUID_SYSCALL_NUMBER => handlers::sys_setfsid(a[0] as u32, false),
        SETFSGID_SYSCALL_NUMBER => handlers::sys_setfsid(a[0] as u32, true),
        GETRESUID_SYSCALL_NUMBER => handlers::sys_getresuid(a[0], a[1], a[2]),
        SETRESGID_SYSCALL_NUMBER => handlers::sys_setresgid(a[0] as u32, a[1] as u32, a[2] as u32),
        GETRESGID_SYSCALL_NUMBER => handlers::sys_getresgid(a[0], a[1], a[2]),
        VHANGUP_SYSCALL_NUMBER => session::sys_vhangup(),
        breengel_abi::SYS_WINDOW => window::sys_window(a[0], a[1], a[2]),
        gpu_abi::SYS_TEST_CONTROL => crate::test_control::sys_test_control(a[0], a[1], a[2]),
        gpu_abi::SYS_GPU => {
            #[cfg(target_arch = "x86_64")]
            let _masked = crate::tracing::providers::gpu::X86SyscallMask::enter();
            crate::gpu::sys_gpu(a[0], a[1], a[2])
        },
        _ => return None,
    })
}

pub mod ipc;
pub mod mqueue;
pub mod sysv;

// Socket calls the SyscallNumber tables do not name (Linux numbers).
#[cfg(target_arch = "x86_64")]
pub const SENDMSG_SYSCALL_NUMBER: u64 = 46;
#[cfg(target_arch = "aarch64")]
pub const SENDMSG_SYSCALL_NUMBER: u64 = 211;
#[cfg(target_arch = "x86_64")]
pub const RECVMSG_SYSCALL_NUMBER: u64 = 47;
#[cfg(target_arch = "aarch64")]
pub const RECVMSG_SYSCALL_NUMBER: u64 = 212;
#[cfg(target_arch = "x86_64")]
pub const SENDMMSG_SYSCALL_NUMBER: u64 = 307;
#[cfg(target_arch = "aarch64")]
pub const SENDMMSG_SYSCALL_NUMBER: u64 = 269;
#[cfg(target_arch = "x86_64")]
pub const RECVMMSG_SYSCALL_NUMBER: u64 = 299;
#[cfg(target_arch = "aarch64")]
pub const RECVMMSG_SYSCALL_NUMBER: u64 = 243;
#[cfg(target_arch = "x86_64")]
pub const ACCEPT4_SYSCALL_NUMBER: u64 = 288;
#[cfg(target_arch = "aarch64")]
pub const ACCEPT4_SYSCALL_NUMBER: u64 = 242;

// Linux IPC number constants.
#[cfg(target_arch = "x86_64")]
pub const MQ_OPEN_SYSCALL_NUMBER: u64 = 240;
#[cfg(target_arch = "aarch64")]
pub const MQ_OPEN_SYSCALL_NUMBER: u64 = 180;
#[cfg(target_arch = "x86_64")]
pub const MQ_UNLINK_SYSCALL_NUMBER: u64 = 241;
#[cfg(target_arch = "aarch64")]
pub const MQ_UNLINK_SYSCALL_NUMBER: u64 = 181;
#[cfg(target_arch = "x86_64")]
pub const MQ_TIMEDSEND_SYSCALL_NUMBER: u64 = 242;
#[cfg(target_arch = "aarch64")]
pub const MQ_TIMEDSEND_SYSCALL_NUMBER: u64 = 182;
#[cfg(target_arch = "x86_64")]
pub const MQ_TIMEDRECEIVE_SYSCALL_NUMBER: u64 = 243;
#[cfg(target_arch = "aarch64")]
pub const MQ_TIMEDRECEIVE_SYSCALL_NUMBER: u64 = 183;
#[cfg(target_arch = "x86_64")]
pub const MQ_NOTIFY_SYSCALL_NUMBER: u64 = 244;
#[cfg(target_arch = "aarch64")]
pub const MQ_NOTIFY_SYSCALL_NUMBER: u64 = 184;
#[cfg(target_arch = "x86_64")]
pub const MQ_GETSETATTR_SYSCALL_NUMBER: u64 = 245;
#[cfg(target_arch = "aarch64")]
pub const MQ_GETSETATTR_SYSCALL_NUMBER: u64 = 185;
#[cfg(target_arch = "x86_64")]
pub const MSGGET_SYSCALL_NUMBER: u64 = 68;
#[cfg(target_arch = "aarch64")]
pub const MSGGET_SYSCALL_NUMBER: u64 = 186;
#[cfg(target_arch = "x86_64")]
pub const MSGSND_SYSCALL_NUMBER: u64 = 69;
#[cfg(target_arch = "aarch64")]
pub const MSGSND_SYSCALL_NUMBER: u64 = 189;
#[cfg(target_arch = "x86_64")]
pub const MSGRCV_SYSCALL_NUMBER: u64 = 70;
#[cfg(target_arch = "aarch64")]
pub const MSGRCV_SYSCALL_NUMBER: u64 = 188;
#[cfg(target_arch = "x86_64")]
pub const MSGCTL_SYSCALL_NUMBER: u64 = 71;
#[cfg(target_arch = "aarch64")]
pub const MSGCTL_SYSCALL_NUMBER: u64 = 187;
#[cfg(target_arch = "x86_64")]
pub const SEMGET_SYSCALL_NUMBER: u64 = 64;
#[cfg(target_arch = "aarch64")]
pub const SEMGET_SYSCALL_NUMBER: u64 = 190;
#[cfg(target_arch = "x86_64")]
pub const SEMOP_SYSCALL_NUMBER: u64 = 65;
#[cfg(target_arch = "aarch64")]
pub const SEMOP_SYSCALL_NUMBER: u64 = 193;
#[cfg(target_arch = "x86_64")]
pub const SEMCTL_SYSCALL_NUMBER: u64 = 66;
#[cfg(target_arch = "aarch64")]
pub const SEMCTL_SYSCALL_NUMBER: u64 = 191;
#[cfg(target_arch = "x86_64")]
pub const SEMTIMEDOP_SYSCALL_NUMBER: u64 = 220;
#[cfg(target_arch = "aarch64")]
pub const SEMTIMEDOP_SYSCALL_NUMBER: u64 = 192;
#[cfg(target_arch = "x86_64")]
pub const SHMGET_SYSCALL_NUMBER: u64 = 29;
#[cfg(target_arch = "aarch64")]
pub const SHMGET_SYSCALL_NUMBER: u64 = 194;
#[cfg(target_arch = "x86_64")]
pub const SHMAT_SYSCALL_NUMBER: u64 = 30;
#[cfg(target_arch = "aarch64")]
pub const SHMAT_SYSCALL_NUMBER: u64 = 196;
#[cfg(target_arch = "x86_64")]
pub const SHMDT_SYSCALL_NUMBER: u64 = 67;
#[cfg(target_arch = "aarch64")]
pub const SHMDT_SYSCALL_NUMBER: u64 = 197;
#[cfg(target_arch = "x86_64")]
pub const SHMCTL_SYSCALL_NUMBER: u64 = 31;
#[cfg(target_arch = "aarch64")]
pub const SHMCTL_SYSCALL_NUMBER: u64 = 195;
// End Linux IPC number constants.
