use bu_diag::Diagnostics;
use bu_opt::Info;
use std::process::ExitCode;

const STATUS: u8 = bu_diag::FAILURE;
const HELP: &str = "Usage: false [ARG]...\n\
Return failure. Arguments are ignored unless a single --help or --version requests information.\n";

fn main() -> ExitCode {
    let diag = Diagnostics("false");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, bu_diag::FAILURE);
    }
    match bu_opt::information(std::env::args_os().skip(1)) {
        Some(Info::Help) => diag.help(HELP, STATUS),
        Some(Info::Version) => diag.version(env!("CARGO_PKG_VERSION"), STATUS),
        None => STATUS.into(),
    }
}
