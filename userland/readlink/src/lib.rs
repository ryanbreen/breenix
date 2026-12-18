pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    realpath::run_with_args("readlink", argv)
}
