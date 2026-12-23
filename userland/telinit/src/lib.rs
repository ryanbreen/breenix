#![forbid(unsafe_code)]
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    let mut argv = argv.peekable();
    let program = argv.next();
    if argv.peek().is_some_and(|arg| arg == "--version") {
        return bu_diag::Diagnostics("telinit").version(env!("CARGO_PKG_VERSION"), 0);
    }
    let argv = program.into_iter().chain(argv);
    bu_initctl::client("telinit", argv)
}
