#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    gzip::run_with_args("gunzip", env!("CARGO_PKG_VERSION"), argv)
}
