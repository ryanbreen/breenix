#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    id::run_with_args("groups", env!("CARGO_PKG_VERSION"), argv)
}
