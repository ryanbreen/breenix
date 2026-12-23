//! unicode_stop(1): take the console on standard input out of UTF-8 mode, the
//! keyboard back to K_XLATE and the output to its default character set. A
//! terminal that is not a virtual console is left alone.
#![forbid(unsafe_code)]
use bu_keyboard::{keyboard_stdin, unicode};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "unicode_stop";
const HELP: &str = "Usage: unicode_stop
Take the virtual console on standard input out of UTF-8 mode, undoing
unicode_start. Another kind of terminal is left alone.

  -h, --help     show this help
  -V, --version  show the version";

fn failed(message: impl std::fmt::Display) -> ExitCode {
    let _ = writeln!(io::stderr(), "{NAME}: {message}");
    ExitCode::FAILURE
}

fn printed(result: io::Result<()>) -> ExitCode {
    result.map_or_else(|e| failed(bu_diag::file_error(&e)), |()| ExitCode::SUCCESS)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    // Any other operand is ignored, as the reference ignores it.
    match args.as_slice() {
        [only] if only == "--help" || only == "-h" => {
            return printed(bu_diag::stdout(|out| writeln!(out, "{HELP}")));
        }
        [only] if only == "--version" || only == "-V" => {
            return printed(bu_diag::print_version(NAME, env!("CARGO_PKG_VERSION")));
        }
        _ => {}
    }
    let terminal = unicode::terminal();
    if !terminal.as_deref().is_some_and(unicode::is_console) {
        let skipped = unicode::skipped(NAME, terminal.as_deref());
        return printed(bu_diag::stdout(|out| writeln!(out, "{skipped}")));
    }
    match keyboard_stdin() {
        Ok(console) => printed(unicode::switch(&console, false)),
        Err(e) => failed(e),
    }
}
