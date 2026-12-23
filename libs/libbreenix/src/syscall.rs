//! Raw syscall primitives for Breenix
//!
//! This module provides the low-level syscall interface.
//!
//! x86_64: Uses SYSCALL with Linux AMD64 calling convention:
//! - Syscall number in RAX
//! - Arguments in RDI, RSI, RDX, R10, R8, R9
//! - Return value in RAX; RCX and R11 are clobbered
//!
//! ARM64: Uses SVC #0 with Linux ARM64 calling convention:
//! - Syscall number in X8
//! - Arguments in X0-X5
//! - Return value in X0

use core::arch::asm;

/// Read pool output without waiting for credited entropy, for non-secret callers.
pub const GRND_INSECURE: u32 = 0x0004;

/// Syscall numbers matching kernel/src/syscall/mod.rs
///
/// x86_64: Uses the Linux x86_64 ABI's system call numbers.
/// ARM64: Uses the Linux ARM64 (asm-generic/unistd.h) system call numbers.
#[cfg(target_arch = "x86_64")]
pub mod nr {
    pub const CLOSE_RANGE: u64 = 436;
    // Process interfaces (rust-lang libc crate numbers).
    pub const ACCT: u64 = 163;
    pub const REBOOT: u64 = 169;
    pub const WAITID: u64 = 247;
    pub const PIDFD_SEND_SIGNAL: u64 = 424;
    pub const PIDFD_OPEN: u64 = 434;
    pub const SETNS: u64 = 308;
    pub const PRCTL: u64 = 157;
    pub const MQ_OPEN: u64 = 240;
    pub const MQ_UNLINK: u64 = 241;
    pub const MQ_TIMEDSEND: u64 = 242;
    pub const MQ_TIMEDRECEIVE: u64 = 243;
    pub const MQ_NOTIFY: u64 = 244;
    pub const MQ_GETSETATTR: u64 = 245;
    pub const MSGGET: u64 = 68;
    pub const MSGSND: u64 = 69;
    pub const MSGRCV: u64 = 70;
    pub const MSGCTL: u64 = 71;
    pub const SEMGET: u64 = 64;
    pub const SEMOP: u64 = 65;
    pub const SEMCTL: u64 = 66;
    pub const SEMTIMEDOP: u64 = 220;
    pub const SHMGET: u64 = 29;
    pub const SHMAT: u64 = 30;
    pub const SHMDT: u64 = 67;
    pub const SHMCTL: u64 = 31;

    // Linux x86_64 ABI numbers
    pub const READ: u64 = 0;
    pub const WRITE: u64 = 1;
    pub const CLOSE: u64 = 3;
    pub const FSTAT: u64 = 5;
    pub const FSTATFS: u64 = 138;
    pub const MOUNT: u64 = 165;
    pub const UMOUNT2: u64 = 166;
    pub const POLL: u64 = 7;
    pub const LSEEK: u64 = 8;
    // Rust libc 0.2.191 Linux SYS_*xattr constants.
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
    pub const MMAP: u64 = 9;
    pub const MPROTECT: u64 = 10;
    pub const MUNMAP: u64 = 11;
    pub const BRK: u64 = 12;
    pub const SIGACTION: u64 = 13;
    pub const SIGPROCMASK: u64 = 14;
    pub const SIGRETURN: u64 = 15;
    pub const IOCTL: u64 = 16;
    pub const PREAD64: u64 = 17;
    pub const PWRITE64: u64 = 18;
    pub const READV: u64 = 19;
    pub const WRITEV: u64 = 20;
    pub const ACCESS: u64 = 21;
    pub const PIPE: u64 = 22;
    pub const SELECT: u64 = 23;
    pub const YIELD: u64 = 24;
    pub const MREMAP: u64 = 25;
    pub const MADVISE: u64 = 28;
    pub const DUP: u64 = 32;
    pub const DUP2: u64 = 33;
    pub const PAUSE: u64 = 34;
    pub const NANOSLEEP: u64 = 35;
    pub const GETITIMER: u64 = 36;
    pub const ALARM: u64 = 37;
    pub const SETITIMER: u64 = 38;
    pub const GETPID: u64 = 39;
    pub const SOCKET: u64 = 41;
    pub const CONNECT: u64 = 42;
    pub const ACCEPT: u64 = 43;
    pub const SENDTO: u64 = 44;
    pub const RECVFROM: u64 = 45;
    pub const SENDMSG: u64 = 46;
    pub const RECVMSG: u64 = 47;
    pub const SHUTDOWN: u64 = 48;
    pub const BIND: u64 = 49;
    pub const LISTEN: u64 = 50;
    pub const GETSOCKNAME: u64 = 51;
    pub const GETPEERNAME: u64 = 52;
    pub const SOCKETPAIR: u64 = 53;
    pub const SETSOCKOPT: u64 = 54;
    pub const GETSOCKOPT: u64 = 55;
    pub const CLONE: u64 = 56;
    pub const FORK: u64 = 57;
    pub const EXEC: u64 = 59;
    pub const EXIT: u64 = 60;
    pub const WAIT4: u64 = 61;
    pub const KILL: u64 = 62;
    pub const FCNTL: u64 = 72;
    pub const FLOCK: u64 = 73;
    pub const FSYNC: u64 = 74;
    pub const SYNC: u64 = 162;
    pub const FDATASYNC: u64 = 75;
    pub const TRUNCATE: u64 = 76;
    pub const FTRUNCATE: u64 = 77;
    pub const FALLOCATE: u64 = 285; // fallocate(2), Breenix x86-64 syscall table
    pub const GETCWD: u64 = 79;
    pub const CHDIR: u64 = 80;
    pub const FCHDIR: u64 = 81;
    pub const RENAME: u64 = 82;
    pub const MKDIR: u64 = 83;
    pub const RMDIR: u64 = 84;
    pub const LINK: u64 = 86;
    pub const UNLINK: u64 = 87;
    pub const SYMLINK: u64 = 88;
    pub const READLINK: u64 = 89;
    pub const FCHMOD: u64 = 91;
    pub const FCHMODAT: u64 = 268;
    pub const FCHOWN: u64 = 93;
    pub const FCHOWNAT: u64 = 260;
    pub const UMASK: u64 = 95;
    pub const GETGROUPS: u64 = 115;
    pub const SETGROUPS: u64 = 116;
    pub const SETUID: u64 = 105;
    pub const SETREUID: u64 = 113;
    pub const SETREGID: u64 = 114;
    pub const SETRESUID: u64 = 117;
    pub const GETRESUID: u64 = 118;
    pub const SETRESGID: u64 = 119;
    pub const GETRESGID: u64 = 120;
    pub const VHANGUP: u64 = 153;
    pub const SETPGID: u64 = 109;
    pub const GETPPID: u64 = 110;
    pub const SETSID: u64 = 112;
    pub const GETPGID: u64 = 121;
    pub const GETSID: u64 = 124;
    pub const SIGPENDING: u64 = 127;
    pub const SIGTIMEDWAIT: u64 = 128;
    pub const SIGSUSPEND: u64 = 130;
    pub const SIGALTSTACK: u64 = 131;
    pub const MKNOD: u64 = 133;
    pub const SCHED_SETPARAM: u64 = 142;
    pub const SCHED_GETPARAM: u64 = 143;
    pub const SCHED_SETSCHEDULER: u64 = 144;
    pub const SCHED_GETSCHEDULER: u64 = 145;
    // capget(2) and capset(2) (rust-lang libc crate numbers).
    pub const CAPGET: u64 = 125;
    pub const CAPSET: u64 = 126;
    // seccomp(2) (rust-lang libc crate number).
    pub const SECCOMP: u64 = 317;
    // personality(2), sched_setattr(2), and sched_getattr(2) (rust-lang libc crate numbers).
    pub const PERSONALITY: u64 = 135;
    pub const SCHED_SETATTR: u64 = 314;
    pub const SCHED_GETATTR: u64 = 315;
    pub const SCHED_GET_PRIORITY_MAX: u64 = 146;
    pub const SCHED_GET_PRIORITY_MIN: u64 = 147;
    pub const SCHED_RR_GET_INTERVAL: u64 = 148;
    pub const ARCH_PRCTL: u64 = 158;
    pub const GETTID: u64 = 186;
    pub const FUTEX: u64 = 202;
    pub const GETDENTS64: u64 = 217;
    pub const SET_TID_ADDRESS: u64 = 218;
    pub const CLOCK_SETTIME: u64 = 227;
    pub const CLOCK_GETTIME: u64 = 228;
    pub const EXIT_GROUP: u64 = 231;
    pub const TGKILL: u64 = 234;
    pub const OPEN: u64 = 2;           // Linux x86_64 open
    pub const NEWFSTATAT: u64 = 262;
    pub const OPENAT: u64 = 257;
    pub const MKDIRAT: u64 = 258;
    pub const MKNODAT: u64 = 259;
    pub const UNLINKAT: u64 = 263;
    pub const RENAMEAT: u64 = 264;
    pub const RENAMEAT2: u64 = 316;
    pub const LINKAT: u64 = 265;
    pub const SYMLINKAT: u64 = 266;
    pub const READLINKAT: u64 = 267;
    pub const FACCESSAT: u64 = 269;
    pub const PSELECT6: u64 = 270;
    pub const PPOLL: u64 = 271;
    pub const SET_ROBUST_LIST: u64 = 273;
    pub const DUP3: u64 = 292;
    pub const PIPE2: u64 = 293;
    pub const GETRANDOM: u64 = 318;
    // PTY syscalls (Breenix-specific, same on both architectures)
    pub const POSIX_OPENPT: u64 = 400;
    pub const GRANTPT: u64 = 401;
    pub const UNLOCKPT: u64 = 402;
    pub const PTSNAME: u64 = 403;
    // Graphics syscalls (Breenix-specific)
    pub const FBINFO: u64 = 410;
    pub const FBDRAW: u64 = 411;
    pub const FBMMAP: u64 = 412;
    pub const GET_MOUSE_POS: u64 = 413;
    // Audio syscalls (Breenix-specific)
    pub const AUDIO_INIT: u64 = 420;
    pub const AUDIO_WRITE: u64 = 421;
    // Display takeover (Breenix-specific)
    pub const TAKE_OVER_DISPLAY: u64 = 431;
    pub const GIVE_BACK_DISPLAY: u64 = 432;
    // Resource limits and system info
    pub const GETRLIMIT: u64 = 97;
    pub const GETRUSAGE: u64 = 98;
    pub const PRLIMIT64: u64 = 302;
    pub const UNAME: u64 = 63;
    // Rust libc 0.2.191, Linux x86_64 SYS_*.
    pub const SETHOSTNAME: u64 = 170;
    pub const SETDOMAINNAME: u64 = 171;
    pub const SYSLOG: u64 = 103;
    pub const SWAPON: u64 = 167;
    pub const SWAPOFF: u64 = 168;
    pub const IOPRIO_SET: u64 = 251;
    pub const IOPRIO_GET: u64 = 252;
    // epoll
    pub const EPOLL_WAIT: u64 = 232;
    pub const EPOLL_CTL: u64 = 233;
    pub const EPOLL_PWAIT: u64 = 281;
    pub const ACCEPT4: u64 = 288;
    pub const EPOLL_CREATE1: u64 = 291;
    // Process spawning (Breenix-specific)
    pub const SPAWN: u64 = 440;
    // Priority-protect mutex ceilings (Breenix-specific)
    pub const PRIO_CEILING: u64 = 510;
    // Testing syscalls (Breenix-specific)
    pub const COW_STATS: u64 = 500;
    pub const SIMULATE_OOM: u64 = 501;
}

#[cfg(target_arch = "aarch64")]
pub mod nr {
    pub const CLOSE_RANGE: u64 = 436;
    // Process interfaces (rust-lang libc crate numbers).
    pub const ACCT: u64 = 89;
    pub const REBOOT: u64 = 142;
    pub const WAITID: u64 = 95;
    pub const PIDFD_SEND_SIGNAL: u64 = 424;
    pub const PIDFD_OPEN: u64 = 434;
    pub const SETNS: u64 = 268;
    pub const PRCTL: u64 = 167;
    pub const MQ_OPEN: u64 = 180;
    pub const MQ_UNLINK: u64 = 181;
    pub const MQ_TIMEDSEND: u64 = 182;
    pub const MQ_TIMEDRECEIVE: u64 = 183;
    pub const MQ_NOTIFY: u64 = 184;
    pub const MQ_GETSETATTR: u64 = 185;
    pub const MSGGET: u64 = 186;
    pub const MSGSND: u64 = 189;
    pub const MSGRCV: u64 = 188;
    pub const MSGCTL: u64 = 187;
    pub const SEMGET: u64 = 190;
    pub const SEMOP: u64 = 193;
    pub const SEMCTL: u64 = 191;
    pub const SEMTIMEDOP: u64 = 192;
    pub const SHMGET: u64 = 194;
    pub const SHMAT: u64 = 196;
    pub const SHMDT: u64 = 197;
    pub const SHMCTL: u64 = 195;

    // Linux ARM64 ABI numbers (asm-generic/unistd.h)
    // ARM64 Linux has NO legacy syscalls: use *at variants instead of
    // open/mkdir/rmdir/link/unlink/symlink/readlink/mknod/rename/access.
    // Use dup3 instead of dup2, pipe2 instead of pipe, clone instead of fork.

    // I/O
    pub const GETCWD: u64 = 17;
    pub const DUP: u64 = 23;
    pub const DUP3: u64 = 24;
    pub const FCNTL: u64 = 25;
    pub const FLOCK: u64 = 32;
    pub const IOCTL: u64 = 29;

    // Filesystem *at variants
    pub const MKNODAT: u64 = 33;
    pub const MKDIRAT: u64 = 34;
    pub const UNLINKAT: u64 = 35;
    pub const SYMLINKAT: u64 = 36;
    pub const LINKAT: u64 = 37;
    pub const RENAMEAT: u64 = 38;
    pub const RENAMEAT2: u64 = 276;
    pub const TRUNCATE: u64 = 45;
    pub const FTRUNCATE: u64 = 46;
    pub const FALLOCATE: u64 = 47; // fallocate(2), Breenix ARM64 syscall table
    pub const FACCESSAT: u64 = 48;
    pub const FCHMOD: u64 = 52;
    pub const FCHMODAT: u64 = 53;
    pub const FCHOWN: u64 = 55;
    pub const FCHOWNAT: u64 = 54;
    pub const GETRUSAGE: u64 = 165;
    pub const UMASK: u64 = 166;
    pub const GETGROUPS: u64 = 158;
    pub const SETGROUPS: u64 = 159;
    pub const SETREGID: u64 = 143;
    pub const SETUID: u64 = 146;
    pub const SETREUID: u64 = 145;
    pub const SETRESUID: u64 = 147;
    pub const GETRESUID: u64 = 148;
    pub const SETRESGID: u64 = 149;
    pub const GETRESGID: u64 = 150;
    pub const VHANGUP: u64 = 58;
    pub const CHDIR: u64 = 49;
    pub const FCHDIR: u64 = 50;
    pub const OPENAT: u64 = 56;
    pub const CLOSE: u64 = 57;
    pub const PIPE2: u64 = 59;
    pub const GETDENTS64: u64 = 61;
    pub const LSEEK: u64 = 62;
    // Rust libc 0.2.191 Linux SYS_*xattr constants.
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
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const READV: u64 = 65;
    pub const WRITEV: u64 = 66;
    pub const PREAD64: u64 = 67;
    pub const PWRITE64: u64 = 68;

    // I/O multiplexing
    pub const PSELECT6: u64 = 72;
    pub const PPOLL: u64 = 73;
    pub const READLINKAT: u64 = 78;
    pub const NEWFSTATAT: u64 = 79;
    pub const FSTAT: u64 = 80;
    pub const FSTATFS: u64 = 44;
    pub const MOUNT: u64 = 40;
    pub const UMOUNT2: u64 = 39;
    pub const FSYNC: u64 = 82;
    pub const SYNC: u64 = 81;
    pub const FDATASYNC: u64 = 83;

    // Process management
    pub const EXIT: u64 = 93;
    pub const EXIT_GROUP: u64 = 94;
    pub const SET_TID_ADDRESS: u64 = 96;
    pub const FUTEX: u64 = 98;
    pub const SET_ROBUST_LIST: u64 = 99;

    // Timers
    pub const NANOSLEEP: u64 = 101;
    pub const GETITIMER: u64 = 102;
    pub const SETITIMER: u64 = 103;
    pub const CLOCK_SETTIME: u64 = 112;
    pub const CLOCK_GETTIME: u64 = 113;

    // Scheduling
    pub const SCHED_SETPARAM: u64 = 118;
    pub const SCHED_GETPARAM: u64 = 121;
    pub const SCHED_SETSCHEDULER: u64 = 119;
    pub const SCHED_GETSCHEDULER: u64 = 120;
    // capget(2) and capset(2) (rust-lang libc crate numbers).
    pub const CAPGET: u64 = 90;
    pub const CAPSET: u64 = 91;
    // seccomp(2) (rust-lang libc crate number).
    pub const SECCOMP: u64 = 277;
    // personality(2), sched_setattr(2), and sched_getattr(2) (rust-lang libc crate numbers).
    pub const PERSONALITY: u64 = 92;
    pub const SCHED_SETATTR: u64 = 274;
    pub const SCHED_GETATTR: u64 = 275;
    pub const YIELD: u64 = 124;
    pub const SCHED_GET_PRIORITY_MAX: u64 = 125;
    pub const SCHED_GET_PRIORITY_MIN: u64 = 126;
    pub const SCHED_RR_GET_INTERVAL: u64 = 127;

    // Signals
    pub const KILL: u64 = 129;
    pub const TGKILL: u64 = 131;
    pub const SIGALTSTACK: u64 = 132;
    pub const SIGSUSPEND: u64 = 133;
    pub const SIGACTION: u64 = 134;
    pub const SIGPROCMASK: u64 = 135;
    pub const SIGPENDING: u64 = 136;
    pub const SIGTIMEDWAIT: u64 = 137;
    pub const SIGRETURN: u64 = 139;

    // Session/process group
    pub const SETPGID: u64 = 154;
    pub const GETPGID: u64 = 155;
    pub const GETSID: u64 = 156;
    pub const SETSID: u64 = 157;

    // Process info
    pub const GETPID: u64 = 172;
    pub const GETPPID: u64 = 173;
    pub const GETTID: u64 = 178;

    // Socket
    pub const SOCKET: u64 = 198;
    pub const SOCKETPAIR: u64 = 199;
    pub const BIND: u64 = 200;
    pub const LISTEN: u64 = 201;
    pub const ACCEPT: u64 = 202;
    pub const CONNECT: u64 = 203;
    pub const GETSOCKNAME: u64 = 204;
    pub const GETPEERNAME: u64 = 205;
    pub const SENDTO: u64 = 206;
    pub const RECVFROM: u64 = 207;
    pub const SETSOCKOPT: u64 = 208;
    pub const GETSOCKOPT: u64 = 209;
    pub const SHUTDOWN: u64 = 210;
    pub const SENDMSG: u64 = 211;
    pub const RECVMSG: u64 = 212;
    pub const ACCEPT4: u64 = 242;

    // Memory
    pub const BRK: u64 = 214;
    pub const MUNMAP: u64 = 215;
    pub const MREMAP: u64 = 216;
    pub const CLONE: u64 = 220;
    pub const EXEC: u64 = 221;
    pub const MMAP: u64 = 222;
    pub const MPROTECT: u64 = 226;
    pub const MADVISE: u64 = 233;

    // Wait
    pub const WAIT4: u64 = 260;

    // Random
    pub const GETRANDOM: u64 = 278;

    // NOTE: ARM64 Linux has NO legacy syscalls: open, dup2, pipe, fork,
    // access, rename, mkdir, rmdir, link, unlink, symlink, readlink,
    // mknod, select, poll, alarm, pause. Callers must use the *at variants
    // (openat, mkdirat, etc.) or modern replacements (dup3, pipe2, clone)
    // with the correct argument counts. See libbreenix/src/fs.rs for examples.

    // PTY syscalls (Breenix-specific, same on both architectures)
    pub const POSIX_OPENPT: u64 = 400;
    pub const GRANTPT: u64 = 401;
    pub const UNLOCKPT: u64 = 402;
    pub const PTSNAME: u64 = 403;
    // Graphics syscalls (Breenix-specific)
    // 410–412 are retired on ARM64 under B42.
    pub const GET_MOUSE_POS: u64 = 413;
    // Audio syscalls (Breenix-specific)
    pub const AUDIO_INIT: u64 = 420;
    pub const AUDIO_WRITE: u64 = 421;
    // Display takeover (Breenix-specific)
    pub const TAKE_OVER_DISPLAY: u64 = 431;
    pub const GIVE_BACK_DISPLAY: u64 = 432;
    // Resource limits and system info (ARM64 has no getrlimit; use prlimit64)
    pub const PRLIMIT64: u64 = 261;
    pub const UNAME: u64 = 160;
    // Rust libc 0.2.191, Linux aarch64 SYS_*.
    pub const SETHOSTNAME: u64 = 161;
    pub const SETDOMAINNAME: u64 = 162;
    pub const SYSLOG: u64 = 116;
    pub const SWAPON: u64 = 224;
    pub const SWAPOFF: u64 = 225;
    pub const IOPRIO_SET: u64 = 30;
    pub const IOPRIO_GET: u64 = 31;
    // epoll
    pub const EPOLL_CREATE1: u64 = 20;
    pub const EPOLL_CTL: u64 = 21;
    pub const EPOLL_PWAIT: u64 = 22;
    // Process spawning (Breenix-specific)
    pub const SPAWN: u64 = 440;
    // Priority-protect mutex ceilings (Breenix-specific)
    pub const PRIO_CEILING: u64 = 510;
    // Testing syscalls (Breenix-specific)
    pub const COW_STATS: u64 = 500;
    pub const SIMULATE_OOM: u64 = 501;
}

/// Raw syscall functions - use higher-level wrappers when possible
#[cfg(target_arch = "x86_64")]
pub mod raw {
    use super::*;

    #[inline(always)]
    pub unsafe fn syscall0(num: u64) -> u64 {
        let ret: u64;
        asm!(
            "syscall",
            in("rax") num,
            lateout("rax") ret,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall1(num: u64, arg1: u64) -> u64 {
        let ret: u64;
        asm!(
            "syscall",
            in("rax") num,
            in("rdi") arg1,
            lateout("rax") ret,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall2(num: u64, arg1: u64, arg2: u64) -> u64 {
        let ret: u64;
        asm!(
            "syscall",
            in("rax") num,
            in("rdi") arg1,
            in("rsi") arg2,
            lateout("rax") ret,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall3(num: u64, arg1: u64, arg2: u64, arg3: u64) -> u64 {
        let ret: u64;
        asm!(
            "syscall",
            in("rax") num,
            in("rdi") arg1,
            in("rsi") arg2,
            in("rdx") arg3,
            lateout("rax") ret,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall4(num: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64) -> u64 {
        let ret: u64;
        asm!(
            "syscall",
            in("rax") num,
            in("rdi") arg1,
            in("rsi") arg2,
            in("rdx") arg3,
            in("r10") arg4,
            lateout("rax") ret,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall5(num: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64) -> u64 {
        let ret: u64;
        asm!(
            "syscall",
            in("rax") num,
            in("rdi") arg1,
            in("rsi") arg2,
            in("rdx") arg3,
            in("r10") arg4,
            in("r8") arg5,
            lateout("rax") ret,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall6(
        num: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
    ) -> u64 {
        let ret: u64;
        asm!(
            "syscall",
            in("rax") num,
            in("rdi") arg1,
            in("rsi") arg2,
            in("rdx") arg3,
            in("r10") arg4,
            in("r8") arg5,
            in("r9") arg6,
            lateout("rax") ret,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
        ret
    }
}

/// ARM64 raw syscall functions
/// Uses SVC #0 with syscall number in X8, args in X0-X5, return in X0
#[cfg(target_arch = "aarch64")]
pub mod raw {
    use super::*;

    #[inline(always)]
    pub unsafe fn syscall0(num: u64) -> u64 {
        let ret: u64;
        asm!(
            "svc #0",
            in("x8") num,
            lateout("x0") ret,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall1(num: u64, arg1: u64) -> u64 {
        let ret: u64;
        asm!(
            "svc #0",
            in("x8") num,
            inlateout("x0") arg1 => ret,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall2(num: u64, arg1: u64, arg2: u64) -> u64 {
        let ret: u64;
        asm!(
            "svc #0",
            in("x8") num,
            inlateout("x0") arg1 => ret,
            in("x1") arg2,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall3(num: u64, arg1: u64, arg2: u64, arg3: u64) -> u64 {
        let ret: u64;
        asm!(
            "svc #0",
            in("x8") num,
            inlateout("x0") arg1 => ret,
            in("x1") arg2,
            in("x2") arg3,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall4(num: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64) -> u64 {
        let ret: u64;
        asm!(
            "svc #0",
            in("x8") num,
            inlateout("x0") arg1 => ret,
            in("x1") arg2,
            in("x2") arg3,
            in("x3") arg4,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall5(num: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64) -> u64 {
        let ret: u64;
        asm!(
            "svc #0",
            in("x8") num,
            inlateout("x0") arg1 => ret,
            in("x1") arg2,
            in("x2") arg3,
            in("x3") arg4,
            in("x4") arg5,
            options(nostack),
        );
        ret
    }

    #[inline(always)]
    pub unsafe fn syscall6(
        num: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
    ) -> u64 {
        let ret: u64;
        asm!(
            "svc #0",
            in("x8") num,
            inlateout("x0") arg1 => ret,
            in("x1") arg2,
            in("x2") arg3,
            in("x3") arg4,
            in("x4") arg5,
            in("x5") arg6,
            options(nostack),
        );
        ret
    }
}
