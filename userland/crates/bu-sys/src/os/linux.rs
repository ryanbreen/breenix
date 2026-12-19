//! Linux LP64. Black-box observations on ARM64 Linux 7.0.14 in the pinned
//! bcapture image. The probes record inputs and expected results. The x86-64
//! open flags have a separate ABI and require a native run at release.
use super::posix::checked;
use std::{io, os::unix::process::CommandExt, process::Command};

#[path = "linux/tty.rs"]
pub(crate) mod tty;
pub use tty::{set_terminal_attributes, terminal_attributes};
#[path = "signals.rs"]
pub(crate) mod signals;

// gettimeofday(2), setitimer(2), and getrusage(2). lock_timer and
// child_usage check timeval stride, fractional seconds, and following fields.
pub(crate) type Microseconds = i64;

// POSIX timespec, LP64 time_t and long. utimensat(2), tested by timestamps.
#[repr(C)]
pub(crate) struct Time {
    pub sec: i64,
    pub nsec: i64,
}

// stat(2), stat(3type), and LSB AMD64 data definitions. status_fields
// checks the consumed fields. On ARM64 fstatat wrote 128 bytes for a
// seven-byte file, with mode at 16, size at 48, and times starting at 72.
#[repr(C)]
pub(crate) struct Stat {
    pub dev: u64,
    pub ino: u64,
    #[cfg(target_arch = "x86_64")]
    pub nlink: u64,
    pub mode: u32,
    #[cfg(target_arch = "aarch64")]
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    #[cfg(target_arch = "aarch64")]
    reserved: u64,
    pub size: i64,
    #[cfg(target_arch = "aarch64")]
    pub blksize: i32,
    #[cfg(target_arch = "x86_64")]
    pub blksize: i64,
    pub blocks: i64,
    pub accessed: Time,
    pub modified: Time,
    pub changed: Time,
    #[cfg(target_arch = "aarch64")]
    tail: u64,
    #[cfg(target_arch = "x86_64")]
    tail: [u64; 3],
}

// statvfs(3) and statfs(2), LP64. volume_fields compares path and fd.
// On /dev the two calls wrote 112 and 120 bytes into sentinel buffers.
// NAME_MAX was at 80 and 64, respectively. Only statfs returned both
// words of the filesystem ID. mounted_volumes checks the type on /proc.
#[repr(C)]
pub(crate) struct Vfs {
    pub bsize: u64,
    pub frsize: u64,
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    favail: u64,
    fsid: u64,
    pub flags: u64,
    pub namemax: u64,
    spare: [u64; 3],
}

#[repr(C)]
pub(crate) struct StatFs {
    pub kind: i64,
    sizes_and_counts: [u64; 6],
    pub fsid: [i32; 2],
    tail: [u64; 7],
}

// mknod(2) and umask(2), checked by node_mode.
pub(crate) type Mode = u32;
pub(crate) type Device = u64;

/// lseek(2) reports ENXIO when no more data follows the requested offset.
pub fn seek_extent(file: &std::fs::File, start: u64, hole: bool) -> io::Result<Option<u64>> {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn lseek(fd: i32, offset: i64, whence: i32) -> i64;
    }
    let offset = i64::try_from(start).map_err(|_| io::ErrorKind::InvalidInput)?;
    let whence = if hole { SEEK_HOLE } else { SEEK_DATA };
    // SAFETY: lseek(2) takes the number of a live descriptor and two
    // integers. Std cannot seek to data or a hole.
    let position = unsafe { lseek(file.as_raw_fd(), offset, whence) };
    if position >= 0 {
        return Ok(Some(position as u64));
    }
    let error = io::Error::last_os_error();
    if !hole && error.raw_os_error() == Some(ENXIO) {
        Ok(None)
    } else {
        Err(error)
    }
}

// uname(2), getpwuid(3), and getaddrinfo(3). ARM64 Linux 7.0.14.
// system_names found field starts 0, 65, 130, 195, 260, and 325.
// accounts found the home pointer at byte 32. resolver found the canonical
// name at byte 32 and the address at byte 24.
table! {
    "open(2)" => archive_output {
        O_WRONLY: u32 = 1;
        O_CREAT: u32 = 0x40;
        O_EXCL: u32 = 0x80;
    }
    "open(2)" => shell_opens {
        O_TRUNC: u32 = 0x200;
        O_APPEND: u32 = 0x400;
    }
    "stat(2)" => archive_output { S_IFSOCK: u32 = 0o140000; }
    "open(2)" => archive_reads { O_NOATIME: u32 = 0x40000; }
    "lseek(2)" => archive_reads {
        SEEK_DATA: i32 = 3;
        SEEK_HOLE: i32 = 4;
    }
    "statfs(2)" => mounted_volumes {
        PROC_MAGIC: i64 = 0x9fa0;
        TMPFS_MAGIC: i64 = 0x01021994;
        OVERLAY_MAGIC: i64 = 0x794c7630;
    }
    "clock_gettime(2), clock_settime(2)" => realtime_bounds { CLOCK_REALTIME: i32 = 0; }
    "open(2), unlinkat(2)" => pinned_entries {
        O_CLOEXEC: u32 = 0x80000;
        AT_REMOVEDIR: i32 = 0x200;
        O_PATH: u32 = 0x200000;
    }
    "readdir(3)" => remaining_names {
        NAME_OFFSET: usize = 19;
    }
    "utimensat(2)" => timestamp_markers {
        UTIME_NOW: i64 = 0x3fff_ffff;
        UTIME_OMIT: i64 = 0x3fff_fffe;
    }
    "uname(2)" => system_names {
        UTS_WIDTH: usize = 65;
        UTS_COUNT: usize = 6;
    }
    "getpwuid(3), getgrgid(3)" => short_account_buffers { ERANGE: i32 = 34; }
    "getaddrinfo(3), getnameinfo(3)" => resolver {
        AI_CANONNAME: i32 = 2;
        NI_NUMERICHOST: i32 = 1;
    }
    // /sys/class/net/lo/flags read 0x9 and eth0/flags 0x1003. Both were up (0x1).
    "getifaddrs(3)" => interface_addresses { IFF_UP: u32 = 0x1; IFF_LOOPBACK: u32 = 0x8; }
    "msgctl(2), semctl(2), shmctl(2)" => errno_ipc {
        EIDRM: i32 = 43;
    }
    "open(2), chown(2), tcgetattr(3)" => errno_files {
        EPERM: i32 = 1;
        ENXIO: i32 = 6;
        EMFILE: i32 = 24;
        ENOTTY: i32 = 25;
        ELOOP: i32 = 40;
    }
    "open(2), read(2)" => errno_devices {
        ENODEV: i32 = 19;
    }
    "open(2)" => files {
        O_DIRECTORY: u32 = if cfg!(target_arch = "aarch64") { 0x4000 } else { 0x10000 };
        O_NOFOLLOW: u32 = if cfg!(target_arch = "aarch64") { 0x8000 } else { 0x20000 };
        O_NONBLOCK: u32 = 0x800;
    }
    "stat(2), mknod(2)" => files {
        S_IFMT: u32 = 0o170000;
        S_IFIFO: u32 = 0o010000;
        S_IFCHR: u32 = 0o020000;
        S_IFDIR: u32 = 0o040000;
        S_IFBLK: u32 = 0o060000;
        S_IFREG: u32 = 0o100000;
        S_IFLNK: u32 = 0o120000;
    }
    "access(2)" => files {
        R_OK: u32 = 4;
        W_OK: u32 = 2;
        X_OK: u32 = 1;
    }
    "utimensat(2)" => timestamps {
        AT_FDCWD: i32 = -100;
        AT_SYMLINK_NOFOLLOW: i32 = 0x100;
    }
    "fcntl(2), close(2)" => process_and_descriptors {
        F_GETFD: i32 = 1;
        F_GETFL: i32 = 3;
        F_SETFL: i32 = 4;
        EBADF: i32 = 9;
    }
    "kill(2)" => process_and_descriptors { ESRCH: i32 = 3; }
    "fcntl(2)" => shell_descriptors { F_DUPFD_CLOEXEC: i32 = 1030; }
    "getrlimit(2)" => shell_limits {
        RLIMIT_DATA: i32 = 2;
        RLIMIT_STACK: i32 = 3;
        RLIMIT_CORE: i32 = 4;
        RLIMIT_NOFILE: i32 = 7;
        RLIM_INFINITY: u64 = u64::MAX;
    }
    "getpriority(2), setpriority(2)" => priority_selectors {
        PRIO_PROCESS: i32 = 0;
        PRIO_PGRP: i32 = 1;
        PRIO_USER: i32 = 2;
    }
    "sigaction(2), siginterrupt(3)" => launcher_signals { SA_RESTART: u64 = 0x10000000; }
    "sigaction(2)" => reused_handler { SA_SIGINFO: u64 = 4; }
    "setitimer(2)" => lock_timer { ITIMER_REAL: i32 = 0; }
    "flock(2)" => lock_operations {
        LOCK_SH: i32 = 1;
        LOCK_UN: i32 = 8;
    }
    "flock(2)" => process_and_descriptors {
        LOCK_EX: i32 = 2;
        LOCK_NB: i32 = 4;
    }
    "signal(2)" => scratch_cleanup {
        SIG_DFL: u64 = 0;
        SIG_IGN: u64 = 1;
    }
    // Linux signal(7), standard signal numbering, x86/ARM column.
    // signal_numbers also checks /bin/kill -l in the pinned image.
    "sigaction(2), kill(2)" => signal_numbers {
        SIGILL: i32 = 4;
        SIGTRAP: i32 = 5;
        SIGABRT: i32 = 6;
        SIGBUS: i32 = 7;
        SIGFPE: i32 = 8;
        SIGSEGV: i32 = 11;
        SIGUSR2: i32 = 12;
        SIGSTKFLT: i32 = 16;
        SIGVTALRM: i32 = 26;
        SIGPROF: i32 = 27;
        SIGIO: i32 = 29;
        SIGPWR: i32 = 30;
        SIGSYS: i32 = 31;
    }
    "signal(2), kill(2)" => notifications {
        SIGHUP: i32 = 1;
        SIGINT: i32 = 2;
        SIGQUIT: i32 = 3;
        SIGKILL: i32 = 9;
        SIGUSR1: i32 = 10;
        SIGPIPE: i32 = 13;
        SIGALRM: i32 = 14;
        SIGTERM: i32 = 15;
        SIGCHLD: i32 = 17;
        SIGXCPU: i32 = 24;
        SIGXFSZ: i32 = 25;
        SIGWINCH: i32 = 28;
    }
    "sigprocmask(2)" => notifications {
        SIG_BLOCK: i32 = 0;
        SIG_SETMASK: i32 = 2;
    }
    "termios(3)" => terminal_modes {
        NCCS: usize = 32;
        TCSANOW: i32 = 0;
        ECHO: u32 = 8;
        VERASE: usize = 2;
        VEOF: usize = 4;
    }
    "ioctl(2)" => terminal_modes {
        TIOCGWINSZ: usize = 0x5413;
        TIOCSWINSZ: usize = 0x5414;
    }
    "ioctl(2), fcntl(2)" => child_terminal_and_limits {
        TIOCSCTTY: usize = 0x540e;
        F_SETFD: i32 = 2;
        FD_CLOEXEC: i32 = 1;
    }
    "getrlimit(2)" => child_terminal_and_limits {
        RLIMIT_CPU: i32 = 0;
        RLIMIT_FSIZE: i32 = 1;
        RLIMIT_NPROC: i32 = 6;
        RLIMIT_AS: i32 = 9;
    }
    "termios(3)" => screen_modes {
        BRKINT: u32 = 2;
        ICRNL: u32 = 0x100;
        OPOST: u32 = 1;
        ONLCR: u32 = 4;
        EXPAND_TABS: u32 = 0x1800;
        ISIG: u32 = 1;
        ICANON: u32 = 2;
        ECHOE: u32 = 0x10;
        ECHOK: u32 = 0x20;
        ECHONL: u32 = 0x40;
        ECHOCTL: u32 = 0x200;
        VMIN: usize = 6;
        VTIME: usize = 5;
        VSTART: usize = 8;
        VSTOP: usize = 9;
        VDISCARD: usize = 13;
        VLNEXT: usize = 15;
        DISABLED: u8 = 0;
    }
    "termios(3)" => control_slots {
        VINTR: usize = 0;
        VQUIT: usize = 1;
        VKILL: usize = 3;
        VEOL: usize = 11;
        VEOL2: usize = 16;
        VSUSP: usize = 10;
        VWERASE: usize = 14;
        VREPRINT: usize = 12;
        VSWTC: usize = 7;
    }
    "open(2)" => no_controlling_tty {
        O_NOCTTY: i32 = 0x100;
    }
    "termios(3)" => baud_rates {
        BAUD: u32 = 0x100f;
        RATES: &[u32] = &[
            0, 50, 75, 110, 134, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 9600, 19200, 38400, 0, 57600,
            115200, 230400, 460800, 500000, 576000, 921600, 1000000, 1152000, 1500000, 2000000, 2500000,
            3000000, 3500000, 4000000,
        ];
    }
    "termios(3)" => terminal_flags {
        TCSADRAIN: i32 = 1;
        TCSAFLUSH: i32 = 2;
        IGNBRK: u32 = 1;
        ISTRIP: u32 = 32;
        INLCR: u32 = 64;
        IGNCR: u32 = 128;
        IXON: u32 = 0x400;
        IEXTEN: u32 = 0x8000;
        NOFLSH: u32 = 0x80;
        TOSTOP: u32 = 0x100;
        TAB_BITS: [u32; 4] = [0, 0x800, 0x1000, EXPAND_TABS];
        CSIZE: u32 = 48;
        CREAD: u32 = 128;
        PARENB: u32 = 256;
        CONTROL: &[(&str, u32)] = &[
            ("parenb", PARENB), ("parodd", 512), ("cmspar", 1 << 30),
            ("cs", CSIZE), ("hupcl", 1024), ("cstopb", 64),
            ("cread", CREAD), ("clocal", 2048), ("crtscts", 1 << 31),
        ];
        INPUT: &[(&str, u32)] = &[
            ("ignbrk", IGNBRK), ("brkint", BRKINT), ("ignpar", 4),
            ("parmrk", 8), ("inpck", 16), ("istrip", ISTRIP),
            ("inlcr", INLCR), ("igncr", IGNCR), ("icrnl", ICRNL),
            ("ixon", IXON), ("ixoff", 4096), ("iuclc", 512),
            ("ixany", 2048), ("imaxbel", 8192), ("iutf8", 16384),
        ];
        OUTPUT: &[(&str, u32)] = &[
            ("opost", OPOST), ("olcuc", 2), ("ocrnl", 8),
            ("onlcr", ONLCR), ("onocr", 16), ("onlret", 32),
            ("ofill", 64), ("ofdel", 128), ("nl", 256),
            ("cr", 0x600), ("tab", EXPAND_TABS), ("bs", 8192),
            ("vt", 16384), ("ff", 32768),
        ];
        LOCAL: &[(&str, u32)] = &[
            ("isig", ISIG), ("icanon", ICANON), ("iexten", IEXTEN),
            ("echo", ECHO), ("echoe", ECHOE), ("echok", ECHOK),
            ("echonl", ECHONL), ("noflsh", NOFLSH), ("xcase", 4),
            ("tostop", TOSTOP), ("echoprt", 1024), ("echoctl", ECHOCTL),
            ("echoke", 2048), ("flusho", 4096), ("extproc", 65536),
        ];
    }
    "tcflush(3)" => input_readiness { TCIFLUSH: i32 = 0; }
    "sigaction(2), kill(2)" => job_signals {
        SIGSTOP: i32 = 19;
        SIGCONT: i32 = 18;
        SIGURG: i32 = 23;
        SIGTSTP: i32 = 20;
        SIGTTIN: i32 = 21;
        SIGTTOU: i32 = 22;
    }
    "poll(2), read(2)" => recorder_io {
        POLLIN: i16 = 1;
        POLLOUT: i16 = 4;
        EIO: i32 = 5;
    }
}

#[repr(i32)]
#[derive(Clone, Copy)]
pub enum Resource {
    CpuSeconds = RLIMIT_CPU,
    FileSize = RLIMIT_FSIZE,
    ProcessCount = RLIMIT_NPROC,
    AddressSpace = RLIMIT_AS,
}

pub fn prepare_case_child(command: &mut Command, caps: &[(Resource, u64)]) {
    // getrlimit(2), LP64 soft and hard limits, tested by child_terminal_and_limits.
    extern "C" {
        fn getrlimit(resource: i32, limits: *mut [u64; 2]) -> i32;
        fn setrlimit(resource: i32, limits: *const [u64; 2]) -> i32;
    }
    crate::launch::new_session(command, false);
    let caps = caps.to_vec();
    // Preserve stricter limits.
    let cap_limits = move || {
        for &(resource, cap) in &caps {
            let mut limits = [0; 2];
            // SAFETY: getrlimit(2) writes two 64-bit words to the exclusive
            // array. Std has no resource limits.
            checked(unsafe { getrlimit(resource as i32, &mut limits) })?;
            let limits = limits.map(|limit| limit.min(cap));
            // SAFETY: setrlimit(2) only reads two live 64-bit words. Std has
            // no resource limits.
            checked(unsafe { setrlimit(resource as i32, &limits) })?;
        }
        Ok(())
    };
    // SAFETY: the callback owns a copy of the limits and only makes system
    // calls on its stack, so it neither allocates nor takes a lock after the
    // fork. Std has no safe hook between fork and exec.
    unsafe { command.pre_exec(cap_limits) };
}

/// Apply fallocate(2) flags to an open file range.
pub fn fallocate(file: &std::fs::File, mode: u32, start: u64, len: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn fallocate(fd: i32, mode: i32, offset: i64, len: i64) -> i32;
    }
    // SAFETY: std lacks range allocation flags. The call takes only
    // scalar arguments and a live file descriptor.
    if unsafe { fallocate(file.as_raw_fd(), mode as i32, start as i64, len as i64) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
