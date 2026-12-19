//! FreeBSD 15.2-RELEASE amd64. Inputs, observations, and probe names
//! are recorded in docs/portable/freebsd-vm.md.

// gettimeofday(2), lock_timer, and child_usage.
pub(crate) type Microseconds = i64;

// termios(4) and tcgetattr(3), modes and control_slots.
#[repr(C)]
#[derive(Default)]
pub(crate) struct Attributes {
    pub input: u32,
    pub output: u32,
    pub control: u32,
    pub local: u32,
    pub chars: [u8; NATIVE_NCCS],
    pub ispeed: u32,
    pub ospeed: u32,
}

// poll(2), readiness checks both entries and the returned event fields.
#[repr(C)]
pub(crate) struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

#[path = "signals.rs"]
pub(crate) mod signals;

// POSIX timespec, LP64 time_t and long. utimensat(2), tested by timestamps.
#[repr(C)]
pub(crate) struct Time {
    pub sec: i64,
    pub nsec: i64,
}

// stat(2), amd64 checked by status_fields. Reserve space after
// st_blksize for the unused flags, generation, and spare fields.
#[repr(C)]
pub(crate) struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub accessed: Time,
    pub modified: Time,
    pub changed: Time,
    birth: Time,
    pub size: i64,
    pub blocks: i64,
    pub blksize: i32,
    tail: [u64; 16],
}

// statfs(2) and statvfs(3), amd64 checked by volume_fields and
// mounted_volumes. The manual specifies the statfs field order and
// the corresponding statvfs sizes. The source precedes the target.
#[repr(C)]
pub(crate) struct StatFs {
    version: u32,
    pub kind: u32,
    pub flags: u64,
    pub frsize: u64,
    pub bsize: u64,
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: i64,
    pub files: u64,
    pub ffree: i64,
    io_counts: [u64; 4],
    spare: [u64; 10],
    pub namemax: u32,
    owner: u32,
    pub fsid: [i32; 2],
    reserved: [u8; 80],
    pub name: [u8; 16],
    pub source: [u8; 1024],
    pub target: [u8; 1024],
}

// mknod(2) and umask(2), checked by node_mode and device_numbers.
pub(crate) type Mode = u16;
pub(crate) type Device = u64;

// makedev(3), device_numbers and high_device_numbers against stat(1).
// %Hr and %Lr widen signed int results. Bits 32..40 are unused.
pub mod device {
    pub const MAX_MAJOR: u64 = 0xffff_ffff;
    pub const MAX_MINOR: u64 = 0xffff00ff;
    pub fn major(dev: u64) -> u64 {
        (((dev >> 8) & 0xff) | ((dev >> 32) & 0xffff_ff00)) as i32 as u64
    }
    pub fn minor(dev: u64) -> u64 {
        (dev & MAX_MINOR) as i32 as u64
    }
    pub fn encode(major: u64, minor: u64) -> u64 {
        ((major & 0xff) << 8) | ((major & 0xffff_ff00) << 32) | (minor & MAX_MINOR)
    }
}

// uname(3), getpwent(3), and getaddrinfo(3).
// system_names, accounts, and resolver check the field offsets.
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
    "signal(3)" => archive_signals {
        SIGUSR1: i32 = 30;
        SIGUSR2: i32 = 31;
    }
    "open(2)" => no_controlling_tty { O_NOCTTY: i32 = 0x8000; }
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
    "termios(4)" => terminal_flags {

        ISTRIP: u32 = 32;
        INLCR: u32 = 64;
        IGNCR: u32 = 128;
        IXON: u32 = 0x200;
        IEXTEN: u32 = 0x400;
        NOFLSH: u32 = 0x80000000;
        TOSTOP: u32 = 0x400000;
        TAB_BITS: [u32; 4] = [0, 0, 0, EXPAND_TABS];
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
            ("onocr", 0x20), ("onlret", 0x40), ("tab", EXPAND_TABS),
        ];
        LOCAL: &[(&str, u32)] = &[
            ("isig", ISIG), ("icanon", ICANON), ("iexten", IEXTEN),
            ("echo", ECHO), ("echoe", ECHOE), ("echok", ECHOK),
            ("echonl", ECHONL), ("noflsh", NOFLSH), ("tostop", TOSTOP),
            ("echoprt", 0x20), ("echoctl", ECHOCTL), ("echoke", 0x1),
            ("flusho", 0x800000), ("altwerase", ALTWERASE),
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
        SIGWINCH: i32 = 28;
        SIG_BLOCK: i32 = 1;
        SIG_UNBLOCK: i32 = 2;
        SIG_SETMASK: i32 = 3;
    }
    "fcntl(2)" => launch_descriptors {
        F_SETFD: i32 = 2;
        FD_CLOEXEC: i32 = 1;
    }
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
    }
    "fcntl(2)" => shell_descriptors { F_DUPFD_CLOEXEC: i32 = 17; }
    "getrlimit(2)" => shell_limits {
        RLIMIT_CPU: i32 = 0;
        RLIMIT_FSIZE: i32 = 1;
        RLIMIT_DATA: i32 = 2;
        RLIMIT_STACK: i32 = 3;
        RLIMIT_CORE: i32 = 4;
        RLIMIT_NPROC: i32 = 7;
        RLIMIT_NOFILE: i32 = 8;
        RLIMIT_AS: i32 = 10;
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

    "getmntinfo(3), getfsstat(2)" => mounted_volumes { MNT_NOWAIT: i32 = 2; }
    "clock_gettime(2), clock_settime(2)" => realtime_bounds { CLOCK_REALTIME: i32 = 0; }
    "open(2), unlinkat(2)" => pinned_entries {
        O_CLOEXEC: u32 = 0x100000;
        AT_REMOVEDIR: i32 = 0x800;
    }
    "readdir(3)" => remaining_names {
        NAME_OFFSET: usize = 24;
    }
    "utimensat(2)" => timestamp_markers {
        UTIME_NOW: i64 = -1;
        UTIME_OMIT: i64 = -2;
    }
    "uname(3)" => system_names {
        UTS_WIDTH: usize = 32;
        UTS_COUNT: usize = 5;
    }
    "getpwuid(3), getgrgid(3)" => short_account_buffers { ERANGE: i32 = 34; }
    "getaddrinfo(3), getnameinfo(3)" => resolver {
        AI_CANONNAME: i32 = 2;
        NI_NUMERICHOST: i32 = 2;
    }
    // The FreeBSD Handbook, section 7.3, shows ifconfig(8) printing
    // flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> for lo0 and 8863 for em0.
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
    }
    "open(2)" => freebsd_files {
        O_DIRECTORY: u32 = 0x20000;
        O_NOFOLLOW: u32 = 0x100;
        O_NONBLOCK: u32 = 4;
    }
    "stat(2), mkfifo(2)" => freebsd_files {
        S_IFMT: u32 = 0o170000;
        S_IFIFO: u32 = 0o010000;
        S_IFCHR: u32 = 0o020000;
        S_IFDIR: u32 = 0o040000;
        S_IFBLK: u32 = 0o060000;
        S_IFREG: u32 = 0o100000;
        S_IFLNK: u32 = 0o120000;
    }
    "access(2)" => freebsd_files {
        R_OK: u32 = 4;
        W_OK: u32 = 2;
        X_OK: u32 = 1;
    }
    "utimensat(2)" => timestamps {
        AT_FDCWD: i32 = -100;
        AT_SYMLINK_NOFOLLOW: i32 = 0x200;
    }
    "fcntl(2), intro(2)" => process_and_descriptors {
        F_GETFD: i32 = 1;
        F_GETFL: i32 = 3;
        F_SETFL: i32 = 4;
        EBADF: i32 = 9;
    }
    "kill(2), intro(2)" => process_and_descriptors { ESRCH: i32 = 3; }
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
