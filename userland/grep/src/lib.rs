#![forbid(unsafe_code)]
mod literals;
mod options;
mod output;
mod search;

use bu_diag::{file_error, Diagnostics, TROUBLE};
use bu_walk::{Disk, Event, FileSystem, Follow, Node};
pub use options::TABLE as OPTIONS;
use options::{Binary, Dirs, Options};
use output::{Output, Palette, Row};
use search::Search;
use std::{
    cell::Cell,
    collections::VecDeque,
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader, Seek, SeekFrom, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    process::ExitCode,
};

// Filter before descending so excluded subtrees cannot produce spurious
// lookup errors. Once -q succeeds the walker need not open another path.
struct Tree<'a> {
    opts: &'a Options,
    done: Cell<bool>,
}
impl FileSystem for Tree<'_> {
    fn stat(&self, path: &Path, follow: bool) -> io::Result<Node> {
        Disk.stat(path, follow)
    }
    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        if self.done.get() {
            return Ok(vec![]);
        }
        let mut entries = Disk.children(path)?;
        entries.retain(|child| self.opts.accepts(child, true, false) || !child.is_dir());
        Ok(entries)
    }
}

fn identity(file: &fs::File) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().ok()?;
    m.is_file().then_some((m.dev(), m.ino()))
}

fn report(path: &OsStr, message: &str) {
    let mut err = io::stderr().lock();
    let _ = err.write_all(b"grep: ");
    let _ = err.write_all(path.as_bytes());
    let _ = writeln!(err, ": {message}");
}

struct Run<'a, W> {
    opts: &'a Options,
    search: Search,
    output: Option<(u64, u64)>,
    palette: Palette,
    out: &'a mut W,
    matched: bool,
    failed: bool,
    printed: bool,
}

// Input ends at LF. A match selects its whole line once, including
// overlapping matches. Inverted output can copy entire gaps at once.
fn scan_lines(
    re: &bu_regex::Union,
    mut buf: &[u8],
    o: &Options,
    out: &mut impl Write,
) -> io::Result<usize> {
    let mut count = 0;
    loop {
        let hit = re.find_at_bytes(buf, 0).map_err(io::Error::other)?;
        let (start, end) = match &hit {
            Some(m) => {
                let start = buf[..m.start]
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |i| i + 1);
                let end = m.end + buf[m.end..].iter().position(|&b| b == b'\n').unwrap() + 1;
                (start, end)
            }
            None => (buf.len(), buf.len()),
        };
        let selected = if o.invert {
            &buf[..start]
        } else {
            &buf[start..end]
        };
        if !selected.is_empty() {
            if o.count {
                count += if o.invert {
                    selected.iter().filter(|&&b| b == b'\n').count()
                } else {
                    1
                };
            } else {
                out.write_all(selected)?;
                count = 1;
            }
        }
        if end == buf.len() {
            return Ok(count);
        }
        buf = &buf[end..];
    }
}

impl<W: Write> Run<'_, W> {
    fn error(&mut self, path: &OsStr, e: io::Error) {
        self.failed = true;
        if !self.opts.silent {
            report(path, &file_error(&e));
        }
    }

    fn operand(&mut self, file: &OsStr) -> io::Result<()> {
        let o = self.opts;
        let path = Path::new(file);
        let show = o.filename.unwrap_or(o.files.len() > 1);
        if file == "-" {
            return self.scan(file, &o.label, show, 0);
        }
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                self.error(file, e);
                return Ok(());
            }
        };
        if !meta.is_dir() {
            if o.accepts(path, false, true) && (meta.is_file() || o.devices.unwrap_or(true)) {
                self.scan(file, file, show, meta.len())?;
            }
            return Ok(());
        }
        if !o.implicit && !o.accepts(path, true, true) {
            return Ok(());
        }
        match o.dirs {
            Dirs::Skip => return Ok(()),
            Dirs::Read => {
                self.error(file, io::Error::from_raw_os_error(21));
                return Ok(());
            }
            Dirs::Recurse => {}
        }
        let tree = Tree {
            opts: o,
            done: Cell::new(false),
        };
        let mut result = Ok(());
        let follow = if o.logical {
            Follow::Logical
        } else {
            Follow::Arguments
        };
        bu_walk::walk(
            &tree,
            path,
            bu_walk::Options {
                follow,
                ..Default::default()
            },
            |path, event| {
                if tree.done.get() {
                    return;
                }
                let disk_path = path.as_os_str();
                let path = if o.implicit {
                    path.strip_prefix(".").unwrap_or(path)
                } else {
                    path
                };
                let name = path.as_os_str();
                match event {
                    Err(e) => self.error(name, e),
                    Ok(Event::Cycle) => {
                        if !o.silent {
                            report(name, "warning: recursive directory loop");
                        }
                    }
                    Ok(Event::Leaf(node)) if !node.symlink && o.accepts(path, false, false) => {
                        match fs::metadata(path) {
                            Ok(m) if m.is_file() || o.devices.unwrap_or(o.logical) => {
                                result =
                                    self.scan(disk_path, name, o.filename.unwrap_or(true), m.len())
                            }
                            Err(e) => self.error(name, e),
                            _ => {}
                        }
                    }
                    _ => {}
                }
                tree.done.set(result.is_err() || o.quiet && self.matched)
            },
        );
        result
    }

    fn scan(&mut self, file: &OsStr, name: &OsStr, show: bool, size: u64) -> io::Result<()> {
        // Duplicate seekable stdin so -m can put the shared open file
        // description back just after the last selected record, even with -A.
        let o = self.opts;
        let input_file = if file == "-" {
            io::stdin().as_fd().try_clone_to_owned().map(fs::File::from)
        } else {
            fs::File::open(file)
        };
        let mut f = match input_file {
            Ok(f) => f,
            Err(e) => {
                self.error(name, e);
                return Ok(());
            }
        };
        if !o.quiet
            && !o.count
            && o.list.is_none()
            && self.output.is_some()
            && identity(&f) == self.output
        {
            self.failed = true;
            if !o.silent {
                report(name, "input file is also the output");
            }
            return Ok(());
        }
        let start = if file == "-" && o.max.is_some() {
            f.stream_position().ok()
        } else {
            None
        };
        // -T aligns numbers on the size of a regular file. The size of a pipe
        // is unknown, so its numbers take the width of the largest offset.
        let width = if !o.tab {
            0
        } else if size > 0 {
            size.to_string().len()
        } else if f.metadata().is_ok_and(|m| !m.is_file()) {
            i64::MAX.to_string().len()
        } else {
            0
        };
        let mut input = BufReader::with_capacity(128 * 1024, f);
        let mut resume = None;
        let mut printer = Output {
            out: self.out,
            opts: o,
            palette: &self.palette,
            name,
            show,
            width,
            previous: 0,
            suppressed: false,
            printed: &mut self.printed,
        };
        let mut history = VecDeque::new();
        let (mut number, mut offset, mut count, mut trailing) = (0, 0, 0, 0);
        let mut binary = false;
        let ordinary = !o.quiet && o.list.is_none() && !o.count;
        let limit = o.max.unwrap_or(usize::MAX);
        let mut read_error = None;
        let mut inspected = 0usize;
        let detect = o.binary != Binary::Text && o.delim != 0;
        let lines = if o.delim == b'\n'
            && !show
            && !o.number
            && !o.byte
            && !o.context
            && !o.only
            && !o.color
            && !o.flush
            && !o.quiet
            && o.list.is_none()
            && o.max.is_none()
        {
            self.search.lines(o)
        } else {
            None
        };
        let mut fresh = false;
        'records: while count < limit || trailing > 0 {
            let mut bytes = Vec::new();
            let mut len = 0;
            let mut repeats = 1;
            loop {
                let buf = match input.fill_buf() {
                    Ok([]) if len == 0 => break 'records,
                    Ok([]) => break,
                    Ok(buf) => buf,
                    Err(e) => {
                        read_error = Some(e);
                        break 'records;
                    }
                };
                // Classify the buffered block before publishing its first line.
                if inspected == 0 {
                    inspected = buf.len();
                    fresh = true;
                    if detect && !binary && buf.contains(&0) {
                        binary = true;
                        if o.binary == Binary::Skip {
                            break 'records;
                        }
                    }
                }
                // Leave a partial record for the original assembler. A
                // malformed block also needs its per-line binary handling.
                if fresh && len == 0 && !binary {
                    fresh = false;
                    if let Some(re) = lines {
                        if let Some(last) = buf.iter().rposition(|&b| b == b'\n') {
                            let block = &buf[..=last];
                            if !detect || std::str::from_utf8(block).is_ok() {
                                let hits = scan_lines(re, block, o, printer.out)?;
                                self.matched |= hits != 0;
                                count += hits;
                                input.consume(last + 1);
                                inspected -= last + 1;
                                continue 'records;
                            }
                        }
                    }
                }
                // A sparse extent can contain millions of identical empty records.
                if binary && bytes.is_empty() && buf[0] == 0 {
                    repeats = buf.iter().take_while(|&&b| b == 0).count();
                    input.consume(repeats);
                    inspected = inspected.saturating_sub(repeats);
                    len += repeats;
                    break;
                }
                let end = buf.iter().position(|&b| b == o.delim || binary && b == 0);
                let n = end.unwrap_or(buf.len());
                bytes.extend_from_slice(&buf[..n]);
                let used = n + usize::from(end.is_some());
                inspected = inspected.saturating_sub(used);
                input.consume(used);
                len += used;
                if end.is_some() {
                    break;
                }
            }
            number += 1;
            let mut row = Row {
                bytes,
                line: number,
                offset,
                hits: Vec::new(),
            };
            offset += len as u64;
            let hits = self
                .search
                .spans(&row.bytes, ordinary && (o.only || o.color))
                .map_err(io::Error::other)?;
            // After -m, finish the trailing window without counting another
            // selection or extending the window on a matching context row.
            let selected = count < limit && hits.is_some() != o.invert;
            row.hits = hits.unwrap_or_default();
            if selected {
                self.matched = true;
                count += repeats.min(limit - count);
                if count == limit {
                    resume = Some(offset)
                }
                if o.quiet || o.list.is_some() {
                    break;
                }
                if !ordinary {
                    continue;
                }
                if binary {
                    printer.suppressed = true;
                    break;
                }
                for prior in history.drain(..) {
                    printer.row(&prior, false)?
                }
                printer.row(&row, true)?;
                trailing = o.after;
            } else if binary {
                trailing = 0;
            } else if trailing > 0 {
                printer.row(&row, false)?;
                trailing -= 1;
            } else if ordinary && o.before > 0 {
                if history.len() == o.before {
                    history.pop_front();
                }
                history.push_back(row);
            }
        }
        if let (Some(start), Some(end)) = (start, resume) {
            input.seek(SeekFrom::Start(start + end))?;
        }
        if printer.suppressed && o.binary == Binary::Detect {
            report(name, "binary file matches");
        }
        printer.summary(count)?;
        if let Some(e) = read_error {
            self.error(name, e)
        }
        Ok(())
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("grep", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics("grep");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, TROUBLE);
    }
    let o = match Options::parse(name, &options::arguments(argv.skip(1))) {
        Ok(o) => o,
        Err(options::ParseError::File(path, e)) => {
            report(&path, &file_error(&e));
            return TROUBLE.into();
        }
        Err(options::ParseError::Usage) => {
            eprintln!("Usage: grep [OPTION]... PATTERNS [FILE]...\nTry 'grep --help' for more information.");
            return TROUBLE.into();
        }
        Err(options::ParseError::Trouble(e)) => return diag.error(e, TROUBLE),
        Err(options::ParseError::Directory(value)) => {
            let mut err = io::stderr().lock();
            let reason = if matches!(value.as_bytes(), b"" | b"r" | b"re") {
                "ambiguous"
            } else {
                "invalid"
            };
            let _ = write!(err, "grep: {reason} argument ");
            let _ = err.write_all(&bu_quote::Style::Locale.quote_bytes(value.as_bytes()));
            let _ = writeln!(
                err,
                " for ‘--directories’
Valid arguments are:
  - ‘read’
  - ‘recurse’
  - ‘skip’
Usage: grep [OPTION]... PATTERNS [FILE]...
Try 'grep --help' for more information."
            );
            return ExitCode::FAILURE;
        }
    };
    match o.mode {
        '?' => return diag.help(options::HELP, 0),
        'V' => return Diagnostics(name).version(version, 0),
        _ => {}
    }
    if o.list != Some(false)
        && (o.max == Some(0)
            || !o.invert && o.patterns.is_empty()
            || o.invert && !o.exact && !o.word && o.patterns.iter().any(Vec::is_empty))
    {
        return ExitCode::FAILURE;
    }
    let search = match Search::new(&o) {
        Ok(s) => s,
        Err(e) => return diag.error(e, TROUBLE),
    };
    let mut status = 1;
    let result = bu_io::stdout(|out| {
        let mut state = Run {
            opts: &o,
            search,
            output: io::stdout()
                .as_fd()
                .try_clone_to_owned()
                .ok()
                .and_then(|fd| identity(&fs::File::from(fd))),
            palette: Palette::new(o.color),
            out,
            matched: false,
            failed: false,
            printed: false,
        };
        for file in &o.files {
            state.operand(file)?;
            if o.quiet && state.matched {
                break;
            }
        }
        status = if o.quiet && state.matched {
            0
        } else if state.failed {
            TROUBLE
        } else {
            u8::from(!state.matched)
        };
        Ok(())
    });
    match result {
        Ok(()) => status.into(),
        Err(e) => diag.error(format!("write error: {}", file_error(&e)), TROUBLE),
    }
}
