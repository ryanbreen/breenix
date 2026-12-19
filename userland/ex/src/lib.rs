#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    vi::run_with_args("ex", env!("CARGO_PKG_VERSION"), argv)
}
