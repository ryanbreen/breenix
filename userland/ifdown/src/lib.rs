#![forbid(unsafe_code)]
pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    ifup::dispatch(false, env!("CARGO_PKG_VERSION"), args)
}
