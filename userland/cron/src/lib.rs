pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    let mut argv = argv.peekable();
    let program = argv.next();
    if argv
        .peek()
        .is_some_and(|arg| arg == "--version" || arg == "-V")
    {
        return bu_diag::Diagnostics("cron").version(env!("CARGO_PKG_VERSION"), 0);
    }
    let argv = program.into_iter().chain(argv);
    crond::cron(argv)
}
