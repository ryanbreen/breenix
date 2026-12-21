//! klogd
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("console", Some('c'), Arg::Required),
    Spec::new("no-detach", Some('n'), Arg::Flag),
    Spec::new("file", Some('f'), Arg::Required),
    Spec::new("input", None, Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: klogd [-n] [-c LEVEL] [-f FILE]\nForward kernel records to the local log socket. Stay attached with -n.\n-c sets the console level (1 through 8). Use -f - for stdout and --input - for saved device records.";
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s.to_owned())
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut out = io::stderr().lock();
            let _ = out.write_all(b"klogd: ");
            let _ = out.write_all(e.as_bytes());
            let _ = writeln!(out);

            return ExitCode::from(1);
        }
    };
    for o in &parsed.options {
        match o.name {
            "help" => return bu_sys::finish("klogd", writeln!(io::stdout(), "{HELP}")),
            "version" => {
                return bu_sys::finish(
                    "klogd",
                    writeln!(
                        io::stdout(),
                        "{}",
                        bu_diag::version_line("klogd", env!("CARGO_PKG_VERSION"))
                    ),
                )
            }
            _ => (),
        }
    }
    match run(parsed, &args) {
        Ok(n) => ExitCode::from(n),
        Err(e) => {
            let _ = writeln!(io::stderr(), "klogd: {e}");
            ExitCode::from(1)
        }
    }
}

use bu_machine::klog::{self, Control};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, Read},
    path::Path,
};
fn run(p: Parsed<'_>, args: &[OsString]) -> io::Result<u8> {
    let value = |s| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == s)
            .and_then(|o| o.value)
    };
    if !p.operands.is_empty() || value("input").is_some_and(|v| v != "-") {
        return Err(bad("unexpected argument"));
    }
    let level = value("console")
        .map(|v| {
            v.to_str()
                .and_then(|s| s.parse::<u8>().ok())
                .filter(|n| (1..=8).contains(n))
                .ok_or_else(|| bad("invalid console level"))
        })
        .transpose()?;
    if !p.options.iter().any(|o| o.name == "no-detach") {
        detach(args)?;
        return Ok(0);
    }
    if let Some(level) = level {
        klog::control(Control::ConsoleLevel(level))?
    }
    let mut out: Option<Box<dyn Write>> = match value("file") {
        Some(f) if f == "-" => Some(Box::new(io::stdout())),
        Some(f) => Some(Box::new(
            OpenOptions::new().create(true).append(true).open(f)?,
        )),
        None => None,
    };
    let mut forward = |row: &[u8]| -> io::Result<()> {
        let end = row
            .iter()
            .position(|&c| c == b';')
            .ok_or_else(|| bad("invalid kernel record"))?;
        let pri = std::str::from_utf8(row[..end].split(|&b| b == b',').next().unwrap())
            .ok()
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|p| *p < 192)
            .ok_or_else(|| bad("invalid kernel priority"))?;
        let mut bytes = format!("<{pri}>kernel: ").into_bytes();
        bytes.extend(row[end + 1..].split(|&c| c == b'\n').next().unwrap());
        if let Some(file) = &mut out {
            bytes.push(b'\n');
            file.write_all(&bytes)
        } else {
            bu_syslog::send(Path::new(bu_syslog::SOCKET), &bytes)
        }
    };
    if value("input") == Some(OsStr::new("-")) {
        for row in io::stdin().lock().split(b'\n') {
            forward(&row?)?
        }
    } else {
        let mut dev = File::open("/dev/kmsg")?;
        let mut buf = [0; 8192];
        loop {
            let n = match dev.read(&mut buf) {
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => continue, // overwritten record
                r => r?,
            };
            if n == 0 {
                break;
            }
            if let Err(e) = forward(&buf[..n]) {
                if value("file").is_some() {
                    return Err(e);
                }
                eprintln!("klogd: {e}")
            }
        }
    }
    Ok(0)
}
fn detach(args: &[OsString]) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut c = Command::new(std::env::current_exe()?);
    c.arg0("klogd")
        .arg("-n")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    bu_sys::launch::new_session(&mut c, false);
    c.spawn().map(|_| ())
}
