//! kbdrate(8): report or set the keyboard's repeat delay and rate through
//! KDKBDREP (Breenix's K57; bu_sys::console names its source). The request
//! carries the delay and the period in milliseconds, so the rate becomes the
//! period 1000 / RATE. kbdrate(8) lists the IBM keyboard's 32 rates for its
//! controller interface; KDKBDREP takes any period, as the reference sends it.
//! The argument forms, the reports, and the statuses follow the reference as
//! recorded in suite/README.md.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use bu_sys::console;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    process::ExitCode,
};

const USAGE: u8 = 64;
const HELP: &str = "Usage: kbdrate [-r RATE] [-d DELAY] [-p] [-s]
Set the keyboard's repeat rate and the delay before a held key repeats.
Without -r or -d, set 10.9 characters a second after 250 ms.

  -r, --rate=RATE    repeat RATE characters a second
  -d, --delay=DELAY  start repeating after DELAY milliseconds
  -p, --print        report the current setting and change nothing
  -s, --silent       do not report the new setting
  -h, --help         show this help
  -V, --version      show the version";

const OPTIONS: &[Spec] = &[
    Spec::new("rate", Some('r'), Arg::Required),
    Spec::new("delay", Some('d'), Arg::Required),
    Spec::new("print", Some('p'), Arg::Flag),
    Spec::new("silent", Some('s'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

/// The default rate and delay of kbdrate(8) on Intel systems.
pub const DEFAULT_RATE: f64 = 10.9;
pub const DEFAULT_DELAY: i32 = 250;

/// The leading number of a word as strtod(3) reads it: optional white space
/// and sign, then a decimal or hexadecimal number, INF, INFINITY, or NAN. A
/// word with no number reads as 0.
pub fn rate_value(word: &[u8]) -> f64 {
    let start = word
        .iter()
        .position(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r'))
        .unwrap_or(word.len());
    let mut s = &word[start..];
    let negative = s.first() == Some(&b'-');
    if matches!(s.first(), Some(b'-' | b'+')) {
        s = &s[1..];
    }
    let lower: Vec<u8> = s.iter().take(8).map(u8::to_ascii_lowercase).collect();
    let magnitude = if lower.starts_with(b"inf") {
        f64::INFINITY
    } else if lower.starts_with(b"nan") {
        f64::NAN
    } else if lower.starts_with(b"0x")
        && s.get(2)
            .is_some_and(|b| b.is_ascii_hexdigit() || *b == b'.')
    {
        hexadecimal(&s[2..])
    } else {
        decimal(s)
    };
    if negative {
        -magnitude
    } else {
        magnitude
    }
}

fn decimal(s: &[u8]) -> f64 {
    let digits = |from: usize| s[from..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut end = digits(0);
    let whole = end;
    if s.get(end) == Some(&b'.') {
        let fraction = digits(end + 1);
        if whole + fraction == 0 {
            return 0.0;
        }
        end += 1 + fraction;
    } else if whole == 0 {
        return 0.0;
    }
    if matches!(s.get(end), Some(b'e' | b'E')) {
        let mut at = end + 1;
        if matches!(s.get(at), Some(b'-' | b'+')) {
            at += 1;
        }
        let exponent = digits(at);
        if exponent > 0 {
            end = at + exponent;
        }
    }
    std::str::from_utf8(&s[..end])
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(0.0)
}

fn hexadecimal(s: &[u8]) -> f64 {
    let mut value = 0f64;
    let mut scale = 0i32;
    let mut i = 0;
    let mut seen = false;
    let mut point = false;
    while let Some(&b) = s.get(i) {
        if b == b'.' && !point {
            point = true;
        } else if let Some(d) = (b as char).to_digit(16) {
            value = value * 16.0 + f64::from(d);
            if point {
                scale -= 4;
            }
            seen = true;
        } else {
            break;
        }
        i += 1;
    }
    if !seen {
        return 0.0;
    }
    if matches!(s.get(i), Some(b'p' | b'P')) {
        let rest = &s[i + 1..];
        let (sign, digits) = match rest.first() {
            Some(b'-') => (-1, &rest[1..]),
            Some(b'+') => (1, &rest[1..]),
            _ => (1, rest),
        };
        let n = digits.iter().take_while(|b| b.is_ascii_digit()).count();
        if n > 0 {
            let exponent: i32 = std::str::from_utf8(&digits[..n])
                .unwrap()
                .parse()
                .unwrap_or(i32::MAX);
            scale = scale.saturating_add(sign * exponent);
        }
    }
    value * 2f64.powi(scale)
}

/// The leading integer of a word as atoi(3) reads it: strtol's value,
/// saturated to a long, then narrowed to an int.
pub fn delay_value(word: &[u8]) -> i32 {
    let start = word
        .iter()
        .position(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r'))
        .unwrap_or(word.len());
    let mut s = &word[start..];
    let negative = s.first() == Some(&b'-');
    if matches!(s.first(), Some(b'-' | b'+')) {
        s = &s[1..];
    }
    let mut value: i64 = 0;
    for &b in s.iter().take_while(|b| b.is_ascii_digit()) {
        let digit = i64::from(b - b'0');
        value = if negative {
            value.saturating_mul(10).saturating_sub(digit)
        } else {
            value.saturating_mul(10).saturating_add(digit)
        };
    }
    value as i32
}

/// The KDKBDREP fields for a delay and a rate: at least 1 ms each, and the
/// period 1000 / RATE whole milliseconds.
pub fn request(delay: i32, rate: f64) -> (i32, i32) {
    let period = if rate > 0.0 {
        (1000.0 / rate) as i32
    } else {
        0
    };
    (delay.max(1), period.max(1))
}

/// The rate a period gives, or 0 when repeating is off.
fn rate_of(period: i32) -> f64 {
    if period == 0 {
        0.0
    } else {
        1000.0 / f64::from(period)
    }
}

/// What the command line asks.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub rate: f64,
    pub delay: i32,
    pub print: bool,
    pub silent: bool,
}

/// The keyboard's repeat setting.
pub trait Repeat {
    /// KDKBDREP: set the fields that are not negative; return the record
    /// written back.
    fn repeat(&self, delay: i32, period: i32) -> io::Result<(i32, i32)>;
}

impl Repeat for File {
    fn repeat(&self, delay: i32, period: i32) -> io::Result<(i32, i32)> {
        console::repeat(self, delay, period)
    }
}

/// How a run ends: the message after "kbdrate: " and the status.
#[derive(Debug, PartialEq)]
pub enum End {
    Done,
    /// -p on a keyboard without KDKBDREP: the reference's report on stdout.
    NotSupported,
    /// The first request failed, so the reference would program the
    /// keyboard controller through /dev/port.
    Controller,
    Failed(String),
}

/// Report or set the repeat on `keyboard`, writing reports to `out`.
pub fn run(settings: &Settings, keyboard: &impl Repeat, out: &mut impl Write) -> io::Result<End> {
    let Ok((delay, period)) = keyboard.repeat(-1, -1) else {
        if settings.print {
            out.write_all(b"Not supported\n")?;
            return Ok(End::NotSupported);
        }
        return Ok(End::Controller);
    };
    if settings.print {
        writeln!(out, "Typematic Rate is {:.1} cps", rate_of(period))?;
        writeln!(out, "Current keyboard delay {delay} ms")?;
        writeln!(out, "Current keyboard period {period} ms")?;
        return Ok(End::Done);
    }
    // The reference reports the old setting even with -s.
    writeln!(out, "old delay {delay}, period {period}")?;
    let (delay, period) = request(settings.delay, settings.rate);
    let set = keyboard
        .repeat(delay, period)
        .and_then(|_| keyboard.repeat(-1, -1));
    match set {
        Ok((delay, period)) => {
            if !settings.silent {
                writeln!(
                    out,
                    "Typematic Rate set to {:.1} cps (delay = {delay} ms)",
                    rate_of(period)
                )?;
            }
            Ok(End::Done)
        }
        Err(e) => Ok(End::Failed(format!(
            "ioctl KDKBDREP: {}",
            bu_diag::file_error(&e)
        ))),
    }
}

/// The reference falls back to the keyboard controller's ports when the
/// console has no KDKBDREP. kbdrate opens /dev/port as it does, so a host
/// without the device reports the same error, but it does not program the
/// controller.
fn controller() -> String {
    match File::options().read(true).write(true).open("/dev/port") {
        Err(e) => format!("Cannot open /dev/port: {}", bu_diag::file_error(&e)),
        Ok(_) => "the console has no KDKBDREP, and kbdrate does not program the \
                  keyboard controller through /dev/port"
            .into(),
    }
}

enum Parsed {
    Run(Settings),
    Help,
    Version,
    Usage(OsString),
}

fn parse(args: &[OsString]) -> Parsed {
    let (parsed, result) = bu_opt::getopt_partial(OPTIONS, args);
    let mut settings = Settings {
        rate: DEFAULT_RATE,
        delay: DEFAULT_DELAY,
        print: false,
        silent: false,
    };
    // getopt(3) acts on each option as it reads it, so -h or -V before a
    // bad option still answers.
    for option in &parsed.options {
        let value = option.value.map_or(&b""[..], OsStr::as_bytes);
        match option.name {
            "help" => return Parsed::Help,
            "version" => return Parsed::Version,
            "rate" => settings.rate = rate_value(value),
            "delay" => settings.delay = delay_value(value),
            "print" => settings.print = true,
            _ => settings.silent = true,
        }
    }
    match result {
        Ok(()) => Parsed::Run(settings),
        Err(message) => Parsed::Usage(message),
    }
}

fn printed(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "kbdrate: {}", bu_diag::file_error(&e));
            ExitCode::FAILURE
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let settings = match parse(&args) {
        Parsed::Run(settings) => settings,
        Parsed::Help => return printed(bu_diag::stdout(|out| writeln!(out, "{HELP}"))),
        Parsed::Version => {
            return printed(bu_diag::print_version("kbdrate", env!("CARGO_PKG_VERSION")))
        }
        Parsed::Usage(message) => {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"kbdrate: ");
            let _ = err.write_all(message.as_bytes());
            let _ = writeln!(err, "\n{HELP}");
            return ExitCode::from(USAGE);
        }
    };
    // The reference sends its requests to standard input.
    let keyboard = io::stdin().as_fd().try_clone_to_owned().map(File::from);
    let mut out = io::stdout().lock();
    let end = keyboard.and_then(|k| {
        let end = run(&settings, &k, &mut out)?;
        out.flush()?;
        Ok(end)
    });
    let message = match end {
        Ok(End::Done) => return ExitCode::SUCCESS,
        Ok(End::NotSupported) => return ExitCode::FAILURE,
        Ok(End::Controller) => controller(),
        Ok(End::Failed(message)) => message,
        Err(e) => bu_diag::file_error(&e),
    };
    let _ = writeln!(io::stderr(), "kbdrate: {message}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests;
