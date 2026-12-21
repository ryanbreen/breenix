//! Breenix integration commands also used on Linux.

mod ipc;
pub mod klog;
mod mounts;
pub mod process;
mod sched;
pub mod timex;
pub mod vt;

#[cfg(target_arch = "x86_64")]
pub use bu_sys::cpu::cpuid;
pub use mounts::mounts_at;

#[cfg(any(target_os = "breenix", target_os = "linux"))]
fn os_error(libbreenix::error::Error::Os(errno): libbreenix::error::Error) -> std::io::Error {
    std::io::Error::from_raw_os_error(errno as i32)
}
