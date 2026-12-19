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
            for &path in group {
                match bu_io::input(path) {
                    Ok(input) => inputs.push(input),
                    Err(e) => {
                        failed = true;
                        if !quiet {
                            DIAG.operand(path, bu_diag::file_error(&e));
                        }
                    }
                }
            }
            if !inputs.is_empty() {
                style.print(&mut inputs, group[0], out)?;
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

// A form feed terminates a partial line and can be followed by one newline.
#[derive(Default)]
struct Page {
    lines: Vec<Vec<u8>>,
    feed: bool,
}
fn read_page(input: &mut dyn BufRead, limit: usize, after_page: bool) -> io::Result<Page> {
    let mut page = Page::default();
    let mut line = Vec::new();
    let mut skip_break = after_page;
    while page.lines.len() < limit {
        let bytes = input.fill_buf()?;
        if bytes.is_empty() {
            if !line.is_empty() {
                page.lines.push(line)
            }
            break;
        }
        let n = bytes
            .iter()
            .position(|&c| c == b'\n' || c == 12)
            .unwrap_or(bytes.len());
        let delimiter = bytes.get(n).copied();
        line.extend_from_slice(&bytes[..n]);
        input.consume(n + usize::from(delimiter.is_some()));
        if delimiter == Some(12) {
            if input.fill_buf()?.first() == Some(&b'\n') {
                input.consume(1)
            }
            if !skip_break || !line.is_empty() {
                if !line.is_empty() {
                    page.lines.push(line)
                }
                page.feed = true;
                break;
            }
        } else if delimiter.is_some() {
            page.lines.push(std::mem::take(&mut line))
        }
        skip_break = false;
    }
    Ok(page)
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
    fn text(&mut self, bytes: &[u8], width: usize) -> io::Result<()> {
        self.spaces()?;
        if !self.tabs && width == usize::MAX {
            return self.out.write_all(bytes);
        }
        let start = self.pos;
        for (i, u) in bytes.unit_indices() {
            let raw = &bytes[i..i + u.width()];
            let n = match u.scalar() {
                Some('\t') => 8 - self.pos.saturating_sub(start) % 8,
                Some('\x08') => {
                    self.pos = self.pos.saturating_sub(1);
                    self.sent = self.sent.min(self.pos);
                    0
                }
                _ => bu_screen::columns(raw),
            };
            if self.pos.saturating_sub(start) + n > width {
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
}

impl Style<'_> {
    fn print(
        &self,
        inputs: &mut [Box<dyn BufRead>],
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
            inputs.len()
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
        let mut previous = vec![false; inputs.len()];
        let mut first = self.start;
        for page in 1usize.. {
            let mut sources = Vec::new();
            for (input, full) in inputs.iter_mut().zip(&mut previous) {
                let data = read_page(input, limit, *full)?;
                *full = data.lines.len() == limit;
                sources.push(data);
            }
            let feed = sources.iter().any(|p| p.feed);
            let n = sources.iter().map(|p| p.lines.len()).max().unwrap_or(0);
            if n == 0 && !feed {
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
            let rows = if self.merge { n } else { n.div_ceil(count) };
            for y in 0..rows {
                let mut row = Row {
                    out,
                    pos: 0,
                    sent: 0,
                    tabs: count > 1 || self.merge,
                };
                if let (true, Some(num)) = (self.merge, self.number) {
                    row.number(first + y, num)?
                }
                for x in 0..count {
                    // Balance the last page by giving the first n % count columns one extra line.
                    let idx = if self.merge {
                        y
                    } else if self.across {
                        y * count + x
                    } else {
                        if y >= n / count + usize::from(x < n % count) {
                            break;
                        }
                        x * (n / count) + x.min(n % count) + y
                    };
                    if idx >= n {
                        break;
                    }
                    row.pos = row.pos.max(left + x * (cell + 1));
                    if let (false, Some(num)) = (self.merge, self.number) {
                        row.number(first + idx, num)?
                    }
                    let width = if self.clip {
                        cell.saturating_sub(num_width - left).max(1)
                    } else {
                        usize::MAX
                    };
                    let source = if self.merge { x } else { 0 };
                    if let Some(line) = sources[source].lines.get(idx) {
                        row.text(line, width)?
                    } else {
                        row.spaces()?
                    }
                }
                writeln!(row.out)?;
            }
            first += n;
            if self.margins && !self.feed {
                bu_io::pad(out, b'\n', height - rows + 5)?
            } else if (self.margins || feed) && !self.discard {
                out.write_all(&[12])?
            }
        }
        Ok(())
    }
}
