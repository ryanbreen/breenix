pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    gzip::run_with_args("uncompress", argv)
}
