//! script(1) timing formats. The field names, time precision and messages
//! follow the bsdutils script captured with bcapture --linux.
use crate::options::Options;
use bu_sys::terminal::Winsize;
use bu_time::{Timestamp, Zone};
use std::{
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io::{self, BufWriter, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

type Writer = BufWriter<Box<dyn Write>>;
struct Log {
    file: Writer,
    input: bool,
    output: bool,
}
pub struct Logs {
    files: Vec<Log>,
    timing: Option<Writer>,
    advanced: bool,
    flush: bool,
    start: Instant,
    last: Instant,
    remaining: Option<u64>,
}
fn open(path: &OsStr, append: bool, protect: bool) -> Result<Writer, OsString> {
    let link="output file \x60typescript' is a link\nUse --force if you really want to use it.\nProgram not started.";
    if protect && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink() || m.nlink() > 1) {
        return Err(link.into());
    }
    let error = |e: io::Error| {
        let mut msg = OsString::from("cannot open ");
        msg.push(path);
        msg.push(format!(": {}", bu_diag::file_error(&e)));
        msg
    };
    // open(2): check the actual inode before truncating. Create private logs
    // with owner read/write only because they can include hidden input.
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .append(append)
        .mode(0o600)
        .custom_flags(if protect {
            bu_sys::OpenFlags::NOFOLLOW as i32
        } else {
            0
        })
        .open(path)
        .map_err(error)?;
    let meta = file.metadata().map_err(error)?;
    if protect && meta.nlink() > 1 {
        return Err(link.into());
    }
    if !append && meta.is_file() {
        file.set_len(0).map_err(error)?;
    }
    Ok(BufWriter::new(Box::new(file)))
}
fn stamp() -> io::Result<String> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let zone = Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    Timestamp::new(secs as i64, 0)
        .and_then(|t| zone.format(t, "%F %T%:z"))
        .map_err(|_| io::Error::other("date out of range"))
}
fn field(w: &mut impl Write, value: &OsStr) -> io::Result<()> {
    // Keep metadata on a single line even for multiline shell commands.
    for part in value.as_bytes().split_inclusive(|b| *b == b'\n') {
        if let Some(word) = part.strip_suffix(b"\n") {
            w.write_all(word)?;
            w.write_all(b"\\n")?;
        } else {
            w.write_all(part)?;
        }
    }
    Ok(())
}
impl Logs {
    pub fn open(o: &Options<'_>) -> Result<Self, OsString> {
        if o.timing.is_some() && (o.timing == o.input || o.timing == o.output) {
            return Err("timing and data logs must be different files".into());
        }
        let mut files = Vec::new();
        if let Some(path) = o.output {
            files.push(Log {
                file: open(path, o.append, o.protect)?,
                output: true,
                input: o.input == Some(path),
            });
        }
        if let Some(path) = o.input.filter(|p| Some(*p) != o.output) {
            files.push(Log {
                file: open(path, o.append, false)?,
                output: false,
                input: true,
            });
        }
        let timing = match o.timing {
            None => None,
            Some(p) if p == "/dev/stderr" => {
                Some(BufWriter::new(Box::new(io::stderr()) as Box<dyn Write>))
            }
            Some(p) => Some(open(p, o.append, false)?),
        };
        let start = Instant::now();
        Ok(Self {
            files,
            timing,
            advanced: o.advanced,
            flush: o.flush,
            start,
            last: start,
            remaining: o.limit,
        })
    }
    fn header(&mut self, key: &str, value: &OsStr) -> io::Result<()> {
        if let Some(w) = self.timing.as_mut().filter(|_| self.advanced) {
            write!(w, "H 0.000000 {key} ")?;
            field(w, value)?;
            writeln!(w)?;
        }
        Ok(())
    }
    pub fn begin(
        &mut self,
        o: &Options<'_>,
        shell: &OsStr,
        size: Option<Winsize>,
    ) -> io::Result<()> {
        let now = stamp()?;
        let command = o.program.join(OsStr::new(" "));
        let cmd = o
            .command
            .or_else(|| (!o.program.is_empty()).then_some(command.as_os_str()));
        let mut context = Vec::new();
        self.header("START_TIME", now.as_ref())?;
        if let Some(c) = cmd {
            context.extend_from_slice(b"COMMAND=\"");
            field(&mut context, c)?;
            context.extend_from_slice(b"\" ");
        }
        if let Some(w) = size {
            if let Some(term) = std::env::var_os("TERM") {
                self.header("TERM", &term)?;
                context.extend_from_slice(b"TERM=\"");
                field(&mut context, &term)?;
                context.extend_from_slice(b"\" ");
            }
            if let Ok(tty) = std::fs::read_link("/proc/self/fd/0") {
                self.header("TTY", tty.as_os_str())?;
            }
            self.header("COLUMNS", w.ws_col.to_string().as_ref())?;
            self.header("LINES", w.ws_row.to_string().as_ref())?;
            write!(context, "COLUMNS=\"{}\" LINES=\"{}\"", w.ws_col, w.ws_row)?;
        } else {
            context.extend_from_slice(b"<not executed on terminal>");
        }
        self.header("SHELL", shell)?;
        if let Some(c) = cmd {
            self.header("COMMAND", c)?;
        }
        for (key, path) in [
            ("TIMING_LOG", o.timing),
            ("OUTPUT_LOG", o.output),
            ("INPUT_LOG", o.input),
        ] {
            if let Some(p) = path {
                self.header(key, p)?;
            }
        }
        if !o.quiet {
            let mut out = io::stdout().lock();
            write!(out, "Script started")?;
            for (path, label) in [
                (o.output, "output log file"),
                (o.input, "input log file"),
                (o.timing, "timing file"),
            ] {
                if let Some(p) = path {
                    write!(out, ", {label} is '")?;
                    out.write_all(p.as_bytes())?;
                    out.write_all(b"'")?;
                }
            }
            writeln!(out, ".")?;
        }
        for log in &mut self.files {
            write!(log.file, "Script started on {now} [")?;
            log.file.write_all(&context)?;
            writeln!(log.file, "]")?;
        }
        self.start = Instant::now();
        self.last = self.start;
        Ok(())
    }
    fn debit(&mut self, n: usize) {
        if let Some(left) = self.remaining.as_mut() {
            *left = left.saturating_sub(n as u64);
        }
    }
    pub fn exceeded(&self) -> bool {
        self.remaining == Some(0)
    }
    fn timing(&mut self, kind: char, body: &str) -> io::Result<()> {
        if let Some(w) = &mut self.timing {
            let now = Instant::now();
            let delta = now.duration_since(self.last);
            self.last = now;
            let mut line = format!("{}.{:06} {body}\n", delta.as_secs(), delta.subsec_micros());
            if self.advanced {
                line.insert(0, ' ');
                line.insert(0, kind);
            }
            w.write_all(line.as_bytes())?;
            self.debit(line.len());
        }
        Ok(())
    }
    pub fn resize(&mut self, w: Winsize) -> io::Result<()> {
        if self.advanced {
            self.timing(
                'S',
                &format!("SIGWINCH ROWS={} COLS={}", w.ws_row, w.ws_col),
            )?;
        }
        Ok(())
    }
    pub fn record(&mut self, input: bool, bytes: &[u8]) -> io::Result<()> {
        if let Some(log) = self
            .files
            .iter_mut()
            .find(|l| if input { l.input } else { l.output })
        {
            log.file.write_all(bytes)?;
            self.debit(bytes.len());
            self.timing(if input { 'I' } else { 'O' }, &bytes.len().to_string())?;
            if self.flush {
                self.flush()?;
            }
        }
        Ok(())
    }
    pub fn flush(&mut self) -> io::Result<()> {
        for log in &mut self.files {
            log.file.flush()?;
        }
        if let Some(w) = &mut self.timing {
            w.flush()?;
        }
        Ok(())
    }
    pub fn finish(&mut self, status: i32) -> io::Result<()> {
        let now = stamp()?;
        let reason = if self.exceeded() {
            "<max output size exceeded>".to_owned()
        } else {
            format!("COMMAND_EXIT_CODE=\"{status}\"")
        };
        for log in &mut self.files {
            writeln!(log.file, "\nScript done on {now} [{reason}]")?;
        }
        self.header(
            "DURATION",
            format!("{:.6}", self.start.elapsed().as_secs_f64()).as_ref(),
        )?;
        self.header("EXIT_CODE", status.to_string().as_ref())?;
        self.flush()
    }
}
