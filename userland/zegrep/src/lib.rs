pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    zgrep::run_with_args("zegrep", argv)
}
