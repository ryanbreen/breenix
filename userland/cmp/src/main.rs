mod options;
use bu_diag::Diagnostics;
use std::{
    io::{self, Read, Write},
    process::ExitCode,
};
fn main() -> ExitCode {
    let diag = Diagnostics("cmp");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 2);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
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
        Err(e) => diag.error(e, 2),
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
fn count(s: &str) -> Result<u64, String> {
    if let Ok(n) = s.parse() {
        return Ok(n);
    }
    if let Some(n) = s
        .strip_suffix('b')
        .and_then(|x| x.parse::<u64>().ok())
        .and_then(|x| x.checked_mul(512))
    {
        return Ok(n);
    }
    if let Some(bu_human::BlockSize::Fixed(n, _)) = bu_human::parse(s) {
        if let Ok(n) = n.get().try_into() {
            return Ok(n);
        }
    }
    Err(format!("invalid byte count '{s}'"))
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
fn run(p: bu_opt::Parsed) -> Result<u8, String> {
    let (mut list, mut quiet, mut bytes, mut limit, mut skip) =
        (false, false, false, u64::MAX, [0, 0]);
    for o in p.options {
        let v = o.value.unwrap_or_default().to_string_lossy();
        match o.name {
            "verbose" => list = true,
            "quiet" | "silent" => quiet = true,
            "print-bytes" => bytes = true,
            "ignore-initial" => {
                let (a, b) = v.split_once(':').unwrap_or((&v, &v));
                skip = [skip[0].max(count(a)?), skip[1].max(count(b)?)];
            }
            "bytes" => limit = limit.min(count(&v)?),
            _ => {}
        }
    }
    if list && quiet {
        return Err("options -l and -s are incompatible".into());
    }
    let args = p.operands;
    if args.is_empty() || args.len() > 4 {
        return Err("expected one or two files and optional skips".into());
    }
    for (i, s) in args.iter().skip(2).enumerate() {
        skip[i] = skip[i].max(count(&s.to_string_lossy())?);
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
    for (i, name) in names.iter().enumerate() {
        let mut f = match bu_io::input(name) {
            Ok(f) => f,
            Err(_) if quiet => return Ok(2),
            Err(e) => {
                return Err(format!(
                    "{}: {}",
                    name.to_string_lossy(),
                    bu_diag::file_error(&e)
                ))
            }
        };
        if let Ok(m) = std::fs::metadata(name) {
            if m.is_file() {
                length = length.min(m.len().saturating_sub(skip[i]));
            }
        }
        io::copy(&mut f.by_ref().take(skip[i]), &mut io::sink()).map_err(|e| e.to_string())?;
        files.push(f);
    }
    let width = length.to_string().len();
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
                        let file = names[usize::from(pair.0.is_some())];
                        let mut stderr = io::stderr().lock();
                        stderr.write_all(b"cmp: EOF on ")?;
                        stderr.write_all(file.as_encoded_bytes())?;
                        if i == 0 {
                            writeln!(stderr, " which is empty")?
                        } else if list {
                            writeln!(stderr, " after byte {i}")?
                        } else {
                            writeln!(
                                stderr,
                                " after byte {i}, line {}",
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
    .map_err(|e| e.to_string())?;
    Ok(status)
}
