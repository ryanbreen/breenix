//! Keyword-in-context indexes, following GNU coreutils §7.5.
#![forbid(unsafe_code)]
use bu_bytes::ByteSlice;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_regex::Regex;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    ops::Range,
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const DIAG: Diagnostics<'_> = Diagnostics("ptx");
const HELP: &str = "\
Usage: ptx [OPTION]... [FILE]...
       ptx -G [OPTION]... [INPUT [OUTPUT]]
Sort keywords and display each in its original context. Read - for stdin.
  -A, --auto-reference       show file and line number
  -r, --references           reserve the first field for a reference
  -G, --traditional          index whitespace fields by line and emit roff
  -W, --word-regexp=RE       select keywords with a regular expression
  -S, --sentence-regexp=RE   set the context boundary
  -f, --ignore-case          sort without case distinctions
  -w, --width=N              set the output width (72)
  -g, --gap-size=N           leave N spaces between fields (3)
  -F, --flag-truncation=STR  mark missing context with STR (default /)
  -R, --right-side-refs      put references after the context
  -O, --format=roff          generate roff macro calls
  -M, --macro-name=NAME      call NAME instead of xx
  -t, --typeset-mode         use a default width of 100
      --help                 show this guide
      --version              show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("auto-reference", Some('A'), Arg::Flag),
    Spec::new("references", Some('r'), Arg::Flag),
    Spec::new("traditional", Some('G'), Arg::Flag),
    Spec::new("word-regexp", Some('W'), Arg::Required),
    Spec::new("sentence-regexp", Some('S'), Arg::Required),
    Spec::new("ignore-case", Some('f'), Arg::Flag),
    Spec::new("width", Some('w'), Arg::Required),
    Spec::new("gap-size", Some('g'), Arg::Required),
    Spec::new("flag-truncation", Some('F'), Arg::Required),
    Spec::new("right-side-refs", Some('R'), Arg::Flag),
    Spec::short_only("roff", 'O'),
    Spec::new("format", None, Arg::Required),
    Spec::new("macro-name", Some('M'), Arg::Required),
    Spec::new("typeset-mode", Some('t'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
struct Style<'a> {
    auto: bool,
    references: bool,
    right: bool,
    traditional: bool,
    roff: bool,
    fold: bool,
    width: usize,
    gap: usize,
    flag: Vec<u8>,
    name: &'a [u8],
}

// Translate the grouping and repetition syntax of Emacs patterns to ERE.
// Escaped controls also apply to the truncation mark.
fn decode(bytes: &[u8], regexp: bool) -> Vec<u8> {
    let mut result = Vec::new();
    let mut bytes = bytes.iter().copied();
    let mut bracket = false;
    while let Some(c) = bytes.next() {
        if c == b'\\' {
            let Some(code) = bytes.next() else {
                result.push(c);
                break;
            };
            let escaped = match code {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                b'f' => 12,
                b'v' => 11,
                b'a' => 7,
                b'(' | b')' | b'|' if regexp && !bracket => code,
                b'\\' if !regexp => code,
                _ => {
                    result.push(c);
                    code
                }
            };
            result.push(escaped);
        } else {
            if regexp {
                match c {
                    // In Emacs syntax an inner '[' is a member, even before
                    // a colon. Spell it as one ERE collating element.
                    b'[' if bracket => {
                        result.extend_from_slice(b"[.[.]");
                        continue;
                    }
                    b'[' => bracket = true,
                    b']' => bracket = false,
                    b'(' | b')' | b'|' | b'{' | b'}' if !bracket => result.push(b'\\'),
                    _ => {}
                }
            }
            result.push(c);
        }
    }
    result
}

fn compile(pattern: &[u8]) -> Result<Regex, ExitCode> {
    Regex::new_bytes(pattern, Default::default()).map_err(|e| DIAG.error(e, 1))
}
fn next_match(re: &Regex, text: &[u8], mut start: usize) -> Result<Option<Range<usize>>, ExitCode> {
    while start < text.len() {
        let Some(hit) = re
            .find_at_bytes(text, start)
            .map_err(|e| DIAG.error(e, 1))?
        else {
            break;
        };
        if !hit.is_empty() {
            return Ok(Some(hit));
        }
        let Some(unit) = text[hit.start..].units().next() else {
            break;
        };
        start = hit.start + unit.width();
    }
    Ok(None)
}

struct Entry<'a> {
    sentence: &'a [u8],
    keyword: Range<usize>,
    reference: Vec<u8>,
}
impl Entry<'_> {
    fn key(&self) -> &[u8] {
        &self.sentence[self.keyword.clone()]
    }
}
impl Style<'_> {
    fn index<'a>(
        &self,
        file: &OsStr,
        bytes: &'a [u8],
        separator: Option<&Regex>,
        words: &Regex,
        index: &mut Vec<Entry<'a>>,
    ) -> Result<(), ExitCode> {
        let mut start = 0;
        let mut line = 1;
        let mut counted = 0;
        while start < bytes.len() {
            let end = match separator {
                Some(re) => next_match(re, bytes, start)?.map_or(bytes.len(), |m| m.end),
                None => bytes.len(),
            };
            let mut sentence = &bytes[start..end];
            let mut reference = &[][..];
            if self.references {
                let first = sentence
                    .iter()
                    .position(u8::is_ascii_whitespace)
                    .unwrap_or(sentence.len());
                reference = &sentence[..first];
                sentence = sentence[first..].trim_ascii_start();
            }
            let offset = end - sentence.len();
            let mut pos = 0;
            while let Some(keyword) = next_match(words, sentence, pos)? {
                let id = if self.auto {
                    let target = offset + keyword.start;
                    line += bytes[counted..target]
                        .iter()
                        .filter(|&&b| b == b'\n')
                        .count();
                    counted = target;
                    let mut id = if file == "-" {
                        Vec::new()
                    } else {
                        file.as_bytes().to_vec()
                    };
                    id.extend_from_slice(format!(":{line}").as_bytes());
                    id
                } else {
                    reference.to_vec()
                };
                pos = keyword.end;
                index.push(Entry {
                    sentence,
                    keyword,
                    reference: id,
                });
            }
            start = end;
        }
        Ok(())
    }
}

// Fit complete words against either edge, keeping the keyword even when
// wider than its half of the page. The unused part can cross to the other side.
fn prefix(text: &[u8], limit: usize, min: usize) -> (&[u8], &[u8]) {
    let end = if text.len() <= limit {
        text.len()
    } else {
        text[..=limit]
            .iter()
            .rposition(u8::is_ascii_whitespace)
            .unwrap_or(0)
            .max(min.min(text.len()))
    };
    (text[..end].trim_ascii_end(), text[end..].trim_ascii_start())
}
fn suffix(text: &[u8], limit: usize) -> (&[u8], &[u8]) {
    let start = if text.len() <= limit {
        0
    } else {
        let from = text.len() - limit - 1;
        text[from..]
            .iter()
            .position(u8::is_ascii_whitespace)
            .map_or(text.len(), |n| from + n + 1)
    };
    (
        text[start..].trim_ascii_start(),
        text[..start].trim_ascii_end(),
    )
}
fn emit(out: &mut impl Write, text: &[u8], roff: bool) -> io::Result<()> {
    for &c in text {
        if roff && c == b'"' {
            out.write_all(b"\"")?
        }
        out.write_all(&[if c.is_ascii_whitespace() || c == 11 {
            b' '
        } else {
            c
        }])?;
    }
    Ok(())
}

impl Style<'_> {
    fn write(&self, index: &[Entry<'_>], out: &mut impl Write) -> io::Result<()> {
        let refs = self.references || self.auto;
        let margin = if refs && !self.right {
            index
                .iter()
                .map(|e| e.reference.len())
                .max()
                .unwrap_or_default()
                + self.gap
        } else {
            0
        };
        let half = self.width.saturating_sub(margin) / 2;
        let middle = margin + half;
        let gap = if refs { 0 } else { self.gap };
        let right = half.saturating_sub(2 * self.flag.len() + usize::from(self.traditional));
        let left = right.saturating_sub(if self.traditional { 0 } else { self.gap });
        // The lookback includes room for the longest keyword crossing the edge.
        let longest = index.iter().map(|e| e.key().len()).max().unwrap_or(0);
        let lookback = (half + longest).saturating_sub(1);
        for e in index {
            let (before, prior) = suffix(e.sentence[..e.keyword.start].trim_ascii(), left);
            let (after, later) = prefix(
                e.sentence[e.keyword.start..].trim_ascii_end(),
                right,
                e.key().len(),
            );
            let (tail, later) = prefix(later, left.saturating_sub(before.len() + self.gap + 1), 0);
            let (head, prior) = suffix(
                prior,
                right
                    .saturating_sub(after.len() + self.gap)
                    .min(lookback.saturating_sub(e.keyword.start - prior.len())),
            );
            let missing = |text: &[u8]| {
                if text.is_empty() {
                    &[][..]
                } else {
                    self.flag.as_slice()
                }
            };
            let start = missing(prior);
            let end = missing(later);
            let mut fields = [tail, before, after, head].map(<[u8]>::to_vec);
            let front = if head.is_empty() { 1 } else { 3 };
            let back = if tail.is_empty() { 2 } else { 0 };
            fields[front].splice(0..0, start.iter().copied());
            fields[back].extend_from_slice(end);
            if self.roff {
                out.write_all(b".")?;
                out.write_all(self.name)?;
                for field in fields.iter().chain(refs.then_some(&e.reference)) {
                    out.write_all(b" \"")?;
                    emit(out, field, true)?;
                    out.write_all(b"\"")?;
                }
            } else {
                let mut pos = 0;
                if refs && !self.right {
                    emit(out, &e.reference, false)?;
                    pos = e.reference.len();
                    if self.auto {
                        out.write_all(b":")?;
                        pos += 1
                    }
                }
                let [tail, before, after, head] = fields;
                let mut field = |column: usize, value: &[u8]| -> io::Result<()> {
                    if !value.is_empty() {
                        bu_io::pad(out, b' ', column.saturating_sub(pos))?;
                        emit(out, value, false)?;
                        pos = pos.max(column) + value.len();
                    }
                    Ok(())
                };
                field(margin + gap, &tail)?;
                field(
                    (middle + gap).saturating_sub(self.gap + before.len()),
                    &before,
                )?;
                field(middle + gap, &after)?;
                field((margin + half * 2 + gap).saturating_sub(head.len()), &head)?;
                if refs && self.right {
                    field(self.width + self.gap, &e.reference)?
                }
            }
            writeln!(out)?;
        }
        Ok(())
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return DIAG.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    run(&args).unwrap_or_else(|e| e)
}
fn run(args: &[OsString]) -> Result<ExitCode, ExitCode> {
    let mut p = bu_opt::getopt_native(OPTIONS, args).map_err(|e| DIAG.usage_os(&e, 1))?;
    let mut style = Style {
        auto: false,
        references: false,
        right: false,
        traditional: false,
        roff: false,
        fold: false,
        width: 72,
        gap: 3,
        flag: vec![b'/'],
        name: b"xx",
    };
    let mut word = None;
    let mut sep = None;
    let mut width = None;
    for opt in &p.options {
        let val = opt.value.unwrap_or_default().as_bytes();
        match opt.name {
            "help" => return Ok(DIAG.help(HELP, 0)),
            "version" => return Ok(DIAG.version(env!("CARGO_PKG_VERSION"), 0)),
            "auto-reference" => style.auto = true,
            "references" => style.references = true,
            "right-side-refs" => style.right = true,
            "traditional" => {
                style.traditional = true;
                style.roff = true;
                style.right = true
            }
            "roff" => style.roff = true,
            "format" if val == b"roff" => style.roff = true,
            "format" => return Err(DIAG.error("unsupported output format", 1)),
            "macro-name" => style.name = val,
            "ignore-case" => style.fold = true,
            "typeset-mode" => style.width = 100,
            "flag-truncation" => style.flag = decode(val, false),
            "word-regexp" => word = Some(val),
            "sentence-regexp" => sep = Some(val),
            "gap-size" | "width" => {
                let n = std::str::from_utf8(val)
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                    .ok_or_else(|| DIAG.error("invalid field width", 1))?
                    as usize;
                if opt.name == "width" {
                    width = Some(n)
                } else {
                    style.gap = n
                }
            }
            _ => unreachable!(),
        }
    }
    if let Some(w) = width {
        style.width = w
    }
    let words = match word {
        Some(w) if !w.is_empty() => compile(&decode(w, true))?,
        _ if style.traditional => compile(b"[^ \t\n]+")?,
        _ => compile(b"[[:alpha:]]+")?,
    };
    let separator = match sep {
        Some(b"") => None,
        Some(re) => Some(compile(&decode(re, true))?),
        None if style.references || style.traditional => Some(compile(b"\n")?),
        None => Some(compile(b"[.:?!][\"')]*(\n|\t|  )[ \t\n]*")?),
    };
    if p.operands.is_empty() {
        p.operands.push(OsStr::new("-"))
    }
    if style.traditional && p.operands.len() > 2 {
        return Err(DIAG.usage("too many operands", 1));
    }
    let output = if style.traditional && p.operands.len() == 2 {
        p.operands.pop()
    } else {
        None
    };
    let mut data = Vec::new();
    for &file in &p.operands {
        let mut bytes = Vec::new();
        bu_io::input(file)
            .and_then(|mut f| f.read_to_end(&mut bytes))
            .map_err(|e| {
                DIAG.error(
                    format_args!("{}: {}", bu_diag::input_name(file), bu_diag::file_error(&e)),
                    1,
                )
            })?;
        data.push(bytes);
    }
    let mut index = Vec::new();
    for (&file, bytes) in p.operands.iter().zip(&data) {
        style.index(file, bytes, separator.as_ref(), &words, &mut index)?;
    }
    index.sort_by(|a, b| {
        if style.fold {
            a.key()
                .iter()
                .map(u8::to_ascii_uppercase)
                .cmp(b.key().iter().map(u8::to_ascii_uppercase))
        } else {
            a.key().cmp(b.key())
        }
    });
    let result = if let Some(path) = output.filter(|f| *f != "-") {
        let file =
            std::fs::File::create(path).map_err(|e| DIAG.operand(path, bu_diag::file_error(&e)))?;
        bu_io::buffered(file, |out| style.write(&index, out))
    } else {
        bu_io::stdout(|out| style.write(&index, out))
    };
    Ok(DIAG.finish(result, 0))
}
