#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_archive::zip::run_with_args(env!("CARGO_PKG_VERSION"), argv)
}
