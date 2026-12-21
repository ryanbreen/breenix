#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_terminfo::command("captoinfo", env!("CARGO_PKG_VERSION"), argv)
}
