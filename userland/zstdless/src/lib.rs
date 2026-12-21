//! zstdless(1). less opens each file itself through an input preprocessor,
//! so a file that cannot be read is reported by zstd and then by less, as
//! the reference does (cases `missing`, `multi`, `multi-missing`, and
//! `stdin`). The preprocessor receives the name
//! as a quoted positional parameter rather than as shell source.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, process::CommandExt},
    process::{Command, ExitCode},
};

/// `|-` also decodes standard input. `-f` passes other data through.
const PREPROCESSOR: &str = "|-zstd -cdfq -- %s";

fn page(args: Vec<OsString>) -> io::Result<u8> {
    for arg in &args {
        if arg == "--" {
            break;
        }
        if arg == "-" || !arg.as_bytes().starts_with(b"-") {
            continue;
        }
        if arg == "--help" {
            writeln!(io::stdout(),"Usage: zstdless [LESS-OPTION ...] [--] [FILE ...]\nRead Zstandard data through less.")?;
            return Ok(0);
        }
        if arg == "--version" {
            writeln!(
                io::stdout(),
                "{}",
                bu_diag::version_line("zstdless", env!("CARGO_PKG_VERSION"))
            )?;
            return Ok(0);
        }
    }
    Err(Command::new("less")
        .env("LESSOPEN", PREPROCESSOR)
        .args(args)
        .exec())
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match page(argv.skip(1).collect()) {
        Ok(s) => s.into(),
        Err(e) => {
            eprintln!("zstdless: {e}");
            ExitCode::FAILURE
        }
    }
}
