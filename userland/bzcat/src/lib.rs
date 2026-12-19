#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bzip2::run_with_args("bzcat", env!("CARGO_PKG_VERSION"), argv)
}
