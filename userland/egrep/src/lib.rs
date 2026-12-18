#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    grep::run_with_args("egrep", env!("CARGO_PKG_VERSION"), argv)
}
