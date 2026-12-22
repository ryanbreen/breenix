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
  -d, --double-space          insert a blank line after each row
  -o, --indent=N              indent output by N spaces
  -s, --separator[=CHAR]      separate columns with CHAR (default tab)
  -J, --join-lines            print full lines across columns
  -e, --expand-tabs[=CHAR[N]] expand input tabs
  -i, --output-tabs[=CHAR[N]] replace spaces with tabs
  -v, --show-nonprinting      escape nonprinting bytes in octal
      --pages=FIRST[:LAST]    print only the selected pages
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
    Spec::new("double-space", Some('d'), Arg::Flag),
    Spec::new("indent", Some('o'), Arg::Required),
    Spec::new("separator", Some('s'), Arg::Optional),
    Spec::new("join-lines", Some('J'), Arg::Flag),
    Spec::new("expand-tabs", Some('e'), Arg::Optional),
    Spec::new("output-tabs", Some('i'), Arg::Optional),
    Spec::new("show-nonprinting", Some('v'), Arg::Flag),
    Spec::new("pages", None, Arg::Required),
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

#[derive(Default)]
struct Layout {
    indent: usize,
    double: bool,
    join: bool,
    /// Whether -s or -J joins the columns with `separator` instead of gaps.
    separated: bool,
    /// The character between columns when they are separated; none for -s
    /// alone with a page width.
    separator: Option<u8>,
    /// Whether separated columns keep their widths, as with -s and a width.
    align: bool,
    input_tab: Option<(u8, usize)>,
    output_tab: Option<(u8, usize)>,
    octal: bool,
    first: usize,
    last: Option<usize>,
}

struct Style<'a> {
    layout: Layout,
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
        layout: Layout::default(),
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
    let (mut width_given, mut page_width) = (false, false);
    for opt in &p.options {
        let val = opt.value.unwrap_or_default().as_bytes();
        match opt.name {
            "help" => return Ok(DIAG.help(HELP, 0)),
            "version" => return Ok(DIAG.version(env!("CARGO_PKG_VERSION"), 0)),
            "double-space" => style.layout.double = true,
            "indent" => {
                style.layout.indent = if val == b"0" {
                    0
                } else {
                    positive(val, "invalid indentation")?
                }
            }
            "join-lines" => style.layout.join = true,
            "separator" => {
                style.layout.separated = true;
                style.layout.separator = match val {
                    [] => None,
                    [c] => Some(*c),
                    _ => return Err(DIAG.error("invalid separator", 1)),
                }
            }
            "show-nonprinting" => style.layout.octal = true,
            "expand-tabs" | "output-tabs" => {
                let (ch, stop) = match val.split_first() {
                    Some((&c, rest)) if !c.is_ascii_digit() => (c, rest),
                    _ => (b'\t', val),
                };
                let tab = Some((
                    ch,
                    if stop.is_empty() {
                        8
                    } else {
                        positive(stop, "invalid tab width")?
                    },
                ));
                if opt.name == "expand-tabs" {
                    style.layout.input_tab = tab;
                } else {
                    style.layout.output_tab = tab;
                }
            }
            "pages" => {
                let mut range = val.splitn(2, |&c| c == b':');
                style.layout.first = positive(range.next().unwrap(), "invalid first page")?;
                style.layout.last = range
                    .next()
                    .map(|v| positive(v, "invalid last page"))
                    .transpose()?;
                if style.layout.last.is_some_and(|n| n < style.layout.first) {
                    return Err(DIAG.error("invalid page range", 1));
                }
            }
            "merge" => style.merge = true,
            "across" => style.across = true,
            "columns" => style.columns = positive(val, "invalid number of columns")?,
            "width" | "page-width" => {
                let width = positive(val, "'-w PAGE_WIDTH' invalid number of characters")?;
                // -W sets the width whichever comes last.
                if opt.name == "page-width" || !page_width {
                    style.width = width;
                }
                page_width |= opt.name == "page-width";
                width_given = true;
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
    let multi = style.columns > 1 || style.merge;
    style.clip = page_width;
    if style.layout.join || style.layout.separated {
        // pr(1): -s alone separates with a tab without -w and with no
        // character with it, and keeps truncating columns when -w is set.
        // -J turns truncation off.
        let bare = style.layout.separated && style.layout.separator.is_none();
        if !(bare && width_given) {
            style.layout.separator.get_or_insert(b'\t');
        }
        style.layout.separated = true;
        style.clip &= !style.layout.join;
        style.clip |= width_given && multi && !style.layout.join;
        style.layout.align = style.clip && multi;
    } else {
        style.clip |= multi;
    }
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
                            DIAG.error(
                                format_args!(
                                    "{}: {}",
                                    bu_diag::input_name(path),
                                    bu_diag::file_error(&e)
                                ),
                                1,
                            );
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

/// A file, or standard input for one or more dashes.
type Input = Box<dyn BufRead>;

fn form_feed(input: &mut Input) -> io::Result<()> {
    input.consume(1);
    if input.fill_buf()?.first() == Some(&b'\n') {
        input.consume(1)
    }
    Ok(())
}

/// The lines that one file gives, a page at a time. A form feed ends a
/// partial line and the page, and can be followed by one newline. Repeated
/// dashes share an input, but each ends its own page.
struct Source {
    input: usize,
    lines: usize,
    limit: usize,
    /// The page ended at its line limit, so the next one can start with a
    /// form feed that does not add a page.
    full: bool,
    feed: bool,
    ended: bool,
}
impl Source {
    fn new(input: usize, limit: usize) -> Self {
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
    fn line(&mut self, inputs: &mut [Input]) -> io::Result<bool> {
        let input = &mut inputs[self.input];
        while !self.ended {
            if self.lines == self.limit {
                self.ended = true;
                break;
            }
            match input.fill_buf()?.first() {
                None => self.ended = true,
                Some(12) => {
                    form_feed(input)?;
                    self.ended = self.lines != 0 || !self.full;
                    self.feed = self.ended;
                    self.full = false;
                }
                Some(_) => break,
            }
        }
        Ok(!self.ended)
    }
    /// Pass on the line in pieces as they arrive.
    fn read(
        &mut self,
        inputs: &mut [Input],
        mut take: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let input = &mut inputs[self.input];
        self.lines += 1;
        loop {
            let bytes = input.fill_buf()?;
            let end = bytes.iter().position(|&c| c == b'\n' || c == 12);
            let (n, delimiter) = match end {
                Some(n) => (n, Some(bytes[n])),
                None => (bytes.len(), None),
            };
            if n == 0 && delimiter.is_none() {
                return Ok(());
            }
            take(&bytes[..n])?;
            input.consume(n);
            match delimiter {
                None => (),
                Some(12) => {
                    self.feed = true;
                    self.ended = true;
                    return form_feed(input);
                }
                Some(_) => {
                    input.consume(1);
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

/// Join a piece to the character that the last one left unfinished.
fn whole(partial: &mut Vec<u8>, piece: &[u8], last: bool) -> Vec<u8> {
    let mut bytes = std::mem::take(partial);
    bytes.extend_from_slice(piece);
    if !last {
        *partial = bytes.split_off(bytes.len() - unfinished(&bytes));
    }
    bytes
}

/// The columns a character takes when this many of its cell are in use.
fn advance(c: Option<char>, raw: &[u8], used: usize) -> usize {
    match c {
        Some('\t') => 8 - used % 8,
        Some('\x08') => 0,
        _ => bu_screen::columns(raw),
    }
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
    layout: &'a Layout,
    pos: usize,
    sent: usize,
}
impl<W: Write> Row<'_, W> {
    /// Write the blank run up to `pos`: a single column as a space, a longer
    /// run with a tab at each stop it reaches.
    fn spaces(&mut self) -> io::Result<()> {
        let single = self.pos == self.sent + 1;
        while self.tabs && !single && self.sent < self.pos {
            let (ch, stop) = self.layout.output_tab.unwrap_or((b'\t', 8));
            let next = self.sent + stop - self.sent % stop;
            if next > self.pos {
                break;
            }
            self.out.write_all(&[ch])?;
            self.sent = next;
        }
        // The output can be past `pos` when a separated column overflowed;
        // then what follows is written where the output is.
        bu_io::pad(self.out, b' ', self.pos.saturating_sub(self.sent))?;
        self.sent = self.sent.max(self.pos);
        Ok(())
    }
    fn number(&mut self, number: usize, (sep, digits): (u8, usize)) -> io::Result<()> {
        let text = number.to_string();
        self.pos += digits.saturating_sub(text.len());
        self.spaces()?;
        self.out
            .write_all(&text.as_bytes()[text.len().saturating_sub(digits)..])?;
        let shown = digits.min(text.len());
        self.pos += shown;
        self.sent += shown;
        if sep == b'\t' && self.tabs {
            self.pos += 8 - digits % 8;
        } else {
            self.out.write_all(&[sep])?;
            if sep == b'\t' {
                self.pos += 8 - self.pos % 8;
                self.sent += 8 - self.sent % 8;
            } else {
                self.pos += 1;
                self.sent += 1;
            }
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
        if !self.tabs
            && cell.width == usize::MAX
            && self.layout.input_tab.is_none()
            && !self.layout.octal
        {
            return self.out.write_all(piece);
        }
        if cell.full {
            return Ok(());
        }
        let bytes = whole(&mut cell.partial, piece, last);
        for (i, u) in bytes.unit_indices() {
            let raw = &bytes[i..i + u.width()];
            let used = self.pos.saturating_sub(cell.start);
            if let Some((_, stop)) = self.layout.input_tab.filter(|(ch, _)| raw == [*ch]) {
                let spaces = stop - used % stop;
                self.pos += spaces.min(cell.width.saturating_sub(used));
                if !self.tabs {
                    self.spaces()?;
                }
                continue;
            }
            if self.layout.octal && raw != b"\t" && u.scalar().is_none_or(char::is_control) {
                if used + 4 * raw.len() > cell.width {
                    cell.full = true;
                    break;
                }
                self.spaces()?;
                for b in raw {
                    write!(self.out, "\\{b:03o}")?;
                }
                self.pos += 4 * raw.len();
                self.sent += 4 * raw.len();
                continue;
            }
            let n = advance(u.scalar(), raw, used);
            if u.scalar() == Some('\x08') {
                self.pos = self.pos.saturating_sub(1);
                self.sent = self.sent.min(self.pos);
            }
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
                self.sent += n;
            }
        }
        Ok(())
    }
    /// Copy a line from its source without holding it.
    fn line(&mut self, source: &mut Source, inputs: &mut [Input], width: usize) -> io::Result<()> {
        let mut cell = self.cell(width)?;
        source.read(inputs, |piece| self.text(&mut cell, piece, false))?;
        self.text(&mut cell, &[], true)
    }
}

/// The most memory that the lines of a held page can use.
const PAGE: usize = 16 * 1024 * 1024;

/// The lines of one page, each cut where it leaves its cell.
#[derive(Default)]
struct Page {
    text: Vec<u8>,
    /// Where each line ends in the text.
    ends: Vec<u32>,
}
impl Page {
    fn line(&self, i: usize) -> &[u8] {
        let start = i.checked_sub(1).map_or(0, |i| self.ends[i]);
        &self.text[start as usize..self.ends[i] as usize]
    }
    fn check(&self) -> io::Result<()> {
        if self.text.len() + size_of_val(&self.ends[..]) > PAGE {
            return Err(io::Error::other("page too long to hold in columns"));
        }
        Ok(())
    }
    fn hold(&mut self, source: &mut Source, inputs: &mut [Input], width: usize) -> io::Result<()> {
        // A backspace in the cell's first column can leave it.
        let mut col = 0isize;
        let mut partial = Vec::new();
        let mut full = false;
        let mut fit = |piece: &[u8], last| {
            if full {
                return Ok(());
            }
            let bytes = whole(&mut partial, piece, last);
            for (i, u) in bytes.unit_indices() {
                let raw = &bytes[i..i + u.width()];
                let used = col.max(0) as usize;
                let n = advance(u.scalar(), raw, used);
                if used + n > width {
                    full = true;
                    break;
                }
                col += if u.scalar() == Some('\x08') {
                    -1
                } else {
                    n as isize
                };
                self.text.extend_from_slice(raw);
            }
            self.check()
        };
        source.read(inputs, |piece| fit(piece, false))?;
        fit(&[], true)?;
        self.ends.push(self.text.len() as u32);
        self.check()
    }
}

impl Style<'_> {
    fn print(
        &self,
        mut inputs: Vec<Input>,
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
        let body = if self.margins {
            self.length - 10
        } else {
            self.length
        };
        let spacing = if self.layout.double { 2 } else { 1 };
        let height = (body / spacing).max(1);
        let count = if self.merge {
            files.len()
        } else {
            self.columns
        };
        let num_width = self
            .number
            .map_or(0, |(sep, d)| d + if sep == b'\t' { 8 - d % 8 } else { 1 });
        let left = if self.merge { num_width } else { 0 };
        // Columns are a space apart, or a separator apart, or adjoin when -s
        // has no character.
        let gap = if self.layout.separated {
            usize::from(self.layout.separator.is_some())
        } else {
            1
        };
        let cell = self.width.saturating_sub(left + (count - 1) * gap) / count;
        // Several columns place themselves from the indent, which becomes
        // part of the row; a single column keeps its own positions.
        let multi = count > 1 || self.merge;
        let origin = if multi { self.layout.indent } else { 0 };
        if count > 1 && cell == 0 && self.clip {
            return Err(io::Error::other("page width too narrow"));
        }
        let limit = if self.merge { height } else { height * count };
        let mut sources: Vec<_> = files.iter().map(|&i| Source::new(i, limit)).collect();
        let text_width = if self.clip {
            cell.saturating_sub(num_width - left).max(1)
        } else {
            usize::MAX
        };
        let mut first = self.start;
        for page in 1..=self.layout.last.unwrap_or(usize::MAX) {
            let mut started = false;
            for source in &mut sources {
                source.next_page();
                started |= source.line(&mut inputs)? || source.feed;
            }
            if !started {
                break;
            }
            if page < self.layout.first {
                for source in &mut sources {
                    while source.line(&mut inputs)? {
                        source.read(&mut inputs, |_| Ok(()))?;
                        if !self.merge {
                            first += 1;
                        }
                    }
                }
                if self.merge {
                    first += sources.iter().map(|s| s.lines).max().unwrap_or(0);
                }
                continue;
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
                bu_io::pad(out, b' ', self.layout.indent)?;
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
                let mut page = Page::default();
                while sources[0].line(&mut inputs)? {
                    page.hold(&mut sources[0], &mut inputs, text_width)?;
                }
                Some(page)
            };
            let mut rows = 0;
            let mut n = 0;
            loop {
                let more = match &held {
                    Some(page) => rows < page.ends.len().div_ceil(count),
                    None => {
                        let mut more = false;
                        for source in &mut sources {
                            more |= source.line(&mut inputs)?;
                        }
                        more
                    }
                };
                if !more {
                    break;
                }
                if !multi {
                    bu_io::pad(out, b' ', self.layout.indent)?;
                }
                let mut row = Row {
                    layout: &self.layout,
                    out,
                    pos: origin,
                    sent: 0,
                    tabs: self.layout.output_tab.is_some()
                        || (multi && (!self.layout.separated || self.layout.align)),
                };
                if let (true, Some(num)) = (self.merge, self.number) {
                    row.number(first + rows, num)?
                }
                for x in 0..count {
                    let mut line = None;
                    let mut idx = n;
                    if let Some(page) = &held {
                        // Balance the last page by giving the first columns one extra line.
                        let lines = page.ends.len();
                        let (short, extra) = (lines / count, lines % count);
                        if rows >= short + usize::from(x < extra) {
                            break;
                        }
                        idx = x * short + x.min(extra) + rows;
                        line = Some(page.line(idx));
                    } else if !self.merge && !sources[0].line(&mut inputs)? {
                        break;
                    }
                    let start = origin + left + x * (cell + gap);
                    if !self.layout.separated {
                        row.pos = row.pos.max(start);
                    } else if self.layout.align && x != 0 {
                        // Fill the last column to its width; the separator,
                        // if any, follows it.
                        row.pos = row.pos.max(start - gap);
                    }
                    if x != 0 && (!self.layout.separated || self.layout.align) {
                        // A column's blanks end where the next column starts.
                        row.spaces()?;
                    }
                    if let (Some(sep), true) = (self.layout.separator, x != 0) {
                        row.spaces()?;
                        row.out.write_all(&[sep])?;
                        if self.layout.align {
                            // A column that overflowed its width leaves the
                            // output past the next column's start.
                            row.sent += 1;
                            row.pos = start;
                        } else {
                            row.pos = 0;
                            row.sent = 0;
                        }
                    }
                    if let (false, Some(num)) = (self.merge, self.number) {
                        row.number(first + idx, num)?
                    }
                    let source = &mut sources[if self.merge { x } else { 0 }];
                    if let Some(line) = line {
                        let mut cell = row.cell(text_width)?;
                        row.text(&mut cell, line, true)?
                    } else if source.line(&mut inputs)? {
                        row.line(source, &mut inputs, text_width)?
                    } else {
                        row.spaces()?
                    }
                    n += usize::from(!self.merge);
                }
                bu_io::pad(row.out, b'\n', spacing.min(body))?;
                rows += 1;
            }
            first += if self.merge { rows } else { n };
            let feed = sources.iter().any(|source| source.feed);
            if self.margins && !self.feed {
                bu_io::pad(out, b'\n', body - rows * spacing.min(body) + 5)?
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

    fn pages(
        options: &[&str],
        files: &[usize],
        input: impl BufRead + 'static,
    ) -> io::Result<Vec<u8>> {
        let number = |name: &str, default| {
            let value = options.iter().find_map(|s| s.strip_prefix(name));
            value.map_or(default, |s| s.parse().unwrap())
        };
        let style = Style {
            layout: Layout::default(),
            length: number("-l", 66),
            width: number("-w", 72),
            columns: number("-c", 1),
            merge: options.contains(&"-m"),
            across: false,
            header: None,
            date: b"",
            margins: false,
            discard: false,
            feed: false,
            clip: true,
            number: None,
            start: 1,
        };
        let mut out = Vec::new();
        style.print(vec![Box::new(input)], files, OsStr::new("-"), &mut out)?;
        Ok(out)
    }

    // Expected bytes are from GNU pr 9.7 with LC_ALL=C.
    #[test]
    fn a_form_feed_ends_only_its_own_column() {
        let input = io::Cursor::new("a\x0cb\nc\nd\n");
        let out = pages(&["-m", "-w9", "-l2"], &[0, 0], input).unwrap();
        assert_eq!(
            out.escape_ascii().to_string(),
            r"a    b\n     c\n\x0cd    \n"
        );
    }

    #[test]
    fn a_held_line_keeps_the_text_after_marks_without_width() {
        let input = [b"A", &[0; 5000][..], b"B\nC\n"].concat();
        let out = pages(&["-c2", "-w20"], &[0], io::Cursor::new(input)).unwrap();
        assert_eq!(out.len(), 5007);
        assert!(out.contains(&b'B'));
    }

    #[test]
    fn a_page_too_large_to_hold_is_an_error() {
        // Neither input ends, so only the limit can stop the reading.
        for byte in [b"\n", b"\0"] {
            let input = io::BufReader::new(io::repeat(byte[0]));
            assert!(pages(&["-c2", "-l2000000000"], &[0], input).is_err());
        }
    }
}
