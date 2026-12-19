#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    gzip::run_with_args("uncompress", env!("CARGO_PKG_VERSION"), argv)
}
