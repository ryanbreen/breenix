#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: pv [OPTION]... [FILE]...
Copy input to standard output and show progress on the terminal.
  -p, --progress            Draw a bar for the transferred fraction.
  -t, --timer               Show elapsed time.
  -e, --eta                 Estimate the remaining time for known sizes.
  -r, --rate                Show the transfer rate.
  -s, --size SIZE           Set the total byte count. K, M, and G scale by powers of 1024.
  -b, --bytes               Show the number of bytes copied.
  -f, --force               Display statistics even when redirected.
  -q, --quiet               Omit the entire display.
  --help                    Show this summary.
  --version                 Print the release.
";

const OPTIONS: &[Spec] = &[
    Spec::new("progress", Some('p'), Arg::Flag),
    Spec::new("timer", Some('t'), Arg::Flag),
    Spec::new("eta", Some('e'), Arg::Flag),
    Spec::new("rate", Some('r'), Arg::Flag),
    Spec::new("size", Some('s'), Arg::Required),
    Spec::new("bytes", Some('b'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("pv");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => ExitCode::from(status),
        Err(e) => diag.error(e, 1),
    }
}

use std::{
    ffi::OsStr,
    fs::File,
    io::{IsTerminal, Read},
    os::fd::AsFd,
    os::unix::ffi::OsStrExt,
    time::{Duration, Instant},
};

fn size(s: &OsStr) -> io::Result<u64> {
    if s.as_bytes().starts_with(b"@") {
        return Ok(std::fs::metadata(OsStr::from_bytes(&s.as_bytes()[1..]))?.len());
    }
    if s == "0" {
        return Ok(0);
    }
    if let Some(bu_human::BlockSize::Fixed(n, _)) = s.to_str().and_then(bu_human::parse) {
        if let Ok(v) = u64::try_from(n.get()) {
            return Ok(v);
        }
    }
    if let Some((whole, tail)) = s.to_str().and_then(|v| v.split_once('.')) {
        let end = tail
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len());
        let (fraction, suffix) = tail.split_at(end);
        if !fraction.is_empty() && whole.bytes().all(|b| b.is_ascii_digit()) {
            let power = match suffix.to_ascii_uppercase().as_str() {
                "K" => 1,
                "M" => 2,
                "G" => 3,
                "T" => 4,
                "P" => 5,
                "E" => 6,
                _ => return Err(io::Error::other("invalid size")),
            };
            let scale = 1024u64.pow(power);
            // Work right to left so even long fractions need no large denominator.
            let part = fraction
                .bytes()
                .rev()
                .fold(0, |n, digit| (n + u64::from(digit - b'0') * scale) / 10);
            if let Some(n) = whole
                .parse::<u64>()
                .ok()
                .and_then(|n| n.checked_mul(scale))
                .and_then(|n| n.checked_add(part))
            {
                return Ok(n);
            }
        }
    }
    Err(io::Error::other("invalid size"))
}

fn clock(t: u64) -> String {
    format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

fn units(mut n: f64) -> String {
    for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB"] {
        if n < 1024. {
            let precision = usize::from(n < 100. && unit != "B");
            return format!("{n:4.precision$}{unit:>3}");
        }
        n /= 1024.;
    }
    format!("{n:.1} EiB")
}

struct Meter<'a> {
    fields: Vec<&'a str>,
    total: Option<u64>,
    start: Instant,
    last: Duration,
    previous: u64,
    copied: u64,
}

impl Meter<'_> {
    fn show(&mut self, done: bool) -> io::Result<()> {
        let elapsed = self.start.elapsed();
        let interval = elapsed - self.last;
        if !done && interval < Duration::from_secs(1) {
            return Ok(());
        }
        let mut row = Vec::new();
        let has = |name| self.fields.is_empty() || self.fields.contains(&name);
        let rate = if done {
            self.copied as f64 / elapsed.as_secs_f64().max(1e-9)
        } else {
            (self.copied - self.previous) as f64 / interval.as_secs_f64()
        };
        if has("bytes") {
            row.push(units(self.copied as f64))
        }
        if has("timer") {
            row.push(clock(elapsed.as_secs()))
        }
        if has("rate") {
            row.push(format!("[{}/s]", units(rate)))
        }
        if let Some(total) = self.total.filter(|&n| n > 0) {
            if has("progress") {
                let pct = self.copied as u128 * 100 / total as u128;
                let width = bu_sys::terminal_columns(io::stderr().as_fd())
                    .filter(|&w| w > 0)
                    .unwrap_or(80) as usize;
                let fixed = row.iter().map(|s| s.len() + 1).sum::<usize>()
                    + if has("eta") { 12 } else { 0 };
                let span = width.saturating_sub(fixed + 7);
                let fill = span * pct.min(100) as usize / 100;
                let mut bar = "=".repeat(fill.saturating_sub(1));
                if fill > 0 {
                    bar.push('>')
                }
                row.push(format!("[{bar:<span$}] {pct:3}%"))
            }
            if has("eta") && self.copied > 0 {
                let left = total.saturating_sub(self.copied) as f64 * elapsed.as_secs_f64()
                    / self.copied as f64;
                row.push(if done {
                    " ".repeat(11)
                } else {
                    format!("ETA {}", clock(left as u64))
                })
            }
        } else if has("progress") {
            let pos = (elapsed.as_secs() % 36).abs_diff(18) as usize;
            row.push(format!("[{}<=>{}]", " ".repeat(pos), " ".repeat(18 - pos)))
        }
        self.previous = self.copied;
        self.last = elapsed;
        let mut err = io::stderr().lock();
        write!(err, "{}\r{}", row.join(" "), if done { "\n" } else { "" })?;
        err.flush()
    }
}

/// The reference's line for an input it cannot open; the name stays raw bytes.
fn open_failure(path: &OsStr, e: &io::Error) -> Vec<u8> {
    [
        b"pv: failed to read file: ",
        path.as_bytes(),
        b": ",
        bu_diag::file_error(e).as_bytes(),
        b"\n",
    ]
    .concat()
}

fn run(mut p: Parsed) -> io::Result<u8> {
    if p.operands.is_empty() {
        p.operands.push(OsStr::new("-"))
    }
    let mut display = io::stderr().is_terminal();
    let mut fields = Vec::new();
    let mut total = None;
    for o in p.options {
        match o.name {
            "size" => total = Some(size(o.value.unwrap())?),
            "force" => display = true,
            "quiet" => display = false,
            name => fields.push(name),
        }
    }
    if total.is_none() {
        total = p.operands.iter().try_fold(0u64, |sum, path| {
            let m = if *path == "-" {
                File::from(io::stdin().as_fd().try_clone_to_owned().ok()?)
                    .metadata()
                    .ok()?
            } else {
                std::fs::metadata(path).ok()?
            };
            if m.is_file() {
                sum.checked_add(m.len())
            } else {
                None
            }
        })
    }
    let mut meter = Meter {
        fields,
        total,
        start: Instant::now(),
        last: Duration::ZERO,
        previous: 0,
        copied: 0,
    };
    let mut buf = vec![0; 65536];
    let mut out = io::stdout().lock();
    let mut status = 0;
    for path in p.operands {
        let mut input = if path == "-" {
            File::from(bu_sys::stdin()?.as_fd().try_clone_to_owned()?)
        } else {
            match File::open(path) {
                Ok(f) => f,
                Err(e) => {
                    let _ = io::stderr().write_all(&open_failure(path, &e));
                    status |= 2;
                    continue;
                }
            }
        };
        loop {
            if display {
                let next = meter.last + Duration::from_secs(1);
                let wait = next.saturating_sub(meter.start.elapsed());
                if !bu_sys::screen::poll_input(Some(input.as_fd()), wait)? {
                    meter.show(false)?;
                    continue;
                }
            }
            let n = match input.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    bu_diag::Diagnostics("pv").operand(path, bu_diag::file_error(&e));
                    status |= 16;
                    break;
                }
            };
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            out.flush()?;
            meter.copied += n as u64;
            if display {
                meter.show(false)?
            }
        }
    }
    if display {
        meter.show(true)?
    }
    Ok(status)
}
