#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    hostname::nis("nisdomainname", env!("CARGO_PKG_VERSION"), argv)
}
