#[cfg(target_os = "breenix")]
mod breenix;
#[cfg(target_os = "breenix")]
pub(crate) use breenix::signal;
#[cfg(target_os = "breenix")]
pub(crate) use breenix::signal::{SA_SIGINFO, SIG_DFL, SIG_IGN};
#[cfg(target_os = "breenix")]
pub(crate) use breenix::{
    attributes, filesystem, fs, native_attributes, native_time, status, timestamp, tty,
    AT_SYMLINK_NOFOLLOW, EBADF, ESRCH, F_GETFD, F_GETFL, F_SETFL, LOCK_EX, LOCK_NB,
};

#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
#[macro_use]
mod table;
#[cfg(not(target_os = "breenix"))]
pub(crate) mod config;

#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(target_os = "freebsd", path = "freebsd.rs")]
pub(crate) mod abi;
#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
pub(crate) use abi as fs;
#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
pub(crate) use abi::{
    EBADF, ESRCH, F_GETFD, F_GETFL, F_SETFL, LOCK_EX, LOCK_NB, SA_SIGINFO, SIG_DFL, SIG_IGN,
};
#[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
pub(crate) mod posix;
