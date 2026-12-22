#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::{self, Write};
use std::process::ExitCode;

const HELP: &str = r#"Usage: sort [OPTION]... [FILE]...
  +F[.C] [-F[.C]] selects a zero-based key with an exclusive end.
Order records from files or stdin. Use -z for NUL records and -t SEP for fields.
  -k F[.C][OPTS][,F[.C][OPTS]] compare a key (fields and bytes start at 1)
  -b skip blanks   -d dictionary   -f fold case   -i printable only   -r reverse
  -g floating point   -h scaled sizes   -M months   -n decimals   -V versions
  -R random key order   --random-source=FILE supply seed bytes
  -s preserve ties   -u keep first equal key   -m merge sorted inputs
  -c report first disorder   -C only set status   -o FILE write results
  -S SIZE buffer budget   -T DIR scratch area   --batch-size=N merge fan-in
  --compress-program=PROG pack runs   --parallel=N accept a worker limit
  --files0-from=FILE read NUL-separated paths   --debug mark key spans
  --help  Show usage     --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("ignore-leading-blanks", Some('b'), Arg::Flag),
    Spec::new("dictionary-order", Some('d'), Arg::Flag),
    Spec::new("ignore-case", Some('f'), Arg::Flag),
    Spec::new("general-numeric-sort", Some('g'), Arg::Flag),
    Spec::new("ignore-nonprinting", Some('i'), Arg::Flag),
    Spec::new("month-sort", Some('M'), Arg::Flag),
    Spec::new("human-numeric-sort", Some('h'), Arg::Flag),
    Spec::new("numeric-sort", Some('n'), Arg::Flag),
    Spec::new("random-sort", Some('R'), Arg::Flag),
    Spec::new("random-source", None, Arg::Required),
    Spec::new("reverse", Some('r'), Arg::Flag),
    Spec::new("sort", None, Arg::Required),
    Spec::new("version-sort", Some('V'), Arg::Flag),
    Spec::new("batch-size", None, Arg::Required),
    // Only the long form takes a method. In -cu the u is a second flag.
    Spec::new("check", None, Arg::Optional),
    Spec::new("", Some('c'), Arg::Flag),
    Spec::new("quiet-check", Some('C'), Arg::Flag),
    Spec::new("compress-program", None, Arg::Required),
    Spec::new("debug", None, Arg::Flag),
    Spec::new("files0-from", None, Arg::Required),
    Spec::new("key", Some('k'), Arg::Required),
    Spec::new("merge", Some('m'), Arg::Flag),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("stable", Some('s'), Arg::Flag),
    Spec::new("buffer-size", Some('S'), Arg::Required),
    Spec::new("field-separator", Some('t'), Arg::Required),
    Spec::new("temporary-directory", Some('T'), Arg::Required),
    Spec::new("parallel", None, Arg::Required),
    Spec::new("unique", Some('u'), Arg::Flag),
    Spec::new("zero-terminated", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

// Convert the GNU manual's zero-based, half-open positions to -k.
fn position(s: &str, start: bool) -> Option<String> {
    let s = s.strip_prefix(if start { '+' } else { '-' })?;
    let flags = s.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    if !flags.bytes().all(|b| b"bdfighMnRrV".contains(&b)) {
        return None;
    }
    let number = &s[..s.len() - flags.len()];
    let (field, column) = number.split_once('.').unwrap_or((number, "0"));
    // A count past the largest integer means the end of the line. Leave room
    // for the conversion below (CVE-2025-5278).
    let count = |digits: &str| -> Option<usize> {
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(digits.parse().unwrap_or(usize::MAX).min(usize::MAX - 1))
    };
    let (field, column) = (count(field)?, count(column)?);
    if !start && column == 0 {
        return Some(format!("{field}{flags}"));
    }
    Some(format!(
        "{}.{}{flags}",
        field + 1,
        column + usize::from(start)
    ))
}

fn traditional_keys(args: &mut Vec<std::ffi::OsString>) {
    let posix = std::env::var_os("POSIXLY_CORRECT").is_some();
    let mut traditional = bu_sys::configuration::posix2_version() != 200112;
    let mut i = 0;
    while i < args.len() {
        let word = &args[i];
        if word == "--" {
            break;
        }
        if let Some(mut key) = word.to_str().and_then(|s| position(s, true)) {
            let end = args
                .get(i + 1)
                .and_then(|w| w.to_str())
                .and_then(|s| position(s, false));
            traditional |= !posix && end.is_some();
            if traditional {
                if let Some(end) = end {
                    key.push(',');
                    key.push_str(&end);
                    args.remove(i + 1);
                }
                args[i] = format!("-k{key}").into();
                i += 1;
                continue;
            }
        }
        // Do not interpret a separator, output path, or other required value as a key.
        let takes_next = match word.as_encoded_bytes() {
            [b'-', b'-', long @ ..] => {
                !long.contains(&b'=')
                    && matches!(bu_opt::long_option(OPTIONS, long), Ok((_, Arg::Required)))
            }
            [b'-', short @ ..] if !short.is_empty() => {
                short.iter().position(|b| b"koStT".contains(b)) == Some(short.len() - 1)
            }
            _ if posix => break,
            _ => false,
        };
        i += 1 + usize::from(takes_next);
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("sort");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 2);
    }
    let mut args: Vec<_> = argv.skip(1).collect();
    traditional_keys(&mut args);

    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 2),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.report_help(HELP, 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => status.into(),
        Err(e) => diag.error(e, 2),
    }
}

mod key;
mod runs;

use key::{Key, Order};
use runs::Storage;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::ffi::OsStringExt;

fn failure(action: &str, path: &OsStr, e: io::Error) -> io::Error {
    let name = path
        .to_str()
        .map(str::to_owned)
        .unwrap_or_else(|| bu_quote::diagnostic(path));
    io::Error::other(format!(
        "{action} failed: {name}: {}",
        bu_diag::file_error(&e)
    ))
}
fn input(name: &OsStr) -> io::Result<Box<dyn BufRead>> {
    if name == "-" {
        bu_io::input(name)
    } else {
        let f = File::open(name).map_err(|e| {
            io::Error::other(format!(
                "cannot read: {}: {}",
                bu_quote::diagnostic(name),
                bu_diag::file_error(&e)
            ))
        })?;
        Ok(Box::new(BufReader::new(f)))
    }
}
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "freebsd"))]
#[test]
fn percentage_budget() {
    let pages = bu_sys::configuration::system(85).unwrap().unwrap();
    let size = bu_sys::configuration::system(30).unwrap().unwrap();
    assert_eq!(budget("25%").unwrap(), (pages * size / 4) as usize);
}

fn budget(s: &str) -> io::Result<usize> {
    let bad = || {
        io::Error::other(format!(
            "invalid --buffer-size argument {}",
            bu_quote::locale(s)
        ))
    };
    if let Some(percent) = s.strip_suffix('%') {
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "freebsd"))]
        let bytes = bu_sys::configuration::physical_memory()?;
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "freebsd")))]
        let bytes = std::fs::read_to_string("/proc/meminfo")?
            .lines()
            .find_map(|l| {
                l.strip_prefix("MemTotal:")?
                    .split_whitespace()
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
            .ok_or_else(bad)?
            .saturating_mul(1024);
        let pct = percent.parse::<usize>().map_err(|_| bad())?;
        return Ok(bytes.saturating_mul(pct) / 100);
    }
    if let Some(n) = s.strip_suffix('b') {
        return n.parse().map_err(|_| bad());
    }
    if let Ok(n) = s.parse::<usize>() {
        return n.checked_mul(1024).ok_or_else(bad);
    }
    match bu_human::parse(s) {
        Some(bu_human::BlockSize::Fixed(n, _)) => n.get().try_into().map_err(|_| bad()),
        _ => Err(bad()),
    }
}
fn check(file: &OsStr, order: &Order, end: u8, quiet: bool) -> io::Result<u8> {
    let mut prev = None::<Vec<u8>>;
    for (i, line) in input(file)?.split(end).enumerate() {
        let line = line?;
        if let Some(a) = &prev {
            let cmp = order.cmp(a, &line);
            if cmp.is_gt() || order.unique && cmp.is_eq() {
                if !quiet {
                    let mut err = io::stderr().lock();
                    write!(
                        err,
                        "sort: {}:{}: disorder: ",
                        bu_diag::input_name(file),
                        i + 1
                    )?;
                    err.write_all(&line)?;
                    err.write_all(&[end])?
                }
                return Ok(1);
            }
        }
        prev = Some(line)
    }
    Ok(0)
}

fn run(p: bu_opt::Parsed) -> io::Result<u8> {
    let mut order = Order::default();
    let mut store = Storage::default();
    let mut max = 8 * 1024 * 1024;
    let mut quiet = None;
    let mut merge = false;
    let mut output = None;
    let mut list = None;
    let mut source = None;
    for o in p.options {
        let s = o.value.and_then(OsStr::to_str).unwrap_or("");
        let s = if matches!(o.name, "sort" | "check") && o.value.is_some() {
            let choices: &[&str] = if o.name == "check" {
                &["quiet", "silent", "diagnose-first"]
            } else {
                &[
                    "general-numeric",
                    "human-numeric",
                    "month",
                    "numeric",
                    "random",
                    "version",
                ]
            };
            let mut found = choices.iter().filter(|word| word.starts_with(s));
            match (found.next(), found.next()) {
                (Some(word), None) => *word,
                _ => {
                    let mut message = format!(
                        "invalid argument {} for {}\nValid arguments are:",
                        bu_quote::locale(o.value.unwrap()),
                        bu_quote::locale(format!("--{}", o.name))
                    );
                    for &word in choices {
                        message.push_str(if word == "silent" { ", " } else { "\n  - " });
                        message.push_str(&bu_quote::locale(word));
                    }
                    Diagnostics("sort").usage(message, 1);
                    return Ok(1);
                }
            }
        } else {
            s
        };
        let number = || {
            s.parse::<usize>().ok().filter(|&n| n > 0).ok_or_else(|| {
                io::Error::other(format!(
                    "invalid --{} argument {}",
                    o.name,
                    bu_quote::locale(s)
                ))
            })
        };
        match o.name {
            "stable" => order.stable = true,
            "unique" => order.unique = true,
            "merge" => merge = true,
            "key" => order.keys.push(Key::parse(s)?),
            "field-separator" => {
                let sep = match o.value.unwrap().as_encoded_bytes() {
                    b"\\0" => 0,
                    [c] => *c,
                    _ => {
                        return Err(io::Error::other(format!(
                            "multi-character tab {}",
                            bu_quote::locale(s)
                        )))
                    }
                };
                if order.sep.replace(sep).is_some_and(|old| old != sep) {
                    return Err(io::Error::other("incompatible tabs"));
                }
            }
            "check" | "" => {
                let q = match s {
                    "" | "diagnose-first" => false,
                    "quiet" | "silent" => true,
                    _ => unreachable!(),
                };
                if quiet.replace(q).is_some_and(|old| old != q) {
                    return Err(io::Error::other("options '-cC' are incompatible"));
                }
            }
            "quiet-check" => {
                if quiet.replace(true) == Some(false) {
                    return Err(io::Error::other("options '-cC' are incompatible"));
                }
            }
            "output" => {
                if output.is_some() && output != o.value {
                    return Err(io::Error::other("multiple output files specified"));
                }
                output = o.value
            }
            "files0-from" => list = o.value,
            "zero-terminated" => store.end = 0,
            "temporary-directory" => store.dirs.push(o.value.unwrap().into()),
            "buffer-size" => max = budget(s)?,
            "parallel" => {
                number()?;
            }
            "batch-size" => {
                store.fan = number()?.min(32);
                if store.fan < 2 {
                    return Err(io::Error::other(format!(
                        "minimum --batch-size argument is {}",
                        bu_quote::locale("2")
                    )));
                }
            }
            "compress-program" => store.compressor = o.value.map(OsString::from),
            "random-source" => source = o.value,
            "debug" => order.debug = true,
            "sort" => order.flags.set(match s {
                "numeric" => 'n',
                "human-numeric" => 'h',
                "general-numeric" => 'g',
                "month" => 'M',
                "version" => 'V',
                "random" => 'R',
                _ => {
                    return Err(io::Error::other(format!(
                        "invalid argument for {}",
                        bu_quote::locale("--sort")
                    )))
                }
            })?,
            name => order.flags.set(match name {
                "ignore-leading-blanks" => 'b',
                "dictionary-order" => 'd',
                "ignore-case" => 'f',
                "ignore-nonprinting" => 'i',
                "reverse" => 'r',
                "month-sort" => 'M',
                "version-sort" => 'V',
                "human-numeric-sort" => 'h',
                "numeric-sort" => 'n',
                "general-numeric-sort" => 'g',
                "random-sort" => 'R',
                _ => unreachable!(),
            })?,
        }
    }
    order.validate()?;
    if order.random() {
        order.seed.resize(16, 0);
        if let Some(path) = source {
            File::open(path)
                .map_err(|e| failure("open", path, e))?
                .read_exact(&mut order.seed)?
        } else if !matches!(bu_sys::random_bytes(&mut order.seed), Ok(16)) {
            return Err(io::Error::other("cannot obtain random bytes"));
        }
    }
    if store.dirs.is_empty() {
        store.dirs.push(std::env::temp_dir())
    }
    let mut files: Vec<OsString> = p.operands.into_iter().map(OsStr::to_owned).collect();
    if let Some(path) = list {
        if !files.is_empty() {
            return Err(io::Error::other("extra operand with --files0-from"));
        }
        for item in input(path)?.split(0) {
            let name = item?;
            if name.is_empty() || path == "-" && name == b"-" {
                return Err(io::Error::other("invalid file name in --files0-from"));
            }
            files.push(OsString::from_vec(name))
        }
        if files.is_empty() {
            return Err(io::Error::other("no input from --files0-from"));
        }
    } else if files.is_empty() {
        files.push("-".into())
    }
    if let Some(q) = quiet {
        if files.len() != 1 || output.is_some() || order.debug {
            return Err(io::Error::other("incompatible options with --check"));
        }
        return check(&files[0], &order, store.end, q);
    }
    if order.debug {
        if output.is_some() {
            return Err(io::Error::other("options '-o --debug' are incompatible"));
        }
        order.explain();
    }
    let mut rows = Vec::new();
    let mut used = 0usize;
    let end = store.end;
    let many = files.len() > 1;
    for file in files {
        for line in input(&file)?.split(end) {
            let line = line.map_err(|e| failure("read", &file, e))?;
            used = used.saturating_add(line.capacity() + std::mem::size_of::<Vec<u8>>());
            rows.push(line);
            if used >= max {
                store.spill(&mut rows, &order, merge)?;
                used = 0
            }
        }
        if merge && many && !rows.is_empty() {
            store.spill(&mut rows, &order, true)?;
            used = 0
        }
    }
    // No input descriptor is still being read, even for hard-linked output.
    if store.spilled() && !rows.is_empty() {
        store.spill(&mut rows, &order, merge)?
    }
    // Finish all scratch writes before -o can truncate an input.
    let drain = store.spilled().then(|| store.prepare(&order)).transpose()?;
    let send = |w: &mut dyn Write| {
        if let Some(drain) = drain {
            drain(w)
        } else {
            runs::write_rows(&mut rows, &order, end, merge, w, true)
        }
    };
    if let Some(path) = output {
        bu_io::buffered(
            File::create(path).map_err(|e| failure("open", path, e))?,
            |w| send(w),
        )?
    } else if let Err(e) = bu_io::stdout(|w| send(w)) {
        if e.raw_os_error() == Some(bu_sys::errno::EBADF) {
            Diagnostics("sort").error(
                format_args!(
                    "fflush failed: 'standard output': {}",
                    bu_diag::file_error(&e)
                ),
                2,
            );
            return Err(io::Error::other("write error"));
        }
        return Err(e);
    }
    Ok(0)
}
