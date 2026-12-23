#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    xzdec::run_with_args("lzmadec", env!("CARGO_PKG_VERSION"), argv)
}
