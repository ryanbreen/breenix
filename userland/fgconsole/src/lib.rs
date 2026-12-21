#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    chvt::run_with_args("fgconsole", env!("CARGO_PKG_VERSION"), argv)
}
