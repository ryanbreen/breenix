#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_activity::main(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"), argv)
}
