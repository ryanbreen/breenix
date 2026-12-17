#[cfg(any(target_os = "breenix", target_os = "linux"))]
mod breenix;
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub(crate) use breenix::*;

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
#[macro_use]
mod table;

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(target_os = "freebsd", path = "freebsd.rs")]
pub(crate) mod abi;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub(crate) use abi as fs;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub(crate) use abi::{EBADF, ESRCH, F_GETFD, F_GETFL, F_SETFL, LOCK_EX, LOCK_NB};
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub(crate) mod posix;
