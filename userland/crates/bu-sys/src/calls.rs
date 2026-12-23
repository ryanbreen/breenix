//! System calls that neither std nor libbreenix wraps, made by number.
//!
//! Linux makes them through the C library's syscall(2), and Breenix, which
//! takes Linux's numbers, through libbreenix. macOS and FreeBSD number their
//! calls differently and lack every one named here, so `call` answers ENOSYS
//! there without making a call, and `ioctl` answers ENOTTY, as Linux does for
//! a file that lacks the request.
//!
//! The numbers are the rust-lang libc crate's `SYS_*` constants for Linux on
//! x86_64 and aarch64.
use std::io;

#[cfg(all(any(target_os = "linux", target_os = "breenix"), target_arch = "x86_64"))]
pub(crate) mod number {
    pub const IOCTL: usize = 16;
    pub const SOCKET: usize = 41;
    pub const WAIT4: usize = 61;
    pub const PTRACE: usize = 101;
    pub const GETGROUPS: usize = 115;
    pub const GETRESUID: usize = 118;
    pub const GETRESGID: usize = 120;
    pub const CAPGET: usize = 125;
    pub const CAPSET: usize = 126;
    pub const FSTATFS: usize = 138;
    pub const PRCTL: usize = 157;
    pub const SWAPON: usize = 167;
    pub const SWAPOFF: usize = 168;
    pub const UNSHARE: usize = 272;
    pub const SETNS: usize = 308;
    pub const SECCOMP: usize = 317;
}

/// aarch64's numbers. The architectures this crate does not run on, which
/// only `cargo check` reaches, share them.
#[cfg(not(all(any(target_os = "linux", target_os = "breenix"), target_arch = "x86_64")))]
pub(crate) mod number {
    pub const IOCTL: usize = 29;
    pub const FSTATFS: usize = 44;
    pub const CAPGET: usize = 90;
    pub const CAPSET: usize = 91;
    pub const UNSHARE: usize = 97;
    pub const PTRACE: usize = 117;
    pub const GETRESUID: usize = 148;
    pub const GETRESGID: usize = 150;
    pub const GETGROUPS: usize = 158;
    pub const PRCTL: usize = 167;
    pub const SOCKET: usize = 198;
    pub const SWAPON: usize = 224;
    pub const SWAPOFF: usize = 225;
    pub const WAIT4: usize = 260;
    pub const SETNS: usize = 268;
    pub const SECCOMP: usize = 277;
}

/// The calls added since both architectures share one table.
pub(crate) mod shared {
    pub const PIDFD_OPEN: usize = 434;
    pub const PIDFD_GETFD: usize = 438;
    pub const LANDLOCK_CREATE_RULESET: usize = 444;
    pub const LANDLOCK_ADD_RULE: usize = 445;
    pub const LANDLOCK_RESTRICT_SELF: usize = 446;
}

/// ENOSYS on macOS and FreeBSD (intro(2)).
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
const ENOSYS: i32 = 78;

/// Make one system call, with unused arguments zero.
///
/// # Safety
///
/// Every pointer among the arguments must be valid for what the call does
/// with it, and the call must not break an invariant of the running program.
#[cfg(target_os = "linux")]
pub(crate) unsafe fn call(number: usize, args: [usize; 6]) -> io::Result<usize> {
    extern "C" {
        fn syscall(number: std::ffi::c_long, ...) -> std::ffi::c_long;
    }
    let [a, b, c, d, e, f] = args;
    // SAFETY: the caller vouches for the arguments. A call that takes fewer
    // ignores the rest.
    let result = unsafe { syscall(number as std::ffi::c_long, a, b, c, d, e, f) };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(result as usize)
}

/// # Safety
///
/// As for the Linux backend.
#[cfg(target_os = "breenix")]
pub(crate) unsafe fn call(number: usize, args: [usize; 6]) -> io::Result<usize> {
    let [a, b, c, d, e, f] = args.map(|arg| arg as u64);
    // SAFETY: the caller vouches for the arguments. A call that takes fewer
    // ignores the rest.
    let result = unsafe { libbreenix::syscall::raw::syscall6(number as u64, a, b, c, d, e, f) } as i64;
    if (-4095..0).contains(&result) {
        return Err(io::Error::from_raw_os_error(-result as i32));
    }
    Ok(result as usize)
}

/// # Safety
///
/// Nothing: this backend makes no call.
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
pub(crate) unsafe fn call(_: usize, _: [usize; 6]) -> io::Result<usize> {
    Err(io::Error::from_raw_os_error(ENOSYS))
}

/// Make one ioctl(2) request.
///
/// # Safety
///
/// `argument` must be what the request takes: an integer, or a pointer to a
/// live record that the kernel may read, and write when the request says so.
pub(crate) unsafe fn ioctl(file: std::os::fd::BorrowedFd<'_>, request: usize, argument: usize) -> io::Result<usize> {
    use std::os::fd::AsRawFd;
    if cfg!(not(any(target_os = "linux", target_os = "breenix"))) {
        return Err(io::Error::from_raw_os_error(crate::errno::ENOTTY));
    }
    // SAFETY: the caller vouches for the argument, and the descriptor is live.
    unsafe { call(number::IOCTL, [file.as_raw_fd() as usize, request, argument, 0, 0, 0]) }
}
