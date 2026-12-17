//! FreeBSD amd64. Manual names and candidate values for cross-checking.
//! Native probes are pending a FreeBSD runtime. Do not infer runtime
//! validation from a successful cross-build.

// POSIX timespec, LP64 time_t and long. utimensat(2), tested by timestamps.
#[repr(C)]
pub(crate) struct Time {
    pub sec: i64,
    pub nsec: i64,
}

// uname(3), getpwent(3), and getaddrinfo(3). Cross-check candidates only.
// system_names, accounts, and resolver need a native run.
table! {
    "clock_gettime(2), clock_settime(2)" => realtime_bounds { CLOCK_REALTIME: i32 = 0; }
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
