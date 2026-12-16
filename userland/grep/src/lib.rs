mod options;
mod output;
mod search;

use bu_diag::{file_error, Diagnostics, TROUBLE};
use bu_walk::{Disk, Event, FileSystem, Follow, Node};
use options::{Binary, Dirs, Options};
use output::{Output, Palette, Row};
use search::Search;
use std::{
    cell::Cell,
    collections::VecDeque,
    fs,
    io::{self, BufRead, BufReader, Seek, SeekFrom, Write},
    os::fd::AsFd,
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

impl<W: Write> Run<'_, W> {
    fn error(&mut self, path: &str, e: io::Error) {
        self.failed = true;
        if !self.opts.silent {
            Diagnostics("grep").error(format_args!("{path}: {}", file_error(&e)), TROUBLE);
        }
    }

    fn operand(&mut self, file: &str) -> io::Result<()> {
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
        if !o.accepts(path, true, true) {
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
                let path = if o.implicit {
                    path.strip_prefix(".").unwrap_or(path)
                } else {
                    path
                };
                let name = path.to_string_lossy();
                match event {
                    Err(e) => self.error(&name, e),
                    Ok(Event::Cycle) => {
                        if !o.silent {
                            Diagnostics("grep").error(
                                format_args!("warning: {name}: recursive directory loop"),
                                TROUBLE,
                            );
                        }
                    }
                    Ok(Event::Leaf(node)) if !node.symlink && o.accepts(path, false, false) => {
                        match fs::metadata(path) {
                            Ok(m) if m.is_file() || o.devices.unwrap_or(o.logical) => {
                                result =
                                    self.scan(&name, &name, o.filename.unwrap_or(true), m.len())
                            }
                            Err(e) => self.error(&name, e),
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

    fn scan(&mut self, file: &str, name: &str, show: bool, size: u64) -> io::Result<()> {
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
                Diagnostics("grep").error(
                    format_args!("{name}: input file is also the output"),
                    TROUBLE,
                );
            }
            return Ok(());
        }
        let start = if file == "-" && o.max.is_some() {
            f.stream_position().ok()
        } else {
            None
        };
        let mut input = BufReader::new(f);
        let mut resume = None;
        let mut printer = Output {
            out: self.out,
            opts: o,
            palette: &self.palette,
            name,
            show,
            width: if o.tab && size > 0 {
                size.to_string().len()
            } else {
                0
            },
            previous: 0,
            printed: &mut self.printed,
        };
        let mut history = VecDeque::new();
        let (mut number, mut offset, mut count, mut trailing) = (0, 0, 0, 0);
        let mut binary = false;
        let ordinary = !o.quiet && o.list.is_none() && !o.count;
        let limit = o.max.unwrap_or(usize::MAX);
        let mut read_error = None;
        let mut inspected = 0;
        while count < limit || trailing > 0 {
            let mut bytes = Vec::new();
            // Inspect the buffered block before publishing a line. A NUL later
            // in this block also classifies its first record as binary.
            if o.binary != Binary::Text && o.delim != 0 && !binary && inspected == 0 {
                match input.fill_buf() {
                    Ok(buf) => {
                        binary = buf.contains(&0);
                        inspected = buf.len()
                    }
                    Err(e) => {
                        read_error = Some(e);
                        break;
                    }
                }
            }
            let len = match input.read_until(o.delim, &mut bytes) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    read_error = Some(e);
                    break;
                }
            };
            inspected = inspected.saturating_sub(len);
            if bytes.last() == Some(&o.delim) {
                bytes.pop();
            }
            if o.binary != Binary::Text && o.delim != 0 && bytes.contains(&0) {
                binary = true
            }
            if binary {
                if o.binary == Binary::Skip {
                    break;
                }
                // Binary detection allows NUL to terminate a record too.
                for part in bytes.split(|&b| b == 0) {
                    if self
                        .search
                        .spans(part, false)
                        .map_err(io::Error::other)?
                        .is_some()
                        != o.invert
                    {
                        self.matched = true;
                        count += 1;
                        if ordinary || o.list.is_some() || o.quiet || count == limit {
                            break;
                        }
                    }
                }
                if count != 0 && (ordinary || o.list.is_some() || o.quiet) {
                    if ordinary {
                        Diagnostics("grep").error(format_args!("{name}: binary file matches"), 0);
                    }
                    break;
                }
                continue;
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
                count += 1;
                if count == limit {
                    resume = Some(offset)
                }
                if o.quiet || o.list.is_some() {
                    break;
                }
                if !ordinary {
                    continue;
                }
                if o.binary == Binary::Detect && std::str::from_utf8(&row.bytes).is_err() {
                    Diagnostics("grep").error(format_args!("{name}: binary file matches"), 0);
                    break;
                }
                for prior in history.drain(..) {
                    printer.row(&prior, false)?
                }
                printer.row(&row, true)?;
                trailing = o.after;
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
        printer.summary(count)?;
        if let Some(e) = read_error {
            self.error(name, e)
        }
        Ok(())
    }
}

pub fn run(name: &str) -> ExitCode {
    let diag = Diagnostics("grep");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, TROUBLE);
    }
    if matches!(name, "egrep" | "fgrep") {
        let flag = if name == "egrep" { "-E" } else { "-F" };
        Diagnostics(name).error(
            format_args!("warning: {name} is obsolescent; using grep {flag}"),
            0,
        );
    }
    let o = match Options::parse(name, &options::arguments()) {
        Ok(o) => o,
        Err(e) => return diag.error(e, TROUBLE),
    };
    match o.mode {
        '?' => return diag.help(options::HELP, 0),
        'V' => return diag.version(env!("CARGO_PKG_VERSION"), 0),
        _ => {}
    }
    if o.max == Some(0) {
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
        Err(e) => diag.error(e, TROUBLE),
    }
}
