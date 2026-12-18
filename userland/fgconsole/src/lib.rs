pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    chvt::run_with_args("fgconsole", argv)
}
