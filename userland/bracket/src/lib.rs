#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    test_expr::run_with_args(true, env!("CARGO_PKG_VERSION"), argv)
}
