#![forbid(unsafe_code)]
use bu_terminfo::Entry;
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const USAGE: &str = "Usage: tabs [-dn] [-T type] [-interval | stop,...]
Use +N for relative stops. Inspect with -d and suppress changes with -n.";

/// What goes to stderr: the whole text, so names that are not UTF-8 reach it unchanged.
struct Failure(Vec<u8>);
impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Self(format!("tabs: {e}\n").into_bytes())
    }
}
fn invalid() -> Failure {
    Failure(b"tabs: invalid tab stop list\n".to_vec())
}
fn usage() -> Failure {
    Failure(format!("{USAGE}\n").into_bytes())
}

fn run(mut args: impl Iterator<Item = OsString>) -> Result<(), Failure> {
    let mut term = env::var_os("TERM").unwrap_or_else(|| "xterm".into());
    let (mut debug, mut dry) = (false, false);
    let mut list = Vec::<u8>::new();
    let mut margin = 0usize;
    while let Some(a) = args.next() {
        let preset: &[u8] = match a.as_bytes() {
            b"-V" | b"--version" => {
                return Ok(writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("tabs", env!("CARGO_PKG_VERSION"))
                )?)
            }
            b"--help" => return Ok(writeln!(io::stdout(), "{USAGE}")?),
            b"-d" => {
                debug = true;
                continue;
            }
            b"-dn" | b"-nd" => {
                debug = true;
                dry = true;
                continue;
            }
            b"-n" => {
                dry = true;
                continue;
            }
            b"-T" => {
                term = args.next().ok_or_else(usage)?;
                continue;
            }
            s if s.starts_with(b"-T") => {
                term = OsStr::from_bytes(&s[2..]).to_owned();
                continue;
            }
            s if s.starts_with(b"+m") => {
                margin = if s.len() == 2 {
                    10
                } else {
                    std::str::from_utf8(&s[2..])
                        .ok()
                        .and_then(|n| n.parse().ok())
                        .ok_or_else(invalid)?
                };
                continue;
            }
            b"-a" => b"1,10,16,36,72",
            b"-a2" => b"1,10,16,40,72",
            b"-c" => b"1,8,12,16,20,55",
            b"-c2" => b"1,6,10,14,49",
            b"-c3" => b"1,6,10,14,18,22,26,30,34,38,42,46,50,54,58,62,67",
            b"-f" => b"1,7,11,15,19,23",
            b"-p" => b"1,5,9,13,17,21,25,29,33,37,41,45,49,53,57,61",
            b"-s" => b"1,10,55",
            b"-u" => b"1,12,20,44",
            [b'-', digits @ ..] if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) => {
                digits
            }
            [b'-', ..] => return Err(usage()),
            s => {
                if !list.is_empty() {
                    list.push(b',')
                }
                list.extend_from_slice(s);
                continue;
            }
        };
        list = preset.to_vec();
    }
    // The reference names the first byte that cannot be part of a stop list.
    if let Some(&c) = list.iter().find(|c| !b"0123456789,+ ".contains(c)) {
        return Err(Failure(
            [b"tabs: unexpected character found '", &[c][..], b"'\n"].concat(),
        ));
    }
    let list = String::from_utf8(list).expect("checked ASCII");
    let list = if list.is_empty() { "8".into() } else { list };
    let db = Entry::load(&term).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            Failure([b"'", term.as_bytes(), b"': unknown terminal type.\n"].concat())
        } else {
            e.into()
        }
    })?;
    let width = env::var("COLUMNS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&w| w > 0)
        .unwrap_or(db.columns())
        .min(65535);
    if margin >= width {
        return Err(invalid());
    }
    let mut stops = vec![];
    let repeated = !list.contains([',', ' ']);
    if repeated {
        let step = list.parse::<u16>().map_err(|_| invalid())? as usize;
        if step > 0 {
            stops.extend((1 + margin..=width).step_by(step));
        }
    } else {
        let mut prev = 0usize;
        for s in list.split([',', ' ']) {
            let mut n = s.parse::<u16>().map_err(|_| invalid())? as usize;
            if s.starts_with('+') {
                n += prev
            }
            if n <= prev {
                return Err(invalid());
            }
            prev = n;
            if n + margin <= width {
                stops.push(n + margin)
            }
        }
    }
    let (Some(clear), Some(set)) = (db.text("tbc"), db.text("hts")) else {
        return Err(Failure(
            [
                b"tabs: terminal type '",
                term.as_bytes(),
                b"' cannot reset tabs\n",
            ]
            .concat(),
        ));
    };
    let mut out = io::stdout().lock();
    if !dry {
        out.write_all(clear)?;
        out.write_all(b"\r")?;
        let mut pos = 1;
        for &n in &stops {
            out.write_all(&vec![b' '; n - pos])?;
            out.write_all(set)?;
            pos = n;
        }
        if !stops.is_empty() {
            if repeated {
                out.write_all(&vec![b' '; width - pos])?
            }
            out.write_all(b"\r")?;
        }
    }
    if debug {
        writeln!(out, "tabs {list}")?;
        for i in 1..=width {
            out.write_all(&[match i % 10 {
                0 => 48 + (i / 10 % 10) as u8,
                5 => b'+',
                _ => b'-',
            }])?;
        }
        writeln!(out)?;
        for i in 1..=width {
            out.write_all(if stops.binary_search(&i).is_ok() {
                b"*"
            } else {
                b"-"
            })?;
        }
        writeln!(out)?;
        writeln!(out, "{}", vec!["*"; stops.len()].join("\t"))?;
    }
    Ok(out.flush()?)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(Failure(text)) = run(argv.skip(1)) {
        let _ = io::stderr().lock().write_all(&text);
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
