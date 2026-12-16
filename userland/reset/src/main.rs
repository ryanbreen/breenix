fn main() -> std::process::ExitCode {
    if std::env::args_os().skip(1).any(|s| s == "-V") {
        return bu_diag::Diagnostics("reset").version(env!("CARGO_PKG_VERSION"), 0);
    }
    // An explicit terminal type uses the same descriptor probing as tput reset.
    if std::env::args_os().nth(1).is_some() {
        if let Err((status, reason)) = reset::initialize(true) {
            return bu_diag::Diagnostics("reset").error(reason, status);
        }
        return bu_diag::Diagnostics("reset").finish(
            bu_io::stdout(|out| {
                use std::io::Write;
                out.write_all(reset::RIS)
            }),
            0,
        );
    }
    if let Err(error) = reset::restore() {
        eprintln!("reset: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
