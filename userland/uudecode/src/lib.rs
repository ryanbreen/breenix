pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    uuencode::run_with_args("uudecode", argv)
}
