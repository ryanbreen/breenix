use bu_diag::{Diagnostics, TROUBLE};
use std::{io, process::ExitCode};
fn main() -> ExitCode {
    let diag = Diagnostics("bu-diag");
    match std::env::args().nth(1).as_deref() {
        Some("operand") => diag.operand("a b", "missing"),
        Some("usage") => diag.usage("invalid option -- 'x'", TROUBLE),
        Some("broken") => diag.finish(Err(io::ErrorKind::BrokenPipe.into()), 0),
        _ => unreachable!(),
    }
}
