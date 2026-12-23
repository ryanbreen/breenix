#![forbid(unsafe_code)]
mod options;
use bu_diag::Diagnostics;
use std::{
    io::{self, Read, Write},
    process::ExitCode,
};
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("cmp");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 2);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(options::OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 2),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(s) => ExitCode::from(s),
        Err(e) => {
            let _ = io::stderr().write_all(&[b"cmp: ".as_slice(), &e, b"\n"].concat());
            2.into()
        }
    }
}

const HELP: &str = "Usage: cmp [OPTION]... FILE1 [FILE2 [SKIP1 [SKIP2]]]
Compare bytes, reading stdin for an omitted second file or a dash.
  -b, --print-bytes       include character representations
  -l, --verbose           list every mismatch in octal
  -s, --quiet, --silent   report through exit status alone
  -i, --ignore-initial=N[:M]  skip leading bytes
  -n, --bytes=N           compare at most N bytes
  --help                  show usage    -v, --version  show release
";
fn usage(reason: &[u8]) -> Vec<u8> {
    [reason, b"\ncmp: Try 'cmp --help' for more information."].concat()
}
fn count(raw: &[u8], option: &str) -> Result<u64, Vec<u8>> {
    let invalid = || usage(&[format!("invalid {option} value '").as_bytes(), raw, b"'"].concat());
    let s = std::str::from_utf8(raw).map_err(|_| invalid())?;
    if s.ends_with('b') {
        return Err(invalid());
    }
    if let Ok(n) = s.parse() {
        return Ok(n);
    }
    if let Some(bu_human::BlockSize::Fixed(n, _)) = bu_human::parse(s) {
        if let Ok(n) = n.get().try_into() {
            return Ok(n);
        }
    }
    Err(invalid())
}
fn show(b: u8) -> String {
    let mut s = String::new();
    if b >= 128 {
        s.push_str("M-");
    }
    match b & 127 {
        127 => s.push_str("^?"),
        c @ 0..=31 => {
            s.push('^');
            s.push((64 + c) as char)
        }
        c => s.push(c as char),
    }
    s
}
fn position_unit(print_bytes: bool) -> &'static str {
    // GNU uses the POSIX wording only in the plain first-difference message.
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty());
    if !print_bytes && locale.is_none_or(|value| value == "C" || value == "POSIX") {
        "char"
    } else {
        "byte"
    }
}
fn run(p: bu_opt::Parsed) -> Result<u8, Vec<u8>> {
    let (mut list, mut quiet, mut bytes, mut limit, mut skip) =
        (false, false, false, u64::MAX, [0, 0]);
    for o in p.options {
        let v = o.value.unwrap_or_default().as_encoded_bytes();
        match o.name {
            "verbose" => list = true,
            "quiet" | "silent" => quiet = true,
            "print-bytes" | "print-chars" => bytes = true,
            "ignore-initial" => {
                let mut parts = v.splitn(2, |&c| c == b':');
                let a = parts.next().unwrap();
                let b = parts.next().unwrap_or(a);
                skip = [
                    skip[0].max(count(a, "--ignore-initial")?),
                    skip[1].max(count(b, "--ignore-initial")?),
                ];
            }
            "bytes" => limit = limit.min(count(v, "--bytes")?),
            _ => {}
        }
    }
    if list && quiet {
        return Err(usage(b"options -l and -s are incompatible"));
    }
    let args = p.operands;
    if args.is_empty() || args.len() > 4 {
        return Err("expected one or two files and optional skips".into());
    }
    for (i, s) in args.iter().skip(2).enumerate() {
        skip[i] = skip[i].max(count(s.as_encoded_bytes(), "skip")?);
    }
    let names = [
        args[0],
        args.get(1)
            .copied()
            .unwrap_or_else(|| std::ffi::OsStr::new("-")),
    ];
    if names.iter().all(|s| *s == "-") {
        return Ok(0);
    }
    let mut files = Vec::new();
    let mut length = limit;
    let mut sizes = [None; 2];
    for (i, name) in names.iter().enumerate() {
        let mut f = match bu_io::input(name) {
            Ok(f) => f,
            Err(_) if quiet => return Ok(2),
            Err(e) => {
                return Err([
                    name.as_encoded_bytes(),
                    b": ",
                    bu_diag::file_error(&e).as_bytes(),
                ]
                .concat())
            }
        };
        if *name != "-" {
            if let Ok(m) = std::fs::metadata(name) {
                if m.is_dir() {
                    if quiet {
                        return Ok(2);
                    }
                    return Err([name.as_encoded_bytes(), b": Is a directory"].concat());
                }
                if m.is_file() {
                    let size = m.len().saturating_sub(skip[i]).min(limit);
                    sizes[i] = Some(size);
                    length = length.min(size);
                }
            }
        }
        io::copy(&mut f.by_ref().take(skip[i]), &mut io::sink())
            .map_err(|e| e.to_string().into_bytes())?;
        files.push(f);
    }
    if quiet && matches!(sizes,[Some(x),Some(y)] if x != y) {
        return Ok(1);
    }
    // A file offset, the widest number here, has 19 digits.
    let width = length.min(i64::MAX as u64).to_string().len();
    let (a, b) = (names[0].as_encoded_bytes(), names[1].as_encoded_bytes());
    let (mut line, mut status) = (1u64, 0);
    let mut last_lf = false;
    let mut y = files.pop().unwrap().bytes();
    let mut x = files.pop().unwrap().bytes();
    // GNU cmp keeps the comparison status when stdout was closed at exec.
    // Still scan all of -l so later input errors and EOF reach stderr.
    let stdout_open = bu_sys::stdout_ready().is_ok();
    bu_io::stdout(|out| {
        for i in 0..limit {
            let pair = (x.next().transpose()?, y.next().transpose()?);
            let (l, r) = match pair {
                (None, None) => break,
                (Some(l), Some(r)) => (l, r),
                _ => {
                    status = 1;
                    if !quiet {
                        let file = if pair.0.is_none() { &a } else { &b };
                        let mut err = io::stderr().lock();
                        err.write_all(b"cmp: EOF on ")?;
                        err.write_all(file)?;
                        if i == 0 {
                            writeln!(err, " which is empty")?
                        } else if list {
                            writeln!(err, " after byte {i}")?
                        } else {
                            let prep = if last_lf { "" } else { "in " };
                            writeln!(
                                err,
                                " after byte {i}, {prep}line {}",
                                line - u64::from(last_lf)
                            )?
                        }
                    }
                    break;
                }
            };
            if l != r {
                status = 1;
                let n = i + 1;
                if quiet || !stdout_open {
                    if !list {
                        break;
                    }
                } else if list {
                    if bytes {
                        writeln!(out, "{n:width$} {l:3o} {:4} {r:3o} {}", show(l), show(r))?
                    } else {
                        writeln!(out, "{n:width$} {l:3o} {r:3o}")?
                    }
                } else {
                    out.write_all(names[0].as_encoded_bytes())?;
                    out.write_all(b" ")?;
                    out.write_all(names[1].as_encoded_bytes())?;
                    write!(out, " differ: {} {n}, line {line}", position_unit(bytes))?;
                    if bytes {
                        write!(out, " is {l:3o} {} {r:3o} {}", show(l), show(r))?
                    }
                    writeln!(out)?;
                    break;
                }
            }
            last_lf = l == b'\n';
            line += u64::from(last_lf);
        }
        Ok(())
    })
    .map_err(|e| e.to_string().into_bytes())?;
    Ok(status)
}
