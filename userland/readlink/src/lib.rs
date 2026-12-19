#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    realpath::run_with_args("readlink", env!("CARGO_PKG_VERSION"), argv)
}
