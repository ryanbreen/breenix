//! Paginate text or print files in parallel columns (GNU coreutils §4.2).
#![forbid(unsafe_code)]
use bu_bytes::ByteSlice;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_time::{Timestamp, Zone};
use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};
const DIAG: Diagnostics<'_> = Diagnostics("pr");
const HELP: &str = "\
Usage: pr [OPTION]... [FILE]...
Prepare pages from each FILE, reading standard input for - or no files.
  -COLUMNS, --columns=N        fill N columns down the page
  -a, --across                 fill columns from left to right
  -m, --merge                  place input files side by side
  -l, --length=N               lines per page including margins (66)
  -w, --width=N                set header and multi-column width (72)
  -W, --page-width=N           also clip single-column lines
  -n, --number-lines[=SEP[DIGITS]]  prefix lines with a number (5 digits, tab)
  -N, --first-line-number=N    number the first line N
  -t, --omit-header            drop top and bottom margins
  -T, --omit-pagination        also discard form feeds
  -h, --header=TEXT            replace the file name in page headings
  -D, --date-format=FORMAT     set the date style in page headings
  -F, -f, --form-feed          end each page with a form feed
  -r, --no-file-warnings       silence file open errors
      --help                   display these instructions
      --version                display the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("columns", None, Arg::Required),
    Spec::new("across", Some('a'), Arg::Flag),
    Spec::new("merge", Some('m'), Arg::Flag),
    Spec::new("length", Some('l'), Arg::Required),
    Spec::new("width", Some('w'), Arg::Required),
    Spec::new("page-width", Some('W'), Arg::Required),
    Spec::new("number-lines", Some('n'), Arg::Optional),
    Spec::new("first-line-number", Some('N'), Arg::Required),
    Spec::new("omit-header", Some('t'), Arg::Flag),
    Spec::new("omit-pagination", Some('T'), Arg::Flag),
    Spec::new("header", Some('h'), Arg::Required),
    Spec::new("date-format", Some('D'), Arg::Required),
    Spec::new("form-feed", Some('F'), Arg::Flag),
    Spec::short_only("form-feed", 'f'),
    Spec::new("no-file-warnings", Some('r'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

struct Style<'a> {
    length: usize,
    width: usize,
    columns: usize,
    merge: bool,
    across: bool,
    header: Option<&'a [u8]>,
    date: &'a [u8],
    margins: bool,
    discard: bool,
    feed: bool,
    clip: bool,
    number: Option<(u8, usize)>,
    start: usize,
}

fn positive(value: &[u8], name: &str) -> Result<usize, ExitCode> {
    let number = std::str::from_utf8(value)
        .ok()
        .and_then(|s| s.parse::<usize>().ok());
    number
        .filter(|&n| (1..=i32::MAX as usize).contains(&n))
        .ok_or_else(|| {
            let suffix = if number.is_some() {
                ": Numerical result out of range"
            } else {
                ""
            };
            DIAG.error(format_args!("{name}: ‘{}’{suffix}", value.diagnostic()), 1)
        })
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return DIAG.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    run(&args).unwrap_or_else(|e| e)
}
fn run(args: &[OsString]) -> Result<ExitCode, ExitCode> {
    let p = bu_opt::parse_native(OPTIONS, args, false, |s| {
        s.len() > 1 && s[1..].iter().all(u8::is_ascii_digit)
    })
    .map_err(|e| DIAG.usage_os(&e, 1))?;
    let mut style = Style {
        length: 66,
        width: 72,
        columns: 1,
        merge: false,
        across: false,
        header: None,
        date: b"%Y-%m-%d %H:%M",
        margins: true,
        discard: false,
        feed: false,
        clip: false,
        number: None,
        start: 1,
    };
    let mut quiet = false;
    for opt in &p.options {
        let val = opt.value.unwrap_or_default().as_bytes();
        match opt.name {
            "help" => return Ok(DIAG.help(HELP, 0)),
            "version" => return Ok(DIAG.version(env!("CARGO_PKG_VERSION"), 0)),
            "merge" => style.merge = true,
            "across" => style.across = true,
            "columns" => style.columns = positive(val, "invalid number of columns")?,
            "width" | "page-width" => {
                style.width = positive(val, "'-w PAGE_WIDTH' invalid number of characters")?;
                style.clip |= opt.name == "page-width"
            }
            "length" => style.length = positive(val, "'-l PAGE_LENGTH' invalid number of lines")?,
            "number-lines" => {
                let (sep, digits) = match val.split_first() {
                    Some((&c, rest)) if !c.is_ascii_digit() => (c, rest),
                    _ => (b'\t', val),
                };
                let n = if digits.is_empty() {
                    5
                } else {
                    positive(digits, "invalid number of digits")?
                };
                style.number = Some((sep, n));
            }
            "first-line-number" => style.start = positive(val, "invalid starting line number")?,
            "header" => style.header = Some(val),
            "date-format" => style.date = val,
            "omit-pagination" => {
                style.margins = false;
                style.discard = true;
            }
            "omit-header" => style.margins = false,
            "form-feed" => style.feed = true,
            "no-file-warnings" => quiet = true,
            _ => unreachable!(),
        }
    }
    let mut files = Vec::new();
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    for path in p.operands {
        if path.as_bytes().starts_with(b"-")
            && path.len() > 1
            && args[..end]
                .iter()
                .any(|a| std::ptr::eq(a.as_os_str(), path))
        {
            style.columns = positive(&path.as_bytes()[1..], "invalid number of columns")?;
        } else {
            files.push(path)
        }
    }
    if files.is_empty() {
        files.push(OsStr::new("-"))
    }
    if style.merge && (style.columns != 1 || style.across) {
        return Err(DIAG.error(
            "cannot specify number of columns when printing in parallel",
            1,
        ));
    }
    style.margins &= style.length > 10;
    style.clip |= style.columns > 1 || style.merge;
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for group in files.chunks(if style.merge { files.len() } else { 1 }) {
            let mut inputs = Vec::new();
            // Repeated dashes take their lines from the same standard input.
            let mut columns = Vec::new();
            let mut stdin = None;
            for &path in group {
                if let (true, Some(index)) = (path == "-", stdin) {
                    columns.push(index);
                    continue;
                }
                match bu_io::input(path) {
                    Ok(input) => {
                        if path == "-" {
                            stdin = Some(inputs.len());
                        }
                        columns.push(inputs.len());
                        inputs.push(input);
                    }
                    Err(e) => {
                        failed = true;
                        if !quiet {
                            DIAG.operand(path, bu_diag::file_error(&e));
                        }
                    }
                }
            }
            if !inputs.is_empty() {
                style.print(inputs, &columns, group[0], out)?;
            }
        }
        Ok(())
    });
    Ok(DIAG.finish(result, failed.into()))
}

fn date(file: Option<&OsStr>, fmt: &[u8]) -> io::Result<Vec<u8>> {
    let time = if let Some(name) = file {
        let meta = std::fs::metadata(name)?;
        Timestamp::new(meta.mtime(), meta.mtime_nsec() as u32)
    } else {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        Timestamp::new(now.as_secs() as i64, now.subsec_nanos())
    }
    .map_err(|_| io::Error::other("time out of range"))?;
    let zone = Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    let mut out = Vec::new();
    for chunk in fmt.utf8_chunks() {
        let text = zone
            .format(time, chunk.valid())
            .map_err(|_| io::Error::other("invalid date format"))?;
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(chunk.invalid());
    }
    Ok(out)
}

/// One file's lines, a page at a time. A form feed ends a partial line and
/// the page, and can be followed by one newline.
struct Source {
    input: Box<dyn BufRead>,
    lines: usize,
    limit: usize,
    /// The page ended at its line limit, so the next one can start with a
    /// form feed that does not add a page.
    full: bool,
    feed: bool,
    ended: bool,
}
impl Source {
    fn new(input: Box<dyn BufRead>, limit: usize) -> Self {
        Self {
            input,
            lines: 0,
            limit,
            full: false,
            feed: false,
            ended: false,
        }
    }
    fn next_page(&mut self) {
        self.full = self.lines == self.limit;
        self.lines = 0;
        self.feed = false;
        self.ended = false;
    }
    /// Whether another line starts on this page.
    fn line(&mut self) -> io::Result<bool> {
        while !self.ended {
            if self.lines == self.limit {
                self.ended = true;
                break;
            }
            match self.input.fill_buf()?.first() {
                None => self.ended = true,
                Some(12) => {
                    self.form_feed()?;
                    self.ended = self.lines != 0 || !self.full;
                    self.feed = self.ended;
                    self.full = false;
                }
                Some(_) => break,
            }
        }
        Ok(!self.ended)
    }
    fn form_feed(&mut self) -> io::Result<()> {
        self.input.consume(1);
        if self.input.fill_buf()?.first() == Some(&b'\n') {
            self.input.consume(1)
        }
        Ok(())
    }
    /// Pass on the line in pieces as they arrive.
    fn read(&mut self, mut take: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        self.lines += 1;
        loop {
            let bytes = self.input.fill_buf()?;
            let end = bytes.iter().position(|&c| c == b'\n' || c == 12);
            let (n, delimiter) = match end {
                Some(n) => (n, Some(bytes[n])),
                None => (bytes.len(), None),
            };
            if n == 0 && delimiter.is_none() {
                return Ok(());
            }
            take(&bytes[..n])?;
            self.input.consume(n);
            match delimiter {
                None => (),
                Some(12) => {
                    self.feed = true;
                    self.ended = true;
                    return self.form_feed();
                }
                Some(_) => {
                    self.input.consume(1);
                    return Ok(());
                }
            }
        }
    }
}

/// The length of a trailing character that needs more bytes.
fn unfinished(bytes: &[u8]) -> usize {
    (1..=bytes.len().min(3))
        .find(|n| {
            std::str::from_utf8(&bytes[bytes.len() - n..])
                .is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())
        })
        .unwrap_or(0)
}

/// The part of a row that one line can fill. The line arrives in pieces.
struct Cell {
    start: usize,
    width: usize,
    /// The start of a character that the last piece did not finish.
    partial: Vec<u8>,
    full: bool,
}

// Defer spaces so that a run crossing a column boundary can become a tab.
struct Row<'a, W> {
    out: &'a mut W,
    tabs: bool,
    pos: usize,
    sent: usize,
}
impl<W: Write> Row<'_, W> {
    fn spaces(&mut self) -> io::Result<()> {
        while self.tabs && self.sent < self.pos {
            let next = self.sent + 8 - self.sent % 8;
            if next > self.pos {
                break;
            }
            self.out
                .write_all(if next == self.sent + 1 { b" " } else { b"\t" })?;
            self.sent = next;
        }
        bu_io::pad(self.out, b' ', self.pos - self.sent)?;
        self.sent = self.pos;
        Ok(())
    }
    fn number(&mut self, number: usize, (sep, digits): (u8, usize)) -> io::Result<()> {
        let text = number.to_string();
        self.pos += digits.saturating_sub(text.len());
        self.spaces()?;
        self.out
            .write_all(&text.as_bytes()[text.len().saturating_sub(digits)..])?;
        self.pos += digits.min(text.len());
        self.sent = self.pos;
        if sep == b'\t' && self.tabs {
            self.pos += 8 - digits % 8;
        } else {
            self.out.write_all(&[sep])?;
            self.pos += if sep == b'\t' { 8 - self.pos % 8 } else { 1 };
            self.sent = self.pos;
        }
        Ok(())
    }
    fn cell(&mut self, width: usize) -> io::Result<Cell> {
        self.spaces()?;
        Ok(Cell {
            start: self.pos,
            width,
            partial: Vec::new(),
            full: false,
        })
    }
    fn text(&mut self, cell: &mut Cell, piece: &[u8], last: bool) -> io::Result<()> {
        if !self.tabs && cell.width == usize::MAX {
            return self.out.write_all(piece);
        }
        if cell.full {
            return Ok(());
        }
        let mut bytes = std::mem::take(&mut cell.partial);
        bytes.extend_from_slice(piece);
        if !last {
            cell.partial = bytes.split_off(bytes.len() - unfinished(&bytes));
        }
        for (i, u) in bytes.unit_indices() {
            let raw = &bytes[i..i + u.width()];
            let n = match u.scalar() {
                Some('\t') => 8 - self.pos.saturating_sub(cell.start) % 8,
                Some('\x08') => {
                    self.pos = self.pos.saturating_sub(1);
                    self.sent = self.sent.min(self.pos);
                    0
                }
                _ => bu_screen::columns(raw),
            };
            if self.pos.saturating_sub(cell.start) + n > cell.width {
                cell.full = true;
                break;
            }
            if self.tabs && matches!(u.scalar(), Some(' ' | '\t')) {
                self.pos += n
            } else {
                self.spaces()?;
                self.out.write_all(raw)?;
                self.pos += n;
                self.sent = self.pos;
            }
        }
        Ok(())
    }
    /// Copy a line from its source without holding it.
    fn line(&mut self, source: &mut Source, width: usize) -> io::Result<()> {
        let mut cell = self.cell(width)?;
        source.read(|piece| self.text(&mut cell, piece, false))?;
        self.text(&mut cell, &[], true)
    }
}

/// Keep the part of a line that can fit in a cell, with room for marks that
/// take no columns: 16 bytes for each column, and at least 4096 bytes.
fn hold(source: &mut Source, width: usize) -> io::Result<Vec<u8>> {
    let most = width.saturating_mul(16).max(4096);
    let mut line = Vec::new();
    source.read(|piece| {
        // Three more bytes show whether a character crosses the limit.
        let room = (most + 3).saturating_sub(line.len()).min(piece.len());
        line.extend_from_slice(&piece[..room]);
        Ok(())
    })?;
    if line.len() > most {
        let end = (0..=most).rev().find(|&n| line.is_boundary(n));
        line.truncate(end.unwrap_or(0));
    }
    Ok(line)
}

impl Style<'_> {
    fn print(
        &self,
        inputs: Vec<Box<dyn BufRead>>,
        files: &[usize],
        name: &OsStr,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let file = (!self.merge && name != "-").then_some(name);
        let title = self
            .header
            .or_else(|| file.map(OsStr::as_bytes))
            .unwrap_or_default();
        let date = if self.margins {
            date(file, self.date)?
        } else {
            Vec::new()
        };
        let height = if self.margins {
            self.length - 10
        } else {
            self.length
        };
        let count = if self.merge {
            files.len()
        } else {
            self.columns
        };
        let num_width = self
            .number
            .map_or(0, |(sep, d)| d + if sep == b'\t' { 8 - d % 8 } else { 1 });
        let left = if self.merge { num_width } else { 0 };
        let cell = self.width.saturating_sub(left + count - 1) / count;
        if count > 1 && cell == 0 {
            return Err(io::Error::other("page width too narrow"));
        }
        let limit = if self.merge { height } else { height * count };
        let mut sources: Vec<_> = inputs
            .into_iter()
            .enumerate()
            .map(|(i, input)| {
                let uses = files.iter().filter(|&&file| file == i).count();
                Source::new(input, limit * uses)
            })
            .collect();
        let text_width = if self.clip {
            cell.saturating_sub(num_width - left).max(1)
        } else {
            usize::MAX
        };
        let mut first = self.start;
        for page in 1usize.. {
            let mut started = false;
            for source in &mut sources {
                source.next_page();
                started |= source.line()? || source.feed;
            }
            if !started {
                break;
            }
            if self.margins {
                let label = format!("Page {page}");
                let spaces = self
                    .width
                    .saturating_sub(
                        bu_screen::columns(&date) + bu_screen::columns(title) + label.len(),
                    )
                    .max(2);
                out.write_all(b"\n\n")?;
                out.write_all(&date)?;
                bu_io::pad(out, b' ', spaces / 2)?;
                out.write_all(title)?;
                bu_io::pad(out, b' ', spaces - spaces / 2)?;
                writeln!(out, "{label}\n\n")?;
            }
            // Only columns that run down the page have to wait for its last
            // line, which decides how many rows there are.
            let held = if self.merge || self.across || count == 1 {
                None
            } else {
                let mut lines = Vec::new();
                while sources[0].line()? {
                    lines.push(hold(&mut sources[0], text_width)?);
                }
                Some(lines)
            };
            let mut rows = 0;
            let mut n = 0;
            loop {
                let more = match &held {
                    Some(lines) => rows < lines.len().div_ceil(count),
                    None => {
                        let mut more = false;
                        for source in &mut sources {
                            more |= source.line()?;
                        }
                        more
                    }
                };
                if !more {
                    break;
                }
                let mut row = Row {
                    out,
                    pos: 0,
                    sent: 0,
                    tabs: count > 1 || self.merge,
                };
                if let (true, Some(num)) = (self.merge, self.number) {
                    row.number(first + rows, num)?
                }
                for x in 0..count {
                    let mut line = None;
                    let mut idx = n;
                    if let Some(lines) = &held {
                        // Balance the last page by giving the first columns one extra line.
                        let (short, extra) = (lines.len() / count, lines.len() % count);
                        if rows >= short + usize::from(x < extra) {
                            break;
                        }
                        idx = x * short + x.min(extra) + rows;
                        line = Some(&lines[idx]);
                    } else if !self.merge && !sources[0].line()? {
                        break;
                    }
                    row.pos = row.pos.max(left + x * (cell + 1));
                    if let (false, Some(num)) = (self.merge, self.number) {
                        row.number(first + idx, num)?
                    }
                    let source = &mut sources[if self.merge { files[x] } else { 0 }];
                    if let Some(line) = line {
                        let mut cell = row.cell(text_width)?;
                        row.text(&mut cell, line, true)?
                    } else if source.line()? {
                        row.line(source, text_width)?
                    } else {
                        row.spaces()?
                    }
                    n += usize::from(!self.merge);
                }
                writeln!(row.out)?;
                rows += 1;
            }
            first += if self.merge { rows } else { n };
            let feed = sources.iter().any(|source| source.feed);
            if self.margins && !self.feed {
                bu_io::pad(out, b'\n', height - rows + 5)?
            } else if (self.margins || feed) && !self.discard {
                out.write_all(&[12])?
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_line_is_limited_at_a_character() {
        let text = "é".repeat(40_000) + "\nnext\n";
        let input: Box<dyn BufRead> = Box::new(io::Cursor::new(text));
        let mut source = Source::new(input, 2);
        assert!(source.line().unwrap());
        assert_eq!(hold(&mut source, 257).unwrap(), "é".repeat(2056).as_bytes());
        assert_eq!(hold(&mut source, 257).unwrap(), b"next");
    }
}
