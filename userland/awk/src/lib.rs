pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    gawk::run_with_args(argv)
}
