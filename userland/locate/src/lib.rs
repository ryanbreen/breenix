#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: locate [OPTION]... PATTERN...
Find indexed names by substring, shell pattern, or regular expression.
  -d, --database PATH       Search a colon-separated list of databases.
  -i, --ignore-case         Fold letter case.
  -c, --count               Print the number of matches.
  -l, --limit N             Stop after N results.
  -r, --regex               Treat patterns as regular expressions.
  -e, --existing            Require the path to exist now.
  -E, --non-existing        Require the path to be absent.
  -b, --basename            Search only the last path component.
  -w, --wholename           Search the complete name.
  -0, --null                Terminate paths with a zero byte.
  -A, --all                 Require every pattern to match.
  -p, --print               Print paths even when counting.
  --help                    Show this summary.
  --version                 Print the release.
";

const OPTIONS: &[Spec] = &[
    Spec::new("database", Some('d'), Arg::Required),
    Spec::new("ignore-case", Some('i'), Arg::Flag),
    Spec::new("count", Some('c'), Arg::Flag),
    Spec::new("limit", Some('l'), Arg::Required),
    Spec::new("regex", Some('r'), Arg::Flag),
    Spec::new("existing", Some('e'), Arg::Flag),
    Spec::new("non-existing", Some('E'), Arg::Flag),
    Spec::new("basename", Some('b'), Arg::Flag),
    Spec::new("wholename", Some('w'), Arg::Flag),
    Spec::new("null", Some('0'), Arg::Flag),
    Spec::new("all", Some('A'), Arg::Flag),
    Spec::new("print", Some('p'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("locate");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => ExitCode::from(status),
        Err(e) => diag.error(e, 1),
    }
}

use bu_bytes::{ByteSlice, Unit};
use bu_regex::Regex;
use std::{
    ffi::OsStr,
    fs::File,
    io::{BufRead, BufReader, Read},
    os::unix::ffi::OsStrExt,
    path::Path,
};

fn corrupt() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid LOCATE02 database")
}

fn read_name(input: &mut impl BufRead, name: &mut Vec<u8>, prefix: &mut usize) -> io::Result<bool> {
    let mut b = [0];
    if input.read(&mut b)? == 0 {
        return Ok(false);
    }
    let delta = if b[0] == 128 {
        let mut long = [0; 2];
        input.read_exact(&mut long)?;
        i16::from_be_bytes(long)
    } else {
        b[0] as i8 as i16
    };
    *prefix = prefix
        .checked_add_signed(delta as isize)
        .filter(|&n| n <= name.len())
        .ok_or_else(corrupt)?;
    name.truncate(*prefix);
    if input.read_until(0, name)? == 0 || name.pop() != Some(0) {
        return Err(corrupt());
    }
    Ok(true)
}

// GNU locate defaults to Emacs syntax. Grouping and alternation use
// BRE escapes, but + and ? repeat unless quoted or in a bracket set.
fn emacs(pattern: &[u8]) -> Vec<u8> {
    let mut result = Vec::new();
    let mut input = pattern.iter().copied();
    let mut set = false;
    while let Some(c) = input.next() {
        if !set && c == b'\\' {
            if let Some(next) = input.next() {
                if !matches!(next, b'+' | b'?') {
                    result.push(c)
                }
                result.push(next);
                continue;
            }
        }
        match c {
            b'[' => set = true,
            b']' => set = false,
            b'+' | b'?' if !set => result.push(b'\\'),
            _ => (),
        }
        result.push(c)
    }
    result
}

enum Pattern<'a> {
    Regex(Box<Regex>),
    Glob(&'a [u8]),
    Text(Vec<Unit>),
}

fn units(text: &[u8], fold: bool) -> Vec<Unit> {
    text.units()
        .map(|u| match u {
            Unit::Scalar(c) if fold => Unit::Scalar(bu_regex::fold(c)),
            _ => u,
        })
        .collect()
}

impl Pattern<'_> {
    fn matches(&self, path: &[u8], fold: bool) -> io::Result<bool> {
        Ok(match self {
            Self::Regex(r) => r
                .is_match_bytes(path)
                .map_err(|_| io::Error::other("regex match failed"))?,
            Self::Glob(s) => bu_walk::matches_bytes(s, path, fold),
            Self::Text(s) => s.is_empty() || units(path, fold).windows(s.len()).any(|w| w == s),
        })
    }
}

fn run(p: Parsed) -> io::Result<u8> {
    if p.operands.is_empty() {
        return Err(io::Error::other("missing pattern"));
    }
    let mut db =
        std::env::var_os("LOCATE_PATH").unwrap_or_else(|| "/var/cache/locate/locatedb".into());
    let mut limit = usize::MAX;
    let mut exists = None;
    let mut base = false;
    let has = |name| p.options.iter().any(|o| o.name == name);
    for o in &p.options {
        match o.name {
            "database" => db = o.value.unwrap().into(),
            "limit" => {
                limit = o
                    .value
                    .and_then(OsStr::to_str)
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| io::Error::other("invalid limit"))?
            }
            "existing" | "non-existing" => exists = Some(o.name == "existing"),
            "basename" | "wholename" => base = o.name == "basename",
            _ => (),
        }
    }
    let fold = has("ignore-case");
    let mut patterns = Vec::new();
    for arg in &p.operands {
        let s = arg.as_bytes();
        patterns.push(if has("regex") {
            Pattern::Regex(Box::new(
                Regex::new_bytes(
                    &emacs(s),
                    bu_regex::Options {
                        extended: false,
                        icase: fold,
                        ..Default::default()
                    },
                )
                .map_err(|_| io::Error::other("invalid regular expression"))?,
            ))
        } else if s.iter().any(|c| b"*?[\\".contains(c)) {
            Pattern::Glob(s)
        } else {
            Pattern::Text(units(s, fold))
        })
    }
    let mut out = io::stdout().lock();
    let mut hits = 0;
    let all = has("all");
    let print = !has("count") || has("print");
    let end = if has("null") { 0 } else { b'\n' };
    for file in std::env::split_paths(&db) {
        if hits == limit {
            break;
        }
        let stream: Box<dyn Read> = if file == Path::new("-") {
            Box::new(bu_sys::stdin()?)
        } else {
            Box::new(File::open(file)?)
        };
        let mut input = BufReader::new(stream);
        let mut header = [0; 10];
        input.read_exact(&mut header)?;
        if &header != b"\0LOCATE02\0" {
            return Err(corrupt());
        }
        let mut name = Vec::new();
        let mut prefix = 0;
        while hits < limit && read_name(&mut input, &mut name, &mut prefix)? {
            let text = if base {
                name.rsplit(|&c| c == b'/').next().unwrap()
            } else {
                &name
            };
            let mut matched = all;
            for pat in &patterns {
                matched = pat.matches(text, fold)?;
                if matched != all {
                    break;
                }
            }
            if !matched || exists.is_some_and(|e| Path::new(OsStr::from_bytes(&name)).exists() != e)
            {
                continue;
            }
            hits += 1;
            if print {
                out.write_all(&name)?;
                out.write_all(&[end])?
            }
        }
    }
    if has("count") {
        writeln!(out, "{hits}")?
    }
    Ok(u8::from(hits == 0))
}
