pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    hexdump::run_with_args("hd", argv)
}
