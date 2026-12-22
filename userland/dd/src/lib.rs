#![forbid(unsafe_code)]
use bu_diag::{file_error, Diagnostics};
use bu_human::{BlockSize, Scale};
use std::{
    ffi::{OsStr, OsString},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::fd::AsFd,
    process::ExitCode,
    time::Instant,
};

const HELP: &str = "Usage: dd [NAME=VALUE]...
Transfer blocks between files or standard streams.
  if=FILE of=FILE     Select input and output
  bs=N ibs=N obs=N    Set both block sizes or each separately (default 512)
  skip=N seek=N       Advance by input or output blocks
  count=N             Limit input blocks (append B for bytes)
  cbs=N               Record width for conv=block or conv=unblock
  conv=LIST           block, unblock, sync, swab, lcase, ucase, notrunc, fsync, fdatasync,
                      excl, nocreat, noerror or sparse
  iflag=LIST          fullblock, count_bytes, skip_bytes, nonblock, nofollow
  oflag=LIST          sync, dsync, append, seek_bytes, nonblock, nofollow
  status=LEVEL        none, noxfer or progress
  --help              Show usage
  --version           Show release
";

#[derive(Default)]
struct Job {
    input: Option<OsString>,
    output: Option<OsString>,
    ibs: usize,
    obs: usize,
    bs: Option<usize>,
    skip: u64,
    seek: u64,
    count: Option<u64>,
    skip_bytes: bool,
    seek_bytes: bool,
    count_bytes: bool,
    cbs: usize,
    block: bool,
    unblock: bool,
    pad: bool,
    swab: bool,
    upper: bool,
    lower: bool,
    notrunc: bool,
    fsync: bool,
    fdatasync: bool,
    excl: bool,
    nocreat: bool,
    sparse: bool,
    full: bool,
    sync: bool,
    dsync: bool,
    append: bool,
    noerror: bool,
    input_flags: i32,
    output_flags: i32,
    status: String,
}

fn number(s: &str) -> Option<u64> {
    s.strip_prefix('+')
        .unwrap_or(s)
        .split('x')
        .try_fold(1u64, |product, part| {
            let num = if let Some(n) = part.strip_suffix('w') {
                n.parse::<u64>().ok()?.checked_mul(2)?
            } else if let Some(n) = part.strip_suffix('c') {
                n.parse().ok()?
            } else if part.trim_end_matches('B').parse::<u64>() == Ok(0) {
                0
            } else {
                let BlockSize::Fixed(n, _) = BlockSize::parse(part)? else {
                    return None;
                };
                u64::try_from(n.get()).ok()?
            };
            product.checked_mul(num)
        })
}

impl Job {
    fn input_name(&self) -> String {
        self.input
            .as_deref()
            .map_or_else(|| "standard input".to_owned(), bu_quote::diagnostic)
    }
    fn parse(args: impl Iterator<Item = std::ffi::OsString>) -> Result<Self, String> {
        let mut j = Self {
            ibs: 512,
            obs: 512,
            ..Self::default()
        };
        let mut options = true;
        for arg in args {
            if options && arg == "--" {
                options = false;
                continue;
            }
            let bad = || {
                format!(
                    "unrecognized operand {}\nTry 'dd --help' for more information.",
                    bu_quote::diagnostic(&arg)
                )
            };
            let mut parts = arg.as_bytes().splitn(2, |&b| b == b'=');
            let key = std::str::from_utf8(parts.next().unwrap()).map_err(|_| bad())?;
            let value = OsStr::from_bytes(parts.next().ok_or_else(bad)?);
            match key {
                "if" => {
                    j.input = Some(value.into());
                    continue;
                }
                "of" => {
                    j.output = Some(value.into());
                    continue;
                }
                _ => (),
            }
            let v = value.to_str().ok_or_else(|| {
                let q = bu_quote::diagnostic(value);
                let what = match key {
                    "iflag" => "input flag",
                    "oflag" => "output flag",
                    "conv" => "conversion",
                    "status" => "status level",
                    "bs" | "ibs" | "obs" | "cbs" | "count" | "seek" | "oseek" | "skip"
                    | "iseek" => return format!("invalid number: {q}"),
                    _ => return bad(),
                };
                format!("invalid {what}: {q}\nTry 'dd --help' for more information.")
            })?;
            let invalid = || format!("invalid number: {}", bu_quote::diagnostic(value));
            let n = || number(v).ok_or_else(invalid);
            let size = || {
                usize::try_from(n()?)
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(invalid)
            };
            match key {
                "cbs" => j.cbs = size()?,
                "bs" => j.bs = Some(size()?),
                "ibs" => j.ibs = size()?,
                "obs" => j.obs = size()?,
                "skip" | "iseek" => {
                    j.skip = n()?;
                    j.skip_bytes |= v.ends_with('B')
                }
                "seek" | "oseek" => {
                    j.seek = n()?;
                    j.seek_bytes |= v.ends_with('B')
                }
                "count" => {
                    j.count = Some(n()?);
                    j.count_bytes |= v.ends_with('B')
                }
                "status" => match v {
                    "progress" | "none" | "noxfer" => j.status = v.into(),
                    _ => return Err(format!("invalid status level: '{v}'")),
                },
                "conv" | "iflag" | "oflag" => {
                    for item in v.split(',') {
                        match (key, item) {
                            ("conv", "noerror") => j.noerror = true,
                            ("iflag" | "oflag", "nofollow" | "nonblock") => {
                                let flags = if key == "iflag" {
                                    &mut j.input_flags
                                } else {
                                    &mut j.output_flags
                                };
                                *flags |= if item == "nofollow" {
                                    bu_sys::OpenFlags::NOFOLLOW
                                } else {
                                    bu_sys::OpenFlags::NONBLOCK
                                } as i32;
                            }
                            ("conv", "block") => j.block = true,
                            ("conv", "unblock") => j.unblock = true,
                            ("conv", "sync") => j.pad = true,
                            ("conv", "swab") => j.swab = true,
                            ("conv", "ucase") => j.upper = true,
                            ("conv", "lcase") => j.lower = true,
                            ("conv", "notrunc") => j.notrunc = true,
                            ("conv", "fsync") => j.fsync = true,
                            ("conv", "fdatasync") => j.fdatasync = true,
                            ("conv", "excl") => j.excl = true,
                            ("conv", "nocreat") => j.nocreat = true,
                            ("conv", "sparse") => j.sparse = true,
                            ("iflag", "fullblock") => j.full = true,
                            ("iflag", "skip_bytes") => j.skip_bytes = true,
                            ("iflag", "count_bytes") => j.count_bytes = true,
                            ("oflag", "seek_bytes") => j.seek_bytes = true,
                            ("oflag", "sync") => j.sync = true,
                            ("oflag", "dsync") => j.dsync = true,
                            ("oflag", "append") => j.append = true,
                            _ => {
                                let what = match key {
                                    "conv" => "conversion",
                                    "oflag" => "output flag",
                                    _ => "input flag",
                                };
                                return Err(format!("invalid {what}: '{item}'\nTry 'dd --help' for more information."));
                            }
                        }
                    }
                }
                _ => return Err(bad()),
            }
        }
        if j.upper && j.lower {
            return Err("cannot combine lcase and ucase".into());
        }
        if j.block && j.unblock {
            return Err("cannot combine block and unblock".into());
        }
        if j.cbs == 0 {
            j.block = false;
            j.unblock = false;
        }
        if j.excl && j.nocreat {
            return Err("cannot combine excl and nocreat".into());
        }
        if let Some(bs) = j.bs {
            j.ibs = bs;
            j.obs = bs
        }
        if !j.seek_bytes {
            j.seek = j
                .seek
                .checked_mul(j.obs as u64)
                .ok_or("seek offset too large")?
        }
        if !j.skip_bytes {
            j.skip = j
                .skip
                .checked_mul(j.ibs as u64)
                .ok_or("skip offset too large")?
        }
        Ok(j)
    }
}

#[derive(Default)]
struct Records {
    whole: u64,
    partial: u64,
}
impl Records {
    fn add(&mut self, len: usize, block: usize) {
        if len == block {
            self.whole += 1
        } else {
            self.partial += 1
        }
    }
}

#[derive(Default)]
struct Stats {
    truncated: u64,
    input: Records,
    output: Records,
    bytes: u64,
}
fn units(bytes: u64, scale: Scale) -> String {
    let base = if scale == Scale::Si { 1000.0 } else { 1024.0 };
    let mut value = bytes as f64;
    if value < base {
        return format!("{bytes} B");
    }
    let mut suffix = "";
    for prefix in if scale == Scale::Si {
        ["k", "M", "G", "T", "P", "E"]
    } else {
        ["Ki", "Mi", "Gi", "Ti", "Pi", "Ei"]
    } {
        value /= base;
        suffix = prefix;
        if value < base {
            break;
        }
    }
    let places = usize::from(value < 9.95);
    format!("{value:.places$} {suffix}B")
}
impl Stats {
    fn transfer(&self, start: Instant) -> String {
        let t = start.elapsed().as_secs_f64();
        let bytes = self.bytes;
        let extra = if bytes >= 1024 {
            format!(
                " ({}, {})",
                units(bytes, Scale::Si),
                units(bytes, Scale::IecI)
            )
        } else if bytes >= 1000 {
            format!(" ({})", units(bytes, Scale::Si))
        } else {
            String::new()
        };
        let rate = if t > 0.0 {
            units((bytes as f64 / t).round() as u64, Scale::Si)
        } else {
            "Infinity B".into()
        };
        let t = bu_fmt::number("%.6g", &t.to_string()).unwrap_or_else(|| t.to_string());
        let noun = if bytes == 1 { "byte" } else { "bytes" };
        format!("{bytes} {noun}{extra} copied, {t} s, {rate}/s")
    }
}

struct Sink<'a> {
    job: &'a Job,
    file: File,
    reading: bool,
    pending: Vec<u8>,
    stats: Stats,
    hole: bool,
    // Record boundaries are independent of input and output block sizes.
    column: usize,
    spaces: usize,
}
impl Sink<'_> {
    fn flush_block(&mut self) -> io::Result<()> {
        let bytes = &self.pending;
        if bytes.is_empty() {
            return Ok(());
        }
        let j = self.job;
        {
            let f = &mut self.file;
            self.hole = j.sparse
                && !j.append
                && bytes.iter().all(|b| *b == 0)
                && f.seek(SeekFrom::Current(bytes.len() as i64)).is_ok();
            if !self.hole {
                f.write_all(bytes)?
            }
            if j.sync {
                f.sync_all()?
            } else if j.dsync {
                f.sync_data()?
            }
        }
        self.stats.output.add(bytes.len(), j.obs);
        self.stats.bytes += bytes.len() as u64;
        self.pending.clear();
        Ok(())
    }
    fn push(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let n = bytes.len().min(self.job.obs - self.pending.len());
            self.pending.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if self.pending.len() == self.job.obs {
                self.flush_block()?
            }
        }
        Ok(())
    }

    fn blanks(&mut self, mut count: usize) -> io::Result<()> {
        while count != 0 {
            let n = count.min(512);
            self.push(&[b' '; 512][..n])?;
            count -= n;
        }
        Ok(())
    }

    fn convert(&mut self, bytes: &[u8]) -> io::Result<()> {
        let width = self.job.cbs;
        if self.job.block {
            for &byte in bytes {
                if byte == b'\n' {
                    self.blanks(width.saturating_sub(self.column))?;
                    self.column = 0;
                } else if self.column < width {
                    self.push(&[byte])?;
                    self.column += 1;
                } else if self.column == width {
                    self.stats.truncated += 1;
                    self.column = self.column.saturating_add(1);
                }
            }
        } else if self.job.unblock {
            for &byte in bytes {
                // Delay only spaces that might end the record.
                if byte == b' ' {
                    self.spaces += 1;
                } else {
                    self.blanks(self.spaces)?;
                    self.spaces = 0;
                    self.push(&[byte])?;
                }
                self.column += 1;
                if self.column == width {
                    self.push(b"\n")?;
                    self.column = 0;
                    self.spaces = 0;
                }
            }
        } else {
            self.push(bytes)?;
        }
        Ok(())
    }

    fn copy(&mut self, input: &mut File, buf: &mut [u8], start: Instant) -> io::Result<()> {
        let j = self.job;
        let mut left = j.count.unwrap_or(u64::MAX);
        let mut odd = None;
        let mut last = 0;
        while left > 0 {
            let want = if j.count_bytes {
                left.min(j.ibs as u64) as usize
            } else {
                j.ibs
            };
            let mut n = 0;
            let mut padded_error = false;
            while n < want {
                self.reading = true;
                let read = match input.read(&mut buf[n..want]) {
                    Ok(n) => n,
                    Err(e) if j.noerror && input.metadata()?.is_file() => {
                        let offset = input.stream_position()?;
                        if offset >= input.metadata()?.len() {
                            return Err(e);
                        }
                        if j.status != "none" {
                            eprintln!("dd: error reading {}: {}", j.input_name(), file_error(&e))
                        }
                        input.seek(SeekFrom::Current((want - n) as i64))?;
                        padded_error = j.pad;
                        if !j.pad && n == 0 {
                            continue;
                        }
                        break;
                    }
                    Err(e) => return Err(e),
                };
                self.reading = false;
                n += read;
                if !j.full || read == 0 {
                    break;
                }
            }
            if n == 0 && !padded_error {
                break;
            }
            self.reading = false;
            self.stats.input.add(n, j.ibs);
            left -= if j.count_bytes {
                if padded_error {
                    want as u64
                } else {
                    n as u64
                }
            } else {
                1
            };
            if j.pad {
                buf[n..].fill(if j.block || j.unblock { b' ' } else { 0 });
                n = j.ibs
            }
            let mut bytes = &mut buf[..n];
            if j.upper {
                bytes.make_ascii_uppercase()
            } else if j.lower {
                bytes.make_ascii_lowercase()
            }
            if j.swab {
                // The pairing continues across odd-sized input records.
                if let Some(b) = odd.take() {
                    self.convert(&[bytes[0], b])?;
                    bytes = &mut bytes[1..]
                }
                if bytes.len() % 2 == 1 {
                    odd = bytes.last().copied();
                    let end = bytes.len() - 1;
                    bytes = &mut bytes[..end]
                }
                for pair in bytes.chunks_exact_mut(2) {
                    pair.swap(0, 1)
                }
            }
            self.convert(bytes)?;
            if j.bs.is_some() && !j.block && !j.unblock && !j.swab && !j.upper && !j.lower {
                self.flush_block()?
            }
            let elapsed = start.elapsed().as_secs();
            if j.status == "progress" && elapsed > last {
                eprint!("\r{}", self.stats.transfer(start));
                last = elapsed
            }
        }
        if last > 0 {
            eprintln!()
        }
        if let Some(b) = odd {
            self.convert(&[b])?
        }
        if self.column != 0 {
            if j.block {
                self.blanks(j.cbs.saturating_sub(self.column))?;
            } else {
                self.push(b"\n")?;
            }
        }
        self.flush_block()?;
        {
            let f = &mut self.file;
            if self.hole {
                let end = f.stream_position()?;
                if end > f.metadata()?.len() {
                    f.set_len(end)?
                }
            }
            if j.fsync {
                f.sync_all()?
            } else if j.fdatasync {
                f.sync_data()?
            }
        }
        Ok(())
    }
}

fn run(j: Job) -> Result<(), String> {
    let open_error = |path: &OsStr, e: io::Error| {
        format!(
            "failed to open {}: {}",
            bu_quote::diagnostic(path),
            file_error(&e)
        )
    };
    let reason = |e: io::Error| file_error(&e);
    let mut buf = Vec::new();
    let mut pending = Vec::new();
    buf.try_reserve_exact(j.ibs)
        .map_err(|_| "memory exhausted")?;
    pending
        .try_reserve_exact(j.obs)
        .map_err(|_| "memory exhausted")?;
    buf.resize(j.ibs, 0);
    let mut input = if let Some(path) = &j.input {
        OpenOptions::new()
            .read(true)
            .custom_flags(j.input_flags)
            .open(path)
            .map_err(|e| open_error(path, e))?
    } else {
        File::from(io::stdin().as_fd().try_clone_to_owned().map_err(reason)?)
    };
    if j.skip != 0 {
        let skipped = if input.metadata().map_err(reason)?.is_file() {
            let available = input
                .metadata()
                .map_err(reason)?
                .len()
                .saturating_sub(input.stream_position().map_err(reason)?);
            input
                .seek(SeekFrom::Current(
                    i64::try_from(j.skip).map_err(|_| "skip offset too large")?,
                ))
                .map_err(reason)?;
            available.min(j.skip)
        } else {
            io::copy(&mut Read::by_ref(&mut input).take(j.skip), &mut io::sink()).map_err(reason)?
        };
        if skipped < j.skip && j.status != "none" {
            let name = j.input.as_deref().map_or_else(
                || "standard input".to_owned(),
                |p| {
                    String::from_utf8(bu_quote::Style::ShellEscape.quote_bytes(p.as_bytes()))
                        .expect("escaped input")
                },
            );
            eprintln!("dd: {name}: cannot skip to specified offset");
        }
    }
    let mut file = if let Some(path) = &j.output {
        let f = OpenOptions::new()
            .write(true)
            .append(j.append)
            .custom_flags(j.output_flags)
            .create(!j.nocreat)
            .create_new(j.excl)
            .truncate(!j.notrunc && j.seek == 0 && !j.append)
            .open(path)
            .map_err(|e| open_error(path, e))?;
        if j.append && !j.notrunc && j.seek == 0 && f.metadata().map_err(reason)?.is_file() {
            f.set_len(0).map_err(reason)?
        }
        f
    } else {
        File::from(io::stdout().as_fd().try_clone_to_owned().map_err(reason)?)
    };
    if j.seek != 0 {
        let offset = if j.output.is_some() {
            SeekFrom::Start(j.seek)
        } else {
            SeekFrom::Current(i64::try_from(j.seek).map_err(|_| "seek offset too large")?)
        };
        file.seek(offset).map_err(reason)?;
        if j.output.is_some() && !j.notrunc && file.metadata().map_err(reason)?.is_file() {
            file.set_len(j.seek).map_err(reason)?
        }
    }
    let mut sink = Sink {
        job: &j,
        reading: false,
        file,
        pending,
        stats: Stats::default(),
        hole: false,
        column: 0,
        spaces: 0,
    };
    let start = Instant::now();
    let result = sink.copy(&mut input, &mut buf, start);
    let failure = result.err().map(|e| {
        let (op, name) = if sink.reading {
            ("reading", j.input_name())
        } else {
            (
                "writing",
                j.output
                    .as_deref()
                    .map_or_else(|| "standard output".to_owned(), bu_quote::diagnostic),
            )
        };
        format!("error {op} {name}: {}", file_error(&e))
    });
    let mut lines = Vec::new();
    if j.status != "none" {
        let s = &sink.stats;
        lines.push(format!(
            "{}+{} records in\n{}+{} records out",
            s.input.whole, s.input.partial, s.output.whole, s.output.partial
        ));
        if s.truncated != 0 {
            let noun = if s.truncated == 1 {
                "record"
            } else {
                "records"
            };
            lines.push(format!("{} truncated {noun}", s.truncated));
        }
        if j.status != "noxfer" {
            lines.push(s.transfer(start))
        }
    }
    if let Some(error) = failure {
        lines.insert(0, error);
        return Err(lines.join("\n"));
    }
    for line in lines {
        eprintln!("{line}")
    }
    Ok(())
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let d = Diagnostics("dd");
    if let Err(e) = bu_sys::default_sigpipe() {
        return d.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    match bu_opt::information(args.iter().cloned()) {
        Some(bu_opt::Info::Help) => return d.help(HELP, 0),
        Some(bu_opt::Info::Version) => return d.version(env!("CARGO_PKG_VERSION"), 0),
        None => (),
    }
    match Job::parse(args.into_iter()).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => d.error(e, 1),
    }
}
