#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    ls::run_with_args("vdir", env!("CARGO_PKG_VERSION"), argv)
}
