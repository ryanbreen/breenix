#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    reboot::run("poweroff", env!("CARGO_PKG_VERSION"), argv)
}
