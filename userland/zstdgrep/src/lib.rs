#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    zgrep::run_with_args("zstdgrep", env!("CARGO_PKG_VERSION"), argv)
}
