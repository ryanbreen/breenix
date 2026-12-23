#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    zless::run_with_args("bzmore", env!("CARGO_PKG_VERSION"), argv)
}
