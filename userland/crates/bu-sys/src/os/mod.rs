//! PU2-1 retains the existing libbreenix backend until the host selectors land.
//! The host safety guard routes this closure to the Linux container.
mod breenix;
pub(crate) use breenix::*;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::AT_SYMLINK_NOFOLLOW;
#[cfg(not(target_os = "macos"))]
pub(crate) const AT_SYMLINK_NOFOLLOW: i32 = fs::AT_SYMLINK_NOFOLLOW as i32;
