#![forbid(unsafe_code)]

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bar::run(argv.skip(1))
}
