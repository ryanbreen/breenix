pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    xz::run_with_args("lzcat", argv)
}
