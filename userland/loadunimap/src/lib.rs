//! loadunimap(8): load the console's Unicode map, the table from characters to
//! the positions of their glyphs in the font, with PIO_UNIMAP
//! (ioctl_console(2)); -o saves the map in use first, read with GIO_UNIMAP.
//! The console is looked up before any file. bu-psf reads the map's text;
//! what kbd's loadunimap does with each form is recorded in suite/README.md.
#![forbid(unsafe_code)]
use bu_keyboard::front::{last, Front, CONSOLE, HELP, VERSION};
use bu_opt::{Arg, Spec};
use bu_psf::text::{parse, Dialect};
use bu_sys::console;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fmt::Write as _,
    fs::File,
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::ExitCode,
};

const FRONT: Front = Front {
    name: "loadunimap",
    version: env!("CARGO_PKG_VERSION"),
    help: "Usage: loadunimap [-C DEVICE] [-o FILE] [MAP]
Load the console's Unicode map, the table from characters to the glyphs of
its font, from MAP: a file, or the name of one in /usr/share/unimaps, with
or without its .uni.

  -o, --output=FILE     save the map in use to FILE first
  -C, --console=DEVICE  use this console
  -h, --help            show this help
  -V, --version         show the version",
};
const OPTIONS: &[Spec] = &[
    Spec::new("output", Some('o'), Arg::Required),
    CONSOLE,
    HELP,
    VERSION,
];

/// Where maps named without a slash are looked up.
const MAPS: &str = "/usr/share/unimaps";
const SUFFIX: &str = ".uni";
/// The positions a console font has at most.
const POSITIONS: u32 = console::GLYPHS_MAX as u32;

// sysexits(3)'s EX_DATAERR and EX_NOINPUT.
const DATA: u8 = 65;
const NO_INPUT: u8 = 66;

/// The console requests loadunimap makes. A pair is a character and a
/// position.
trait Screen {
    fn map(&self) -> io::Result<Vec<[u16; 2]>>;
    fn load(&self, pairs: &[[u16; 2]]) -> io::Result<()>;
}

impl Screen for File {
    fn map(&self) -> io::Result<Vec<[u16; 2]>> {
        console::unicode_map(self)
    }
    fn load(&self, pairs: &[[u16; 2]]) -> io::Result<()> {
        console::set_unicode_map(self, pairs)
    }
}

/// The files MAP may name, in the order they are tried.
fn candidates(map: &OsStr) -> Vec<OsString> {
    let with = |start: &[u8], end: &[u8]| OsString::from_vec([start, map.as_bytes(), end].concat());
    if map.as_bytes().contains(&b'/') {
        return vec![map.to_owned(), with(b"", SUFFIX.as_bytes())];
    }
    let maps = format!("{MAPS}/");
    vec![
        map.to_owned(),
        with(maps.as_bytes(), b""),
        with(maps.as_bytes(), SUFFIX.as_bytes()),
    ]
}

/// A map as text that loadunimap reads.
fn text(pairs: &[[u16; 2]]) -> String {
    let mut out = String::new();
    for [character, position] in pairs {
        let _ = writeln!(out, "0x{position:02x}\tU+{character:04x}");
    }
    out
}

/// Save the map in use to `output`, then load `map`. Messages go to `err`
/// after "loadunimap: "; the result is the exit status.
fn run(
    screen: &impl Screen,
    output: Option<&OsStr>,
    map: Option<&OsStr>,
    err: &mut impl Write,
) -> u8 {
    let mut say = |message: std::fmt::Arguments<'_>| {
        let _ = writeln!(err, "loadunimap: {message}");
    };
    let reason = |e: &io::Error| bu_diag::file_error(e);
    if let Some(output) = output {
        let pairs = match screen.map() {
            Ok(pairs) => pairs,
            Err(e) => {
                say(format_args!("ioctl(GIO_UNIMAP): {}", reason(&e)));
                return 1;
            }
        };
        if let Err(e) = std::fs::write(output, text(&pairs)) {
            let name = output.to_string_lossy();
            say(format_args!("Unable to open file: {name}: {}", reason(&e)));
            return DATA;
        }
    }
    let Some(map) = map else {
        return 0;
    };
    let mut found = Err(io::Error::from(io::ErrorKind::NotFound));
    for path in candidates(map) {
        found = std::fs::read(Path::new(&path)).map(|bytes| (path, bytes));
        if !matches!(&found, Err(e) if e.kind() == io::ErrorKind::NotFound) {
            break;
        }
    }
    let (path, bytes) = match found {
        Ok(found) => found,
        Err(e) => {
            let name = map.to_string_lossy();
            say(format_args!(
                "unable to find unimap: {name}: {}",
                reason(&e)
            ));
            return NO_INPUT;
        }
    };
    let name = path.to_string_lossy();
    let entries = parse(&bytes, POSITIONS, Dialect::Map, |rest| {
        let rest = String::from_utf8_lossy(rest);
        say(format_args!("{name}: trailing junk ({rest}) ignored"));
    });
    let entries = match entries {
        Ok(entries) => entries,
        Err(fault) => {
            say(format_args!("{name}: {fault}"));
            return DATA;
        }
    };
    // Each character has one position, and the last line that names it wins.
    let pairs: BTreeMap<u16, u16> = entries
        .into_iter()
        .map(|(position, entry)| (entry[0] as u16, position as u16))
        .collect();
    if pairs.is_empty() {
        say(format_args!("not loading empty unimap"));
        return 0;
    }
    let pairs: Vec<[u16; 2]> = pairs.into_iter().map(|(c, p)| [c, p]).collect();
    if let Err(e) = screen.load(&pairs) {
        say(format_args!("ioctl(PIO_UNIMAP): {}", reason(&e)));
        return 1;
    }
    0
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let start = || {
        let parsed = FRONT.options(OPTIONS, &args)?;
        let output = last(&parsed, "output");
        if parsed.operands.len() > 1 || (output.is_none() && parsed.operands.is_empty()) {
            return Err(FRONT.usage());
        }
        let console = FRONT.console(last(&parsed, "console"))?;
        let map = parsed.operands.first().copied();
        let status = run(&console.0, output, map, &mut io::stderr().lock());
        Ok(ExitCode::from(status))
    };
    start().unwrap_or_else(|status| status)
}

#[cfg(test)]
mod tests;
