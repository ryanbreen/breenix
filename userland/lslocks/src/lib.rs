//! lslocks(8). Resolve paths by device and inode, never by inode alone.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use bu_proc::Proc;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::Path,
    process::ExitCode,
};

const DEFAULT: &str = "COMMAND,PID,TYPE,SIZE,MODE,M,START,END,PATH";
const ALL: &str = "COMMAND,PID,TYPE,SIZE,INODE,MAJ:MIN,MODE,M,START,END,PATH,BLOCKER";

#[derive(Default)]
struct Options {
    pid: Option<i64>,
    raw: bool,
    noheadings: bool,
    bytes: bool,
    accessible: bool,
}
fn read(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(io::Error::other("procfs input exceeds limit"));
    }
    Ok(data)
}

struct Lock<'a> {
    id: &'a str,
    waiting: bool,
    kind: &'a str,
    mandatory: bool,
    mode: &'a str,
    pid: i64,
    major: u64,
    minor: u64,
    inode: u64,
    start: u64,
    end: u64,
}
fn device(dev: u64) -> (u64, u64) {
    (
        (dev >> 8) & 0xfff | (dev >> 32) & 0xfffff000,
        dev & 255 | (dev >> 12) & 0xffffff00,
    )
}
impl<'a> Lock<'a> {
    fn parse(line: &'a [u8]) -> io::Result<Self> {
        let bad = || io::Error::other("malformed /proc/locks record");
        let mut fields = std::str::from_utf8(line)
            .map_err(|_| bad())?
            .split_ascii_whitespace();
        let id = fields
            .next()
            .and_then(|n| n.strip_suffix(':'))
            .ok_or_else(bad)?;
        let mut kind = fields.next().ok_or_else(bad)?;
        let waiting = kind == "->";
        if waiting {
            kind = fields.next().ok_or_else(bad)?;
        }
        let mandatory = fields.next().ok_or_else(bad)? == "MANDATORY";
        let mode = fields.next().ok_or_else(bad)?;
        let pid = fields.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
        let mut key = fields.next().ok_or_else(bad)?.split(':');
        let mut hex = || u64::from_str_radix(key.next().ok_or_else(bad)?, 16).map_err(|_| bad());
        let major = hex()?;
        let minor = hex()?;
        let number = |s: Option<&str>| s.and_then(|n| n.parse::<u64>().ok()).ok_or_else(bad);
        let inode = number(key.next())?;
        let start = number(fields.next())?;
        let end = match fields.next() {
            Some("EOF") => 0,
            s => number(s)?,
        };
        Ok(Self {
            id,
            waiting,
            kind,
            mandatory,
            mode,
            pid,
            major,
            minor,
            inode,
            start,
            end,
        })
    }
    fn matches(&self, dev: u64) -> bool {
        device(dev) == (self.major, self.minor)
    }
    fn resolve(&self, proc: &Proc) -> Option<(Vec<u8>, u64)> {
        let dir = proc.process(u32::try_from(self.pid).ok()?).join("fd");
        for entry in fs::read_dir(dir).ok()?.flatten() {
            let fd = entry.path();
            let Ok(path) = fs::read_link(&fd) else {
                continue;
            };
            let Ok(meta) = fs::metadata(&fd).or_else(|_| fs::metadata(&path)) else {
                continue;
            };
            if meta.ino() == self.inode && self.matches(meta.dev()) {
                return Some((path.into_os_string().into_vec(), meta.len()));
            }
        }
        None
    }
}

// mounts(5) escapes whitespace and backslash as octal.
fn mount_path(lock: &Lock, data: &[u8], dev: impl Fn(&OsStr) -> Option<u64>) -> Option<Vec<u8>> {
    for row in data.split(|&b| b == b'\n') {
        let Some(mut src) = row
            .split(u8::is_ascii_whitespace)
            .filter(|s| !s.is_empty())
            .nth(1)
        else {
            continue;
        };
        let mut path = Vec::new();
        while let Some((&b, rest)) = src.split_first() {
            if let [b'\\', a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', tail @ ..] = src {
                path.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
                src = tail;
            } else {
                path.push(b);
                src = rest;
            }
        }
        if dev(OsStr::from_bytes(&path)).is_some_and(|d| lock.matches(d)) {
            path.extend(b"...");
            return Some(path);
        }
    }
    None
}
fn size(n: u64, bytes: bool) -> String {
    if bytes {
        return n.to_string();
    }
    let mut value = n as f64;
    let mut suffix = 'B';
    for unit in "KMGTPE".chars() {
        if value < 1024. {
            break;
        }
        value /= 1024.;
        suffix = unit;
    }
    format!("{}{suffix}", format!("{value:.1}").trim_end_matches(".0"))
}

fn escape(value: &[u8], raw: bool) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(value.len());
    for chunk in value.utf8_chunks() {
        for ch in chunk.valid().chars() {
            let mut buf = [0; 4];
            let bytes = ch.encode_utf8(&mut buf).as_bytes();
            if ch.is_control() || (raw && matches!(ch, ' ' | '\\')) {
                for byte in bytes {
                    write!(out, "\\x{byte:02x}")?;
                }
            } else {
                out.extend_from_slice(bytes);
            }
        }
        for byte in chunk.invalid() {
            write!(out, "\\x{byte:02x}")?;
        }
    }
    Ok(out)
}

fn report(
    data: &[u8],
    proc: &Proc,
    opts: &Options,
    cols: &[&str],
    out: &mut impl Write,
) -> io::Result<()> {
    let mut rows = Vec::new();
    let mut owner = None;
    let mut mounts = None;
    let mut budget = 8usize << 20;
    for line in data.split(|&c| c == b'\n').filter(|l| !l.is_empty()) {
        let lock = Lock::parse(line)?;
        if !lock.waiting {
            owner = Some((lock.id, lock.pid));
        }
        if opts.pid.is_some_and(|pid| pid != lock.pid) {
            continue;
        }
        let file = if opts.accessible || cols.contains(&"PATH") || cols.contains(&"SIZE") {
            lock.resolve(proc)
        } else {
            None
        };
        if opts.accessible && file.is_none() {
            continue;
        }
        let mut row = Vec::new();
        for col in cols {
            let value = match *col {
                "COMMAND" => {
                    let path = proc.procfs().join(lock.pid.to_string()).join("comm");
                    let mut comm = read(&path, 4096).unwrap_or_else(|_| b"(unknown)".to_vec());
                    if comm.last() == Some(&b'\n') {
                        comm.pop();
                    }
                    comm
                }
                "PID" => lock.pid.to_string().into_bytes(),
                "TYPE" => lock.kind.as_bytes().to_vec(),
                "SIZE" => file
                    .as_ref()
                    .map(|(_, n)| size(*n, opts.bytes).into_bytes())
                    .unwrap_or_default(),
                "INODE" => lock.inode.to_string().into_bytes(),
                "MAJ:MIN" => format!("{}:{}", lock.major, lock.minor).into_bytes(),
                "MODE" => {
                    format!("{}{}", lock.mode, if lock.waiting { "*" } else { "" }).into_bytes()
                }
                "M" => vec![b'0' + u8::from(lock.mandatory)],
                "START" => lock.start.to_string().into_bytes(),
                "END" => lock.end.to_string().into_bytes(),
                "BLOCKER" => owner
                    .filter(|(id, _)| lock.waiting && *id == lock.id)
                    .map(|(_, pid)| pid.to_string().into_bytes())
                    .unwrap_or_default(),
                "PATH" => {
                    if let Some((path, _)) = &file {
                        path.clone()
                    } else {
                        let data = mounts.get_or_insert_with(|| {
                            read(&proc.procfs().join("mounts"), 1 << 20).unwrap_or_default()
                        });
                        mount_path(&lock, data, |p| fs::metadata(p).ok().map(|m| m.dev()))
                            .unwrap_or_else(|| b"...".to_vec())
                    }
                }
                _ => unreachable!(),
            };
            let value = escape(&value, opts.raw)?;
            budget = budget
                .checked_sub(value.len() + 64)
                .ok_or_else(|| io::Error::other("lock table exceeds 8 MiB"))?;
            row.push(value);
        }
        rows.push(row)
    }
    if !opts.raw {
        return bu_proc::write_table(
            out,
            cols,
            &rows,
            !opts.noheadings,
            &["COMMAND", "TYPE", "MODE", "PATH"],
        );
    }
    if !rows.is_empty() && !opts.noheadings {
        writeln!(out, "{}", cols.join(" "))?
    }
    for row in rows {
        for (i, value) in row.iter().enumerate() {
            if i > 0 {
                out.write_all(b" ")?
            }
            out.write_all(value)?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn run(parsed: Parsed) -> Result<(), OsString> {
    if !parsed.operands.is_empty() {
        return Err("unexpected operand".into());
    }
    let mut options = Options::default();
    let mut list = std::env::var_os("LSLOCKS_COLUMNS").unwrap_or_else(|| DEFAULT.into());
    for opt in parsed.options {
        let v = opt.value.unwrap_or_default();
        match opt.name {
            "pid" => {
                options.pid = Some(
                    v.to_str()
                        .and_then(|s| s.parse().ok())
                        .filter(|&n| n > 0)
                        .ok_or("invalid PID")?,
                )
            }
            "output" => list = v.to_owned(),
            "output-all" => list = ALL.into(),
            "bytes" => options.bytes = true,
            "raw" => options.raw = true,
            "noheadings" => options.noheadings = true,
            "noinaccessible" => options.accessible = true,
            // This renderer always writes full paths.
            "notruncate" => {}
            _ => unreachable!(),
        }
    }
    let mut cols = Vec::new();
    let mut names = list.as_bytes();
    if let Some(extra) = names.strip_prefix(b"+") {
        cols.extend(DEFAULT.split(','));
        names = extra
    }
    for name in names.split(|&b| b == b',') {
        if cols.len() >= 64 {
            return Err("at most 64 output columns".into());
        }
        if name.eq_ignore_ascii_case(b"HOLDERS") {
            return Err(
                "HOLDERS requires per-descriptor lock ownership unavailable in /proc/locks".into(),
            );
        }
        cols.push(
            ALL.split(',')
                .find(|c| c.as_bytes().eq_ignore_ascii_case(name))
                .ok_or_else(|| {
                    let mut err = OsString::from("unknown column: ");
                    err.push(OsStr::from_bytes(name));
                    err
                })?,
        );
    }
    let proc = Proc::new("/");
    let data =
        read(&proc.procfs().join("locks"), 1 << 20).map_err(|e| format!("/proc/locks: {e}"))?;
    report(&data, &proc, &options, &cols, &mut io::stdout().lock())
        .map_err(|e| e.to_string().into())
}

const HELP: &str = "Usage: lslocks [OPTIONS]
  -p, --pid PID         Restrict the report to this process
  -o, --output LIST     Choose columns in order, or prefix with + to append
      --output-all      Select all available columns
  -n, --noheadings      Omit the column titles
  -r, --raw             Separate fields with a single space
  -b, --bytes           Print file sizes as byte counts
  -i, --noinaccessible  Skip files that cannot be resolved
  -u, --notruncate      Keep complete paths (the default here)
  -h, --help            Show usage
  -V, --version         Show the release
Columns: COMMAND, PID, TYPE, SIZE, INODE, MAJ:MIN, MODE, M, START, END, PATH, and BLOCKER
";
const OPTIONS: &[Spec] = &[
    Spec::new("pid", Some('p'), Arg::Required),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("noheadings", Some('n'), Arg::Flag),
    Spec::new("raw", Some('r'), Arg::Flag),
    Spec::new("bytes", Some('b'), Arg::Flag),
    Spec::new("noinaccessible", Some('i'), Arg::Flag),
    Spec::new("notruncate", Some('u'), Arg::Flag),
    Spec::new("output-all", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("lslocks: {e}");
        return ExitCode::FAILURE;
    }
    let diag = bu_diag::Diagnostics("lslocks");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = err
                .write_all(b"lslocks: ")
                .and_then(|_| err.write_all(e.as_bytes()))
                .and_then(|_| writeln!(err));
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
