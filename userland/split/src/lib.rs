#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::{self, Write};
use std::process::ExitCode;

const HELP: &str = r#"Usage: split [OPTION]... [INPUT [PREFIX]]
Write consecutive pieces under PREFIX (default x). Read stdin by default.
  -l N lines (default 1000)   -b SIZE bytes   -C SIZE pack whole lines when possible
  -n [l/|r/][K/]N divide by size, align records (l), or cycle records (r)
  -t SEP record delimiter   -u flush each record   -e omit empty pieces
  -a N suffix width   -d decimal   -x hexadecimal   --additional-suffix=TEXT
  --numeric-suffixes[=FROM] or --hex-suffixes[=FROM] set starting digits
  --filter=COMMAND pipe each piece to COMMAND with FILE set   --verbose show names
  --help  Show usage     --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("suffix-length", Some('a'), Arg::Required),
    Spec::new("additional-suffix", None, Arg::Required),
    Spec::new("bytes", Some('b'), Arg::Required),
    Spec::new("line-bytes", Some('C'), Arg::Required),
    Spec::new("decimal", Some('d'), Arg::Flag),
    Spec::new("hexadecimal", Some('x'), Arg::Flag),
    Spec::new("numeric-suffixes", None, Arg::Optional),
    Spec::new("hex-suffixes", None, Arg::Optional),
    Spec::new("elide-empty-files", Some('e'), Arg::Flag),
    Spec::new("filter", None, Arg::Required),
    Spec::new("lines", Some('l'), Arg::Required),
    Spec::new("number", Some('n'), Arg::Required),
    Spec::new("separator", Some('t'), Arg::Required),
    Spec::new("unbuffered", Some('u'), Arg::Flag),
    Spec::new("verbose", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("split");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let mut args: Vec<_> = argv.skip(1).collect();
    let mut previous = None;
    let mut discard = Vec::new();
    for (i, word) in args.iter_mut().take_while(|a| *a != "--").enumerate() {
        if let Some(n) = word
            .to_str()
            .and_then(|s| s.strip_prefix('-'))
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            *word = format!("-l{n}").into();
            if let Some(old) = previous.replace(i) {
                discard.push(old);
            }
        }
    }
    for i in discard.into_iter().rev() {
        args.remove(i);
    }
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.report_help(HELP, 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => status.into(),
        Err(e) => match e
            .get_ref()
            .and_then(|cause| cause.downcast_ref::<FilterExit>())
        {
            Some(code) => code.0.into(),
            None => diag.error(e, 1),
        },
    }
}

use std::ffi::OsString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::process::{Command, Stdio};

enum Mode {
    Lines(usize),
    Bytes(usize),
    Pack(usize),
    Chunks(String),
}
fn size(s: &str) -> io::Result<usize> {
    let parsed = match s.strip_suffix('b') {
        Some(n) => n.parse::<usize>().ok().and_then(|n| n.checked_mul(512)),
        None => match bu_human::parse(s) {
            Some(bu_human::BlockSize::Fixed(n, _)) => n.get().try_into().ok(),
            _ => None,
        },
    };
    parsed
        .filter(|&n| n > 0)
        .ok_or_else(|| io::Error::other(format!("invalid number of bytes: ‘{s}’")))
}
fn positive(s: &str) -> io::Result<usize> {
    s.parse()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| io::Error::other(format!("invalid number: ‘{s}’")))
}
// A filter may consume just a prefix. Continue counting the rest of this
// piece so the next filter starts at the correct input boundary.
#[derive(Debug)]
struct FilterExit(u8);
impl std::fmt::Display for FilterExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "filter exited with {}", self.0)
    }
}
impl std::error::Error for FilterExit {}
struct Filter(std::process::ChildStdin);
impl Write for Filter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.0.write(bytes) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(bytes.len()),
            result => result,
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
struct Piece {
    output: Option<BufWriter<Box<dyn Write>>>,
    child: Option<(std::process::Child, OsString, OsString, bool)>,
}
impl Piece {
    fn finish(&mut self) -> io::Result<()> {
        let result = self.output.take().map_or(Ok(()), |mut out| out.flush());
        if let Some((mut child, name, cmd, verbose)) = self.child.take() {
            let status = child.wait()?;
            if verbose {
                bu_io::stdout(|w| {
                    w.write_all(b"executing with FILE=")?;
                    w.write_all(name.as_encoded_bytes())?;
                    writeln!(w)
                })?;
            }
            if !status.success() {
                let code = status.code().unwrap_or(1);
                let mut err = io::stderr().lock();
                err.write_all(b"split: with FILE=")?;
                err.write_all(name.as_encoded_bytes())?;
                write!(err, ", exit {code} from command: ")?;
                err.write_all(cmd.as_encoded_bytes())?;
                writeln!(err)?;
                return Err(io::Error::other(FilterExit(code as u8)));
            }
            if matches!(&result, Err(e) if e.kind() == io::ErrorKind::BrokenPipe) {
                return Ok(());
            }
        }
        result
    }
}
impl Drop for Piece {
    fn drop(&mut self) {
        if self.output.is_some() || self.child.is_some() {
            let _ = self.finish();
        }
    }
}
struct Names {
    prefix: OsString,
    extra: OsString,
    alphabet: &'static [u8],
    digits: Vec<usize>,
    grow: bool,
    exhausted: bool,
    filter: Option<OsString>,
    verbose: bool,
    original: Option<(Metadata, u64)>,
}
impl Names {
    fn next(&mut self) -> io::Result<OsString> {
        if self.exhausted {
            return Err(io::Error::other("output file suffixes exhausted"));
        }
        let mut name = self.prefix.clone();
        for &d in &self.digits {
            name.push((self.alphabet[d] as char).to_string())
        }
        name.push(&self.extra);
        for i in (0..self.digits.len()).rev() {
            self.digits[i] += 1;
            if i == 0 && self.grow && self.digits[i] == self.alphabet.len() - 1 {
                self.prefix
                    .push((self.alphabet[self.digits[i]] as char).to_string());
                self.digits = vec![0; self.digits.len() + 1];
                break;
            }
            if self.digits[i] < self.alphabet.len() {
                break;
            }
            self.digits[i] = 0;
            if i == 0 {
                self.exhausted = true
            }
        }
        Ok(name)
    }
    fn piece(&mut self, send: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
        let mut piece = self.open(false)?;
        send(piece.output.as_mut().unwrap())?;
        piece.finish()
    }
    fn open(&mut self, round_robin: bool) -> io::Result<Piece> {
        let name = self.next()?;
        if self.verbose && self.filter.is_none() {
            bu_io::stdout(|w| writeln!(w, "creating file {}", bu_quote::diagnostic(&name)))?;
        }
        if let Some(cmd) = &self.filter {
            // Ignored dispositions survive exec. Restore the child's default
            // before each spawn, then handle EPIPE in the parent alone.
            bu_sys::default_sigpipe()?;
            let mut child =
                Command::new(std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()))
                    .arg("-c")
                    .arg(cmd)
                    .env("FILE", &name)
                    .stdin(Stdio::piped())
                    .spawn()?;
            bu_sys::ignore_sigpipe()?;
            let pipe = child.stdin.take().unwrap();
            return Ok(Piece {
                output: Some(BufWriter::new(if round_robin {
                    Box::new(pipe)
                } else {
                    Box::new(Filter(pipe))
                })),
                child: Some((child, name, cmd.clone(), self.verbose)),
            });
        }
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&name)?;
        let meta = f.metadata()?;
        if self
            .original
            .as_ref()
            .is_some_and(|(m, _)| m.dev() == meta.dev() && m.ino() == meta.ino())
        {
            return Err(io::Error::other(format!(
                "{} would overwrite input",
                bu_quote::diagnostic(&name)
            )));
        }
        if meta.is_file() {
            f.set_len(0)?
        }
        Ok(Piece {
            output: Some(BufWriter::new(Box::new(f))),
            child: None,
        })
    }
}
struct Chunks {
    kind: char,
    n: usize,
    pick: Option<usize>,
}
impl Chunks {
    fn parse(s: &str) -> io::Result<Self> {
        let (kind, s) = if let Some(t) = s.strip_prefix("l/") {
            ('l', t)
        } else if let Some(t) = s.strip_prefix("r/") {
            ('r', t)
        } else {
            ('b', s)
        };
        let (pick, n) = if let Some((k, n)) = s.split_once('/') {
            (Some(positive(k)? - 1), positive(n)?)
        } else {
            (None, positive(s)?)
        };
        if pick.is_some_and(|k| k >= n) {
            return Err(io::Error::other("invalid chunk number"));
        }
        Ok(Self { kind, n, pick })
    }
    fn write(
        &self,
        input: &mut dyn BufRead,
        names: &mut Names,
        sep: u8,
        elide: bool,
        flush: bool,
    ) -> io::Result<()> {
        if self.kind == 'r' {
            let mut pieces = Vec::new();
            let mut record = Vec::new();
            let mut index = 0;
            let mut closed = 0;
            // Round robin can consume an unbounded pipe. Open destinations lazily.
            while input.read_until(sep, &mut record)? != 0 {
                if let Some(k) = self.pick {
                    if k == index {
                        bu_io::stdout(|w| w.write_all(&record))?
                    }
                } else {
                    if index == pieces.len() {
                        pieces.push(names.open(true)?)
                    }
                    let piece = &mut pieces[index];
                    if let Some(out) = &mut piece.output {
                        let result = out.write_all(&record).and_then(|()| {
                            if flush {
                                out.flush()
                            } else {
                                Ok(())
                            }
                        });
                        if let Err(e) = result {
                            if piece.child.is_none() || e.kind() != io::ErrorKind::BrokenPipe {
                                return Err(e);
                            }
                            // Keep this slot in the rotation, but stop reading
                            // once no filter can consume another record.
                            piece.output = None;
                            closed += 1;
                            if closed == self.n {
                                break;
                            }
                        }
                    }
                }
                record.clear();
                index = (index + 1) % self.n;
            }
            if self.pick.is_none() && !elide {
                for _ in pieces.len()..self.n {
                    names.piece(|_| Ok(()))?
                }
            }
            for piece in &mut pieces {
                piece.finish()?
            }
            return Ok(());
        }
        // Only streams of unknown length need buffering to locate boundaries.
        let mut data = Vec::new();
        let mut slice;
        let (input, len): (&mut dyn BufRead, usize) =
            if let Some((file, offset)) = names.original.as_ref().filter(|(m, _)| m.is_file()) {
                (input, file.len().saturating_sub(*offset) as usize)
            } else {
                input.read_to_end(&mut data)?;
                slice = data.as_slice();
                (&mut slice, data.len())
            };
        let mut pos = 0;
        for i in 0..self.n {
            let end = (i + 1) * (len / self.n) + (i + 1).min(len % self.n);
            let empty = pos >= end;
            let mut send = |out: &mut dyn Write| {
                // A record crossing several boundaries belongs entirely to
                // its first piece. Never buffer even a single long record.
                let mut extend = false;
                while pos < end || extend {
                    let buf = input.fill_buf()?;
                    if buf.is_empty() {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    let n = if extend {
                        buf.iter()
                            .position(|&b| b == sep)
                            .map_or(buf.len(), |j| j + 1)
                    } else {
                        (end - pos).min(buf.len())
                    };
                    out.write_all(&buf[..n])?;
                    pos += n;
                    extend = self.kind == 'l' && pos >= end && pos < len && buf[n - 1] != sep;
                    input.consume(n);
                }
                Ok(())
            };
            if self.pick == Some(i) {
                return bu_io::stdout(|w| send(w));
            } else if self.pick.is_some() {
                send(&mut io::sink())?
            } else if !elide || !empty {
                names.piece(send)?
            }
        }
        Ok(())
    }
}

fn run(p: bu_opt::Parsed) -> io::Result<u8> {
    let mut mode = None;
    let mut names = Names {
        prefix: p
            .operands
            .get(1)
            .map_or_else(|| "x".into(), |x| x.to_os_string()),
        extra: OsString::new(),
        alphabet: b"abcdefghijklmnopqrstuvwxyz",
        digits: vec![],
        grow: true,
        exhausted: false,
        filter: None,
        verbose: false,
        original: None,
    };
    let mut width = None;
    let mut from = None;
    let mut sep = b'\n';
    let mut elide = false;
    let mut flush = false;
    for o in p.options {
        let s = o.value.and_then(|v| v.to_str()).unwrap_or("");
        let choice = match o.name {
            "lines" => Some(Mode::Lines(positive(s)?)),
            "bytes" => Some(Mode::Bytes(size(s)?)),
            "line-bytes" => Some(Mode::Pack(size(s)?)),
            "number" => Some(Mode::Chunks(s.into())),
            _ => None,
        };
        if let Some(choice) = choice {
            if mode.replace(choice).is_some() {
                return Err(io::Error::other(
                    "cannot split in more than one way\nTry 'split --help' for more information.",
                ));
            }
            continue;
        }
        match o.name {
            "verbose" => names.verbose = true,
            "filter" => names.filter = o.value.map(OsString::from),
            "additional-suffix" => {
                if o.value.unwrap().as_encoded_bytes().contains(&b'/') {
                    return Err(io::Error::other("invalid suffix in output file name"));
                }
                names.extra = o.value.unwrap().into()
            }
            "suffix-length" => {
                if s != "0" {
                    width = Some(positive(s)?)
                }
            }
            "decimal" | "numeric-suffixes" | "hexadecimal" | "hex-suffixes" => {
                names.alphabet = if o.name.starts_with("hex") {
                    b"0123456789abcdef"
                } else {
                    b"0123456789"
                };
                from = o.value;
            }
            "separator" => {
                sep = match o.value.unwrap().as_encoded_bytes() {
                    b"\\0" => 0,
                    [b] => *b,
                    _ => return Err(io::Error::other("multi-character separator")),
                }
            }
            "elide-empty-files" => elide = true,
            "unbuffered" => flush = true,
            _ => {}
        }
    }
    if p.operands.len() > 2 {
        return Err(io::Error::other("extra operand"));
    }
    let mode = mode.unwrap_or(Mode::Lines(1000));
    let chunks = if let Mode::Chunks(ref s) = mode {
        Some(Chunks::parse(s)?)
    } else {
        None
    };
    let base = names.alphabet.len();
    let start = if let Some(v) = from {
        usize::from_str_radix(
            v.to_str()
                .ok_or_else(|| io::Error::other("invalid suffix start value"))?,
            base as u32,
        )
        .map_err(|_| io::Error::other("invalid suffix start value"))?
    } else {
        0
    };
    let max = start.saturating_add(chunks.as_ref().map_or(0, |c| c.n - 1));
    let minimum = max.checked_ilog(base).unwrap_or(0) as usize + 1;
    let width_value = width.unwrap_or(if chunks.is_some() { minimum.max(2) } else { 2 });
    if width_value < minimum && from.is_some() {
        return Err(io::Error::other("numerical suffix start value is too large for the suffix length\nTry 'split --help' for more information."));
    }
    if width_value < minimum || width_value > 255 {
        return Err(io::Error::other("invalid suffix length"));
    }
    names.grow = width.is_none() && from.is_none() && chunks.is_none();
    names.digits = vec![0; width_value];
    let mut value = start;
    for d in names.digits.iter_mut().rev() {
        *d = value % base;
        value /= base
    }
    let mut input: Box<dyn BufRead> = match p.operands.first() {
        Some(&path) if path != "-" => {
            let file = File::open(path).map_err(|e| {
                io::Error::other(format!(
                    "cannot open {} for reading: {}",
                    bu_quote::diagnostic(path),
                    bu_diag::file_error(&e)
                ))
            })?;
            names.original = Some((file.metadata()?, 0));
            Box::new(BufReader::new(file))
        }
        _ => {
            if chunks.as_ref().is_some_and(|c| c.kind != 'r') {
                // Redirection can start partway through a regular file.
                let mut file = File::from(io::stdin().as_fd().try_clone_to_owned()?);
                let meta = file.metadata()?;
                if meta.is_file() {
                    names.original = Some((meta, file.stream_position()?));
                }
            }
            Box::new(io::stdin().lock())
        }
    };
    if let Some(c) = chunks {
        if c.pick.is_some() && names.filter.is_some() {
            return Err(io::Error::other(
                "--filter does not process a chunk extracted to stdout",
            ));
        }
        c.write(&mut input, &mut names, sep, elide, flush)?;
    } else {
        let mut pending = Vec::new();
        while !pending.is_empty() || !input.fill_buf()?.is_empty() {
            names.piece(|out| {
                match mode {
                    Mode::Bytes(n) => {
                        io::copy(&mut input.by_ref().take(n as u64), out)?;
                    }
                    Mode::Lines(n) => {
                        for _ in 0..n {
                            pending.clear();
                            if input.read_until(sep, &mut pending)? == 0 {
                                break;
                            }
                            out.write_all(&pending)?;
                            pending.clear()
                        }
                    }
                    Mode::Pack(n) => {
                        let mut left = n;
                        while left > 0 {
                            if pending.is_empty()
                                && input
                                    .by_ref()
                                    .take(n as u64)
                                    .read_until(sep, &mut pending)?
                                    == 0
                            {
                                break;
                            }
                            // At the boundary an unterminated fragment may still
                            // continue. Start it in a fresh piece.
                            if pending.len() > left
                                || (left < n
                                    && pending.len() == left
                                    && pending.last() != Some(&sep))
                            {
                                break;
                            }
                            out.write_all(&pending)?;
                            left -= pending.len();
                            pending.clear()
                        }
                    }
                    Mode::Chunks(_) => unreachable!(),
                }
                Ok(())
            })?
        }
    }
    Ok(0)
}
