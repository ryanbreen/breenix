//! logger
#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("tag", Some('t'), Arg::Required),
    Spec::new("priority", Some('p'), Arg::Required),
    Spec::new("pid", Some('i'), Arg::Flag),
    Spec::new("stderr", Some('s'), Arg::Flag),
    Spec::new("id", None, Arg::Optional),
    Spec::new("rfc5424", None, Arg::Optional),
    Spec::new("rfc3164", None, Arg::Flag),
    Spec::new("no-act", None, Arg::Flag),
    Spec::new("socket", Some('u'), Arg::Required),
    Spec::new("socket-errors", None, Arg::Required),
    Spec::new("file", Some('f'), Arg::Required),
    Spec::new("skip-empty", Some('e'), Arg::Flag),
    Spec::new("udp", Some('d'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: logger [OPTIONS] [MESSAGE ...]\nSend the words as one record, or read one record per input line.\n-t TAG   -p [FACILITY.]LEVEL   -i or --id[=PID]   -s copy to stderr\n-u SOCKET   -f FILE   -e skip empty lines   --no-act disable delivery\n--rfc3164   --rfc5424[=notime,nohost,notq]   --socket-errors=on|off|auto";
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s.to_owned())
}
/// A message that names an operand's exact bytes.
#[derive(Debug)]
struct Named(Vec<u8>);
impl std::fmt::Display for Named {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.escape_ascii())
    }
}
impl std::error::Error for Named {}

/// Name the part of FACILITY.LEVEL that does not parse, facility first.
fn priority_error(value: &[u8]) -> io::Error {
    let (facility, level) = match value.iter().position(|&b| b == b'.') {
        Some(i) => (Some(&value[..i]), &value[i + 1..]),
        None => (None, value),
    };
    let message =
        match facility.filter(|f| bu_syslog::priority(&[f, &b".info"[..]].concat()).is_none()) {
            Some(name) => [&b"unknown facility name: "[..], name].concat(),
            None => [&b"unknown priority name: "[..], level].concat(),
        };
    io::Error::new(io::ErrorKind::InvalidInput, Named(message))
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut out = io::stderr().lock();
            let _ = out.write_all(b"logger: ");
            let _ = out.write_all(e.as_bytes());
            let _ = writeln!(out);

            return ExitCode::from(1);
        }
    };
    for o in &parsed.options {
        match o.name {
            "help" => return bu_sys::finish("logger", writeln!(io::stdout(), "{HELP}")),
            "version" => {
                return bu_sys::finish(
                    "logger",
                    writeln!(
                        io::stdout(),
                        "{}",
                        bu_diag::version_line("logger", env!("CARGO_PKG_VERSION"))
                    ),
                )
            }
            _ => (),
        }
    }
    match run(parsed) {
        Ok(n) => ExitCode::from(n),
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = match e.get_ref().and_then(|e| e.downcast_ref::<Named>()) {
                Some(Named(message)) => err
                    .write_all(b"logger: ")
                    .and_then(|_| err.write_all(message))
                    .and_then(|_| err.write_all(b"\n")),
                None => writeln!(err, "logger: {e}"),
            };
            ExitCode::from(1)
        }
    }
}

use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    os::unix::net::UnixDatagram,
};
fn run(p: Parsed<'_>) -> io::Result<u8> {
    let mut tag = std::env::var_os("LOGNAME")
        .or_else(|| bu_sys::owner_name(bu_sys::user_ids().0))
        .unwrap_or_else(|| "logger".into());
    let mut pri = 13;
    let mut pid = OsString::new();
    let (mut modern, mut time, mut host, mut quality) = (false, true, false, true);
    let (mut stderr, mut send, mut skip) = (false, true, false);
    let mut path = OsStr::new(bu_syslog::SOCKET);
    let mut errors = None;
    let mut file = None;
    for o in p.options {
        let v = o.value.unwrap_or_default();
        match o.name {
            "tag" => tag = v.to_owned(),
            "priority" => {
                pri =
                    bu_syslog::priority(v.as_bytes()).ok_or_else(|| priority_error(v.as_bytes()))?
            }
            "pid" | "id" => {
                pid = match o.value {
                    Some(n) if n.to_str().and_then(|s| s.parse::<u32>().ok()).is_some() => {
                        n.to_owned()
                    }
                    None => std::process::id().to_string().into(),
                    _ => return Err(bad("invalid PID")),
                }
            }
            "stderr" => stderr = true,
            "no-act" => send = false,
            "socket" => path = v,
            "file" => file = Some(v),
            "skip-empty" => skip = true,
            "socket-errors" => {
                errors = match v.as_bytes() {
                    b"on" => Some(true),
                    b"off" => Some(false),
                    b"auto" => None,
                    _ => return Err(bad("invalid socket error mode")),
                }
            }
            "rfc3164" => {
                modern = false;
                time = true;
                host = true
            }
            "rfc5424" => {
                modern = true;
                time = true;
                host = true;
                quality = true;
                if o.value.is_some() {
                    for item in v.as_bytes().split(|&c| c == b',') {
                        match item {
                            b"notime" => time = false,
                            b"nohost" => host = false,
                            b"notq" => quality = false,
                            _ => return Err(bad("invalid RFC 5424 modifier")),
                        }
                    }
                }
            }
            _ => (),
        }
    }
    if pri < 8 {
        pri += 8;
    }
    let hostname = if host {
        bu_sys::system_fields()?[1].clone()
    } else {
        OsString::new()
    };
    let socket = UnixDatagram::unbound()?;
    let connected = match socket.connect(path) {
        Ok(()) => true,
        Err(e)
            if errors.unwrap_or_else(|| std::path::Path::new("/run/systemd/system").is_dir()) =>
        {
            let mut out = io::stderr().lock();
            out.write_all(b"logger: socket ")?;
            out.write_all(path.as_bytes())?;
            writeln!(
                out,
                ": {}",
                if e.kind() == io::ErrorKind::NotFound {
                    "No such file or directory".to_owned()
                } else {
                    e.to_string()
                }
            )?;
            return Ok(1);
        }
        Err(_) => false,
    };
    let emit = |body: &[u8]| -> io::Result<()> {
        if skip && body.is_empty() {
            return Ok(());
        }
        let stamp = if time {
            bu_syslog::stamp(modern)?
        } else {
            "-".into()
        };
        let mut bytes = bu_syslog::Message {
            pri,
            stamp: stamp.as_bytes(),
            host: hostname.as_bytes(),
            tag: tag.as_bytes(),
            pid: pid.as_bytes(),
            modern,
        }
        .encode(body);
        if modern && quality && time {
            let at = bytes.len() - body.len() - 2;
            bytes.splice(
                at..at + 1,
                br#"[timeQuality tzKnown="1" isSynced="0"]"#.iter().copied(),
            );
        }
        if send && connected {
            socket.send(&bytes)?;
        }
        if stderr {
            let mut err = io::stderr().lock();
            err.write_all(&bytes)?;
            err.write_all(b"\n")?
        }
        Ok(())
    };
    const LIMIT: usize = 1024;
    if p.operands.is_empty() {
        let mut reader: Box<dyn BufRead> = match file {
            None => Box::new(io::stdin().lock()),
            Some(path) => Box::new(BufReader::new(File::open(path)?)),
        };
        let mut row = Vec::with_capacity(LIMIT);
        loop {
            row.clear();
            if reader
                .by_ref()
                .take(LIMIT as u64)
                .read_until(b'\n', &mut row)?
                == 0
            {
                break;
            }
            if row.last() == Some(&b'\n') {
                row.pop();
            } else if row.len() == LIMIT && reader.fill_buf()?.first() == Some(&b'\n') {
                reader.consume(1);
            }
            emit(&row)?;
        }
    } else {
        if file.is_some() {
            return Err(bad("file and message cannot be combined"));
        }
        let mut body = Vec::with_capacity(LIMIT);
        for word in p.operands {
            let bytes = word.as_bytes();
            if !body.is_empty() {
                if body.len() + 1 + bytes.len() > LIMIT {
                    emit(&body)?;
                    body.clear();
                } else {
                    body.push(b' ');
                }
            }
            body.extend_from_slice(&bytes[..bytes.len().min(LIMIT)]);
        }
        emit(&body)?;
    }
    Ok(0)
}
