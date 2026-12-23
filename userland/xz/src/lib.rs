//! xz(1) interface shared by the six invocation names.
#![forbid(unsafe_code)]
use bu_xz::{Format, Listing, Meter, Options, MIB};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, FileTimes, Metadata, OpenOptions, Permissions},
    io::{self, BufRead, BufReader, IsTerminal, Read, Seek, SeekFrom, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
    process::ExitCode,
};

pub mod filter;
mod options;
mod report;
use report::Totals;
#[derive(PartialEq, Eq, Clone, Copy, Default)]
enum Mode {
    #[default]
    Compress,
    Test,
    Decode,
    List,
}
#[derive(Default)]
struct Command {
    opt: Options,
    mode: Mode,
    stdout: bool,
    keep: bool,
    files: Vec<OsString>,
    names: Option<(Option<OsString>, u8)>,
    suffix: Option<OsString>,
    force: bool,
    sparse: bool,
    robot: bool,
    no_warn: bool,
    no_adjust: bool,
    verbose: i8,
    info: u8,
    timeout: usize,
    compress: usize,
    decode: usize,
    blocks: Vec<usize>,
}
fn target(path: &Path, cmd: &Command) -> io::Result<OsString> {
    let name = path.as_os_str().as_bytes();
    if let Some(suffix) = &cmd.suffix {
        if cmd.mode == Mode::Compress {
            if name.ends_with(suffix.as_bytes()) {
                return Err(io::Error::other(
                    "File already has a compressed suffix, skipping",
                ));
            }
            let mut dest = path.as_os_str().to_owned();
            dest.push(suffix);
            return Ok(dest);
        }
        if let Some(base) = name.strip_suffix(suffix.as_bytes()) {
            if !base.is_empty() && !base.ends_with(b"/") {
                return Ok(OsString::from_vec(base.to_vec()));
            }
        }
    }
    if cmd.mode == Mode::Compress {
        let (suffix, tar) = if cmd.opt.format == Format::Lzma {
            (".lzma", ".tlz")
        } else {
            (".xz", ".txz")
        };
        if name.ends_with(suffix.as_bytes()) || name.ends_with(tar.as_bytes()) {
            return Err(io::Error::other(
                "File already has a compressed suffix, skipping",
            ));
        }
        let mut result = path.as_os_str().to_owned();
        result.push(suffix);
        return Ok(result);
    }
    for suffix in [".xz", ".lzma", ".lz", ".txz", ".tlz"] {
        if let Some(base) = name.strip_suffix(suffix.as_bytes()) {
            if base.is_empty() || base.ends_with(b"/") {
                break;
            }
            let mut result = OsString::from_vec(base.to_vec());
            if suffix.starts_with(".t") {
                result.push(".tar")
            }
            return Ok(result);
        }
    }
    Err(io::Error::other("Filename has an unknown suffix, skipping"))
}
fn same(meta: &Metadata, path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.ino() == meta.ino() && m.dev() == meta.dev())
}
// Seek on a newly created file. An explicit length also
// materializes a final run of zeros without writing a sentinel byte.
struct Sparse<'a> {
    file: &'a File,
    len: u64,
}
impl Write for Sparse<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() >= 4096 && data.iter().all(|&b| b == 0) {
            self.file.seek(SeekFrom::Current(data.len() as i64))?;
        } else {
            self.file.write_all(data)?
        }
        self.len += data.len() as u64;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.set_len(self.len)
    }
}

struct Input<R> {
    inner: R,
    count: u64,
}
impl<R: Read> Read for Input<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(b)?;
        self.count += n as u64;
        Ok(n)
    }
}

// A bounded channel allows the encoder to flush while a pipe reader
// waits for the next byte. Start the timer only after receiving data.
struct Timed {
    rx: std::sync::mpsc::Receiver<io::Result<Vec<u8>>>,
    data: io::Cursor<Vec<u8>>,
    timeout: std::time::Duration,
    since: Option<std::time::Instant>,
}
impl Timed {
    fn new(mut r: impl Read + Send + 'static, ms: usize) -> io::Result<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new().spawn(move || loop {
            let mut buf = vec![0; 16384];
            let result = r.read(&mut buf).map(|n| {
                buf.truncate(n);
                buf
            });
            let done = !matches!(&result,Ok(data) if !data.is_empty());
            if tx.send(result).is_err() || done {
                break;
            }
        })?;
        Ok(Self {
            rx,
            data: io::Cursor::default(),
            timeout: std::time::Duration::from_millis(ms as u64),
            since: None,
        })
    }
}
impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        if self.data.position() == self.data.get_ref().len() as u64 {
            use std::sync::mpsc::RecvTimeoutError;
            let result = if let Some(t) = self.since {
                self.rx
                    .recv_timeout(self.timeout.saturating_sub(t.elapsed()))
            } else {
                self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match result {
                Err(RecvTimeoutError::Timeout) => {
                    self.since = None;
                    return Err(io::ErrorKind::TimedOut.into());
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
                Ok(buf) => self.data = io::Cursor::new(buf?),
            }
            self.since.get_or_insert_with(std::time::Instant::now);
        }
        self.data.read(b)
    }
}
struct Output<W> {
    inner: W,
    count: u64,
}
impl<W: Write> Write for Output<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(b)?;
        self.count += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
fn convert(
    input: impl Read + Send + 'static,
    output: impl Write,
    cmd: &Command,
    meter: &mut Meter,
    path: &Path,
) -> io::Result<()> {
    let compress = cmd.mode == Mode::Compress;
    let mut r = Input {
        inner: input,
        count: 0,
    };
    let mut w = Output {
        inner: output,
        count: 0,
    };
    if compress && cmd.timeout != 0 {
        let mut timed = Input {
            inner: Timed::new(r.inner, cmd.timeout)?,
            count: 0,
        };
        bu_xz::encode_blocks(&mut timed, &mut w, cmd.opt, &cmd.blocks)?;
        r.count = timed.count;
    } else if compress {
        bu_xz::encode_blocks(&mut r, &mut w, cmd.opt, &cmd.blocks)?
    } else {
        bu_xz::decode(&mut r, &mut w, cmd.opt, meter)?
    }
    w.flush()?;
    if cmd.verbose > 0 {
        let (packed, unpacked) = if compress {
            (w.count, r.count)
        } else {
            (r.count, w.count)
        };
        let mut err = io::stderr().lock();
        err.write_all(if path == Path::new("-") {
            b"(stdin)"
        } else {
            path.as_os_str().as_bytes()
        })?;
        writeln!(
            err,
            ": {} / {} = {}",
            report::size(packed),
            report::size(unpacked),
            report::ratio(packed, unpacked)
        )?;
    }
    Ok(())
}

fn process(path: &Path, cmd: &Command, meter: &mut Meter) -> io::Result<()> {
    if (cmd.stdout || path == Path::new("-"))
        && cmd.mode == Mode::Compress
        && io::stdout().is_terminal()
    {
        return Err(io::Error::other(
            "Refusing to write compressed data to a terminal",
        ));
    }
    if path == Path::new("-") {
        if cmd.mode != Mode::Compress && io::stdin().is_terminal() {
            return Err(io::Error::other(
                "Refusing to read compressed data from a terminal",
            ));
        }
        if cmd.mode == Mode::Test {
            return convert(io::stdin(), io::sink(), cmd, meter, path);
        }
        return convert(io::stdin(), io::stdout().lock(), cmd, meter, path);
    }
    if cmd.mode == Mode::Test {
        return convert(File::open(path)?, io::sink(), cmd, meter, path);
    }
    if cmd.stdout {
        return convert(File::open(path)?, io::stdout().lock(), cmd, meter, path);
    }
    let link = fs::symlink_metadata(path)?;
    let meta = if cmd.keep || cmd.force {
        fs::metadata(path)?
    } else {
        link.clone()
    };
    if !meta.is_file() {
        return Err(io::Error::other("Not a regular file, skipping"));
    }
    if !cmd.keep && !cmd.force && (meta.nlink() != 1 || meta.mode() & 0o7000 != 0) {
        return Err(io::Error::other(
            "Multiple links or special mode bits, skipping",
        ));
    }
    let dest = match target(path, cmd) {
        Err(warning) if cmd.mode == Mode::Decode => {
            bu_xz::check_format(File::open(path)?, cmd.opt)?;
            return Err(warning);
        }
        result => result?,
    };
    let input = File::open(path)?;
    let src = input.metadata()?;
    if (src.dev(), src.ino()) != (meta.dev(), meta.ino()) {
        return Err(io::Error::other("Input file changed"));
    }
    // With -f, unlink the destination before exclusive creation.
    // Unlinking a symlink leaves the referent intact.
    if cmd.force && (same(&src, Path::new(&dest)) || same(&link, Path::new(&dest))) {
        return Err(io::Error::other("Input and output are the same file"));
    }
    if cmd.force && fs::symlink_metadata(&dest).is_ok() {
        fs::remove_file(&dest)?;
    }
    let out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&dest)?;
    let created = out.metadata()?;
    let result = (|| {
        if cmd.mode == Mode::Decode && cmd.sparse {
            convert(input, Sparse { file: &out, len: 0 }, cmd, meter, path)?;
        } else {
            convert(input, &out, cmd, meter, path)?;
        }
        if (created.uid(), created.gid()) != (src.uid(), src.gid()) {
            fchown(&out, Some(src.uid()), Some(src.gid()))?;
        }
        out.set_permissions(Permissions::from_mode(src.mode() & 0o777))?;
        out.set_times(
            FileTimes::new()
                .set_accessed(src.accessed()?)
                .set_modified(src.modified()?),
        )?;
        out.sync_all()
    })();
    drop(out);
    if let Err(e) = result {
        if same(&created, Path::new(&dest)) {
            let _ = fs::remove_file(&dest);
        }
        return Err(e);
    }
    if !cmd.keep {
        if !same(&link, path) || !same(&created, Path::new(&dest)) {
            return Err(io::Error::other("File changed during conversion"));
        }
        fs::remove_file(path)?
    }
    Ok(())
}

struct Run<'a> {
    name: &'a str,
    cmd: &'a Command,
    meter: Meter,
    totals: Totals,
    status: u8,
}
impl Run<'_> {
    fn file(&mut self, path: &OsStr) {
        let result = if self.cmd.mode == Mode::List {
            if path == "-" {
                if self.cmd.verbose > -2 {
                    eprintln!(
                        "{}: --list does not support reading from standard input",
                        self.name
                    )
                }
                self.status = 1;
                return;
            }
            self.totals.add(path, self.cmd)
        } else {
            process(Path::new(path), self.cmd, &mut self.meter)
        };
        if let Err(e) = result {
            self.diagnose(path, e)
        }
    }
    fn diagnose(&mut self, path: &OsStr, e: io::Error) {
        let name = self.name;
        let msg = bu_diag::file_error(&e);
        let warning = msg.ends_with(", skipping");
        if !warning {
            self.status = 1
        } else if self.status != 1 && !self.cmd.no_warn {
            self.status = 2
        }
        if self.cmd.verbose < -1 || (warning && self.cmd.verbose < 0) {
            return;
        }
        let mut err = io::stderr().lock();
        if msg.starts_with("BCJ ") {
            let _ = writeln!(err, "{name}: {msg}");
            return;
        }
        let _ = write!(err, "{name}: ");
        let destination = (e.kind() == io::ErrorKind::AlreadyExists)
            .then(|| target(Path::new(path), self.cmd).ok())
            .flatten();
        let operand = destination.as_deref().unwrap_or(path);
        let _ = err.write_all(if path == "-" {
            b"(stdin)"
        } else {
            operand.as_bytes()
        });
        let _ = writeln!(err, ": {}", msg.split(" (os error").next().unwrap_or(&msg));
        if let Some(need) = e
            .get_ref()
            .and_then(|e| e.downcast_ref::<bu_xz::MemoryNeeded>())
        {
            let _ = writeln!(
                err,
                "{name}: {} MiB of memory is required. The limit is {} MiB.",
                need.0.div_ceil(MIB),
                self.cmd.opt.memory.div_ceil(MIB)
            );
        }
    }
    fn names(&mut self, path: Option<&OsStr>, sep: u8) -> io::Result<()> {
        let input: Box<dyn Read> = match path {
            Some(p) => Box::new(File::open(p)?),
            None => Box::new(io::stdin().lock()),
        };
        let mut r = BufReader::new(input);
        let mut buf = vec![];
        loop {
            buf.clear();
            // Bound even an unterminated entry, independently of the list length.
            if r.by_ref().take(MIB as u64).read_until(sep, &mut buf)? == 0 {
                return Ok(());
            }
            if buf.pop() != Some(sep) {
                return Err(io::Error::other("Unexpected end of input"));
            }
            if buf.is_empty() {
                continue;
            }
            if buf.contains(&0) {
                return Err(io::Error::other("Null character in filename"));
            }
            self.file(if buf == b"-" {
                OsStr::new("./-")
            } else {
                OsStr::from_bytes(&buf)
            })
        }
    }
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("xz", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let cmd = match Command::parse(name, argv) {
        Ok(c) => c,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("{name}: {e}")
            }
            return ExitCode::FAILURE;
        }
    };
    if cmd.info != 0 {
        return report::info(name, version, &cmd);
    }
    let limit = env::var_os("BTEST_STEP_LIMIT").and_then(|s| options::number(s.as_bytes()).ok());
    let mut state = Run {
        name,
        cmd: &cmd,
        meter: Meter::new(limit.map_or(u64::MAX, |n| n as u64)),
        totals: Totals::default(),
        status: 0,
    };
    for path in &cmd.files {
        state.file(path)
    }
    if let Some((p, sep)) = &cmd.names {
        if let Err(e) = state.names(p.as_deref(), *sep) {
            state.diagnose(p.as_deref().unwrap_or(OsStr::new("-")), e)
        }
    }
    if state.totals.finish(&cmd).is_err() {
        state.status = 1
    }
    if limit.is_some() {
        eprintln!("BTEST_STEPS={}", state.meter.steps)
    }
    ExitCode::from(state.status)
}
