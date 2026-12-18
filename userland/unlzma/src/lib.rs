#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    xz::run_with_args("unlzma", env!("CARGO_PKG_VERSION"), argv)
}
