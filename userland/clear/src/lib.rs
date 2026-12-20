//! Clear the display and, unless -x is given, scrollback.
#![forbid(unsafe_code)]

use std::io::{self, Write};

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    use std::process::Termination;
    run(argv).report()
}

fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> io::Result<()> {
    let args = argv.skip(1);
    let mut keep_scrollback = false;
    let mut stdout = io::stdout().lock();
    for arg in args {
        if arg == "-V" || arg == "--version" {
            return writeln!(
                stdout,
                "{}",
                bu_diag::version_line("clear", env!("CARGO_PKG_VERSION"))
            );
        }
        keep_scrollback |= arg == "-x";
    }
    stdout.write_all(sequence(keep_scrollback))?;
    stdout.flush()
}

/// Breenix's display erase and optional scrollback erase.
pub fn sequence(keep_scrollback: bool) -> &'static [u8] {
    if keep_scrollback {
        b"\x1b[H\x1b[2J"
    } else {
        b"\x1b[H\x1b[2J\x1b[3J"
    }
}
