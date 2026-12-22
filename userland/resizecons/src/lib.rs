//! resizecons(8): change the size of the consoles. The kernel learns the new
//! rows and columns through VT_RESIZE (Breenix's K60), which on Breenix also
//! lays the consoles out again and tells their programs (SIGWINCH), so
//! nothing else is needed there. Elsewhere VT_RESIZE changes only the
//! kernel's idea of the size: the reference first programs the video card
//! from a videomode file COLSxROWS that restoretextmode(8) wrote. Wonderland
//! does not program video cards, so there it looks for the file as the
//! reference does and then leaves the console as it is.
//!
//! The operands are read as the reference reads them (suite/README.md):
//! COLSxROWS splits at the first x, each side read as atoi(3) reads it, and
//! two operands are COLS and ROWS. `-lines ROWS` keeps the columns.
#![forbid(unsafe_code)]
use bu_sys::console;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::Path,
    process::ExitCode,
};

const HELP: &str = "Usage: resizecons COLSxROWS
  or:  resizecons COLS ROWS
  or:  resizecons -lines ROWS
Change the size of the virtual consoles to COLS columns and ROWS rows, or
to ROWS rows with the columns they have. ROWS after -lines is one of 25,
28, 30, 34, 36, 40, 44, 50, and 60.

  -h, --help     show this help
  -V, --version  show the version";

/// The rows -lines accepts, as resizecons(8)'s usage lists them.
pub const LINES: [i32; 9] = [25, 28, 30, 34, 36, 40, 44, 50, 60];

/// What the command line asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Request {
    Size { columns: i32, rows: i32 },
    Lines(i32),
    Help,
    Version,
    Usage,
}

/// A number as atoi(3) reads it: leading white space, a sign, and the
/// digits that follow; nothing readable is 0.
pub fn atoi(text: &[u8]) -> i32 {
    let text = text.trim_ascii_start();
    let (negative, digits) = match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, text),
    };
    let magnitude = digits
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .fold(0i64, |n, &d| {
            n.saturating_mul(10).saturating_add(i64::from(d - b'0'))
        });
    let value = if negative { -magnitude } else { magnitude };
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

pub fn request(args: &[OsString]) -> Request {
    match args {
        [one] => match one.as_bytes() {
            b"-h" | b"--help" => Request::Help,
            b"-V" | b"--version" => Request::Version,
            text => match text.iter().position(|&b| b == b'x') {
                Some(x) => Request::Size {
                    columns: atoi(&text[..x]),
                    rows: atoi(&text[x + 1..]),
                },
                None => Request::Usage,
            },
        },
        [flag, rows] if flag == "-lines" => Request::Lines(atoi(rows.as_bytes())),
        [columns, rows] => Request::Size {
            columns: atoi(columns.as_bytes()),
            rows: atoi(rows.as_bytes()),
        },
        _ => Request::Usage,
    }
}

/// The size as VT_RESIZE takes it, or the reference's words for the number
/// at fault (it names the command twice).
pub fn size(columns: i32, rows: i32) -> Result<(u16, u16), String> {
    let columns = u16::try_from(columns)
        .ok()
        .filter(|&c| c > 0)
        .ok_or_else(|| format!("resizecons: resizecons: invalid columns number {columns}"))?;
    let rows = u16::try_from(rows)
        .ok()
        .filter(|&r| r > 0)
        .ok_or_else(|| format!("resizecons: resizecons: invalid rows number {rows}"))?;
    Ok((columns, rows))
}

/// The console requests resizecons makes.
pub trait Consoles {
    /// The columns the consoles have now.
    fn columns(&self) -> io::Result<u16>;
    fn resize(&self, rows: u16, columns: u16) -> io::Result<()>;
}

impl Consoles for File {
    fn columns(&self) -> io::Result<u16> {
        bu_sys::terminal::window_size(self.as_fd()).map(|w| w.ws_col)
    }
    fn resize(&self, rows: u16, columns: u16) -> io::Result<()> {
        console::resize(self, rows, columns)
    }
}

/// How a run ended: its status and what it printed on standard error.
pub type Outcome = (u8, String);

/// Resize to `columns` and `rows` (None keeps the columns, for -lines).
/// `redraws` says whether VT_RESIZE alone resizes the consoles; when it does
/// not, the videomode file has to exist, and the console is left as it is.
///
/// -lines asks the console for its columns first. Without a console to ask
/// they are 0, which the size check refuses, as the reference does.
pub fn resize<C: Consoles>(
    columns: Option<i32>,
    rows: i32,
    redraws: bool,
    has_mode_file: impl Fn(&str) -> bool,
    open: impl FnOnce() -> io::Result<C>,
) -> Outcome {
    let failed = |message: String| (1, message + "\n");
    let mut open = Some(open);
    let mut opened = None;
    let lines = columns.is_none();
    let columns = match columns {
        Some(columns) => columns,
        None => {
            let console = open.take().map(|open| open()).and_then(Result::ok);
            let columns = console
                .as_ref()
                .and_then(|console| console.columns().ok())
                .map_or(0, i32::from);
            opened = console;
            columns
        }
    };
    let (sent_columns, sent_rows) = match size(columns, rows) {
        Ok(size) => size,
        Err(message) => return failed(message),
    };
    if lines && !LINES.contains(&rows) {
        return failed(format!(
            "resizecons: invalid number of lines {rows}\n{HELP}"
        ));
    }
    let mode = format!("{columns}x{rows}");
    if !redraws && !has_mode_file(&mode) {
        return failed(format!(
            "resizecons: resizecons: cannot find videomode file {mode}"
        ));
    }
    if !redraws {
        return failed(
            "resizecons: cannot program the video card on this system; the consoles are unchanged"
                .into(),
        );
    }
    let consoles = match (opened, open) {
        (Some(consoles), _) => consoles,
        (None, Some(open)) => match open() {
            Ok(consoles) => consoles,
            // The console lookup's own words carry no command name.
            Err(e) => return failed(e.to_string()),
        },
        // -lines found no console, so its columns were 0 and refused above.
        (None, None) => unreachable!("-lines without a console has no columns"),
    };
    match consoles.resize(sent_rows, sent_columns) {
        Ok(()) => (0, String::new()),
        Err(e) => failed(format!(
            "resizecons: VT_RESIZE: {}",
            bu_diag::file_error(&e)
        )),
    }
}

fn printed(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "resizecons: {}", bu_diag::file_error(&e));
            ExitCode::FAILURE
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let (columns, rows) = match request(&args) {
        Request::Help => return printed(bu_diag::stdout(|out| writeln!(out, "{HELP}"))),
        Request::Version => {
            return printed(bu_diag::print_version(
                "resizecons",
                env!("CARGO_PKG_VERSION"),
            ))
        }
        // The reference prints its usage and fails with 1 for every
        // command line it cannot read.
        Request::Usage => {
            let _ = writeln!(io::stderr(), "{HELP}");
            return ExitCode::FAILURE;
        }
        Request::Lines(rows) => (None, rows),
        Request::Size { columns, rows } => (Some(columns), rows),
    };
    let (status, message) = resize(
        columns,
        rows,
        console::RESIZE_REDRAWS,
        |mode| Path::new(OsStr::new(mode)).exists(),
        || bu_keyboard::keyboard_stdin().map(|console| console.0),
    );
    let _ = io::stderr().write_all(message.as_bytes());
    ExitCode::from(status)
}

#[cfg(test)]
mod tests;
