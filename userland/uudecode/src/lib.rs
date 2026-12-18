#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    uuencode::run_with_args("uudecode", env!("CARGO_PKG_VERSION"), argv)
}
