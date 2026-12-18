//! POSIX unistd names. The first number is the public query key used by
//! getconf, xargs, and pgrep. Only the selected host column reaches C.
//! A dash denotes a known name without a native selector.
//!
//! Numeric probes on ARM64 macOS 27.0.1 and Linux 7.0.14 (static musl)
//! queried sysconf(0..=255), pathconf(".", 0..=33), and confstr(0..=8
//! and 1130..=1176). On macOS, Python's os.*conf_names dictionaries
//! identified selectors with equal results. The named tests compare with
//! getconf and the Linux observations. FreeBSD 15.2 selectors were measured
//! with getconf(1). See docs/portable/freebsd-vm.md.

pub(crate) type Row = (&'static str, i32, Option<i32>);

macro_rules! names {
    ($table:ident, $source:literal, $test:ident, { $($name:ident $key:literal => $linux:tt $mac:tt $bsd:tt;)* }) => {
        #[doc = concat!($source, ", tested by ", stringify!($test))]
        pub(crate) const $table: &[Row] = &[$(
            (stringify!($name), $key, {
                #[cfg(target_os = "linux")]
                { names!($linux) }
                #[cfg(target_os = "macos")]
                { names!($mac) }
                #[cfg(target_os = "freebsd")]
                { names!($bsd) }
            }),
        )*];
        #[cfg(test)]
        const _: fn() = super::posix::config_probes::$test;
    };
    (-) => { None };
    ($n:literal) => { Some($n) };
}

names!(SC, "sysconf(3)", system_names, {
    // Name, key, Linux, macOS, and FreeBSD.
    AIO_LISTIO_MAX 23 => 23 42 42;
    AIO_MAX 24 => 24 43 43;
    AIO_PRIO_DELTA_MAX 25 => 25 44 44;
    ARG_MAX 0 => 0 1 1;
    ATEXIT_MAX 87 => 87 107 107;
    BC_BASE_MAX 36 => 36 9 9;
    BC_DIM_MAX 37 => 37 10 10;
    BC_SCALE_MAX 38 => 38 11 11;
    BC_STRING_MAX 39 => 39 12 12;
    CHILD_MAX 1 => 1 2 2;
    CLK_TCK 2 => 2 3 3;
    COLL_WEIGHTS_MAX 40 => 40 13 13;
    DELAYTIMER_MAX 26 => 26 45 45;
    EXPR_NEST_MAX 42 => 42 14 14;
    HOST_NAME_MAX 180 => 180 72 72;
    IOV_MAX 60 => 60 56 56;
    LINE_MAX 43 => 43 15 15;
    LOGIN_NAME_MAX 71 => 71 73 73;
    NGROUPS_MAX 3 => 3 4 4;
    MQ_OPEN_MAX 27 => 27 46 46;
    MQ_PRIO_MAX 28 => 28 75 75;
    OPEN_MAX 4 => 4 5 5;
    PAGESIZE 30 => 30 29 47;
    PTHREAD_DESTRUCTOR_ITERATIONS 73 => 73 85 85;
    PTHREAD_KEYS_MAX 74 => 74 86 86;
    PTHREAD_STACK_MIN 75 => 75 93 93;
    PTHREAD_THREADS_MAX 76 => 76 94 94;
    RE_DUP_MAX 44 => 44 16 16;
    RTSIG_MAX 31 => 31 48 48;
    SEM_NSEMS_MAX 32 => 32 49 49;
    SEM_VALUE_MAX 33 => 33 50 50;
    SIGQUEUE_MAX 34 => 34 51 51;
    STREAM_MAX 5 => 5 26 26;
    SYMLOOP_MAX 173 => 173 120 120;
    TIMER_MAX 35 => 35 52 52;
    TTY_NAME_MAX 72 => 72 101 101;
    TZNAME_MAX 6 => 6 27 27;
    GETGR_R_SIZE_MAX 69 => 69 70 70;
    GETPW_R_SIZE_MAX 70 => 70 71 71;
    NPROCESSORS_CONF 83 => 83 57 57;
    NPROCESSORS_ONLN 84 => 84 58 58;
    _PHYS_PAGES 85 => 85 200 121;
    _AVPHYS_PAGES 86 => 86 - -;
    _POSIX_ADVISORY_INFO 132 => 132 65 -;
    _POSIX_ASYNCHRONOUS_IO 12 => 12 28 28;
    _POSIX_BARRIERS 133 => 133 66 66;
    _POSIX_CLOCK_SELECTION 137 => 137 67 67;
    _POSIX_CPUTIME 138 => 138 68 68;
    _POSIX_FSYNC 15 => 15 38 38;
    _POSIX_IPV6 235 => 235 118 118;
    _POSIX_JOB_CONTROL 7 => 7 6 6;
    _POSIX_MAPPED_FILES 16 => 16 47 29;
    _POSIX_MEMLOCK 17 => 17 30 30;
    _POSIX_MEMLOCK_RANGE 18 => 18 31 31;
    _POSIX_MEMORY_PROTECTION 19 => 19 32 32;
    _POSIX_MESSAGE_PASSING 20 => 20 33 33;
    _POSIX_MONOTONIC_CLOCK 149 => 149 74 74;
    _POSIX_PRIORITIZED_IO 13 => 13 34 34;
    _POSIX_PRIORITY_SCHEDULING 10 => 10 35 35;
    _POSIX_RAW_SOCKETS 236 => 236 119 -;
    _POSIX_READER_WRITER_LOCKS 153 => 153 76 76;
    _POSIX_REALTIME_SIGNALS 9 => 9 36 36;
    _POSIX_REGEXP 155 => 155 77 77;
    _POSIX_SAVED_IDS 8 => 8 7 7;
    _POSIX_SEMAPHORES 21 => 21 37 37;
    _POSIX_SHARED_MEMORY_OBJECTS 22 => 22 39 39;
    _POSIX_SHELL 157 => 157 78 78;
    _POSIX_SPAWN 159 => 159 79 79;
    _POSIX_SPIN_LOCKS 154 => 154 80 80;
    _POSIX_SPORADIC_SERVER 160 => 160 81 81;
    _POSIX_SYNCHRONIZED_IO 14 => 14 40 40;
    _POSIX_THREAD_ATTR_STACKADDR 77 => 77 82 82;
    _POSIX_THREAD_ATTR_STACKSIZE 78 => 78 83 83;
    _POSIX_THREAD_CPUTIME 139 => 139 84 84;
    _POSIX_THREAD_PRIO_INHERIT 80 => 80 87 87;
    _POSIX_THREAD_PRIO_PROTECT 81 => 81 88 88;
    _POSIX_THREAD_PRIORITY_SCHEDULING 79 => 79 89 89;
    _POSIX_THREAD_PROCESS_SHARED 82 => 82 90 90;
    _POSIX_THREAD_ROBUST_PRIO_INHERIT 247 => 247 - -;
    _POSIX_THREAD_ROBUST_PRIO_PROTECT 248 => 248 - -;
    _POSIX_THREAD_SAFE_FUNCTIONS 68 => 68 91 91;
    _POSIX_THREAD_SPORADIC_SERVER 161 => 161 92 -;
    _POSIX_THREADS 67 => 67 96 96;
    _POSIX_TIMEOUTS 164 => 164 95 95;
    _POSIX_TIMERS 11 => 11 41 41;
    _POSIX_TYPED_MEMORY_OBJECTS 165 => 165 102 102;
    _POSIX_VERSION 29 => 29 8 8;
    _POSIX_V8_ILP32_OFF32 250 => - - -;
    _POSIX_V8_ILP32_OFFBIG 251 => - - -;
    _POSIX_V8_LP64_OFF64 252 => - - -;
    _POSIX_V8_LPBIG_OFFBIG 253 => - - -;
    _POSIX_V7_ILP32_OFF32 237 => 237 - -;
    _POSIX_V7_ILP32_OFFBIG 238 => 238 - -;
    _POSIX_V7_LP64_OFF64 239 => 239 - -;
    _POSIX_V7_LPBIG_OFFBIG 240 => 240 - -;
    _POSIX2_C_BIND 47 => 47 18 18;
    _POSIX2_C_DEV 48 => 48 19 19;
    _POSIX2_CHAR_TERM 95 => 95 20 20;
    _POSIX2_FORT_RUN 50 => 50 22 22;
    _POSIX2_LOCALEDEF 52 => 52 23 23;
    _POSIX2_SW_DEV 51 => 51 24 24;
    _POSIX2_UPE 97 => 97 25 25;
    _POSIX2_VERSION 46 => 46 17 17;
    _XOPEN_CRYPT 92 => 92 108 108;
    _XOPEN_ENH_I18N 93 => 93 109 109;
    _XOPEN_REALTIME 130 => 130 111 111;
    _XOPEN_REALTIME_THREADS 131 => 131 112 112;
    _XOPEN_SHM 94 => 94 113 113;
    _XOPEN_UNIX 91 => 91 115 115;
    _XOPEN_VERSION 89 => 89 116 -;
});

names!(PC, "pathconf(2) on macOS and FreeBSD, pathconf(3) on Linux", path_names, {
    // Name, key, Linux, macOS, and FreeBSD.
    FILESIZEBITS 13 => 13 18 12;
    LINK_MAX 0 => 0 1 1;
    MAX_CANON 1 => 1 2 2;
    MAX_INPUT 2 => 2 3 3;
    NAME_MAX 3 => 3 4 4;
    PATH_MAX 4 => 4 5 5;
    PIPE_BUF 5 => 5 6 6;
    POSIX2_SYMLINKS 20 => 20 15 -;
    POSIX_ALLOC_SIZE_MIN 18 => 18 16 10;
    POSIX_REC_INCR_XFER_SIZE 14 => 14 20 14;
    POSIX_REC_MAX_XFER_SIZE 15 => 15 21 15;
    POSIX_REC_MIN_XFER_SIZE 16 => 16 22 16;
    POSIX_REC_XFER_ALIGN 17 => 17 23 17;
    SYMLINK_MAX 19 => 19 24 18;
    TEXTDOMAIN_MAX 22 => - - -;
    _POSIX_ASYNC_IO 10 => 10 17 53;
    _POSIX_CHOWN_RESTRICTED 6 => 6 7 7;
    _POSIX_FALLOC 23 => - - -;
    _POSIX_NO_TRUNC 7 => 7 8 8;
    _POSIX_PRIO_IO 11 => 11 19 54;
    _POSIX_SYNC_IO 9 => 9 25 55;
    _POSIX_TIMESTAMP_RESOLUTION 21 => - - -;
    _POSIX_VDISABLE 8 => 8 9 9;
});

names!(CS, "confstr(3)", string_names, {
    // Name, key, Linux, macOS, and FreeBSD.
    PATH 0 => 0 1 1;
    POSIX_V8_ILP32_OFF32_CFLAGS 1160 => - - -;
    POSIX_V8_ILP32_OFF32_LDFLAGS 1161 => - - -;
    POSIX_V8_ILP32_OFF32_LIBS 1162 => - - -;
    POSIX_V8_ILP32_OFFBIG_CFLAGS 1164 => - - -;
    POSIX_V8_ILP32_OFFBIG_LDFLAGS 1165 => - - -;
    POSIX_V8_ILP32_OFFBIG_LIBS 1166 => - - -;
    POSIX_V8_LP64_OFF64_CFLAGS 1168 => - - -;
    POSIX_V8_LP64_OFF64_LDFLAGS 1169 => - - -;
    POSIX_V8_LP64_OFF64_LIBS 1170 => - - -;
    POSIX_V8_LPBIG_OFFBIG_CFLAGS 1172 => - - -;
    POSIX_V8_LPBIG_OFFBIG_LDFLAGS 1173 => - - -;
    POSIX_V8_LPBIG_OFFBIG_LIBS 1174 => - - -;
    POSIX_V8_THREADS_CFLAGS 1152 => - - -;
    POSIX_V8_THREADS_LDFLAGS 1153 => - - -;
    POSIX_V8_WIDTH_RESTRICTED_ENVS 1151 => - - -;
    V8_ENV 1150 => - - -;
    POSIX_V7_ILP32_OFF32_CFLAGS 1132 => 1132 - -;
    POSIX_V7_ILP32_OFF32_LDFLAGS 1133 => 1133 - -;
    POSIX_V7_ILP32_OFF32_LIBS 1134 => 1134 - -;
    POSIX_V7_ILP32_OFFBIG_CFLAGS 1136 => 1136 - -;
    POSIX_V7_ILP32_OFFBIG_LDFLAGS 1137 => 1137 - -;
    POSIX_V7_ILP32_OFFBIG_LIBS 1138 => 1138 - -;
    POSIX_V7_LP64_OFF64_CFLAGS 1140 => 1140 - -;
    POSIX_V7_LP64_OFF64_LDFLAGS 1141 => 1141 - -;
    POSIX_V7_LP64_OFF64_LIBS 1142 => 1142 - -;
    POSIX_V7_LPBIG_OFFBIG_CFLAGS 1144 => 1144 - -;
    POSIX_V7_LPBIG_OFFBIG_LDFLAGS 1145 => 1145 - -;
    POSIX_V7_LPBIG_OFFBIG_LIBS 1146 => 1146 - -;
    POSIX_V7_THREADS_CFLAGS 1154 => - - -;
    POSIX_V7_THREADS_LDFLAGS 1155 => - - -;
    POSIX_V7_WIDTH_RESTRICTED_ENVS 5 => 5 - -;
    V7_ENV 1149 => 1149 - -;
});
