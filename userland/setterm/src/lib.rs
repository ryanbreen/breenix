//! setterm(1) and console_codes(4). Validate the request before writing.
//! Options take one or two dashes and may be abbreviated, as setterm(1)
//! describes. Arguments are checked as they are read, before the terminal
//! is looked up, so a bad argument is reported even with an unknown --term.
#![forbid(unsafe_code)]
use bu_sys::console::Blank;
use bu_terminfo::Entry;
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const HELP: &str = "Usage: setterm [--term type] [settings ...]
Set --cursor, --bold, or --linewrap to on or off. Choose --foreground and --background colors, --clear the display, or --reset the terminal.";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Flag,
    Required,
    Optional,
}
use Kind::*;
const OPTIONS: &[(&str, Kind)] = &[
    ("appcursorkeys", Required),
    ("append", Required),
    ("background", Required),
    ("blank", Optional),
    ("bfreq", Optional),
    ("blength", Optional),
    ("blink", Required),
    ("bold", Required),
    ("clear", Optional),
    ("clrtabs", Optional),
    ("cursor", Required),
    ("default", Flag),
    ("dump", Optional),
    ("file", Required),
    ("foreground", Required),
    ("half-bright", Required),
    ("hbcolor", Required),
    ("initialize", Flag),
    ("inversescreen", Required),
    ("linewrap", Required),
    ("msg", Required),
    ("msglevel", Required),
    ("powerdown", Optional),
    ("powersave", Required),
    ("regtabs", Optional),
    ("repeat", Required),
    ("reset", Flag),
    ("resize", Flag),
    ("reverse", Required),
    ("store", Flag),
    ("tabs", Optional),
    ("term", Required),
    ("ulcolor", Required),
    ("underline", Required),
    ("help", Flag),
    ("version", Flag),
];
const COLORS: [&str; 10] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "unused", "default",
];

/// A setting read from the command line, with its argument already checked.
enum Setting {
    Switch(&'static str, bool),
    Color(&'static str, usize),
    Number(&'static str, usize),
    Clear(&'static str),
    Blank(&'static str),
    Plain(&'static str),
    Regtabs(usize),
}

/// What goes to stderr after "setterm: ", as bytes.
struct Failure(Vec<u8>);
impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Self(e.to_string().into_bytes())
    }
}
fn text(parts: &[&[u8]]) -> Failure {
    Failure(parts.concat())
}
fn try_help(parts: &[&[u8]]) -> Failure {
    text(&[
        parts.concat().as_slice(),
        b"\nTry 'setterm --help' for more information.",
    ])
}
fn quoted(v: &[u8]) -> Failure {
    text(&[b"argument error: '", v, b"'"])
}
fn unsupported() -> Failure {
    text(&[b"invalid option or argument"])
}

fn resolve(dash: &[u8], body: &[u8]) -> Result<(&'static str, Kind), Failure> {
    if let Some(&(name, kind)) = OPTIONS.iter().find(|(n, _)| n.as_bytes() == body) {
        return Ok((name, kind));
    }
    let found: Vec<_> = OPTIONS
        .iter()
        .filter(|(n, _)| !body.is_empty() && n.as_bytes().starts_with(body))
        .collect();
    match found.as_slice() {
        [&(name, kind)] => Ok((name, kind)),
        [] => Err(try_help(&[b"unrecognized option '", dash, body, b"'"])),
        many => {
            let names: Vec<_> = many.iter().map(|(n, _)| format!("'--{n}'")).collect();
            Err(try_help(&[
                b"option '",
                dash,
                body,
                b"' is ambiguous; possibilities: ",
                names.join(" ").as_bytes(),
            ]))
        }
    }
}

/// A number in 0..=max; a word that is not a number is quoted, one out of range is not.
fn number(v: &[u8], min: usize, max: usize) -> Result<usize, Failure> {
    let n = std::str::from_utf8(v)
        .ok()
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()) && !s.is_empty())
        .ok_or_else(|| quoted(v))?
        .parse::<usize>()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| text(&[b"argument error: ", v]))?;
    Ok(n)
}

fn setting(name: &'static str, value: Option<&OsStr>) -> Result<Setting, Failure> {
    let v = value.map_or(&[][..], |s| s.as_bytes());
    let switch = || match v {
        b"on" => Ok(true),
        b"off" => Ok(false),
        _ => Err(quoted(v)),
    };
    Ok(match name {
        "cursor" | "linewrap" | "inversescreen" | "appcursorkeys" | "repeat" | "bold" | "blink"
        | "half-bright" | "underline" | "reverse" => Setting::Switch(name, switch()?),
        "foreground" | "background" | "hbcolor" | "ulcolor" => Setting::Color(
            name,
            COLORS
                .iter()
                .position(|c| c.as_bytes() == v && *c != "unused")
                .ok_or_else(|| quoted(v))?,
        ),
        "clear" => Setting::Clear(match v {
            b"" | b"all" => "clear",
            b"rest" => "ed",
            _ => return Err(quoted(v)),
        }),
        "blank" => match v {
            b"" => Setting::Blank(""),
            b"force" => Setting::Blank("force"),
            b"poke" => Setting::Blank("poke"),
            _ => Setting::Number(name, number(v, 0, 60)?),
        },
        "powerdown" => Setting::Number(name, number(v, 0, 60)?),
        "bfreq" => Setting::Number(name, number(v, 0, 65535)?),
        "blength" => Setting::Number(name, number(v, 0, 2000)?),
        "regtabs" if value.is_none() => Setting::Regtabs(8),
        "regtabs" => Setting::Regtabs(number(v, 1, 160)?),
        "clrtabs" if value.is_none() => Setting::Plain(name),
        "reset" | "initialize" | "default" | "store" => Setting::Plain(name),
        _ => return Err(unsupported()),
    })
}

fn run(args: &[OsString]) -> Result<(), Failure> {
    if args.is_empty() {
        return Err(try_help(&[b"bad usage"]));
    }
    let mut term = None;
    let mut settings = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let word = word.as_bytes();
        if word == b"--" {
            break;
        }
        // The reference ignores operands.
        let (dash, body) = match word {
            [b'-', b'-', rest @ ..] => (&b"--"[..], rest),
            [b'-', rest @ ..] if !rest.is_empty() => (&b"-"[..], rest),
            _ => continue,
        };
        let mut split = body.splitn(2, |&b| b == b'=');
        let key = split.next().unwrap_or_default();
        let attached = split.next().map(OsStr::from_bytes);
        let (name, kind) = resolve(dash, key)?;
        let value = match kind {
            Flag if attached.is_some() => {
                return Err(try_help(&[
                    b"option '--",
                    name.as_bytes(),
                    b"' doesn't allow an argument",
                ]))
            }
            Flag => None,
            Required => Some(match attached {
                Some(v) => v,
                None => words.next().map(OsString::as_os_str).ok_or_else(|| {
                    try_help(&[b"option '--", name.as_bytes(), b"' requires an argument"])
                })?,
            }),
            // An optional argument may also be the next word, if that word
            // is not an option (and, for --clear, names a region).
            Optional => attached.or_else(|| {
                let next = words.as_slice().first()?.as_os_str();
                let b = next.as_bytes();
                let fits =
                    !b.starts_with(b"-") && (name != "clear" || matches!(b, b"all" | b"rest"));
                fits.then(|| {
                    words.next();
                    next
                })
            }),
        };
        match name {
            "help" => return Ok(writeln!(io::stdout(), "{HELP}")?),
            "version" => {
                return Ok(writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("setterm", env!("CARGO_PKG_VERSION"))
                )?)
            }
            "term" => term = value.map(OsStr::to_owned),
            _ => settings.push(setting(name, value)?),
        }
    }
    let term = term
        .or_else(|| env::var_os("TERM"))
        .ok_or_else(|| text(&[b"$TERM is not defined."]))?;
    let db = Entry::load(&term).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            text(&[term.as_bytes(), b": unknown terminal type"])
        } else {
            e.into()
        }
    })?;
    let cap = |k: &str| {
        db.text(k)
            .ok_or_else(|| io::Error::other(format!("terminal lacks {k}")))
    };
    let mut out = Vec::<u8>::new();
    let mut blank = None;
    for s in settings {
        match s {
            Setting::Switch("cursor", on) => out.extend(cap(if on { "cnorm" } else { "civis" })?),
            Setting::Switch(
                key @ ("bold" | "blink" | "half-bright" | "underline" | "reverse"),
                on,
            ) => {
                let (k, off) = match key {
                    "bold" => ("bold", 22),
                    "blink" => ("blink", 25),
                    "half-bright" => ("dim", 22),
                    "underline" => ("smul", 24),
                    _ => ("rev", 27),
                };
                if on {
                    out.extend(cap(k)?)
                } else if term == "linux" {
                    write!(out, "\x1b[{off}m")?
                } else {
                    out.extend(cap("sgr0")?)
                }
            }
            Setting::Switch(key, on) => {
                let mode = match key {
                    "linewrap" => 7,
                    "inversescreen" => 5,
                    "repeat" => 8,
                    _ => 1,
                };
                write!(out, "\x1b[?{mode}{}", if on { 'h' } else { 'l' })?;
            }
            Setting::Color(key, color) => match key {
                "foreground" => write!(out, "\x1b[3{color}m")?,
                "background" => write!(out, "\x1b[4{color}m")?,
                _ => write!(
                    out,
                    "\x1b[{};{color}]",
                    if key == "ulcolor" { 1 } else { 2 }
                )?,
            },
            Setting::Clear(k) => out.extend(cap(k)?),
            Setting::Blank(action) => blank = Some(action),
            Setting::Number(key, n) => {
                let code = match key {
                    "blank" => 9,
                    "powerdown" => 14,
                    "bfreq" => 10,
                    _ => 11,
                };
                write!(out, "\x1b[{code};{n}]")?;
            }
            Setting::Plain(key @ ("reset" | "initialize")) => {
                for i in 1..=3 {
                    if let Some(t) =
                        db.text(&format!("{}{i}", if key == "reset" { "rs" } else { "is" }))
                    {
                        out.extend(t)
                    }
                }
            }
            Setting::Plain("default") => out.extend(cap("sgr0")?),
            Setting::Plain("store") => out.extend(b"\x1b[8]"),
            Setting::Plain(_) => out.extend(cap("tbc")?),
            Setting::Regtabs(n) => {
                out.extend(cap("tbc")?);
                for col in (n..db.columns().min(65535)).step_by(n) {
                    write!(out, "\x1b[{}G", col + 1)?;
                    out.extend(cap("hts")?)
                }
                out.push(13)
            }
        }
    }
    if let Some(action) = blank {
        if let Some(status) = blank_console(action, console_blank) {
            writeln!(out, "{status}")?
        }
    }
    Ok(io::stdout().write_all(&bu_terminfo::unpadded(&out))?)
}

/// TIOCLINUX on standard input: Breenix's K71 and Linux. macOS has no
/// console, so the request is refused there.
fn console_blank(action: Blank) -> io::Result<i32> {
    use std::os::fd::AsFd;
    let stdin = std::fs::File::from(io::stdin().as_fd().try_clone_to_owned()?);
    bu_sys::console::blank(&stdin, action)
}

/// Run a --blank request. The status to print is returned for the query.
/// A refusal is a warning: the reference reports it and still exits 0, and
/// the other settings on the command line still reach the terminal.
fn blank_console(action: &str, send: impl FnOnce(Blank) -> io::Result<i32>) -> Option<i32> {
    let (operation, request) = match action {
        "force" => ("force blank", Blank::Force),
        "poke" => ("force unblank", Blank::Poke),
        _ => ("get blank status", Blank::Query),
    };
    match send(request) {
        Ok(status) => (request == Blank::Query).then_some(status),
        Err(e) => {
            let _ = writeln!(
                io::stderr(),
                "setterm: cannot {operation}: {}",
                bu_diag::file_error(&e)
            );
            None
        }
    }
}

#[test]
fn blank_requests_and_refusals() {
    use std::cell::Cell;
    let sent = Cell::new(None);
    let answer = |status| {
        let sent = &sent;
        move |request| {
            sent.set(Some(request));
            Ok(status)
        }
    };
    assert_eq!(blank_console("", answer(3)), Some(3));
    assert_eq!(sent.get(), Some(Blank::Query));
    assert_eq!(blank_console("force", answer(0)), None);
    assert_eq!(sent.get(), Some(Blank::Force));
    assert_eq!(blank_console("poke", answer(0)), None);
    assert_eq!(sent.get(), Some(Blank::Poke));
    let refused = |_| Err(io::Error::from_raw_os_error(bu_sys::errno::ENOTTY));
    assert_eq!(blank_console("", refused), None);
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    if let Err(Failure(message)) = run(&args) {
        let _ = io::stderr()
            .lock()
            .write_all(&[&b"setterm: "[..], &message, b"\n"].concat());
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
