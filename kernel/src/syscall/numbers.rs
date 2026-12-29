//! The numbers of calls that `SyscallNumber` does not name, for both architectures (rust
//! libc 0.2.191, Linux SYS_*). `tests/syscall_again_structure.rs` holds them against
//! `scripts/metal/linux-calls.rs`, which makes each of these calls on Linux.

macro_rules! numbers {
    ($($name:ident = $x86_64:literal, $aarch64:literal;)*) => {
        $(pub const $name: u64 = if cfg!(target_arch = "x86_64") { $x86_64 } else { $aarch64 };)*
    };
}

// Each as x86-64 has it, and then as ARM64 has it.
numbers! {
    COPY_FILE_RANGE_SYSCALL_NUMBER = 326, 285;
    SPLICE_SYSCALL_NUMBER = 275, 76;
    TEE_SYSCALL_NUMBER = 276, 77;
    VMSPLICE_SYSCALL_NUMBER = 278, 75;
    PREADV2_SYSCALL_NUMBER = 327, 286;
    PWRITEV2_SYSCALL_NUMBER = 328, 287;
    SYNC_FILE_RANGE_SYSCALL_NUMBER = 277, 84;
    EPOLL_PWAIT2_SYSCALL_NUMBER = 441, 441;
    OPENAT2_SYSCALL_NUMBER = 437, 437;
    PIDFD_GETFD_SYSCALL_NUMBER = 438, 438;
    KCMP_SYSCALL_NUMBER = 312, 272;
    MLOCK2_SYSCALL_NUMBER = 325, 284;
    SETTIMEOFDAY_SYSCALL_NUMBER = 164, 170;
    CLOCK_ADJTIME_SYSCALL_NUMBER = 305, 266;
    IO_SETUP_SYSCALL_NUMBER = 206, 0;
    IO_DESTROY_SYSCALL_NUMBER = 207, 1;
    IO_GETEVENTS_SYSCALL_NUMBER = 208, 4;
    IO_SUBMIT_SYSCALL_NUMBER = 209, 2;
    IO_CANCEL_SYSCALL_NUMBER = 210, 3;
    IO_PGETEVENTS_SYSCALL_NUMBER = 333, 292;
}
