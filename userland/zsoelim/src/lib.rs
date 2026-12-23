//! zsoelim(1): replace `.so` requests with the files they name, which may be
//! compressed.
#![forbid(unsafe_code)]
use bu_man::{
    command::{Command, Values},
    page,
    soelim::Expander,
};
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

const NAME: &str = "zsoelim";
const COMMAND: Command = Command {
    name: NAME,
    version: env!("CARGO_PKG_VERSION"),
    synopsis: "zsoelim [OPTION...] [FILE...]",
    help: "\
Copy each FILE, or standard input, with every .so request replaced by the
contents of the file it names. Either file may be compressed.

  -C, --compatible   accepted for compatibility
  -d, --debug        name each file read on standard error
  -?, -h, --help     show this help and exit
      --usage        show the synopsis and exit
  -V, --version      show the version and exit
",
    options: &[
        Spec::new("compatible", Some('C'), Flag),
        Spec::new("debug", Some('d'), Flag),
        Spec::new("help", Some('?'), Flag),
        Spec::short_only("help", 'h'),
        Spec::new("usage", None, Flag),
        Spec::new("version", Some('V'), Flag),
    ],
};

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut parsed = match COMMAND.parse(&args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    if parsed.operands.is_empty() {
        parsed.operands.push(OsStr::new("-"));
    }
    let expander = Expander {
        command: NAME,
        root: PathBuf::new(),
    };
    let mut status = ExitCode::SUCCESS;
    for name in &parsed.operands {
        if parsed.has("debug") {
            let _ = writeln!(io::stderr(), "opening {}", name.display());
        }
        let text = if *name == "-" {
            page::decompress(io::stdin().lock(), None)
        } else {
            expander.open(name)
        };
        let text = match text {
            Ok(text) => text,
            Err(e) => {
                expander.cannot_open(name, &e);
                // The reference passes over a missing file, and stops at one
                // it may not read.
                if e.kind() != io::ErrorKind::NotFound {
                    status = 2.into();
                }
                continue;
            }
        };
        let mut out = Vec::new();
        let result = expander.expand(name, &text, &mut out);
        if io::stdout().write_all(&out).is_err() {
            return ExitCode::FAILURE;
        }
        if result.is_err() {
            return 2.into();
        }
    }
    status
}
