//! whois mkpasswd(1), restricted to the two SHA-crypt methods.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use std::{
    ffi::OsString,
    io::{self, BufRead, IsTerminal, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const HELP: &str = "Usage: mkpasswd [OPTIONS] [PASSWORD [SALT]]
  -m, --method TYPE   Select sha-256 or sha-512 (default).
  -S, --salt SALT     Supply a salt of 8 to 16 crypt characters.
  -R, --rounds N      Select the iteration count, 1000 through 999999999.
  -s, --stdin         Read the first line, up to 1024 bytes.
  -h, --help          Show these options.
  --version           Show the package version.
Use standard input or the terminal prompt to keep passwords out of argv.";

fn read_line() -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let n = io::stdin()
        .lock()
        .take((bu_crypt::MAX_PASSWORD + 2) as u64)
        .read_until(b'\n', &mut bytes)?;
    if n == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    Ok(bytes)
}
fn prompt() -> io::Result<Vec<u8>> {
    use bu_screen::{Event, InputMode, Terminal};
    let mut terminal = Terminal::open_input(InputMode::Prompt)?;
    write!(io::stderr(), "Password: ")?;
    let mut bytes = Vec::new();
    loop {
        match terminal.wait(std::time::Duration::MAX)? {
            Event::Key(b'\n' | b'\r') => break,
            Event::Key(8 | 127) => {
                bytes.pop();
            }
            Event::Key(4) | Event::Eof | Event::Signal(_) | Event::Suspend => {
                return Err(io::ErrorKind::Interrupted.into())
            }
            Event::Key(b) if bytes.len() < bu_crypt::MAX_PASSWORD => bytes.push(b),
            Event::Key(_) => {
                terminal.discard_input()?;
                return Err(io::ErrorKind::InvalidInput.into());
            }
            Event::Resize | Event::Timeout => {}
        }
    }
    writeln!(io::stderr())?;
    Ok(bytes)
}

/// Most failures take the program prefix. The reference words a few
/// (an unknown method) as a bare sentence.
enum Failure {
    Prefixed(&'static str),
    Bare(Vec<u8>),
}
impl From<&'static str> for Failure {
    fn from(message: &'static str) -> Self {
        Failure::Prefixed(message)
    }
}

fn run(args: &[OsString]) -> Result<String, Failure> {
    let opts = [
        Spec::new("method", Some('m'), Arg::Required),
        Spec::new("salt", Some('S'), Arg::Required),
        Spec::new("rounds", Some('R'), Arg::Required),
        Spec::new("stdin", Some('s'), Arg::Flag),
        Spec::new("help", Some('h'), Arg::Flag),
        Spec::new("version", None, Arg::Flag),
    ];
    let parsed = bu_opt::getopt_native(&opts, args).map_err(|_| "invalid option")?;
    let mut method = None;
    let mut rounds = String::new();
    let mut salt = None;
    let mut stdin = false;
    for o in parsed.options {
        let value = || o.value.and_then(|s| s.to_str()).ok_or("invalid setting");
        match o.name {
            "method" => {
                method = Some(match o.value.unwrap_or_default().as_bytes() {
                    b"sha-512" | b"sha512" | b"sha512crypt" | b"$6$" => "$6$",
                    b"sha-256" | b"sha256" | b"sha256crypt" | b"$5$" => "$5$",
                    b"help" => return Ok("sha-512\nsha-256".into()),
                    other => {
                        return Err(Failure::Bare(
                            [&b"Invalid method '"[..], other, b"'.\n"].concat(),
                        ))
                    }
                })
            }
            "salt" => salt = Some(value()?),
            "rounds" => {
                rounds = format!(
                    "rounds={}$",
                    value()?.parse::<u32>().map_err(|_| "invalid rounds")?
                )
            }
            "stdin" => stdin = true,
            "help" => return Ok(HELP.into()),
            "version" => {
                return Ok(
                    concat!("mkpasswd (Breenix Wonderland) ", env!("CARGO_PKG_VERSION")).into(),
                )
            }
            _ => unreachable!(),
        }
    }
    if parsed.operands.len() > 2 || (stdin && !parsed.operands.is_empty()) {
        return Err("unexpected operand".into());
    }
    if let Some(arg) = parsed.operands.get(1) {
        if salt.is_some() {
            return Err("duplicate salt".into());
        }
        salt = Some(arg.to_str().ok_or("invalid salt")?);
    }
    // A modular setting can supply defaults, but cannot replace an
    // explicit selection or bypass the raw salt length check.
    if let Some(s) = salt.filter(|s| s.starts_with('$')) {
        let (prefix, tail) = s.split_at_checked(3).ok_or("invalid salt")?;
        if !matches!(prefix, "$5$" | "$6$") || method.is_some_and(|m| m != prefix) {
            return Err("invalid or conflicting method".into());
        }
        method = Some(prefix);
        salt = Some(if tail.starts_with("rounds=") {
            let (cost, raw) = tail.split_once('$').ok_or("missing salt")?;
            let cost = format!("{cost}$");
            if !rounds.is_empty() && rounds != cost {
                return Err("conflicting rounds".into());
            }
            rounds = cost;
            raw
        } else {
            tail
        });
    }
    let raw = match salt {
        Some(s) if (8..=16).contains(&s.len()) && !s.contains('$') => s.to_owned(),
        Some(_) => return Err("salt must have 8 to 16 characters".into()),
        None => bu_crypt::salt()?,
    };
    let setting = format!("{}{rounds}{raw}", method.unwrap_or("$6$"));
    let password = if let Some(arg) = parsed.operands.first() {
        arg.as_bytes().to_vec()
    } else if stdin && !io::stdin().is_terminal() {
        read_line().map_err(|_| "cannot read password")?
    } else {
        prompt().map_err(|_| "cannot read terminal password")?
    };
    Ok(bu_crypt::crypt(&password, &setting)?)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(&argv.skip(1).collect::<Vec<_>>()) {
        Ok(s) => {
            if writeln!(io::stdout().lock(), "{s}").is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(Failure::Prefixed(e)) => {
            eprintln!("mkpasswd: {e}");
            ExitCode::FAILURE
        }
        Err(Failure::Bare(e)) => {
            let _ = io::stderr().lock().write_all(&e);
            ExitCode::FAILURE
        }
    }
}
