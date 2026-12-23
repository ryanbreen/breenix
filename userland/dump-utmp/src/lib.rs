//! dump-utmp(8): print login records (utmp(5)) one per line, or copy them raw.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_time::Zone;
use bu_utmp::{Layout, Record};
use std::{
    ffi::{OsStr, OsString},
    fmt::Display,
    fs,
    io::{self, BufWriter, Read, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    process::ExitCode,
};

const NAME: &str = "dump-utmp";
const HELP: &str = "Usage: dump-utmp [OPTION]... FILE...
Print the login records in each FILE (- for standard input), one per line,
with fields separated by '|'.

  -r, --reverse     print each file's records last first
  -R, --raw         copy the records as they are
  -n, --num NUMBER  stop after NUMBER records in all
  -h, --help        show this help and exit
      --version     show the version and exit

The fields are the user, the terminal, the record's type, its ID, the
process ID, the host, and the time.
The system's files are /var/log/wtmp and /run/utmp.
";

const TABLE: [Spec; 5] = [
    Spec::new("reverse", Some('r'), Flag),
    Spec::new("raw", Some('R'), Flag),
    Spec::new("num", Some('n'), Required),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", None, Flag),
];

/// The arguments without the options dump-utmp does not know. The reference
/// warns about each one and goes on.
fn known(args: &[OsString], err: &mut dyn Write) -> Vec<OsString> {
    let mut warn = |reason: OsString| {
        let _ = writeln!(err, "{NAME}: {}", reason.to_string_lossy());
    };
    let mut kept = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let bytes = word.as_bytes();
        // Whether the option's value is the next word, whatever it holds.
        let mut value_follows = false;
        if word == "--" {
            kept.push(word.clone());
            kept.extend(words.cloned());
            break;
        } else if let Some(body) = bytes.strip_prefix(b"--") {
            let attached = body.contains(&b'=');
            match bu_opt::long_option(&TABLE, body) {
                Err(reason) => {
                    warn(reason);
                    continue;
                }
                Ok((name, Flag)) if attached => {
                    warn(format!("option '--{name}' doesn't allow an argument").into());
                    continue;
                }
                Ok((_, arg)) => value_follows = arg == Required && !attached,
            }
            kept.push(word.clone());
        } else if bytes.len() > 1 && bytes[0] == b'-' {
            let mut cluster = vec![b'-'];
            for (i, &b) in bytes.iter().enumerate().skip(1) {
                if b == b'n' {
                    cluster.extend(&bytes[i..]);
                    value_follows = i + 1 == bytes.len();
                    break;
                } else if matches!(b, b'r' | b'R' | b'h') {
                    cluster.push(b);
                } else {
                    let shown = OsString::from_vec([b"invalid option -- '", &[b][..], b"'"].concat());
                    warn(shown);
                }
            }
            if cluster.len() > 1 {
                kept.push(OsString::from_vec(cluster));
            }
        } else {
            kept.push(word.clone());
        }
        if value_follows {
            kept.extend(words.next().cloned());
        }
    }
    kept
}

/// One record as a line of `|`-separated fields. The ID is four bytes with no
/// end mark, so each is shown: a NUL as a space, and what does not print as `?`.
pub fn line(r: &Record, zone: &Zone) -> Vec<u8> {
    let id = r.id.map(|b| match b {
        0 => b' ',
        0x20..0x7f => b,
        _ => b'?',
    });
    let mut out = Vec::new();
    bu_utmp::column(&mut out, &r.user, 32);
    out.push(b'|');
    bu_utmp::column(&mut out, &r.line, 32);
    out.extend_from_slice(format!("|{}|", r.kind).as_bytes());
    out.extend_from_slice(&id);
    out.extend_from_slice(format!("|{:5}|", r.pid).as_bytes());
    bu_utmp::column(&mut out, &r.host, 256);
    out.push(b'|');
    out.extend_from_slice(bu_utmp::date(zone, r.seconds, "%a %b %e %H:%M:%S %Y").as_bytes());
    out.push(b'\n');
    out
}

/// A whole input, `-` meaning standard input. What stops reading partway,
/// such as a directory, leaves the records before it.
fn read(path: &OsStr) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let _ = if path == "-" {
        io::stdin().lock().read_to_end(&mut data)
    } else {
        fs::File::open(path)?.read_to_end(&mut data)
    };
    Ok(data)
}

fn usage(err: &mut dyn Write, message: impl Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}\nTry '{NAME} --help' for more information.");
    1
}

fn fail(err: &mut dyn Write, message: impl Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}");
    1
}

pub fn run(args: &[OsString], zone: &Zone, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let args = known(args, err);
    let parsed = match bu_opt::getopt_native(&TABLE, &args) {
        Ok(parsed) => parsed,
        Err(reason) => return usage(err, reason.to_string_lossy()),
    };
    let (mut reverse, mut raw, mut left) = (false, false, u64::MAX);
    for option in &parsed.options {
        match option.name {
            "reverse" => reverse = true,
            "raw" => raw = true,
            "num" => match bu_acct::atoi(option.value.unwrap_or_default()) {
                n if n > 0 => left = n as u64,
                _ => return fail(err, "number of lines to print must be positive and non-zero"),
            },
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            _ => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
        }
    }
    if parsed.operands.is_empty() {
        return usage(err, "no login record file named");
    }
    for path in &parsed.operands {
        if left == 0 {
            break;
        }
        let data = match read(path) {
            Ok(data) => data,
            Err(e) => {
                let _ = writeln!(err, "{}", bu_acct::open_message(path, &e));
                continue;
            }
        };
        let layout = Layout::guess(&data);
        let mut records: Vec<&[u8]> = data.chunks_exact(layout.size()).collect();
        if reverse {
            records.reverse();
        }
        for record in records {
            if left == 0 {
                break;
            }
            left -= 1;
            let written = if raw { out.write_all(record) } else { out.write_all(&line(&Record::decode(record, layout), zone)) };
            if let Err(e) = written {
                return fail(err, format_args!("write error: {}", bu_diag::file_error(&e)));
            }
        }
    }
    match out.flush() {
        Ok(()) => 0,
        Err(e) => fail(err, format_args!("write error: {}", bu_diag::file_error(&e))),
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut out = BufWriter::new(bu_sys::Stdout);
    run(&args, &bu_utmp::zone(), &mut out, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
