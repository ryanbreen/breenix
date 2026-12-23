#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    zdiff::run_with_args("bzdiff", env!("CARGO_PKG_VERSION"), argv)
}
