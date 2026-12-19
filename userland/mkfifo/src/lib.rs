#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    mknod::run_with_args("mkfifo", env!("CARGO_PKG_VERSION"), argv)
}
