//! What zip says while it works, on the terminal and in its log.
use super::options::{Method, Options};
use super::record::{Item, Verb};
use super::*;

pub(super) struct Report {
    /// Messages go to stderr when the archive itself is stdout.
    stderr: bool,
    pub quiet: bool,
    pub verbose: bool,
    log: Option<File>,
    log_all: bool,
}
impl Report {
    pub fn new(o: &Options, stderr: bool) -> Self {
        Self {
            stderr,
            quiet: o.has("q"),
            verbose: o.has("v"),
            log: None,
            log_all: o.has("li"),
        }
    }
    fn now() -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        Timestamp::new(now, 0)
            .and_then(|t| zone().format(t, "%a %b %e %H:%M:%S %Y"))
            .unwrap_or_default()
    }
    /// Open the log that -lf names. A name without an extension gains .log.
    pub fn open_log(&mut self, o: &Options, args: &[Vec<u8>]) -> Result<()> {
        let Some(name) = &o.log else { return Ok(()) };
        let mut name = name.clone();
        if path(&name).extension().is_none() && !name.ends_with(b".") {
            name.extend(b".log");
        }
        let mut file = File::options()
            .create(true)
            .write(true)
            .append(o.has("la"))
            .truncate(!o.has("la"))
            .open(path(&name))?;
        let mut head = format!(
            "---------\nZip log opened {}\ncommand line arguments:\n ",
            Self::now()
        )
        .into_bytes();
        for arg in args {
            head.extend(arg);
            head.push(b' ');
        }
        head.extend(b"\n\n");
        file.write_all(&head)?;
        self.log = Some(file);
        Ok(())
    }
    pub fn close_log(&mut self, entries: u64, bytes: u64) -> Result<()> {
        if let Some(log) = &mut self.log {
            write!(
                log,
                "\nTotal {entries} entries ({bytes} bytes)\nDone {}\n",
                Self::now()
            )?;
        }
        Ok(())
    }
    fn write(&mut self, text: &[u8], show: bool, log: bool) -> Result<()> {
        if show {
            if self.stderr {
                io::stderr().write_all(text)?;
            } else {
                let mut out = io::stdout().lock();
                out.write_all(text)?;
                out.flush()?;
            }
        }
        match &mut self.log {
            Some(file) if log => file.write_all(text),
            _ => Ok(()),
        }
    }
    /// Progress: -q leaves it out, and the log holds it with -li.
    pub fn say(&mut self, parts: &[&[u8]]) -> Result<()> {
        self.write(&parts.concat(), !self.quiet, self.log_all)
    }
    /// Text that the user asked for, whatever -q says.
    pub fn show(&mut self, parts: &[&[u8]]) -> Result<()> {
        self.write(&parts.concat(), true, true)
    }
    pub fn warn(&mut self, parts: &[&[u8]]) -> Result<()> {
        let text = [b"\tzip warning: ", &parts.concat()[..], b"\n"].concat();
        self.write(&text, !self.quiet, true)
    }
    /// End zip with `status` and the reason, which -q doesn't hide.
    pub fn fail(&mut self, parts: &[&[u8]], status: u8) -> io::Error {
        let text = [b"\nzip error: ", &parts.concat()[..], b"\n"].concat();
        self.end(&text, status)
    }
    /// The same for a file: the cause comes first.
    pub fn fail_file(
        &mut self,
        cause: &io::Error,
        what: &str,
        file: &[u8],
        status: u8,
    ) -> io::Error {
        let cause = bu_diag::file_error(cause);
        let text = [
            format!("zip I/O error: {cause}\nzip error: {what} (").as_bytes(),
            file,
            b")\n",
        ]
        .concat();
        self.end(&text, status)
    }
    fn end(&mut self, text: &[u8], status: u8) -> io::Error {
        match self.write(text, true, true) {
            Ok(()) => io::Error::other(Exit(status)),
            Err(e) => e,
        }
    }
}

/// Dots for bytes read. A reader fills its first window before it reports,
/// so the count for a compressed file starts one window late.
pub(super) struct Dots {
    every: u64,
    global: bool,
    /// Bytes of the files before this one, for -dg.
    earlier: u64,
    shown: u64,
    started: bool,
    deflate: bool,
    active: bool,
    stderr: bool,
}
const READ: u64 = 16 << 10;
impl Dots {
    fn begin(&mut self, method: Method) {
        self.active = true;
        self.deflate = method == Method::Deflate && !self.global;
        if !self.global {
            self.shown = 0;
            self.started = false;
        }
    }
    pub fn end(&mut self) {
        self.active = false;
    }
    fn put(&mut self, text: &[u8]) -> Result<()> {
        if self.stderr {
            io::stderr().write_all(text)
        } else {
            let mut out = io::stdout().lock();
            out.write_all(text)?;
            out.flush()
        }
    }
    /// `size` bytes of this file are read; at the end, `whole` is true.
    pub fn tick(&mut self, size: u64, whole: bool) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        let (units, each) = if self.global {
            (self.earlier + size, self.every - READ)
        } else if self.deflate {
            let window = 2 * READ;
            let full = size / window;
            if full < 2 {
                return Ok(());
            }
            (full - 1, (self.every / window).saturating_sub(1))
        } else if whole {
            (size.div_ceil(READ), self.every / READ - 1)
        } else {
            (size / READ, self.every / READ - 1)
        };
        if !self.started && (size > 0 || self.global) {
            self.started = true;
            self.put(b" ")?;
        }
        let wanted = units / each.max(1);
        while self.shown < wanted {
            self.shown += 1;
            self.put(b".")?;
        }
        Ok(())
    }
}

/// A byte count in at most four columns.
fn human(n: u64) -> String {
    let (mut value, mut unit) = (n, 0);
    let mut below = 0;
    while value >= 1000 {
        below = value % 1024;
        value /= 1024;
        unit += 1;
    }
    if unit == 0 {
        return n.to_string();
    }
    let letter = [' ', 'K', 'M', 'G', 'T', 'P', 'E'][unit];
    if value < 10 {
        format!("{value}.{}{letter}", below * 10 / 1024)
    } else {
        format!("{value}{letter}")
    }
}

/// The space saved in whole percent, negative when the entry grew.
fn percent(size: u64, packed: u64) -> i64 {
    if size == 0 {
        return 0;
    }
    let saved = (i128::from(size) - i128::from(packed)) * 200 / i128::from(size);
    ((saved + 1) / 2) as i64
}

/// Entries and bytes, done and left.
#[derive(Default)]
struct Tally {
    entries: u64,
    bytes: u64,
}

pub(super) struct Progress {
    pub report: Report,
    counts: bool,
    bytes: bool,
    sizes: bool,
    volumes: bool,
    dots: Option<Dots>,
    done: Tally,
    left: Tally,
    /// Entries and bytes added.
    pub added: (u64, u64),
    /// Bytes in the new archive, before and after compression.
    total: (u64, u64),
    unreadable: Tally,
    cause: Option<io::Error>,
    /// -c: ask for a comment for each entry added.
    pub ask_entries: bool,
    /// -z: ask for the archive's comment.
    pub ask_archive: bool,
    /// The archive that -sv names volumes for.
    pub split: Option<PathBuf>,
}
impl Progress {
    pub fn new(o: &Options, report: Report, items: &[Item]) -> Self {
        let mut left = Tally::default();
        for item in items.iter().filter(|i| i.verb != Verb::Keep) {
            left.entries += 1;
            left.bytes += item.input_size();
        }
        Self {
            counts: o.has("dc"),
            bytes: o.has("db"),
            sizes: o.has("du"),
            volumes: o.has("dv"),
            dots: o
                .dot_size()
                .filter(|_| o.has("dg") || !report.quiet)
                .map(|every| Dots {
                    every,
                    global: o.has("dg"),
                    earlier: 0,
                    shown: 0,
                    started: false,
                    deflate: false,
                    active: false,
                    stderr: report.stderr,
                }),
            report,
            done: Tally::default(),
            left,
            added: (0, 0),
            total: (0, 0),
            unreadable: Tally::default(),
            cause: None,
            ask_entries: o.has("c"),
            ask_archive: o.has("z"),
            split: None,
        }
    }
    /// The start of an entry's line. `volume` counts from 0.
    pub fn begin(&mut self, item: &Item, volume: u16) -> Result<()> {
        if item.verb == Verb::Keep {
            return Ok(());
        }
        let size = item.input_size();
        let mut line = Vec::new();
        if self.volumes {
            write!(line, "1>{}: ", volume + 1)?;
        }
        if self.counts {
            write!(line, "{:3}/{:3} ", self.done.entries, self.left.entries)?;
        }
        if self.bytes {
            write!(
                line,
                "[{:>4}/{:>4}] ",
                human(self.done.bytes),
                human(self.left.bytes)
            )?;
        }
        line.extend(match item.verb {
            Verb::Keep | Verb::Add => &b"  adding: "[..],
            Verb::Update => b"updating: ",
            Verb::Freshen => b"freshening: ",
            Verb::Delete => b"deleting: ",
            Verb::Copy => b" copying: ",
        });
        line.extend(&item.entry.name);
        if self.sizes {
            write!(line, " ({})", human(size))?;
        }
        self.report.say(&[&line])?;
        self.done.entries += 1;
        self.done.bytes += size;
        self.left.entries -= 1;
        self.left.bytes = self.left.bytes.saturating_sub(size);
        if !matches!(item.verb, Verb::Delete | Verb::Copy) {
            if let Some(dots) = &mut self.dots {
                dots.begin(item.method());
                if dots.global {
                    dots.tick(0, false)?;
                }
            }
        }
        Ok(())
    }
    pub fn dots(&mut self) -> Option<&mut Dots> {
        self.dots.as_mut()
    }
    /// A warning in the middle of an entry's line.
    pub fn interrupt(&mut self, parts: &[&[u8]]) -> Result<()> {
        self.report.say(&[b"\n"])?;
        self.report.warn(parts)
    }
    /// The end of an entry's line.
    pub fn finish(&mut self, item: &Item) -> Result<()> {
        let e = &item.entry;
        if let Some(dots) = &mut self.dots {
            dots.end();
            if item.is_new() {
                dots.earlier += e.size;
            }
        }
        if item.verb == Verb::Keep {
            return Ok(());
        }
        if matches!(item.verb, Verb::Delete | Verb::Copy) {
            return self.report.say(&[b"\n"]);
        }
        self.added.0 += 1;
        self.added.1 += e.size;
        let mut line = String::new();
        if self.report.verbose {
            line = format!("\t(in={}) (out={})", e.size, e.compressed);
        }
        let how = match e.method {
            8 => "deflated",
            12 => "bzipped",
            _ => "stored",
        };
        line.push_str(&format!(" ({how} {}%)\n", percent(e.size, e.compressed)));
        self.report.say(&[line.as_bytes()])
    }
    pub fn written(&mut self, e: &Member) {
        self.total.0 += e.size;
        self.total.1 += e.compressed;
    }
    /// A file that can't be read is left out, and zip goes on.
    pub fn unreadable(&mut self, item: &Item, cause: io::Error) -> Result<()> {
        self.interrupt(&[b"could not open for reading: ", &item.entry.name])?;
        self.unreadable.entries += 1;
        self.unreadable.bytes += item.input_size();
        self.cause = Some(cause);
        Ok(())
    }
    /// Report the volumes that an entry filled.
    pub fn closed(&mut self, volumes: &[usize]) -> Result<()> {
        let Some(archive) = self.split.clone() else {
            return Ok(());
        };
        if !volumes.is_empty() {
            self.report.say(&[b"\n"])?;
        }
        for &n in volumes {
            let name = volumes::name(&archive, n);
            self.report.say(&[b"\tClosing split ", &name, b"\n"])?;
        }
        Ok(())
    }
    /// The totals after the last entry. The status is 18 after a file that
    /// couldn't be read.
    pub fn end(&mut self, entries: usize) -> Result<u8> {
        if self.dots.as_ref().is_some_and(|d| d.global) {
            self.report.show(&[b"\n"])?;
        }
        let mut status = 0;
        if let Some(cause) = &self.cause {
            eprintln!("zip warning: {}", bu_diag::file_error(cause));
            let text = format!(
                "\nzip warning: Not all files were readable\n  files/entries read:  {} ({} bytes)  skipped:  {} ({} bytes)\n",
                self.added.0,
                human(self.added.1),
                self.unreadable.entries,
                human(self.unreadable.bytes)
            );
            self.report.show(&[text.as_bytes()])?;
            status = 18;
        }
        if entries == 0 {
            self.report.warn(&[b"zip file empty"])?;
        }
        let (size, packed) = self.total;
        let text = format!(
            "total bytes={size}, compressed={packed} -> {}% savings\n",
            percent(size, packed)
        );
        let (show, log) = (
            self.report.verbose && !self.report.quiet,
            self.report.log_all,
        );
        self.report.write(text.as_bytes(), show, log)?;
        Ok(status)
    }
}
