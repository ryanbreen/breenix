use bu_diag::{file_error, Diagnostics};
use bu_human::{BlockSize, Scale};
use bu_quote::Style;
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
  conv=LIST           sync, swab, lcase, ucase, notrunc, fsync, fdatasync,
                      excl, nocreat or sparse
  iflag=LIST          fullblock, count_bytes, skip_bytes
  oflag=LIST          sync, dsync, append, seek_bytes
  status=LEVEL        none, noxfer or progress
  --help              Show usage
  --version           Show release
";

#[derive(Default)]
struct Job {
    input: Option<String>,
    output: Option<String>,
    ibs: usize,
    obs: usize,
    bs: Option<usize>,
    skip: u64,
    seek: u64,
    count: Option<u64>,
    skip_bytes: bool,
    seek_bytes: bool,
    count_bytes: bool,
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
    status: String,
}

fn number(s: &str) -> Option<u64> {
    s.split('x').try_fold(1u64, |product, part| {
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
    fn parse() -> Result<Self, String> {
        let mut j = Self {
            ibs: 512,
            obs: 512,
            ..Self::default()
        };
        for arg in std::env::args().skip(1) {
            let bad =
                || format!("unrecognized operand '{arg}'\nTry 'dd --help' for more information.");
            let (key, v) = arg.split_once('=').ok_or_else(bad)?;
            let invalid = || format!("invalid number: '{v}'");
            let n = || number(v).ok_or_else(invalid);
            let size = || {
                usize::try_from(n()?)
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(invalid)
            };
            match key {
                "if" => j.input = Some(v.into()),
                "of" => j.output = Some(v.into()),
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
    input: Records,
    output: Records,
    bytes: u64,
}
fn units(bytes: u64, scale: Scale) -> String {
    let s = scale.format(bytes.into());
    let split = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    format!("{} {}B", &s[..split], &s[split..])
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
        let noun = if bytes == 1 { "byte" } else { "bytes" };
        format!("{bytes} {noun}{extra} copied, {t} s, {rate}/s")
    }
}

struct Sink<'a> {
    job: &'a Job,
    file: Option<File>,
    pending: Vec<u8>,
    stats: Stats,
    hole: bool,
}
impl Sink<'_> {
    fn flush_block(&mut self) -> io::Result<()> {
        let bytes = &self.pending;
        if bytes.is_empty() {
            return Ok(());
        }
        let j = self.job;
        if let Some(f) = &mut self.file {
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
        } else {
            bu_sys::Stdout.write_all(bytes)?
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

    fn copy(&mut self, input: &mut dyn Read, buf: &mut [u8], start: Instant) -> io::Result<()> {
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
            while n < want {
                let read = input.read(&mut buf[n..want])?;
                n += read;
                if !j.full || read == 0 {
                    break;
                }
            }
            if n == 0 {
                break;
            }
            self.stats.input.add(n, j.ibs);
            left -= if j.count_bytes { n as u64 } else { 1 };
            if j.pad {
                buf[n..].fill(0);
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
                    self.push(&[bytes[0], b])?;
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
            self.push(bytes)?;
            if j.bs.is_some() && !j.swab && !j.upper && !j.lower {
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
            self.push(&[b])?
        }
        self.flush_block()?;
        if let Some(f) = &mut self.file {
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
    let open_error = |path: &str, e: io::Error| {
        format!(
            "failed to open {}: {}",
            Style::ShellAlways.quote(path),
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
    let mut input: Box<dyn Read> = if let Some(path) = &j.input {
        let mut f = File::open(path).map_err(|e| open_error(path, e))?;
        if j.skip != 0 && f.metadata().map_err(reason)?.is_file() {
            f.seek(SeekFrom::Start(j.skip)).map_err(reason)?;
        } else if j.skip != 0 {
            io::copy(&mut Read::by_ref(&mut f).take(j.skip), &mut io::sink()).map_err(reason)?;
        }
        Box::new(f)
    } else {
        // Share the offset without Stdin's read-ahead across record boundaries.
        let mut stdin = File::from(io::stdin().as_fd().try_clone_to_owned().map_err(reason)?);
        if j.skip != 0 {
            io::copy(&mut Read::by_ref(&mut stdin).take(j.skip), &mut io::sink())
                .map_err(reason)?;
        }
        Box::new(stdin)
    };
    let file = if let Some(path) = &j.output {
        let mut f = OpenOptions::new()
            .write(true)
            .append(j.append)
            .create(!j.nocreat)
            .create_new(j.excl)
            .truncate(!j.notrunc && j.seek == 0 && !j.append)
            .open(path)
            .map_err(|e| open_error(path, e))?;
        if j.seek != 0 {
            f.seek(SeekFrom::Start(j.seek)).map_err(reason)?;
            if !j.notrunc && f.metadata().map_err(reason)?.is_file() {
                f.set_len(j.seek).map_err(reason)?
            }
        }
        Some(f)
    } else {
        if j.seek != 0 {
            return Err("cannot seek: Illegal seek".into());
        }
        None
    };
    let mut sink = Sink {
        job: &j,
        file,
        pending,
        stats: Stats::default(),
        hole: false,
    };
    let start = Instant::now();
    let result = sink.copy(&mut input, &mut buf, start);
    if j.status != "none" {
        let s = &sink.stats;
        eprintln!(
            "{}+{} records in\n{}+{} records out",
            s.input.whole, s.input.partial, s.output.whole, s.output.partial
        );
        if j.status != "noxfer" {
            eprintln!("{}", s.transfer(start))
        }
    }
    result.map_err(reason)
}

fn main() -> ExitCode {
    let d = Diagnostics("dd");
    if let Err(e) = bu_sys::default_sigpipe() {
        return d.error(e, 1);
    }
    match bu_opt::information(std::env::args_os().skip(1)) {
        Some(bu_opt::Info::Help) => return d.help(HELP, 0),
        Some(bu_opt::Info::Version) => return d.version(env!("CARGO_PKG_VERSION"), 0),
        None => (),
    }
    match Job::parse().and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => d.error(e, 1),
    }
}
