#![forbid(unsafe_code)]
use bu_diag::{Diagnostics, TROUBLE};
use std::{io, process::ExitCode};
fn main() -> ExitCode {
    let diag = Diagnostics("bu-diag");
    match std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(|s| s.to_str())
    {
        Some("operand") => diag.operand("a b", "missing"),
        Some("usage") => diag.usage("invalid option -- 'x'", TROUBLE),
        Some("broken") => diag.finish(Err(io::ErrorKind::BrokenPipe.into()), 0),
        _ => unreachable!(),
    }
}
