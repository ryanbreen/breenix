#![forbid(unsafe_code)]
const HELP: &str =
    "Usage: xxd [-rpiubCe] [-c COLS] [-g GROUP] [-l LENGTH] [-s OFFSET] [INPUT [OUTPUT]]
Dump bytes as grouped hex, plain hex (-p), bits (-b) or a C array (-i).
-r reads hex and patches the output at the specified addresses.
";

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::fs::MetadataExt,
    process::ExitCode,
};

const OPT: &[Spec] = &[
    Spec::new("revert", Some('r'), Arg::Flag),
    Spec::new("plain", Some('p'), Arg::Flag),
    Spec::new("postscript", Some('P'), Arg::Flag),
    Spec::new("include", Some('i'), Arg::Flag),
    Spec::new("cols", Some('c'), Arg::Required),
    Spec::new("len", Some('l'), Arg::Required),
    Spec::new("seek", Some('s'), Arg::Required),
    Spec::new("groupsize", Some('g'), Arg::Required),
    Spec::new("offset", Some('o'), Arg::Required),
    Spec::new("name", Some('n'), Arg::Required),
    Spec::new("capitalize", Some('C'), Arg::Flag),
    Spec::new("upper", Some('u'), Arg::Flag),
    Spec::new("bits", Some('b'), Arg::Flag),
    Spec::new("little", Some('e'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];
#[derive(Default)]

struct Config {
    plain: bool,
    include: bool,
    reverse: bool,
    bits: bool,
    little: bool,
    upper: bool,
    capitalize: bool,
    cols: usize,
    group: usize,
    offset: i64,
    seek: i64,
    name: Option<String>,
}

fn number(s: &str) -> io::Result<i64> {
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let s = s.trim_start_matches(['-', '+']);
    let (digits, base) = if let Some(d) = s.strip_prefix("0x") {
        (d, 16)
    } else if s.starts_with('0') {
        (s, 8)
    } else {
        (s, 10)
    };
    i64::from_str_radix(digits, base)
        .map(|n| n * sign)
        .map_err(|_| io::Error::other("invalid number"))
}

fn decode_hex(data: &[u8], max: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut high = None;
    for b in data {
        if let Some(x) = (*b as char).to_digit(16) {
            if let Some(a) = high.take() {
                bytes.push((a * 16 + x) as u8);
                if bytes.len() == max {
                    break;
                }
            } else {
                high = Some(x)
            }
        } else {
            high = None;
        }
    }
    bytes
}

impl Config {
    fn reverse(
        &self,
        input: impl Read,
        out: &mut impl Write,
        mut file: Option<&mut File>,
    ) -> io::Result<()> {
        let mut reader = BufReader::new(input);
        if self.plain {
            let mut high = None;
            let mut after_pair = false;
            let mut junk = false;
            while let Some(b) = reader.by_ref().bytes().next() {
                let b = b?;
                if let Some(x) = (b as char).to_digit(16) {
                    junk = false;
                    after_pair = high.is_some();
                    if let Some(a) = high.take() {
                        out.write_all(&[(a * 16 + x) as u8])?
                    } else {
                        high = Some(x)
                    }
                } else if !b.is_ascii_whitespace() {
                    // A broken pair (including 0x) discards only its high digit.
                    // Two junk characters after a pair end the line's data.
                    high = None;
                    if junk {
                        reader.skip_until(b'\n')?;
                        after_pair = false;
                    }
                    junk = after_pair;
                }
            }
            return Ok(());
        }
        let mut pos = 0;
        // A row has an address, a bounded number of hex cells and
        // an ignored display suffix. Do not buffer an arbitrary suffix.
        let mut line = Vec::new();
        loop {
            line.clear();
            let bound = 64 + self.cols * 4;
            if reader
                .by_ref()
                .take(bound as u64)
                .read_until(b'\n', &mut line)?
                == 0
            {
                break;
            }
            if line.last() == Some(&b'\n') {
                line.pop();
            } else if line.len() == bound {
                reader.skip_until(b'\n')?;
            }
            let Some(colon) = line.iter().position(|b| *b == b':') else {
                continue;
            };
            let Ok(address) = u64::from_str_radix(
                std::str::from_utf8(&line[..colon])
                    .unwrap_or_default()
                    .trim(),
                16,
            ) else {
                continue;
            };
            let address = address
                .checked_add_signed(self.seek)
                .ok_or_else(|| io::Error::other("invalid offset"))?;
            let mut data = &line[colon + 1..];
            if data.starts_with(b"  ") {
                continue;
            }
            if data.first() == Some(&b' ') {
                data = &data[1..]
            }
            if let Some(stop) = data.windows(2).position(|v| v == b"  ") {
                data = &data[..stop]
            }
            let bytes = decode_hex(data, self.cols);
            if let Some(dst) = file.as_deref_mut() {
                dst.seek(SeekFrom::Start(address))?;
                dst.write_all(&bytes)?
            } else {
                if address < pos {
                    out.flush()?;
                    return Err(io::Error::other("cannot seek backwards"));
                }
                io::copy(&mut io::repeat(0).take(address - pos), out)?;
                out.write_all(&bytes)?;
                pos = address
                    .checked_add(bytes.len() as u64)
                    .ok_or_else(|| io::Error::other("offset overflow"))?
            }
        }
        Ok(())
    }
    fn dump(&self, mut input: impl Read, out: &mut impl Write) -> io::Result<()> {
        let hex = |b: u8| {
            if self.upper {
                format!("{b:02X}")
            } else {
                format!("{b:02x}")
            }
        };
        if self.plain {
            let mut col = 0;
            for b in BufReader::new(input).bytes() {
                write!(out, "{}", hex(b?))?;
                col += 1;
                if col == self.cols {
                    writeln!(out)?;
                    col = 0
                }
            }
            if col > 0 {
                writeln!(out)?
            }
            return Ok(());
        }
        let mut total = 0u64;
        let mut row = vec![0; self.cols];
        if self.include {
            if let Some(n) = &self.name {
                writeln!(out, "unsigned char {n}[] = {{")?
            }
        }
        loop {
            let mut used = 0;
            while used < row.len() {
                let n = input.read(&mut row[used..])?;
                if n == 0 {
                    break;
                }
                used += n
            }
            if used == 0 {
                break;
            }
            let data = &row[..used];
            if self.include {
                if total > 0 {
                    writeln!(out, ",")?
                }
                write!(out, "  ")?;
                for (i, &b) in data.iter().enumerate() {
                    if i != 0 {
                        write!(out, ", ")?
                    }
                    write!(out, "0x{}", hex(b))?
                }
            } else {
                write!(out, "{:08x}: ", total.wrapping_add_signed(self.offset))?;
                let slots = if self.little {
                    self.cols.next_multiple_of(self.group)
                } else {
                    self.cols
                };
                for i in 0..slots {
                    if i > 0 && i % self.group == 0 {
                        write!(out, " ")?
                    }
                    let k = if self.little {
                        i / self.group * self.group + self.group - 1 - i % self.group
                    } else {
                        i
                    };
                    match data.get(k) {
                        Some(b) if self.bits => write!(out, "{b:08b}")?,
                        Some(b) => write!(out, "{}", hex(*b))?,
                        None => write!(out, "{}", if self.bits { "        " } else { "  " })?,
                    }
                }
                let overlap = 2 * (slots - self.cols);
                out.write_all(&b"  "[overlap.min(2)..])?;
                for &b in data.iter().skip(overlap.saturating_sub(2)) {
                    out.write_all(&[if (32..127).contains(&b) { b } else { b'.' }])?
                }
                writeln!(out)?
            }
            total += used as u64
        }
        if self.include {
            if total != 0 {
                writeln!(out)?
            }
            if let Some(n) = &self.name {
                writeln!(
                    out,
                    "}};\nunsigned int {n}_{} = {total};",
                    if self.capitalize { "LEN" } else { "len" }
                )?
            }
        }
        Ok(())
    }
}

fn identifier(s: &std::ffi::OsStr) -> String {
    s.as_encoded_bytes()
        .iter()
        .map(|&b| {
            if b.is_ascii_alphanumeric() {
                char::from(b)
            } else {
                '_'
            }
        })
        .collect()
}
#[derive(Debug)]
struct InputError;
impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("input error")
    }
}
impl std::error::Error for InputError {}
fn execute(p: bu_opt::Parsed<'_>) -> io::Result<()> {
    let mut cfg = Config::default();
    let mut limit = u64::MAX;
    let mut cols = None;
    let mut group = None;
    for o in p.options {
        let v = o.value.unwrap_or_default().to_str().unwrap_or_default();
        let unsigned =
            || usize::try_from(number(v)?).map_err(|_| io::Error::other("negative count"));
        match o.name {
            "plain" | "postscript" => cfg.plain = true,
            "include" => cfg.include = true,
            "revert" => cfg.reverse = true,
            "upper" => cfg.upper = true,
            "bits" => cfg.bits = true,
            "little" => cfg.little = true,
            "capitalize" => cfg.capitalize = true,
            "cols" => cols = Some(unsigned()?),
            "groupsize" => group = Some(unsigned()?),
            "len" => limit = unsigned()? as u64,
            "seek" => cfg.seek = number(v)?,
            "offset" => cfg.offset = number(v)?,
            "name" => cfg.name = Some(identifier(o.value.unwrap())),
            _ => unreachable!(),
        }
    }
    cfg.cols = cols
        .filter(|&n| n != 0 || cfg.plain)
        .unwrap_or(if cfg.plain {
            30
        } else if cfg.include {
            12
        } else if cfg.bits {
            6
        } else {
            16
        });
    if !cfg.plain && !(1..=256).contains(&cfg.cols) {
        return Err(io::Error::other("invalid number of columns"));
    }
    cfg.group = group
        .filter(|n| *n > 0 && *n <= cfg.cols)
        .unwrap_or(if group.is_some() {
            cfg.cols
        } else if cfg.bits {
            1
        } else if cfg.little {
            4
        } else {
            2
        });
    if p.operands.len() > 2 {
        return Err(io::Error::other("too many files"));
    }
    let mut source = None;
    let mut input: Box<dyn Read> = match p.operands.first() {
        Some(f) if *f != "-" => {
            let mut file = File::open(f).map_err(|e| {
                let mut err = io::stderr().lock();
                let _ = err
                    .write_all(b"xxd: ")
                    .and_then(|()| err.write_all(f.as_encoded_bytes()))
                    .and_then(|()| writeln!(err, ": {}", bu_diag::file_error(&e)));
                io::Error::other(InputError)
            })?;
            let info = file.metadata()?;
            source = Some((info.dev(), info.ino()));
            if cfg.name.is_none() {
                let mut n = identifier(f);
                if n.starts_with(|c: char| c.is_ascii_digit()) {
                    n.insert_str(0, "__")
                }
                cfg.name = Some(n)
            }
            if !cfg.reverse && cfg.seek != 0 {
                let start = file.seek(if cfg.seek < 0 {
                    SeekFrom::End(cfg.seek)
                } else {
                    SeekFrom::Start(cfg.seek as u64)
                })?;
                cfg.offset = cfg.offset.wrapping_add(start as i64)
            }
            Box::new(file)
        }
        _ => {
            let mut stdin = io::stdin().lock();
            if !cfg.reverse {
                let n = u64::try_from(cfg.seek)
                    .map_err(|_| io::Error::other("cannot seek from end of stdin"))?;
                io::copy(&mut stdin.by_ref().take(n), &mut io::sink())?;
                cfg.offset = cfg.offset.wrapping_add(cfg.seek)
            }
            Box::new(stdin)
        }
    };
    if cfg.capitalize {
        if let Some(n) = cfg.name.as_mut() {
            n.make_ascii_uppercase()
        }
    }
    let mut file = match p.operands.get(1) {
        Some(f) if *f != "-" => {
            let dest = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(f)?;
            let info = dest.metadata()?;
            if source == Some((info.dev(), info.ino())) {
                return Err(io::Error::other("input and output refer to the same file"));
            }
            if !cfg.reverse && info.is_file() {
                dest.set_len(0)?
            }
            Some(dest)
        }
        _ => None,
    };
    if cfg.reverse && !cfg.plain {
        return bu_io::stdout(|out| cfg.reverse(input, out, file.as_mut()));
    }
    let sink: Box<dyn Write> = if let Some(f) = file {
        Box::new(f)
    } else {
        Box::new(bu_sys::Stdout)
    };
    bu_io::buffered(sink, |out| {
        if cfg.reverse {
            cfg.reverse(input, out, None)
        } else {
            cfg.dump(input.by_ref().take(limit), out)
        }
    })
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let d = Diagnostics("xxd");
    let mut args = argv.skip(1).collect::<Vec<_>>();
    for a in &mut args {
        if a == "--" {
            break;
        }
        let Some(s) = a.to_str() else { continue };
        if matches!(
            s,
            "-cols"
                | "-len"
                | "-seek"
                | "-revert"
                | "-plain"
                | "-include"
                | "-groupsize"
                | "-offset"
                | "-name"
                | "-help"
                | "-version"
                | "-bits"
                | "-capitalize"
        ) {
            *a = format!("-{s}").into()
        } else if s == "-ps" {
            *a = "-p".into()
        }
    }
    let p = match bu_opt::parse(OPT, &args, true) {
        Ok(p) => p,
        Err(e) => return d.usage(e, 1),
    };
    for o in &p.options {
        match o.name {
            "help" => return d.help(HELP, 0),
            "version" => return d.version(env!("CARGO_PKG_VERSION"), 0),
            _ => (),
        }
    }
    if p.options.iter().any(|o| o.name == "revert")
        && p.options
            .iter()
            .any(|o| matches!(o.name, "bits" | "little" | "include"))
    {
        return d.error("Sorry, cannot revert this type of hexdump", 255);
    }
    match bu_sys::default_sigpipe().and_then(|()| execute(p)) {
        Err(e) if e.get_ref().is_some_and(|cause| cause.is::<InputError>()) => 2.into(),
        Err(e) if e.to_string() == "cannot seek backwards" => d.error(e, 5),
        result => d.finish(result, 0),
    }
}
