//! GNU tar 1.35, Informative Output, Interactive Operation, and Modifying
//! File and Member Names. Keep the listing separate from archive data.
use super::*;
use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::fs::File;
use std::io::{BufRead, IsTerminal};

#[derive(Default)]
pub struct Display {
    pub quote: reporting::Quoting,
    pub blocks: bool,
    pub transformed: bool,
    pub utc: bool,
    pub full_time: bool,
    pub detailed: bool,
    pub interactive: bool,
    pub stdin_used: bool,
    pub index: Option<Vec<u8>>,
    file: Option<File>,
    tty: RefCell<Option<io::BufReader<File>>>,
    zone: OnceCell<bu_time::Zone>,
    time_width: Cell<usize>,
    terminal: OnceCell<bool>,
}

impl Display {
    pub(super) fn has_index(&self) -> bool {
        self.file.is_some()
    }
}

fn open_error(name: &[u8], err: io::Error) -> io::Error {
    let mut out = io::stderr().lock();
    let _ = out.write_all(&[b"tar: ", name].concat());
    let _ = writeln!(out, ": Cannot open: {}", bu_diag::file_error(&err));
    bad("Error is not recoverable: exiting now")
}

impl Options {
    pub fn verbose(&mut self) {
        self.display.detailed = self.tar && self.verbose;
        self.verbose = true;
    }

    pub fn start_display(&mut self) -> Result<()> {
        if let Some(name) = self.display.index.take() {
            self.display.file = Some(File::create(path(&name)).map_err(|e| open_error(&name, e))?);
        }
        self.progress.start()
    }

    pub fn messages(&self) -> Box<dyn Write + '_> {
        if let Some(file) = &self.display.file {
            Box::new(file)
        } else if self.messages_on_stderr() {
            Box::new(io::stderr().lock())
        } else {
            Box::new(io::stdout().lock())
        }
    }

    fn messages_on_stderr(&self) -> bool {
        self.op == b'c' && self.archive == b"-"
            || !self.tar && self.op != b't'
            || self.op == b'x' && self.extraction.stdout
    }

    /// An unquoted name in the message stream.
    pub(super) fn plain<'a>(&self, name: &'a [u8]) -> Cow<'a, [u8]> {
        let terminal = self.display.terminal.get_or_init(|| {
            if let Some(file) = &self.display.file {
                file.is_terminal()
            } else if self.messages_on_stderr() {
                io::stderr().is_terminal()
            } else {
                io::stdout().is_terminal()
            }
        });
        bu_quote::shown(name, *terminal)
    }

    pub fn confirm(&self, action: &str, name: &[u8]) -> Result<bool> {
        if !self.display.interactive {
            return Ok(true);
        }
        let mut tty = self.display.tty.borrow_mut();
        if (self.display.stdin_used || self.op != b'c' && self.archive == b"-") && tty.is_none() {
            let file = File::open("/dev/tty").map_err(|e| open_error(b"/dev/tty", e))?;
            *tty = Some(io::BufReader::new(file));
        }
        let mut out = self.messages();
        write!(out, "{action} ‘")?;
        out.write_all(&self.plain(name))?;
        write!(out, "’?")?;
        out.flush()?;
        match tty.as_mut() {
            Some(reader) => answer(reader, &mut out),
            None => answer(&mut io::stdin().lock(), &mut out),
        }
    }

    pub fn marker(&self, block: u64, what: &str) -> Result<()> {
        if self.display.blocks {
            writeln!(self.messages(), "block {block}: ** {what} **")?;
        }
        Ok(())
    }

    pub fn block_number(&self, block: u64) -> Result<()> {
        if self.display.blocks {
            write!(self.messages(), "block {block}: ")?;
        }
        Ok(())
    }

    // A preview is only a listing. Drop the prefix through the last parent
    // component before stripping, even if that leaves a blank listing line.
    // Extraction separately validates each destination with extract::clean.
    fn preview_name(&self, name: &mut Vec<u8>, kind: usize) -> Result<()> {
        *name = self.rewrite(std::mem::take(name), kind)?;
        let mut cut = 0;
        if !self.absolute {
            let mut offset = 0;
            for part in name.split_inclusive(|&b| b == b'/') {
                if matches!(part, b".." | b"../") || (offset == cut && part == b"/") {
                    cut = offset + part.len();
                }
                offset += part.len();
            }
            if cut != 0 {
                let what = if kind == 0 {
                    "member names"
                } else {
                    "hard link targets"
                };
                let mut err = io::stderr().lock();
                err.write_all(b"tar: Removing leading `")?;
                err.write_all(&reporting::named(&name[..cut]))?;
                writeln!(err, "' from {what}")?;
            }
        }
        for _ in 0..self.strip {
            let Some(slash) = name[cut..].iter().position(|&b| b == b'/') else {
                name.clear();
                return Ok(());
            };
            cut += slash + 1;
        }
        name.drain(..cut);
        Ok(())
    }

    pub fn preview(&self, e: &mut Entry) -> Result<()> {
        if self.display.transformed {
            self.preview_name(&mut e.name, 0)?;
            if e.hard {
                self.preview_name(&mut e.link, 2)?;
            } else if e.kind() == SYM {
                e.link = self.rewrite(std::mem::take(&mut e.link), 1)?;
            }
        }
        listing(self, e, e.header_block, &e.name)
    }
}

// Keep only the first byte, even on an unbounded input line.
fn answer(input: &mut impl BufRead, out: &mut impl Write) -> Result<bool> {
    // A totals signal can interrupt a blocking terminal or pipe read.
    let first = loop {
        match input.fill_buf() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => break result?.first().copied(),
        }
    };
    if first.is_none() {
        writeln!(out)?;
    } else {
        input.skip_until(b'\n')?;
    }
    Ok(matches!(first, Some(b'y' | b'Y')))
}

#[test]
fn interrupted_reply() {
    struct Reply(bool);
    impl Read for Reply {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
            if !std::mem::replace(&mut self.0, true) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            b"yes\nno\n".as_slice().read(buf)
        }
    }
    let mut input = io::BufReader::new(Reply(false));
    assert!(answer(&mut input, &mut io::sink()).unwrap());
    assert!(!answer(&mut input, &mut io::sink()).unwrap());
}

fn mode(e: &Entry) -> Vec<u8> {
    let mut s = b"----------".to_vec();
    s[0] = match e.kind() {
        DIR => b'd',
        SYM => b'l',
        BLOCK => b'b',
        CHAR => b'c',
        FIFO => b'p',
        SOCKET => b's',
        _ if e.hard => b'h',
        _ => b'-',
    };
    for i in 0..9 {
        if e.mode & (256 >> i) != 0 {
            s[1 + i] = b"rwx"[i % 3]
        }
    }
    for (bit, i, c) in [(0o4000, 3, b's'), (0o2000, 6, b's'), (0o1000, 9, b't')] {
        if e.mode & bit != 0 {
            s[i] = if s[i] == b'-' {
                c.to_ascii_uppercase()
            } else {
                c
            }
        }
    }
    s
}
/// Whether a cpio listing shows this time of day rather than the year:
/// measured, for times within half an average Gregorian year before now,
/// and not for times after now.
fn recent(mtime: i64) -> bool {
    const HALF_YEAR: i64 = 31_556_952 / 2;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    mtime <= now && mtime > now.saturating_sub(HALF_YEAR)
}

pub fn listing(o: &Options, e: &Entry, block: u64, name: &[u8]) -> Result<()> {
    describe(o, e, block, name, false)
}
pub(super) fn describe(
    o: &Options,
    e: &Entry,
    block: u64,
    name: &[u8],
    volume: bool,
) -> Result<()> {
    o.block_number(block)?;
    let mut out = o.messages();
    let detail = if o.op == b't' {
        o.verbose
    } else {
        o.display.detailed
    };
    if detail {
        let mut user = e.user.clone();
        let mut group = e.group.clone();
        if !o.tar {
            user = create::account("/etc/passwd", e.uid);
            group = create::account("/etc/group", e.gid)
        }
        if o.numeric || user.is_empty() {
            user = e.uid.to_string().into_bytes()
        }
        if o.numeric || group.is_empty() {
            group = e.gid.to_string().into_bytes()
        }
        let zone = o.display.zone.get_or_init(|| {
            if o.display.utc {
                return bu_time::Zone::utc();
            }
            bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
                .unwrap_or_else(|_| bu_time::Zone::utc())
        });
        let t = bu_time::Timestamp::new(e.mtime.0, 0).map_err(|_| bad("invalid file time"))?;
        let mut time = zone
            .format(
                t,
                if o.display.full_time {
                    "%Y-%m-%d %H:%M:%S"
                } else if o.tar {
                    "%Y-%m-%d %H:%M"
                } else if recent(e.mtime.0) {
                    "%b %e %H:%M"
                } else {
                    "%b %e  %Y"
                },
            )
            .map_err(|_| bad("invalid listing date"))?;
        if o.display.full_time && e.mtime.1 != 0 {
            // GNU tar 1.35, fraction capture: omit insignificant zeros.
            time.push_str(format!(".{:09}", e.mtime.1).trim_end_matches('0'));
        }
        if volume {
            out.write_all(b"V---------")?;
        } else {
            out.write_all(&mode(e))?;
        }
        if o.xattrs.enabled {
            out.write_all(if e.xattrs.is_empty() { b" " } else { b"*" })?;
        }
        let (user, group) = (o.plain(&user), o.plain(&group));
        if o.tar {
            out.write_all(&[b" ", &user[..], b"/", &group[..]].concat())?;
            // The list golden places the units digit in column 30.
            let width = 17usize.saturating_sub(user.len() + group.len()).max(1);
            // GNU 1.35 interleave keeps the width of earlier fractional times.
            let time_width = o.display.time_width.get().max(time.len());
            o.display.time_width.set(time_width);
            write!(out, " {:width$} {time:time_width$} ", e.size)?
        } else {
            write!(out, " {:3} ", e.nlink)?;
            out.write_all(&user)?;
            write!(
                out,
                "{:width$}",
                "",
                width = 9usize.saturating_sub(user.len())
            )?;
            out.write_all(&group)?;
            // A cpio record's size field holds a symbolic link's target,
            // which the reader moves into the entry's link.
            let size = if e.kind() == SYM {
                e.link.len() as u64
            } else {
                e.size
            };
            write!(
                out,
                " {:width$} {time} ",
                size,
                width = 16usize.saturating_sub(group.len())
            )?
        }
    }
    out.write_all(&o.quoted(name))?;
    if detail && volume {
        out.write_all(b"--Volume Header--")?;
    }
    if o.tar && e.kind() == DIR && !name.ends_with(b"/") {
        out.write_all(b"/")?;
    }
    if detail && (e.kind() == SYM || e.hard) {
        out.write_all(if e.hard { b" link to " } else { b" -> " })?;
        out.write_all(&o.quoted(&e.link))?
    }
    out.write_all(b"\n")?;
    if o.op == b't' && o.display.detailed {
        for attr in &e.xattrs {
            write!(out, "  x: {} ", attr.value.len())?;
            out.write_all(&o.plain(&attr.name))?;
            out.write_all(b"\n")?;
        }
    }
    Ok(())
}
