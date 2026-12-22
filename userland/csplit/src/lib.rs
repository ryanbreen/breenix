#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_regex::{Options, Regex};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{BufRead, BufWriter},
};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const HELP: &str = "Usage: csplit [OPTION]... FILE PATTERN...
Write consecutive pieces of FILE (or - for stdin) and print their byte counts.
A line number starts the next piece there. /BRE/ cuts before a matching
line and %BRE% discards the preceding piece. Append a signed line offset
to either expression. Follow a pattern with {N} or {*} to repeat it.
  -f, --prefix TEXT        Start output names with TEXT (default xx)
  -b, --suffix-format FMT   Use one integer conversion instead of -n
  -n, --digits N           Pad sequence numbers to N digits (default 2)
  -z, --elide-empty-files  Omit empty pieces and reuse their numbers
  -s, -q, --quiet, --silent  Omit byte counts
  -k, --keep-files         Leave pieces in place after an error
      --suppress-matched   Discard each boundary line
      --help, --version    Show usage or release
";

enum Cut {
    Line(usize),
    Match(Box<Regex>, isize),
}
struct Pattern<'a> {
    word: &'a OsStr,
    cut: Cut,
    discard: bool,
    repeats: Option<usize>,
}

fn patterns<'a>(words: &[&'a OsStr]) -> Result<Vec<Pattern<'a>>, String> {
    let mut words = words.iter().copied().peekable();
    let mut result = Vec::new();
    while let Some(word) = words.next() {
        let bytes = word.as_bytes();
        let error = || format!("{}: invalid pattern", bu_quote::locale(word));
        let cut = if let [mark @ (b'/' | b'%'), rest @ ..] = bytes {
            let end = rest.iter().rposition(|c| c == mark).ok_or_else(error)?;
            let offset = match &rest[end + 1..] {
                [] => 0,
                s => std::str::from_utf8(s)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(error)?,
            };
            let re = Regex::new_bytes(
                &rest[..end],
                Options {
                    extended: false,
                    ..Options::default()
                },
            )
            .map_err(|e| format!("{}: {e}", bu_quote::locale(word)))?;
            Cut::Match(Box::new(re), offset)
        } else {
            let n = word
                .to_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(error)?;
            if n == 0 {
                return Err("0: line number must be greater than zero".into());
            }
            Cut::Line(n)
        };
        let mut repeats = Some(0);
        if let Some(count) = words.next_if(|w| w.as_bytes().starts_with(b"{")) {
            repeats = match count
                .to_str()
                .and_then(|s| s.strip_prefix('{')?.strip_suffix('}'))
            {
                Some("*") => None,
                Some(s) => Some(s.parse().map_err(|_| error())?),
                None => return Err(error()),
            };
        }
        result.push(Pattern {
            word,
            cut,
            discard: bytes[0] == b'%',
            repeats,
        });
    }
    Ok(result)
}

struct Suffix {
    before: Vec<u8>,
    conversion: String,
    after: Vec<u8>,
}

impl Suffix {
    fn parse(mut bytes: &[u8]) -> Option<Self> {
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut conversion = None;
        while let Some((&byte, rest)) = bytes.split_first() {
            bytes = rest;
            if byte == b'%' && !rest.starts_with(b"%") {
                if conversion.is_some() {
                    return None;
                }
                let n = rest
                    .iter()
                    .take_while(|&&b| matches!(b, b'#' | b'0'..=b'9' | b'.' | b'-'))
                    .count();
                let (&kind, tail) = rest[n..].split_first()?;
                if !b"diuoxX".contains(&kind) {
                    return None;
                }
                let spec = format!("%{}{}", std::str::from_utf8(&rest[..n]).ok()?, kind as char);
                bu_fmt::number(&spec, "0")?;
                conversion = Some(spec);
                bytes = tail;
            } else {
                if byte == b'%' {
                    bytes = &rest[1..];
                }
                if conversion.is_some() {
                    after.push(byte)
                } else {
                    before.push(byte)
                }
            }
        }
        Some(Self {
            before,
            conversion: conversion?,
            after,
        })
    }
}

struct Outputs<'a> {
    suffix: Option<Suffix>,
    prefix: &'a OsStr,
    digits: usize,
    elide: bool,
    quiet: bool,
    suppress: bool,
    created: usize,
}
impl Outputs<'_> {
    fn path(&self, i: usize) -> OsString {
        let mut path = self.prefix.to_owned();
        if let Some(fmt) = &self.suffix {
            path.push(OsStr::from_bytes(&fmt.before));
            path.push(
                bu_fmt::number(&fmt.conversion, &i.to_string()).expect("validated integer format"),
            );
            path.push(OsStr::from_bytes(&fmt.after));
        } else {
            path.push(format!("{i:0width$}", width = self.digits));
        }
        path
    }
    fn piece(
        &mut self,
        discard: bool,
        action: impl FnOnce(&mut dyn Write) -> io::Result<()>,
        counts: &mut impl Write,
    ) -> io::Result<()> {
        if discard {
            return action(&mut io::sink());
        }
        let path = self.path(self.created);
        let mut f = BufWriter::new(File::create(&path).map_err(|e| {
            io::Error::other(format!(
                "{}: {}",
                bu_quote::diagnostic(&path),
                bu_diag::file_error(&e)
            ))
        })?);
        self.created += 1;
        let result = action(&mut f);
        f.flush()?;
        let len = f.get_ref().metadata()?.len();
        drop(f);
        if len == 0 && self.elide {
            fs::remove_file(path)?;
            self.created -= 1;
        } else if !self.quiet {
            writeln!(counts, "{len}")?;
        }
        result
    }
}

// Retain only the lookbehind required by a negative offset. The next
// search may start beyond the first line still waiting to be written.
struct Input {
    reader: Box<dyn BufRead>,
    pending: VecDeque<Vec<u8>>,
    first: usize,
    search: usize,
}
impl Input {
    fn load(&mut self, index: usize) -> io::Result<bool> {
        while self.first + self.pending.len() <= index {
            let mut line = Vec::new();
            if self.reader.read_until(b'\n', &mut line)? == 0 {
                return Ok(false);
            }
            self.pending.push_back(line);
        }
        Ok(true)
    }
    fn emit(&mut self, out: &mut dyn Write) -> io::Result<bool> {
        if !self.load(self.first)? {
            return Ok(false);
        }
        out.write_all(&self.pending.pop_front().unwrap())?;
        self.first += 1;
        Ok(true)
    }
    fn rest(&mut self, out: &mut dyn Write) -> io::Result<()> {
        while let Some(line) = self.pending.pop_front() {
            out.write_all(&line)?;
        }
        io::copy(&mut self.reader, out)?;
        Ok(())
    }
    fn cut(
        &mut self,
        p: &Pattern<'_>,
        rep: usize,
        suppress: bool,
        out: &mut dyn Write,
    ) -> io::Result<bool> {
        let failure = |reason: &str| {
            let mut msg = format!("{}: {reason}", bu_quote::locale(p.word));
            if rep != 0 {
                msg.push_str(&format!(" on repetition {rep}"));
            }
            io::Error::other(msg)
        };
        let range = || failure("line number out of range");
        let boundary = match &p.cut {
            Cut::Line(n) => n.checked_mul(rep + 1).ok_or_else(range)?,
            Cut::Match(re, offset) => {
                let mut index = self.search.max(self.first);
                let behind = (*offset).min(0).unsigned_abs();
                loop {
                    while self.first < index.saturating_sub(behind) {
                        if !self.emit(out)? {
                            break;
                        }
                    }
                    if !self.load(index)? {
                        self.rest(out)?;
                        if p.repeats.is_none() {
                            return Ok(false);
                        }
                        return Err(failure("match not found"));
                    }
                    let line = &self.pending[index - self.first];
                    if re
                        .is_match_bytes(line.strip_suffix(b"\n").unwrap_or(line))
                        .map_err(io::Error::other)?
                    {
                        self.search = index + 1;
                        break index.checked_add_signed(*offset).ok_or_else(range)?;
                    }
                    index += 1;
                }
            }
        };
        if boundary < self.first {
            return Err(range());
        }
        while self.first < boundary {
            if !self.emit(out)? {
                return Err(range());
            }
        }
        if matches!(p.cut, Cut::Line(_)) && !self.load(boundary)? {
            return Err(range());
        }
        if suppress {
            self.emit(&mut io::sink())?;
        }
        // Numeric cuts leave the boundary unexamined.
        if matches!(p.cut, Cut::Match(..)) {
            self.search = self.search.max(boundary + 1);
        }
        Ok(true)
    }
}

const OPTIONS: &[Spec] = &[
    Spec::new("prefix", Some('f'), Arg::Required),
    Spec::new("suffix-format", Some('b'), Arg::Required),
    Spec::new("digits", Some('n'), Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("silent", Some('s'), Arg::Flag),
    Spec::new("elide-empty-files", Some('z'), Arg::Flag),
    Spec::new("keep-files", Some('k'), Arg::Flag),
    Spec::new("suppress-matched", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("csplit");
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

    let [file, words @ ..] = parsed.operands.as_slice() else {
        return diag.usage("missing operand", 1);
    };
    if words.is_empty() {
        return diag.usage("missing pattern operand", 1);
    }
    let mut files = Outputs {
        prefix: OsStr::new("xx"),
        suffix: None,
        digits: 2,
        elide: false,
        quiet: false,
        suppress: false,
        created: 0,
    };
    let mut keep = false;
    for o in parsed.options {
        match o.name {
            "prefix" => files.prefix = o.value.unwrap(),
            "suffix-format" => {
                let Some(fmt) = Suffix::parse(o.value.unwrap().as_bytes()) else {
                    return diag.error("invalid suffix format", 1);
                };
                files.suffix = Some(fmt);
            }
            "digits" => {
                let Some(n) = o
                    .value
                    .and_then(OsStr::to_str)
                    .and_then(|s| s.parse().ok())
                    .filter(|n: &usize| *n <= 255)
                else {
                    return diag.error("invalid number of digits", 1);
                };
                files.digits = n;
            }
            "quiet" | "silent" => files.quiet = true,
            "keep-files" => keep = true,
            "elide-empty-files" => files.elide = true,
            "suppress-matched" => files.suppress = true,
            _ => unreachable!(),
        }
    }
    let cuts = match patterns(words) {
        Ok(p) => p,
        Err(e) => return diag.error(e, 1),
    };
    let reader = match bu_io::input(file) {
        Ok(r) => r,
        Err(e) => return diag.operand(file, bu_diag::file_error(&e)),
    };
    let mut input = Input {
        reader,
        pending: VecDeque::new(),
        first: 1,
        search: 1,
    };
    let result = bu_io::stdout(|counts| {
        for pattern in cuts {
            for rep in 0..=pattern.repeats.unwrap_or(usize::MAX) {
                let mut more = true;
                let suppress = files.suppress;
                files.piece(
                    pattern.discard,
                    |out| {
                        more = input.cut(&pattern, rep, suppress, out)?;
                        Ok(())
                    },
                    counts,
                )?;
                if !more {
                    return Ok(());
                }
            }
        }
        files.piece(false, |out| input.rest(out), counts)
    });
    if let Err(e) = result {
        if !keep {
            for i in 0..files.created {
                let _ = fs::remove_file(files.path(i));
            }
        }
        return diag.error(e, 1);
    }
    ExitCode::SUCCESS
}
