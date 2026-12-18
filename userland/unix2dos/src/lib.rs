#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    dos2unix::run_with_args("unix2dos", env!("CARGO_PKG_VERSION"), argv)
}
