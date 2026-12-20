#![forbid(unsafe_code)]
pub mod live;
mod log;
mod options;
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(any(target_os = "macos", target_os = "freebsd"), path = "macos.rs")]
mod platform;
mod record;

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    record::main(argv)
}
