//! mapscrn(8): load the console's screen map, the table that turns the bytes
//! a program writes into the characters the console shows. A direct map goes
//! in with PIO_SCRNMAP (Breenix's K59), a map to Unicode with PIO_UNISCRNMAP;
//! -o saves the map in use first, read with GIO_SCRNMAP and GIO_UNISCRNMAP.
//! The console is looked up before anything else, as the reference does.
//!
//! A map file of exactly 256 bytes is a direct map, one of exactly 512 bytes
//! a map to Unicode (256 little-endian 16-bit values), and any other file a
//! text map: lines of two columns, the byte and what it shows. How the
//! reference reads each form and words each error is recorded in
//! suite/README.md; the parser below follows those observations.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use bu_sys::console::{self, SCREEN_MAP};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const USAGE: u8 = 64;
/// sysexits(3)'s EX_DATAERR, the reference's status for a file it cannot
/// find or write.
const DATA: u8 = 65;
const HELP: &str = "Usage: mapscrn [-o FILE] [-C DEVICE] [MAP-FILE]
Load the console's screen map from MAP-FILE, the table that turns each byte
written to the console into the character shown: 256 bytes, 512 bytes of
Unicode values, or lines of two columns, the byte and its character.

  -o, --output=FILE     save the map in use to FILE first
  -C, --console=DEVICE  use this console
  -h, --help            show this help
  -V, --version         show the version";

const OPTIONS: &[Spec] = &[
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("console", Some('C'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

/// The Unicode value the console gives byte `i` when no map names it: the
/// range Linux reserves for direct-to-font characters, ioctl_kd(2).
const DIRECT: u16 = 0xf000;

/// A screen map, as the console takes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Map {
    Direct(Box<[u8; SCREEN_MAP]>),
    Unicode(Box<[u16; SCREEN_MAP]>),
}

/// A map file's text could not be read: the line (from 1) at fault.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unreadable(pub usize);

/// One column of a text map: its value, and whether it was written as U+.
fn value(token: &[u8]) -> Option<(u32, bool)> {
    if let Some(digits) = token
        .strip_prefix(b"U+")
        .or_else(|| token.strip_prefix(b"u+"))
    {
        return number(digits, 16).map(|v| (v, true));
    }
    if let Some(inner) = token.strip_prefix(b"'").and_then(|t| t.strip_suffix(b"'")) {
        let text = std::str::from_utf8(inner).ok()?;
        let mut chars = text.chars();
        let c = chars.next()?;
        return chars.next().is_none().then_some((u32::from(c), false));
    }
    let (digits, radix) = match token {
        [b'0', b'x' | b'X', rest @ ..] => (rest, 16),
        [b'0', rest @ ..] if !rest.is_empty() => (rest, 8),
        _ => (token, 10),
    };
    number(digits, radix).map(|v| (v, false))
}

fn number(digits: &[u8], radix: u32) -> Option<u32> {
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0u32, |n, &b| {
        let d = (b as char).to_digit(radix)?;
        n.checked_mul(radix)?.checked_add(d)
    })
}

/// The columns of one line: white space separates them, a quoted character
/// is one column even when it is a space, and a column that starts with #
/// begins a comment.
fn columns(line: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < line.len() {
        if line[at].is_ascii_whitespace() {
            at += 1;
            continue;
        }
        if line[at] == b'#' {
            break;
        }
        let start = at;
        if line[at] == b'\'' {
            if let Some(close) = line[at + 1..].iter().skip(1).position(|&b| b == b'\'') {
                at += close + 3;
                out.push(&line[start..at]);
                continue;
            }
        }
        while at < line.len() && !line[at].is_ascii_whitespace() {
            at += 1;
        }
        out.push(&line[start..at]);
    }
    out
}

/// Read a text map. A line of fewer than two columns is skipped and columns
/// after the second are ignored, as the reference does; a value over 255 or
/// written as U+, in either column, makes the whole map a map to Unicode.
pub fn text(input: &[u8]) -> Result<Map, Unreadable> {
    let mut pairs = Vec::new();
    let mut unicode = false;
    for (n, line) in input.split(|&b| b == b'\n').enumerate() {
        let columns = columns(line);
        let [index, target, ..] = columns[..] else {
            continue;
        };
        let fault = Unreadable(n + 1);
        let (index, index_unicode) = value(index).filter(|&(v, _)| v < 256).ok_or(fault)?;
        let (target, target_unicode) = value(target).filter(|&(v, _)| v <= 0xffff).ok_or(fault)?;
        unicode |= index_unicode || target_unicode || target > 0xff;
        pairs.push((index as usize, target as u16));
    }
    Ok(if unicode {
        let mut map: [u16; SCREEN_MAP] = std::array::from_fn(|i| DIRECT + i as u16);
        for (i, v) in pairs {
            map[i] = v;
        }
        Map::Unicode(Box::new(map))
    } else {
        let mut map: [u8; SCREEN_MAP] = std::array::from_fn(|i| i as u8);
        for (i, v) in pairs {
            map[i] = v as u8;
        }
        Map::Direct(Box::new(map))
    })
}

/// Read a map file's bytes in whichever form their length names.
pub fn parse(bytes: &[u8]) -> Result<Map, Unreadable> {
    match bytes.len() {
        SCREEN_MAP => Ok(Map::Direct(Box::new(bytes.try_into().expect("256 bytes")))),
        512 => Ok(Map::Unicode(Box::new(std::array::from_fn(|i| {
            u16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]])
        })))),
        _ => text(bytes),
    }
}

/// What -o writes: the direct map while every Unicode value is a direct
/// one (or the Unicode map cannot be read), otherwise the Unicode map.
pub fn saved(direct: &[u8; SCREEN_MAP], unicode: Option<&[u16; SCREEN_MAP]>) -> Vec<u8> {
    match unicode {
        Some(map) if map.iter().any(|&v| v & 0xff00 != DIRECT) => {
            map.iter().flat_map(|v| v.to_le_bytes()).collect()
        }
        _ => direct.to_vec(),
    }
}

/// The console requests mapscrn makes.
pub trait Screen {
    fn direct(&self) -> io::Result<[u8; SCREEN_MAP]>;
    fn unicode(&self) -> io::Result<[u16; SCREEN_MAP]>;
    fn load(&self, map: &Map) -> io::Result<()>;
}

impl Screen for File {
    fn direct(&self) -> io::Result<[u8; SCREEN_MAP]> {
        console::screen_map(self)
    }
    fn unicode(&self) -> io::Result<[u16; SCREEN_MAP]> {
        console::unicode_screen_map(self)
    }
    fn load(&self, map: &Map) -> io::Result<()> {
        match map {
            Map::Direct(map) => console::set_screen_map(self, map),
            Map::Unicode(map) => console::set_unicode_screen_map(self, map),
        }
    }
}

fn name(path: &OsStr) -> String {
    String::from_utf8_lossy(path.as_bytes()).into_owned()
}

/// Save the map in use to `output`, then load `map`. Messages go to `err`
/// after "mapscrn: "; the result is the exit status.
pub fn run(
    screen: &impl Screen,
    output: Option<&OsStr>,
    map: Option<&OsStr>,
    err: &mut impl Write,
) -> u8 {
    if let Some(output) = output {
        let direct = match screen.direct() {
            Ok(direct) => direct,
            Err(e) => {
                let _ = writeln!(
                    err,
                    "mapscrn: ioctl(GIO_SCRNMAP): {}",
                    bu_diag::file_error(&e)
                );
                return 1;
            }
        };
        // The reference reports a Unicode map it cannot read and saves the
        // direct one; the exit status stays 0.
        let unicode = screen
            .unicode()
            .map_err(|e| {
                let _ = writeln!(
                    err,
                    "mapscrn: ioctl(GIO_UNISCRNMAP): {}",
                    bu_diag::file_error(&e)
                );
            })
            .ok();
        if let Err(e) = std::fs::write(output, saved(&direct, unicode.as_ref())) {
            let _ = writeln!(
                err,
                "mapscrn: Unable to open file: {}: {}",
                name(output),
                bu_diag::file_error(&e)
            );
            return DATA;
        }
    }
    let Some(path) = map else {
        return 0;
    };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => {
            let _ = writeln!(err, "mapscrn: Unable to find file: {}", name(path));
            return DATA;
        }
    };
    let map = match parse(&bytes) {
        Ok(map) => map,
        Err(Unreadable(line)) => {
            let _ = writeln!(
                err,
                "mapscrn: Error parsing symbolic map from `{}', line {line}",
                name(path)
            );
            return 1;
        }
    };
    match screen.load(&map) {
        Ok(()) => 0,
        Err(e) => {
            let request = match map {
                Map::Direct(_) => "PIO_SCRNMAP",
                Map::Unicode(_) => "PIO_UNISCRNMAP",
            };
            let _ = writeln!(
                err,
                "mapscrn: ioctl({request}): {}",
                bu_diag::file_error(&e)
            );
            1
        }
    }
}

enum Parsed {
    Run {
        console: Option<OsString>,
        output: Option<OsString>,
        map: Option<OsString>,
    },
    Help,
    Version,
    Usage(OsString),
}

fn parse_args(args: &[OsString]) -> Parsed {
    let (parsed, result) = bu_opt::getopt_partial(OPTIONS, args);
    let (mut console, mut output) = (None, None);
    for option in &parsed.options {
        match option.name {
            "help" => return Parsed::Help,
            "version" => return Parsed::Version,
            "output" => output = option.value.map(OsStr::to_owned),
            _ => console = option.value.map(OsStr::to_owned),
        }
    }
    if let Err(message) = result {
        return Parsed::Usage(message);
    }
    // Operands after the first are ignored, as the reference ignores them.
    let map = parsed.operands.first().map(|o| o.to_os_string());
    Parsed::Run {
        console,
        output,
        map,
    }
}

fn printed(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "mapscrn: {}", bu_diag::file_error(&e));
            ExitCode::FAILURE
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let mut err = io::stderr().lock();
    match parse_args(&args) {
        Parsed::Help => printed(bu_diag::stdout(|out| writeln!(out, "{HELP}"))),
        Parsed::Version => printed(bu_diag::print_version("mapscrn", env!("CARGO_PKG_VERSION"))),
        Parsed::Usage(message) => {
            let _ = err.write_all(b"mapscrn: ");
            let _ = err.write_all(message.as_bytes());
            let _ = writeln!(err, "\n{HELP}");
            ExitCode::from(USAGE)
        }
        Parsed::Run {
            console,
            output,
            map,
        } => match bu_keyboard::keyboard(console.as_deref()) {
            Ok(screen) => {
                ExitCode::from(run(&screen.0, output.as_deref(), map.as_deref(), &mut err))
            }
            // The console lookup's own words carry no command name.
            Err(e) => {
                let _ = writeln!(err, "{e}");
                ExitCode::FAILURE
            }
        },
    }
}

#[cfg(test)]
mod tests;
