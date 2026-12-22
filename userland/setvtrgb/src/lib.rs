//! setvtrgb(8): load the 16 console colours with PIO_CMAP (Breenix's K58;
//! ioctl_kd(2) gives the 48-byte record, red, green, and blue for each
//! colour in turn). The colours come from `vga`, a file, or standard input,
//! in the decimal or the hexadecimal form setvtrgb(8) describes. The file is
//! read before the console is looked up. How the reference reads each form
//! and words each error is recorded in suite/README.md; the parser below
//! follows those observations.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use bu_sys::console::{self, PALETTE};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const USAGE: u8 = 64;
const HELP: &str = "Usage: setvtrgb [-C DEVICE] vga|FILE|-
Load the 16 colours of the virtual consoles: the VGA colours, or those in
FILE or on standard input (-). A decimal FILE has 3 lines, red, green, and
blue, of 16 comma-separated values from 0 to 255; a hexadecimal FILE has 16
colours written #RRGGBB.

  -C, --console=DEVICE  use this console
  -h, --help            show this help
  -V, --version         show the version";

const OPTIONS: &[Spec] = &[
    Spec::new("console", Some('C'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

/// The VGA colours, as setvtrgb(8)'s hexadecimal example lists them.
pub const VGA: [u8; PALETTE] = [
    0x00, 0x00, 0x00, 0xaa, 0x00, 0x00, 0x00, 0xaa, 0x00, 0xaa, 0x55, 0x00, //
    0x00, 0x00, 0xaa, 0xaa, 0x00, 0xaa, 0x00, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, //
    0x55, 0x55, 0x55, 0xff, 0x55, 0x55, 0x55, 0xff, 0x55, 0xff, 0xff, 0x55, //
    0x55, 0x55, 0xff, 0xff, 0x55, 0xff, 0x55, 0xff, 0xff, 0xff, 0xff, 0xff,
];

/// Why a colour file was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// The input is empty.
    Empty,
    /// A decimal file ended before a value.
    Ended,
    /// A decimal value is not a number, in `row` (1 to 3) and `field`.
    Field { row: usize, field: usize },
    /// A decimal row has fewer than 16 values.
    Short(usize),
    /// A decimal row goes on after 16 values.
    Long(usize),
    /// The input ends right after a row's 16th value.
    Unterminated(usize),
    /// Hexadecimal colour `n` (from 1) is not #RRGGBB.
    Colour(usize),
    /// The hexadecimal input ends after this many colours.
    Colours(usize),
}

impl Refusal {
    /// The reference's words, after "setvtrgb: ". In `Field` it names the
    /// row as the field and the field as the line.
    pub fn message(&self, name: &str) -> String {
        let text = match *self {
            Self::Ended => return "fscanf".into(),
            Self::Empty => "File ended unexpectedly.".into(),
            Self::Field { row, field } => format!("Invalid value in field {row} in line {field}."),
            Self::Short(row) => format!("Insufficient number of fields in line {row}."),
            Self::Long(row) => format!("Line {row} is too long."),
            Self::Unterminated(row) => format!("Line {row} has ended unexpectedly."),
            Self::Colour(n) => format!("Invalid value in line {n}."),
            Self::Colours(n) => format!("Insufficient number of colors/lines: {n}"),
        };
        format!("Error: {name}: {text}")
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }
    fn next(&mut self) -> Option<u8> {
        let b = self.peek();
        self.at += usize::from(b.is_some());
        b
    }
    /// Skip white space as scanf(3) does; false at the end of the input.
    fn skip_space(&mut self) -> bool {
        while self
            .peek()
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'))
        {
            self.at += 1;
        }
        self.peek().is_some()
    }
    /// A signed decimal as scanf's %d reads it, kept to its low byte.
    fn decimal(&mut self) -> Option<u8> {
        let negative = self.peek() == Some(b'-');
        if matches!(self.peek(), Some(b'-' | b'+')) {
            self.at += 1;
        }
        let start = self.at;
        let mut value: i64 = 0;
        while let Some(d) = self.peek().filter(u8::is_ascii_digit) {
            let d = i64::from(d - b'0');
            value = if negative {
                value.saturating_mul(10).saturating_sub(d)
            } else {
                value.saturating_mul(10).saturating_add(d)
            };
            self.at += 1;
        }
        (self.at > start).then_some(value as u8)
    }
    /// A hexadecimal of at most two characters as scanf's %2x reads it: the
    /// width counts a sign and a 0x prefix.
    fn hex_pair(&mut self) -> Option<Option<u8>> {
        if !self.skip_space() {
            return None;
        }
        let mut width = 2;
        let negative = self.peek() == Some(b'-');
        if matches!(self.peek(), Some(b'-' | b'+')) {
            self.at += 1;
            width -= 1;
        }
        let rest = &self.bytes[self.at..];
        if width == 2 && rest.first() == Some(&b'0') && matches!(rest.get(1), Some(b'x' | b'X')) {
            self.at += 2;
            return Some(Some(0));
        }
        let mut value: u32 = 0;
        let start = self.at;
        while self.at - start < width {
            let Some(d) = self.peek().and_then(|b| (b as char).to_digit(16)) else {
                break;
            };
            value = value * 16 + d;
            self.at += 1;
        }
        if self.at == start {
            return Some(None);
        }
        Some(Some(if negative {
            value.wrapping_neg() as u8
        } else {
            value as u8
        }))
    }
}

/// Read a colour file into PIO_CMAP's record.
pub fn parse(input: &[u8]) -> Result<[u8; PALETTE], Refusal> {
    match input.first() {
        None => Err(Refusal::Empty),
        Some(b'#') => hexadecimal(input),
        Some(_) => decimal(input),
    }
}

fn decimal(input: &[u8]) -> Result<[u8; PALETTE], Refusal> {
    let mut colours = [0u8; PALETTE];
    let mut c = Cursor {
        bytes: input,
        at: 0,
    };
    for row in 1..=3 {
        for field in 1..=16 {
            if !c.skip_space() {
                return Err(Refusal::Ended);
            }
            colours[3 * (field - 1) + row - 1] =
                c.decimal().ok_or(Refusal::Field { row, field })?;
            match (field, c.next()) {
                (16, None) => return Err(Refusal::Unterminated(row)),
                (16, Some(b'\n')) => {}
                (16, Some(_)) => return Err(Refusal::Long(row)),
                (_, Some(b',')) => {}
                _ => return Err(Refusal::Short(row)),
            }
        }
    }
    Ok(colours)
}

fn hexadecimal(input: &[u8]) -> Result<[u8; PALETTE], Refusal> {
    let mut colours = [0u8; PALETTE];
    let mut c = Cursor {
        bytes: input,
        at: 0,
    };
    for n in 1..=16 {
        if !c.skip_space() {
            return Err(Refusal::Colours(n - 1));
        }
        if c.next() != Some(b'#') {
            return Err(Refusal::Colour(n));
        }
        for channel in 0..3 {
            match c.hex_pair() {
                // The input ended before the first value: as scanf reports it,
                // the colours simply ran out.
                None if channel == 0 => return Err(Refusal::Colours(n - 1)),
                Some(Some(v)) => colours[3 * (n - 1) + channel] = v,
                _ => return Err(Refusal::Colour(n)),
            }
        }
    }
    Ok(colours)
}

/// The colours an operand names, or the message after "setvtrgb: ".
pub fn colours(operand: &OsStr) -> Result<[u8; PALETTE], String> {
    if operand == "vga" {
        return Ok(VGA);
    }
    let (name, mut input): (String, Box<dyn Read>) = if operand == "-" {
        ("stdin".into(), Box::new(io::stdin()))
    } else {
        let file =
            File::open(operand).map_err(|e| format!("fopen: {}", bu_diag::file_error(&e)))?;
        (
            String::from_utf8_lossy(operand.as_bytes()).into_owned(),
            Box::new(file),
        )
    };
    // A read that fails (a directory) ends the input, as getc(3) does.
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n @ 1..) = input.read(&mut chunk) {
        bytes.extend_from_slice(&chunk[..n]);
    }
    parse(&bytes).map_err(|refusal| refusal.message(&name))
}

enum Parsed {
    Run {
        console: Option<OsString>,
        operand: Option<OsString>,
    },
    Help,
    Version,
    Usage(OsString),
}

fn parse_args(args: &[OsString]) -> Parsed {
    let (parsed, result) = bu_opt::getopt_partial(OPTIONS, args);
    let mut console = None;
    for option in &parsed.options {
        match option.name {
            "help" => return Parsed::Help,
            "version" => return Parsed::Version,
            _ => console = option.value.map(OsStr::to_owned),
        }
    }
    if let Err(message) = result {
        return Parsed::Usage(message);
    }
    // Operands after the first are ignored, as the reference ignores them.
    let operand = parsed.operands.first().map(|o| o.to_os_string());
    Parsed::Run { console, operand }
}

fn printed(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "setvtrgb: {}", bu_diag::file_error(&e));
            ExitCode::FAILURE
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let mut err = io::stderr().lock();
    let (device, operand) = match parse_args(&args) {
        Parsed::Help => return printed(bu_diag::stdout(|out| writeln!(out, "{HELP}"))),
        Parsed::Version => {
            return printed(bu_diag::print_version(
                "setvtrgb",
                env!("CARGO_PKG_VERSION"),
            ))
        }
        Parsed::Usage(message) => {
            let _ = err.write_all(b"setvtrgb: ");
            let _ = err.write_all(message.as_bytes());
            let _ = writeln!(err, "\n{HELP}");
            return ExitCode::from(USAGE);
        }
        Parsed::Run { operand: None, .. } => {
            let _ = writeln!(err, "{HELP}");
            return ExitCode::from(USAGE);
        }
        Parsed::Run {
            console,
            operand: Some(operand),
        } => (console, operand),
    };
    let colours = match colours(&operand) {
        Ok(colours) => colours,
        Err(message) => {
            let _ = writeln!(err, "setvtrgb: {message}");
            return ExitCode::FAILURE;
        }
    };
    let result = bu_keyboard::keyboard(device.as_deref()).and_then(|console| {
        console::set_palette(&console.0, &colours)
            .map_err(|e| io::Error::other(format!("setvtrgb: ioctl: {}", bu_diag::file_error(&e))))
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        // The console lookup's own words carry no command name.
        Err(e) => {
            let _ = writeln!(err, "{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
