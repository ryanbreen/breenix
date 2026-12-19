#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::Info;
use std::process::ExitCode;

const STATUS: u8 = bu_diag::SUCCESS;
const HELP: &str = "Usage: true [ARG]...\n\
Return success. Arguments are ignored unless a single --help or --version requests information.\n";

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("true");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, bu_diag::FAILURE);
    }
    match bu_opt::information(argv.skip(1)) {
        Some(Info::Help) => diag.report_help(HELP, STATUS),
        Some(Info::Version) => diag.report_version(env!("CARGO_PKG_VERSION"), STATUS),
        None => STATUS.into(),
    }
}
