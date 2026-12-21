#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    zstd::run("zstdcat", env!("CARGO_PKG_VERSION"), argv)
}
