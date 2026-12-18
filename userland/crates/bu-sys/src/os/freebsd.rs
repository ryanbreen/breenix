//! FreeBSD amd64. Manual names and candidate values for cross-checking.
//! Native probes are pending a FreeBSD runtime. Do not infer runtime
//! validation from a successful cross-build.

// POSIX timespec, LP64 time_t and long. utimensat(2), tested by timestamps.
#[repr(C)]
pub(crate) struct Time {
    pub sec: i64,
    pub nsec: i64,
}

// stat(2), amd64 candidate for status_fields. Reserve space after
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

// statfs(2) and statvfs(3), amd64 candidate for volume_fields and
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

// mknod(2) and umask(2), candidates for node_mode and device_numbers.
pub(crate) type Mode = u16;
pub(crate) type Device = u64;

// makedev(3), candidate for device_numbers against stat(1).
pub mod device {
    pub const MAX_MAJOR: u64 = 0xff;
    pub const MAX_MINOR: u64 = 0xffff00ff;
    pub fn major(dev: u64) -> u64 {
        (dev >> 8) & MAX_MAJOR
    }
    pub fn minor(dev: u64) -> u64 {
        dev & MAX_MINOR
    }
    pub fn encode(major: u64, minor: u64) -> u64 {
        (major << 8) | minor
    }
}

// uname(3), getpwent(3), and getaddrinfo(3). Cross-check candidates only.
// system_names, accounts, and resolver need a native run.
table! {
    "open(2)" => archive_output {
        O_WRONLY: u32 = 1;
        O_CREAT: u32 = 0x200;
        O_EXCL: u32 = 0x800;
    }
    "stat(2)" => archive_output { S_IFSOCK: u32 = 0o140000; }
    "signal(3)" => archive_signals {
        SIGUSR1: i32 = 30;
        SIGUSR2: i32 = 31;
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
        UTS_WIDTH: usize = 256;
        UTS_COUNT: usize = 5;
    }
    "getpwuid(3), getgrgid(3)" => short_account_buffers { ERANGE: i32 = 34; }
    "getaddrinfo(3), getnameinfo(3)" => resolver {
        AI_CANONNAME: i32 = 2;
        NI_NUMERICHOST: i32 = 2;
    }
    "intro(2)" => errno_files {
        EPERM: i32 = 1;
        ENXIO: i32 = 6;
        ENOTTY: i32 = 25;
        ELOOP: i32 = 62;
    }
    "intro(2)" => errno_devices {
        ENODEV: i32 = 19;
        EIO: i32 = 5;
    }
    "open(2)" => files {
        O_DIRECTORY: u32 = 0x20000;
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
        SIG_DFL: usize = 0;
        SIG_IGN: u64 = 1;
        SIG_ERR: usize = usize::MAX;
    }
}
