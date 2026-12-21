#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    nano::entry(argv, true, env!("CARGO_PKG_VERSION"))
}
