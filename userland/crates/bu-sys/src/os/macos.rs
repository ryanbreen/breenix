//! macOS 27.0.1 (26A434), arm64. The probes in tests/posix.rs and
//! tests/terminal.rs record observations where the manual omits a value.

// gettimeofday(2), setitimer(2), and getrusage(2). lock_timer and
// child_usage check timeval stride, fractional seconds, and following fields.
pub(crate) type Microseconds = i32;

/// Disable access time updates for subsequent reads by this process.
pub fn disable_atime_updates() -> std::io::Result<()> {
    // getiopolicy_np(3). A macOS arm64 probe printing these three
    // sys/resource.h constants in argument order returned 2, 0, and 1.
    const IOPOL_TYPE_VFS_ATIME_UPDATES: i32 = 2;
    const IOPOL_SCOPE_PROCESS: i32 = 0;
    const IOPOL_ATIME_UPDATES_OFF: i32 = 1;
    extern "C" {
        fn setiopolicy_np(kind: i32, scope: i32, policy: i32) -> i32;
    }
    // SAFETY: setiopolicy_np(3) takes three integers. Std has no I/O policy.
    let result = unsafe {
        setiopolicy_np(
            IOPOL_TYPE_VFS_ATIME_UPDATES,
            IOPOL_SCOPE_PROCESS,
            IOPOL_ATIME_UPDATES_OFF,
        )
    };
    if result == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// POSIX timespec, LP64 time_t and long. utimensat(2), tested by timestamps.
#[repr(C)]
pub(crate) struct Time {
    pub sec: i64,
    pub nsec: i64,
}

// termios(4), tcsetattr(3), modes. With stty 9600 echo eof ^E, tcgetattr
// wrote 72 bytes into a sentinel buffer. EOF was byte 32, -echo flipped
// bit 3 at byte 24, and both 9600 speeds began at offsets 56 and 64.
#[repr(C)]
#[derive(Default)]
pub(crate) struct Attributes {
    pub input: u64,
    pub output: u64,
    pub control: u64,
    pub local: u64,
    pub chars: [u8; NATIVE_NCCS],
    pub ispeed: u64,
    pub ospeed: u64,
}

// sigaction(2), sigsetops(3), masks_and_actions. sigemptyset wrote
// 00 00 00 00. sigaddset for WINCH and USR1 produced 0x28000000.
#[derive(Default)]
#[repr(C)]
pub(crate) struct Action {
    pub handler: usize,
    pub mask: u32,
    pub flags: i32,
}

// kqueue(2), struct kevent. child_notification checks registration and delivery.
#[derive(Default)]
#[repr(C)]
pub(crate) struct Event {
    pub ident: usize,
    pub filter: i16,
    pub flags: u16,
    pub fflags: u32,
    pub data: isize,
    pub udata: usize,
}

// poll(2), readiness checks both entries and the returned event fields.
#[repr(C)]
pub(crate) struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

// stat(2), 64-bit inode form, checked by status_fields. On a seven-byte
// file fstatat wrote 144 bytes, with the inode at 8, times at 32, size at
// 96, blocks at 104, and block size at 112. On /dev/null MetadataExt
// sign-extended the filesystem ID from the low 32 bits.
#[repr(C)]
pub(crate) struct Stat {
    pub dev: Device,
    pub mode: u16,
    pub nlink: u16,
    pub ino: u64,
    pub uid: u32,
    pub gid: u32,
    pub rdev: Device,
    pub accessed: Time,
    pub modified: Time,
    pub changed: Time,
    birth: Time,
    pub size: i64,
    pub blocks: i64,
    pub blksize: i32,
    tail: [u32; 7],
}

// fstat(2) and flock(2), unlock_pipe. Both lock and unlock on the
// write end of an anonymous pipe return ENOTSUP on macOS 27.0.1.
pub(crate) fn is_pipe(fd: i32) -> bool {
    extern "C" {
        #[cfg_attr(target_arch = "x86_64", link_name = "fstat$INODE64")]
        fn fstat(fd: i32, out: *mut Stat) -> i32;
    }
    let mut stat = std::mem::MaybeUninit::<Stat>::zeroed();
    // SAFETY: fstat(2) checks the number and writes one record no larger than
    // Stat to the private buffer. Std asks only about a File it owns.
    if unsafe { fstat(fd, stat.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: Stat holds only integers, so the zeroed record was valid before
    // the call filled it. Core has no safe zeroed value.
    let stat = unsafe { stat.assume_init() };
    u32::from(stat.mode) & S_IFMT == S_IFIFO
}

// statvfs(3), volume_fields. On / and /dev the call wrote 64 bytes.
// The sizes started at 0 and 8, six 32-bit counts at 16, flags at 48,
// and NAME_MAX at 56. On the data volume statfs reported more than
// 2^32 files. Use its wide counters even when statvfs succeeds.
#[repr(C)]
pub(crate) struct Vfs {
    pub bsize: u64,
    pub frsize: u64,
    counts: [u32; 6],
    fsid: u64,
    pub flags: u64,
    pub namemax: u64,
}

// statfs(2), 64-bit inodes. volume_fields and mounted_volumes check
// the IDs and counts. getmntinfo_r_np with flag 2 returned / and /dev
// 2168 bytes apart with type, target, and source at 72, 88, and 1112.
#[repr(C)]
pub(crate) struct StatFs {
    sizes: [u32; 2],
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub fsid: [i32; 2],
    owner: u32,
    pub kind: u32,
    flags: u32,
    subtype: u32,
    pub name: [u8; 16],
    pub target: [u8; 1024],
    pub source: [u8; 1024],
    spare: [u32; 8],
}

// mknod(2) and umask(2), checked by node_mode and device_numbers.
pub(crate) type Mode = u16;
pub(crate) type Device = i32;

// stat(1) %Hr and %Lr versus MetadataExt::rdev, checked by device_numbers.
// null gave 3,2 for 0x03000002, and random gave 17,0 for 0x11000000.
pub mod device {
    pub const MAX_MAJOR: u64 = 0xff;
    pub const MAX_MINOR: u64 = 0xffffff;
    pub fn major(dev: u64) -> u64 {
        (dev >> 24) & MAX_MAJOR
    }
    pub fn minor(dev: u64) -> u64 {
        dev & MAX_MINOR
    }
    pub fn encode(major: u64, minor: u64) -> u64 {
        ((major << 24) | minor) as super::Device as u64
    }
}

// uname(3), getpwent(3), and getaddrinfo(3). macOS 27.0.1.
// system_names found field starts 0, 256, 512, 768, and 1024.
// accounts found the home pointer at byte 48. resolver found the canonical
// name at byte 24 and the address at byte 32, reversing the manual’s order.
table! {
    "open(2)" => archive_output {
        O_WRONLY: u32 = 1;
        O_CREAT: u32 = 0x200;
        O_EXCL: u32 = 0x800;
    }
    "open(2)" => shell_opens {
        O_TRUNC: u32 = 0x400;
        O_APPEND: u32 = 8;
    }
    "stat(2)" => archive_output { S_IFSOCK: u32 = 0o140000; }
    "getmntinfo(3), getfsstat(2)" => mounted_volumes { MNT_NOWAIT: i32 = 2; }
    "clock_gettime(3), clock_settime(3)" => realtime_bounds { CLOCK_REALTIME: i32 = 0; }
    // On macOS 27.0.1, adding 0x40000000 to O_DIRECTORY allowed a
    // 0311 directory open that otherwise failed with EACCES. The bit
    // alone also opened an executable file, so keep O_DIRECTORY.
    "open(2)" => search_only_pin {
        O_SEARCH: u32 = 0x4000_0000 | O_DIRECTORY;
    }
    "open(2), unlinkat(2)" => pinned_entries {
        O_CLOEXEC: u32 = 0x1000000;
        AT_REMOVEDIR: i32 = 0x80;
    }
    "readdir(3)" => remaining_names {
        NAME_OFFSET: usize = 21;
    }
    "utimensat(2)" => timestamp_markers {
        UTIME_NOW: i64 = -1;
        UTIME_OMIT: i64 = -2;
    }
    "uname(3)" => system_names {
        UTS_WIDTH: usize = 256;
        UTS_COUNT: usize = 5;
    }
    "getpwuid(3), getgrgid(3)" => short_account_buffers { ERANGE: i32 = 34; }
    "getaddrinfo(3), getnameinfo(3)" => resolver {
        AI_CANONNAME: i32 = 2;
        NI_NUMERICHOST: i32 = 2;
    }
    // ifconfig(8) prints flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> for lo0.
    "getifaddrs(3)" => interface_addresses { IFF_UP: u32 = 0x1; IFF_LOOPBACK: u32 = 0x8; }
    "intro(2)" => errno_files {
        EPERM: i32 = 1;
        ENXIO: i32 = 6;
        EMFILE: i32 = 24;
        ENOTTY: i32 = 25;
        ELOOP: i32 = 62;
    }
    "intro(2)" => errno_devices {
        ENODEV: i32 = 19;
        EIO: i32 = 5;
        ENOTSUP: i32 = 45;
    }
    "open(2), grantpt(3)" => terminal_pair {
        O_RDWR: i32 = 2;
        O_NOCTTY: i32 = 0x20000;
    }
    "tty(4), ioctl(2)" => session_size {
        TIOCSCTTY: u64 = 0x20007461;
        TIOCGWINSZ: u64 = 0x40087468;
        TIOCSWINSZ: u64 = 0x80087467;
    }
    "termios(4), tcsetattr(3)" => modes {
        TCSANOW: i32 = 0;
        TCSADRAIN: i32 = 1;
        TCSAFLUSH: i32 = 2;
        IGNBRK: u32 = 1;
        ECHOE: u32 = 2;
        ECHOK: u32 = 4;
        ECHO: u32 = 8;
        ICANON: u32 = 0x100;
        VEOF: usize = 0;
    }
    "termios(4)" => screen_modes {
        BRKINT: u32 = 2;
        ICRNL: u32 = 0x100;
        OPOST: u32 = 1;
        ONLCR: u32 = 2;
        EXPAND_TABS: u32 = 4;
        ISIG: u32 = 0x80;
        ECHONL: u32 = 0x10;
        ECHOCTL: u32 = 0x40;
        VMIN: usize = 16;
        VTIME: usize = 17;
        VSTART: usize = 12;
        VSTOP: usize = 13;
        VDISCARD: usize = 15;
        VLNEXT: usize = 14;
        DISABLED: u8 = 255;
    }
    "termios(4)" => control_slots {
        NATIVE_NCCS: usize = 20;
        VINTR: usize = 8;
        VQUIT: usize = 9;
        VERASE: usize = 3;
        VKILL: usize = 5;
        VEOL: usize = 1;
        VEOL2: usize = 2;
        VSUSP: usize = 10;
        VWERASE: usize = 4;
        VREPRINT: usize = 6;
        VDSUSP: usize = 11;
        VSTATUS: usize = 18;
    }
    // On a fresh PTY, tcsetattr preserved EXTPROC in both directions.
    // ioctl with int 1 then 0 changed the local word 0x5cb -> 0xdcb
    // -> 0x5cb, matching /bin/stty extproc and -extproc.
    "termios(4), tty(4), ioctl(2)" => terminal_flags {
        TIOCEXT: u64 = 0x80047460;
        EXTPROC: u32 = 0x800;
        ISTRIP: u32 = 32;
        INLCR: u32 = 64;
        IGNCR: u32 = 128;
        IXON: u32 = 0x200;
        IEXTEN: u32 = 0x400;
        NOFLSH: u32 = 0x80000000;
        TOSTOP: u32 = 0x400000;
        TAB_BITS: [u32; 4] = [0, 0x400, 0x800, EXPAND_TABS];
        ALTWERASE: u32 = 0x200;
        CONTROL: &[(&str, u32)] = &[
            ("parenb", 0x1000), ("parodd", 0x2000), ("cs", 0x300),
            ("hupcl", 0x4000), ("cstopb", 0x400), ("cread", 0x800),
            ("clocal", 0x8000), ("crtscts", 0x30000), ("mdmbuf", 0x100000),
        ];
        INPUT: &[(&str, u32)] = &[
            ("ignbrk", IGNBRK), ("brkint", BRKINT), ("ignpar", 4),
            ("parmrk", 8), ("inpck", 16), ("istrip", ISTRIP),
            ("inlcr", INLCR), ("igncr", IGNCR), ("icrnl", ICRNL),
            ("ixon", IXON), ("ixoff", 0x400), ("ixany", 2048),
            ("imaxbel", 8192), ("iutf8", 16384),
        ];
        OUTPUT: &[(&str, u32)] = &[
            ("opost", OPOST), ("ocrnl", 0x10), ("onlcr", ONLCR),
            ("onocr", 0x20), ("onlret", 0x40), ("ofill", 0x80),
            ("ofdel", 0x20000), ("nl", 256), ("cr", 0x3000),
            ("tab", 0xc04), ("bs", 0x8000), ("vt", 0x10000),
            ("ff", 0x4000),
        ];
        LOCAL: &[(&str, u32)] = &[
            ("isig", ISIG), ("icanon", ICANON), ("iexten", IEXTEN),
            ("echo", ECHO), ("echoe", ECHOE), ("echok", ECHOK),
            ("echonl", ECHONL), ("noflsh", NOFLSH), ("tostop", TOSTOP),
            ("echoprt", 0x20), ("echoctl", ECHOCTL), ("echoke", 0x1),
            ("flusho", 0x800000), ("extproc", EXTPROC), ("altwerase", ALTWERASE),
        ];
    }
    "tcflush(3)" => input_readiness { TCIFLUSH: i32 = 1; }
    "sigaction(2), kill(2)" => job_signals {
        SIGSTOP: i32 = 17;
        SIGCONT: i32 = 19;
        SIGURG: i32 = 16;
        SIGTSTP: i32 = 18;
        SIGTTIN: i32 = 21;
        SIGTTOU: i32 = 22;
    }
    "poll(2)" => readiness {
        POLLIN: i16 = 1;
        POLLOUT: i16 = 4;
    }
    "sigaction(2), pthread_sigmask(3)" => masks_and_actions {
        SIGUSR1: i32 = 30;
        SIGWINCH: i32 = 28;
        SIG_BLOCK: i32 = 1;
        SIG_UNBLOCK: i32 = 2;
        SIG_SETMASK: i32 = 3;
    }
    "kqueue(2)" => child_notification {
        EVFILT_SIGNAL: i16 = -6;
        EV_ADD: u16 = 1;
    }
    "open(2)" => files {
        O_DIRECTORY: u32 = 0x100000;
        O_NOFOLLOW: u32 = 0x100;
        O_NONBLOCK: u32 = 4;
    }
    "stat(2), mkfifo(2)" => files {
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
        AT_FDCWD: i32 = -2;
        AT_SYMLINK_NOFOLLOW: i32 = 0x20;
    }
    "fcntl(2), intro(2)" => process_and_descriptors {
        F_GETFD: i32 = 1;
        F_GETFL: i32 = 3;
        F_SETFL: i32 = 4;
        EBADF: i32 = 9;
    }
    "kill(2), intro(2)" => process_and_descriptors { ESRCH: i32 = 3; }
    "fcntl(2)" => launch_descriptors {
        F_SETFD: i32 = 2;
        FD_CLOEXEC: i32 = 1;
    }
    // sigaction(2) names the signals. signal_numbers checks the positions
    // observed with /bin/kill -l on arm64 macOS 27.0.1.
    "sigaction(2), kill(2)" => signal_numbers {
        SIGILL: i32 = 4;
        SIGTRAP: i32 = 5;
        SIGEMT: i32 = 7;
        SIGFPE: i32 = 8;
        SIGBUS: i32 = 10;
        SIGSEGV: i32 = 11;
        SIGSYS: i32 = 12;
        SIGVTALRM: i32 = 26;
        SIGPROF: i32 = 27;
        SIGINFO: i32 = 29;
    }
    "signal(3)" => launcher_signals {
        SIGABRT: i32 = 6;
        SIGIO: i32 = 23;
        SIGUSR2: i32 = 31;
    }
    "fcntl(2)" => shell_descriptors { F_DUPFD_CLOEXEC: i32 = 67; }
    "getrlimit(2)" => shell_limits {
        RLIMIT_CPU: i32 = 0;
        RLIMIT_FSIZE: i32 = 1;
        RLIMIT_DATA: i32 = 2;
        RLIMIT_STACK: i32 = 3;
        RLIMIT_CORE: i32 = 4;
        RLIMIT_AS: i32 = 5;
        RLIMIT_NPROC: i32 = 7;
        RLIMIT_NOFILE: i32 = 8;
        RLIM_INFINITY: u64 = i64::MAX as u64;
    }
    "getpriority(2), setpriority(2)" => priority_selectors {
        PRIO_PROCESS: i32 = 0;
        PRIO_PGRP: i32 = 1;
        PRIO_USER: i32 = 2;
    }
    "sigaction(2), siginterrupt(3)" => launcher_signals { SA_RESTART: u64 = 2; }
    "sigaction(2)" => reused_handler { SA_SIGINFO: u64 = 0x40; }
    "setitimer(2)" => lock_timer { ITIMER_REAL: i32 = 0; }
    "flock(2)" => lock_operations {
        LOCK_SH: i32 = 1;
        LOCK_UN: i32 = 8;
    }
    "flock(2)" => process_and_descriptors {
        LOCK_EX: i32 = 2;
        LOCK_NB: i32 = 4;
    }
    "signal(3)" => dispositions {
        SIGHUP: i32 = 1;
        SIGINT: i32 = 2;
        SIGQUIT: i32 = 3;
        SIGKILL: i32 = 9;
        SIGPIPE: i32 = 13;
        SIGALRM: i32 = 14;
        SIGTERM: i32 = 15;
        SIGCHLD: i32 = 20;
        SIGXCPU: i32 = 24;
        SIGXFSZ: i32 = 25;
    }
    "signal(3)" => scratch_cleanup {
        SIG_DFL: u64 = 0;
        SIG_IGN: u64 = 1;
    }
}
