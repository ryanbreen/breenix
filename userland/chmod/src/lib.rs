pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    chown::run_with_args("chmod", argv)
}
