#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    basenc::run_with_args("base32", env!("CARGO_PKG_VERSION"), argv)
}
