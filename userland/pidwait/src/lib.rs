#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    pgrep::run_with_args("pidwait", env!("CARGO_PKG_VERSION"), argv)
}
