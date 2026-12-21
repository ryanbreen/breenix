//! setterm(1) and console_codes(4). Validate the request before writing.
use bu_terminfo::Entry;
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const HELP: &str = "Usage: setterm [--term type] [settings ...]
Set --cursor, --bold, or --linewrap to on or off. Choose --foreground and --background colors, --clear the display, or --reset the terminal.";

fn invalid() -> io::Error {
    io::Error::other("invalid option or argument")
}
fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut term = env::var_os("TERM");
    let mut args = args.peekable();
    let mut options = Vec::new();
    while let Some(arg) = args.next() {
        let b = arg
            .as_encoded_bytes()
            .strip_prefix(b"-")
            .ok_or_else(invalid)?;
        let b = b.strip_prefix(b"-").unwrap_or(b);
        let mut split = b.splitn(2, |&x| x == b'=');
        let key = std::str::from_utf8(split.next().unwrap()).map_err(|_| invalid())?;
        let value = if let Some(v) = split.next() {
            Some(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(v).to_owned())
        } else if args
            .peek()
            .is_some_and(|s| !s.as_encoded_bytes().starts_with(b"-"))
        {
            args.next()
        } else {
            None
        };
        match key {
            "help" => return writeln!(io::stdout(), "{HELP}"),
            "version" => {
                return writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("setterm", env!("CARGO_PKG_VERSION"))
                )
            }
            "term" => term = Some(value.ok_or_else(invalid)?),
            _ => options.push((key.to_owned(), value)),
        }
    }
    let term = term.ok_or_else(|| io::Error::other("$TERM is not defined."))?;
    let db = Entry::load(&term)?;
    let cap = |k: &str| {
        db.text(k)
            .ok_or_else(|| io::Error::other(format!("terminal lacks {k}")))
    };
    let mut out = Vec::<u8>::new();
    let mut blank = None;
    for (key, v) in options {
        let s = match &v {
            Some(x) => x.to_str().ok_or_else(invalid)?,
            None => "",
        };
        let on = || match s {
            "on" => Ok(true),
            "off" => Ok(false),
            _ => Err(invalid()),
        };
        match key.as_str() {
            "cursor" => out.extend(cap(if on()? { "cnorm" } else { "civis" })?),
            "clear" => out.extend(cap(match s {
                "" | "all" => "clear",
                "rest" => "ed",
                _ => return Err(invalid()),
            })?),
            "reset" | "initialize" if s.is_empty() => {
                for i in 1..=3 {
                    if let Some(t) =
                        db.text(&format!("{}{i}", if key == "reset" { "rs" } else { "is" }))
                    {
                        out.extend(t)
                    }
                }
            }
            "default" if s.is_empty() => out.extend(cap("sgr0")?),
            "store" if s.is_empty() => out.extend(b"\x1b[8]"),
            "bold" | "blink" | "half-bright" | "underline" | "reverse" => {
                let (k, off) = match key.as_str() {
                    "bold" => ("bold", 22),
                    "blink" => ("blink", 25),
                    "half-bright" => ("dim", 22),
                    "underline" => ("smul", 24),
                    _ => ("rev", 27),
                };
                if on()? {
                    out.extend(cap(k)?)
                } else if term == "linux" {
                    write!(out, "\x1b[{off}m")?
                } else {
                    out.extend(cap("sgr0")?)
                }
            }
            "foreground" | "background" | "hbcolor" | "ulcolor" => {
                let color = [
                    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
                    "unused", "default",
                ]
                .iter()
                .position(|&c| s == c && c != "unused")
                .ok_or_else(invalid)?;
                match key.as_str() {
                    "foreground" => write!(out, "\x1b[3{color}m")?,
                    "background" => write!(out, "\x1b[4{color}m")?,
                    _ => write!(
                        out,
                        "\x1b[{};{color}]",
                        if key == "ulcolor" { 1 } else { 2 }
                    )?,
                }
            }
            "linewrap" | "inversescreen" | "appcursorkeys" | "repeat" => {
                let mode = match key.as_str() {
                    "linewrap" => 7,
                    "inversescreen" => 5,
                    "repeat" => 8,
                    _ => 1,
                };
                write!(out, "\x1b[?{mode}{}", if on()? { 'h' } else { 'l' })?;
            }
            "blank" if v.is_none() || matches!(s, "force" | "poke") => blank = Some(s.to_owned()),
            "blank" | "powerdown" | "bfreq" | "blength" => {
                let (code, max) = match key.as_str() {
                    "blank" => (9, 60),
                    "powerdown" => (14, 60),
                    "bfreq" => (10, 65535),
                    _ => (11, 2000),
                };
                let n = s
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n <= max)
                    .ok_or_else(invalid)?;
                write!(out, "\x1b[{code};{n}]")?;
            }
            "clrtabs" if s.is_empty() => out.extend(cap("tbc")?),
            "regtabs" => {
                let n = if s.is_empty() {
                    8
                } else {
                    s.parse::<usize>()
                        .ok()
                        .filter(|n| (1..=160).contains(n))
                        .ok_or_else(invalid)?
                };
                out.extend(cap("tbc")?);
                for col in (n..db.columns().min(65535)).step_by(n) {
                    write!(out, "\x1b[{}G", col + 1)?;
                    out.extend(cap("hts")?)
                }
                out.push(13)
            }
            _ => return Err(invalid()),
        }
    }
    if let Some(action) = blank {
        let operation = match action.as_str() {
            "force" => "force blank",
            "poke" => "force unblank",
            _ => "get blank status",
        };
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsFd;
            let status = bu_sys::terminal::console_blank(io::stdin().as_fd(), &action)
                .map_err(|e| io::Error::other(format!("cannot {operation}: {e}")))?;
            if action.is_empty() {
                writeln!(out, "{status}")?
            }
        }
        // Breenix's console takes no blanking requests yet (issue #4266).
        // The other settings on the command line still reach the terminal.
        #[cfg(not(target_os = "linux"))]
        io::stdout().write_all(&bu_terminfo::unpadded(&out))?;
        #[cfg(not(target_os = "linux"))]
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("cannot {operation}: console blanking unavailable"),
        ));
    }
    io::stdout().write_all(&bu_terminfo::unpadded(&out))
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = run(argv.skip(1)) {
        eprintln!("setterm: {e}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
