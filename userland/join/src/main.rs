use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    io::{self, Write},
    process::ExitCode,
};
const HELP: &str = r#"Usage: join [OPTION]... FILE1 FILE2
Join sorted records with equal keys. The first field is the default key.
  -1 N, -2 N  Choose a key per input    -j N  Choose both
  -t CHAR  Set field separator    -z, --zero-terminated  Use NUL records
  -a SIDE  Include unmatched rows    -v SIDE  Show only unmatched rows
  -o LIST  Select 0 (key), 1.N or 2.N fields, or auto for fixed columns
  -e TEXT  Fill missing values    -i, --ignore-case  Fold key case
  --header  Pair first rows    --check-order  Fail on disorder
  --nocheck-order  Skip order checks
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("first", Some('1'), Arg::Required),
    Spec::new("second", Some('2'), Arg::Required),
    Spec::new("also", Some('a'), Arg::Required),
    Spec::new("empty", Some('e'), Arg::Required),
    Spec::new("ignore-case", Some('i'), Arg::Flag),
    Spec::new("field", Some('j'), Arg::Required),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("separator", Some('t'), Arg::Required),
    Spec::new("only", Some('v'), Arg::Required),
    Spec::new("header", None, Arg::Flag),
    Spec::new("check-order", None, Arg::Flag),
    Spec::new("nocheck-order", None, Arg::Flag),
    Spec::new("zero-terminated", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

use std::{
    cmp::Ordering,
    io::{BufRead, Split},
};
fn index(s: &str) -> Option<usize> {
    s.parse::<usize>().ok()?.checked_sub(1)
}
struct Row {
    raw: Vec<u8>,
    fields: Vec<Vec<u8>>,
    key: Vec<u8>,
}
struct Source<'a> {
    lines: Split<Box<dyn BufRead>>,
    name: String,
    key: usize,
    sep: Option<&'a str>,
    insensitive: bool,
    line: usize,
    warned: bool,
    current: Option<Row>,
}
impl Source<'_> {
    fn matches(&self, key: &[u8]) -> bool {
        self.current.as_ref().is_some_and(|r| r.key == key)
    }
    fn advance(&mut self) -> io::Result<()> {
        let Some(bytes) = self.lines.next().transpose()? else {
            self.current = None;
            return Ok(());
        };
        self.line += 1;
        let fields: Vec<Vec<u8>> = match self.sep {
            Some("") => vec![bytes.clone()],
            Some(s) => {
                let mut rest = bytes.as_slice();
                let mut fields = Vec::new();
                while let Some(i) = rest.windows(s.len()).position(|w| w == s.as_bytes()) {
                    fields.push(rest[..i].to_vec());
                    rest = &rest[i + s.len()..];
                }
                fields.push(rest.to_vec());
                fields
            }
            None => bytes
                .split(|b| matches!(b, b' ' | b'\t' | b'\n'))
                .filter(|s| !s.is_empty())
                .map(<[u8]>::to_vec)
                .collect(),
        };
        let mut key = fields.get(self.key).cloned().unwrap_or_default();
        if self.insensitive {
            let mut folded = Vec::with_capacity(key.len());
            for chunk in key.utf8_chunks() {
                folded.extend_from_slice(chunk.valid().to_lowercase().as_bytes());
                folded.extend_from_slice(chunk.invalid());
            }
            key = folded;
        }
        self.current = Some(Row {
            fields,
            key,
            raw: bytes,
        });
        Ok(())
    }
    fn take(&mut self, check: Option<bool>, unpaired: bool) -> io::Result<Row> {
        let row = self.current.take().unwrap();
        self.advance()?;
        if let Some(next) = &self.current {
            if !self.warned && check.unwrap_or(unpaired) && row.key.cmp(&next.key).is_gt() {
                let msg = format!(
                    "{}:{}: is not sorted: {}",
                    self.name,
                    self.line,
                    String::from_utf8_lossy(&next.raw)
                );
                if check == Some(true) {
                    return Err(io::Error::other(msg));
                }
                Diagnostics("join").error(msg, 1);
                self.warned = true
            }
        }
        Ok(row)
    }
}
#[derive(Default)]
struct Output<'a> {
    fields: Vec<Option<(usize, usize)>>,
    auto: bool,
    widths: [usize; 2],
    keys: [usize; 2],
    sep: Option<&'a str>,
    empty: &'a str,
    term: u8,
}
impl Output<'_> {
    fn emit(&self, out: &mut impl Write, rows: [Option<&Row>; 2]) -> io::Result<()> {
        let field = |i: usize, k: usize| {
            rows[i]
                .and_then(|r| r.fields.get(k))
                .map(Vec::as_slice)
                .filter(|s| !s.is_empty())
                .unwrap_or(self.empty.as_bytes())
        };
        let side = usize::from(rows[0].is_none());
        let key = field(side, self.keys[side]);
        let mut first = true;
        let mut put = |s: &[u8]| -> io::Result<()> {
            if !first {
                out.write_all(self.sep.unwrap_or(" ").as_bytes())?
            }
            first = false;
            out.write_all(s)
        };
        if self.fields.is_empty() {
            put(key)?;
            for (i, row) in rows.iter().enumerate() {
                let n = if self.auto {
                    self.widths[i]
                } else {
                    row.map_or(0, |r| r.fields.len())
                };
                for k in 0..n {
                    if k != self.keys[i] {
                        put(field(i, k))?
                    }
                }
            }
        } else {
            for spec in &self.fields {
                put(spec.map_or(key, |(i, k)| field(i, k)))?
            }
        }
        out.write_all(&[self.term])
    }
}
fn main() -> ExitCode {
    let diag = Diagnostics("join");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();

    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let [left, right] = parsed.operands.as_slice() else {
        return diag.usage(
            if parsed.operands.len() < 2 {
                "missing operand"
            } else {
                "extra operand"
            },
            1,
        );
    };

    let mut keys = [0; 2];
    let mut unmatched = [false; 2];
    let (mut paired, mut header, mut insensitive, mut term, mut check) =
        (true, false, false, b'\n', None);
    let mut cfg = Output::default();
    for o in parsed.options {
        let s = o.value.and_then(|v| v.to_str()).unwrap_or("");
        match o.name {
            "first" | "second" | "field" => {
                let Some(k) = index(s) else {
                    return diag.error(format!("invalid field number: ‘{s}’"), 1);
                };
                if o.name != "second" {
                    keys[0] = k
                }
                if o.name != "first" {
                    keys[1] = k
                }
            }
            "also" | "only" => {
                let Some(i) = index(s).filter(|&n| n < 2) else {
                    return diag.error(format!("invalid file number in field spec: ‘{s}’"), 1);
                };
                unmatched[i] = true;
                paired &= o.name != "only"
            }
            "empty" => cfg.empty = s,
            "output" => {
                if s == "auto" {
                    cfg.auto = true
                } else {
                    for field in s.split([',', ' ', '\t']).filter(|s| !s.is_empty()) {
                        if field == "0" {
                            cfg.fields.push(None);
                            continue;
                        }
                        let Some((side, k)) = field
                            .split_once('.')
                            .and_then(|(a, b)| index(a).zip(index(b)))
                            .filter(|&(i, _)| i < 2)
                        else {
                            return diag.error(format!("invalid field specifier: ‘{field}’"), 1);
                        };
                        cfg.fields.push(Some((side, k)))
                    }
                }
            }
            "separator" => {
                if s.chars().count() > 1 && s != "\\0" {
                    return diag.error(format!("multi-character tab ‘{s}’"), 1);
                }
                cfg.sep = Some(if s == "\\0" { "\0" } else { s })
            }
            "ignore-case" => insensitive = true,
            "header" => header = true,
            "zero-terminated" => term = 0,
            "check-order" | "nocheck-order" => check = Some(o.name == "check-order"),
            _ => {}
        }
    }
    if *left == "-" && *right == "-" {
        return diag.error("both files cannot be standard input", 1);
    }
    cfg.term = term;
    cfg.keys = keys;
    let mut sources = Vec::new();
    for (i, f) in [left, right].into_iter().enumerate() {
        let input = match bu_io::input(f) {
            Ok(r) => r,
            Err(e) => {
                return diag.error(
                    format!("{}: {}", f.to_string_lossy(), bu_diag::file_error(&e)),
                    1,
                )
            }
        };
        sources.push(Source {
            lines: input.split(term),
            name: f.to_string_lossy().into_owned(),
            key: keys[i],
            sep: cfg.sep,
            insensitive,
            line: 0,
            warned: false,
            current: None,
        })
    }
    let result = bu_io::stdout(|out| {
        for (i, src) in sources.iter_mut().enumerate() {
            src.advance()?;
            cfg.widths[i] = src.current.as_ref().map_or(0, |row| row.fields.len())
        }
        if header {
            if sources.iter().any(|s| s.current.is_some()) {
                cfg.emit(
                    out,
                    [sources[0].current.as_ref(), sources[1].current.as_ref()],
                )?
            }
            for src in &mut sources {
                src.advance()?
            }
        }
        let mut unpaired = false;
        loop {
            let side = match (&sources[0].current, &sources[1].current) {
                (None, None) => break,
                (Some(_), None) => 0,
                (None, Some(_)) => 1,
                (Some(a), Some(b)) => match a.key.cmp(&b.key) {
                    Ordering::Less => 0,
                    Ordering::Greater => 1,
                    Ordering::Equal => {
                        // Retain only the right-hand run for the Cartesian product.
                        let key = a.key.clone();
                        let mut group = Vec::new();
                        while sources[1].matches(&key) {
                            group.push(sources[1].take(check, unpaired)?)
                        }
                        while sources[0].matches(&key) {
                            let row = sources[0].take(check, unpaired)?;
                            if paired {
                                for other in &group {
                                    cfg.emit(out, [Some(&row), Some(other)])?
                                }
                            }
                        }
                        continue;
                    }
                },
            };
            if unmatched[side] {
                let mut pair = [None, None];
                pair[side] = sources[side].current.as_ref();
                cfg.emit(out, pair)?
            }
            sources[side].take(check, unpaired)?;
            unpaired = true;
        }
        if sources.iter().any(|s| s.warned) {
            return Err(io::Error::other("input is not in sorted order"));
        }
        Ok(())
    });
    diag.finish(result, 0)
}
