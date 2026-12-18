#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    cp::run_with_args("install", env!("CARGO_PKG_VERSION"), argv)
}
