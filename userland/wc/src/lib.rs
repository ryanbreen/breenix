#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = "Usage: wc [OPTION]... [FILE]...
Count input from files or standard input.
  -l --lines  Newlines   -w --words  Words   -m --chars  Characters
  -c --bytes  Bytes   -L --max-line-length  Widest display line
  --files0-from=FILE  Read NUL-separated names
  --total=auto|always|only|never  Control the summary
  --debug  Report the counting method
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("lines", Some('l'), Arg::Flag),
    Spec::new("words", Some('w'), Arg::Flag),
    Spec::new("chars", Some('m'), Arg::Flag),
    Spec::new("bytes", Some('c'), Arg::Flag),
    Spec::new("max-line-length", Some('L'), Arg::Flag),
    Spec::new("files0-from", None, Arg::Required),
    Spec::new("total", None, Arg::Required),
    Spec::new("debug", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let name = "wc";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();

    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let files = parsed.operands;

    let mut show = [false; 5];
    let mut total = "auto";
    let mut list = None;
    let mut debug = false;
    for o in parsed.options {
        match o.name {
            "lines" => show[0] = true,
            "words" => show[1] = true,
            "chars" => show[2] = true,
            "bytes" => show[3] = true,
            "max-line-length" => show[4] = true,
            "files0-from" => list = o.value,
            "debug" => debug = true,
            "total" => {
                total = o.value.unwrap().to_str().unwrap_or("");
                if !matches!(total, "auto" | "always" | "only" | "never") {
                    return diag.usage(format!("invalid argument ‘{}’ for ‘--total’\nValid arguments are:\n  - ‘auto’\n  - ‘always’\n  - ‘only’\n  - ‘never’",bu_diag::option_value(o.value.unwrap())), 1);
                }
            }
            _ => {}
        }
    }
    if !show.contains(&true) {
        show = [true, true, false, true, false]
    }
    if debug && show == [true, false, false, false, false] {
        diag.error("using scalar line counting", 0);
    }
    let implicit = files.is_empty() && list.is_none();
    let mut names: Vec<OsString> = files.into_iter().map(OsStr::to_owned).collect();
    if let Some(path) = list {
        if !names.is_empty() {
            return diag.usage("file operands cannot be combined with --files0-from", 1);
        }
        let read = if path == "-" {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes).map(|_| bytes)
        } else {
            fs::read(path)
        };
        let data = match read {
            Ok(d) => d,
            Err(e) => {
                return diag.error(
                    format!(
                        "cannot open {} for reading: {}",
                        bu_quote::diagnostic(path),
                        bu_diag::file_error(&e)
                    ),
                    1,
                )
            }
        };
        for field in data.split_inclusive(|&b| b == 0) {
            let field = field.strip_suffix(&[0]).unwrap_or(field);
            if field.is_empty() {
                return diag.error("invalid zero-length file name", 1);
            }
            if field == b"-" && path == "-" {
                return diag.error(
                    "when reading file names from stdin, no file name of ‘-’ allowed",
                    1,
                );
            }
            names.push(OsString::from_vec(field.into()))
        }
    } else if implicit {
        names.push("-".into())
    }
    let width = if total == "only" || names.len() == 1 && show.iter().filter(|&&v| v).count() == 1 {
        1
    } else {
        let mut size = 0u128;
        let mut minimum = 1;
        for n in &names {
            use std::os::fd::AsFd;
            let metadata = if n == "-" {
                io::stdin()
                    .as_fd()
                    .try_clone_to_owned()
                    .and_then(|fd| fs::File::from(fd).metadata())
            } else {
                fs::metadata(n)
            };
            match metadata {
                Ok(m) if m.is_file() => size += u128::from(m.len()),
                Ok(_) => minimum = 7,
                Err(_) => (),
            }
        }
        minimum.max(size.to_string().len())
    };
    let mut sums = [0u128; 5];
    let mut failed = false;
    let single_byte = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .is_none_or(|v| v == "C" || v == "POSIX");
    let result = bu_diag::stdout(|out| {
        let mut print = |counts: [u128; 5], label: Option<&OsStr>| -> io::Result<()> {
            let mut sep = "";
            for (i, value) in counts.iter().enumerate() {
                if show[i] {
                    write!(out, "{sep}{value:width$}")?;
                    sep = " "
                }
            }
            if let Some(s) = label {
                out.write_all(b" ")?;
                out.write_all(s.as_bytes())?
            }
            writeln!(out)
        };
        for name in &names {
            let result = if name == "-" {
                count(io::stdin().lock(), single_byte)
            } else {
                fs::File::open(name).and_then(|f| {
                    if show == [false, false, false, true, false] {
                        let m = f.metadata()?;
                        if m.is_file() && m.len() != 0 {
                            return Ok([0, 0, 0, m.len() as u128, 0]);
                        }
                    }
                    count(io::BufReader::new(f), single_byte)
                })
            };
            match result {
                Ok(values) => {
                    for i in 0..4 {
                        sums[i] += values[i]
                    }
                    sums[4] = sums[4].max(values[4]);
                    if total != "only" {
                        print(values, (!implicit).then_some(name.as_os_str()))?
                    }
                }
                Err(e) => {
                    if e.kind() == io::ErrorKind::IsADirectory && total != "only" {
                        print([0; 5], Some(name))?;
                    }
                    diag.error(
                        format!("{}: {}", bu_diag::input_name(name), bu_diag::file_error(&e)),
                        1,
                    );
                    failed = true
                }
            }
        }
        if matches!(total, "always" | "only") || total == "auto" && names.len() > 1 {
            print(sums, (total != "only").then_some(OsStr::new("total")))?
        }
        Ok(())
    });
    diag.finish(result, failed.into())
}
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
};

fn count(mut input: impl Read, single_byte: bool) -> io::Result<[u128; 5]> {
    let mut counts = [0; 5];
    let mut column = 0;
    let mut word = false;
    let mut buf = [0u8; 32768];
    let mut carry = 0;
    let posix = std::env::var_os("POSIXLY_CORRECT").is_some();
    loop {
        let n = input.read(&mut buf[carry..])?;
        if n == 0 {
            break;
        }
        counts[3] += n as u128;
        if single_byte {
            counts[2] += n as u128;
            for &b in &buf[..n] {
                // GNU wc's extra separators include 0xa0 even in byte mode.
                let space = matches!(b, b' ' | b'\t'..=b'\r') || (!posix && b == 0xa0);
                counts[1] += u128::from(!word && !space);
                word = !space;
                counts[0] += u128::from(b == b'\n');
                match b {
                    b'\n' | b'\r' | 0x0c => column = 0,
                    b'\t' => column += 8 - column % 8,
                    b' '..=b'~' => column += 1,
                    _ => (),
                }
                counts[4] = counts[4].max(column);
            }
            continue;
        }
        let mut bytes = &buf[..carry + n];
        while !bytes.is_empty() {
            let (text, skip) = match std::str::from_utf8(bytes) {
                Ok(s) => (s, Some(0)),
                Err(e) => (
                    std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap(),
                    e.error_len(),
                ),
            };
            for c in text.chars() {
                counts[2] += 1;
                if c == '\n' {
                    counts[0] += 1
                }
                match c {
                    '\n' | '\r' | '\x0c' => column = 0,
                    '\t' => column += 8 - column % 8,
                    _ => column += bu_locale::wcwidth(c).max(0) as u128,
                }
                counts[4] = counts[4].max(column);
                let space = if matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}' | '\u{2060}') {
                    !posix
                } else {
                    c.is_whitespace()
                };
                if !space && !word {
                    counts[1] += 1
                }
                word = !space
            }
            bytes = &bytes[text.len()..];
            let Some(skip) = skip else { break };
            if skip > 0 && !word {
                counts[1] += 1;
                word = true
            }
            bytes = &bytes[skip..]
        }
        let end = carry + n;
        carry = bytes.len();
        buf.copy_within(end - carry..end, 0);
    }
    Ok(counts)
}
