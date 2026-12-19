#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    cksum::run_with_args("sha256sum", env!("CARGO_PKG_VERSION"), argv)
}
