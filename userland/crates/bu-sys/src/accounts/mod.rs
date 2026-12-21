//! User and group accounts.

#[cfg(target_os = "breenix")]
mod breenix;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

mod lock;
pub use lock::lock_whole_file;

pub mod session;
