//! unicode_start(1): put the console on standard input in UTF-8 mode, its
//! keyboard and its output, and load a font. A terminal that is not a virtual
//! console is left alone. setfont(8)'s own code loads the font.
#![forbid(unsafe_code)]
use bu_keyboard::{keyboard_stdin, unicode};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "unicode_start";
/// sysexits(3)'s EX_USAGE.
const USAGE: u8 = 64;
const SYNOPSIS: &str = "usage: unicode_start [font [unicode map]]";
const HELP: &str = "Usage: unicode_start [FONT [MAP]]
Put the virtual console on standard input in UTF-8 mode: its keyboard sends
UTF-8, and it reads UTF-8. Another kind of terminal is left alone.

FONT is a console font to load, and MAP a Unicode map for it, as setfont's
FONT and -u MAP are.

  -h, --help     show this help
  -V, --version  show the version";

fn failed(message: impl std::fmt::Display) -> ExitCode {
    let _ = writeln!(io::stderr(), "{message}");
    ExitCode::FAILURE
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let printed = match args.as_slice() {
        [only] if only == "--help" || only == "-h" => {
            Some(bu_diag::stdout(|out| writeln!(out, "{HELP}")))
        }
        [only] if only == "--version" || only == "-V" => {
            Some(bu_diag::print_version(NAME, env!("CARGO_PKG_VERSION")))
        }
        _ => None,
    };
    if let Some(result) = printed {
        return result.map_or_else(|e| failed(format!("{NAME}: {e}")), |()| ExitCode::SUCCESS);
    }
    let terminal = unicode::terminal().filter(|name| unicode::is_console(name));
    let Some(terminal) = terminal else {
        let skipped = unicode::skipped(NAME, unicode::terminal().as_deref());
        let _ = writeln!(io::stderr(), "{skipped}");
        return ExitCode::SUCCESS;
    };
    if args.len() > 2 {
        let _ = writeln!(io::stderr(), "{SYNOPSIS}");
        return ExitCode::from(USAGE);
    }
    let Ok(console) = keyboard_stdin() else {
        return failed("Won't set unicode mode: not a VT.");
    };
    if let Err(e) = unicode::switch(&console, true) {
        return failed(format!("{NAME}: {}", bu_diag::file_error(&e)));
    }
    let mut args = args.into_iter();
    let Some(font) = args.next() else {
        return ExitCode::SUCCESS;
    };
    let mut words: Vec<OsString> = vec!["setfont".into(), "-C".into(), terminal];
    if let Some(map) = args.next() {
        words.extend(["-u".into(), map]);
    }
    words.extend(["--".into(), font]);
    setfont::main(words.into_iter())
}
