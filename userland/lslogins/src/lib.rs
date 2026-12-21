#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_shadow::main("lslogins", env!("CARGO_PKG_VERSION"), argv)
}
