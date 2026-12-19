#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_pager::run_with_args(bu_pager::Mode::More, env!("CARGO_PKG_VERSION"), argv)
}
