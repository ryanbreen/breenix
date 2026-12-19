#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    hexdump::run_with_args("hd", env!("CARGO_PKG_VERSION"), argv)
}
