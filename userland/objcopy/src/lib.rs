#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_elf::edit::run(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        argv.skip(1),
    )
}
