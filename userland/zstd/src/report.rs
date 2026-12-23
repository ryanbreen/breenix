//! Summaries, progress, and --list, in the layouts captured from zstd 1.5.7.
use bu_zstd::{Fault, Listing};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufReader, Write},
    os::unix::ffi::OsStrExt,
    time::{Duration, Instant},
};

/// A size with three significant digits, and its unit.
struct Size(f64, usize, &'static str);
fn size(n: u64) -> Size {
    let mut value = n as f64;
    let mut unit = " B";
    for next in [" KiB", " MiB", " GiB", " TiB", " PiB", " EiB"] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    let digits = match value {
        _ if unit == " B" => 0,
        100.0.. => 0,
        10.0.. => 1,
        _ => 2,
    };
    Size(value, digits, unit)
}
/// In a column of `width`, with the unit beside it.
fn close(n: u64, width: usize) -> String {
    let Size(value, digits, unit) = size(n);
    format!("{value:width$.digits$}{unit}")
}
/// In a column of `width`, with a column for the unit.
fn wide(n: u64, width: usize) -> String {
    let Size(value, digits, unit) = size(n);
    format!("{value:width$.digits$}{unit:>4}")
}

/// Pad a name on the right. Names stay raw bytes.
fn padded(name: &[u8], width: usize) -> Vec<u8> {
    let mut name = name.to_vec();
    name.resize(name.len().max(width), b' ');
    name
}

pub fn compressed(name: &[u8], sizes: (u64, u64), dest: &[u8]) -> Vec<u8> {
    let (from, to) = sizes;
    let ratio = match from {
        0 => " ".to_owned(),
        _ => format!("{:6.2}%  ", to as f64 / from as f64 * 100.0),
    };
    let sizes = format!(" :{ratio} ({} => {}, ", close(from, 6), close(to, 6));
    [&padded(name, 20), sizes.as_bytes(), dest, b") \n"].concat()
}
pub fn restored(name: &[u8], to: u64) -> Vec<u8> {
    [&padded(name, 20), format!(": {to} bytes \n").as_bytes()].concat()
}
pub fn total(decode: bool, files: u64, (from, to): (u64, u64)) -> String {
    if decode {
        return format!("{files} files decompressed : {to:6} bytes total \n");
    }
    let ratio = match from {
        0 => String::new(),
        _ => format!("{:.2}% ", to as f64 / from as f64 * 100.0),
    };
    format!(
        "{files:3} files compressed : {ratio}({} => {})\n",
        wide(from, 6),
        wide(to, 6)
    )
}

/// The line that shows how far the current file is.
pub struct Progress {
    on: bool,
    /// Which file, of how many.
    place: (usize, usize),
    name: Vec<u8>,
    last: Instant,
}
const EVERY: Duration = Duration::from_millis(166);
impl Progress {
    pub fn new(on: bool, place: (usize, usize), name: &[u8]) -> Self {
        Self {
            on,
            place,
            name: name.to_vec(),
            last: Instant::now(),
        }
    }
    fn name(&self) -> Vec<u8> {
        padded(&self.name[self.name.len().saturating_sub(20)..], 20)
    }
    /// The start of a restored file, which shows at once.
    pub fn start(&mut self) {
        if self.on {
            self.restore(0);
        }
    }
    fn restore(&mut self, written: u64) {
        let head = match self.place {
            (_, 1) => Vec::new(),
            (at, of) => format!("Decompress: {at:2}/{of:2} files. Current: ").into_bytes(),
        };
        let done = format!(" : {}...     ", close(written, 0));
        let _ = io::stderr().write_all(&[b"\r", &head[..], &self.name(), done.as_bytes()].concat());
    }
    pub fn update(&mut self, decode: bool, read: u64, written: u64, size: Option<u64>) {
        if !self.on || self.last.elapsed() < EVERY {
            return;
        }
        self.last = Instant::now();
        if decode {
            return self.restore(written);
        }
        self.clear();
        let head = match self.place {
            (_, 1) => Vec::new(),
            (at, of) => {
                let count = format!("Compress: {at}/{of} files. Current: ");
                [count.as_bytes(), &self.name(), b" "].concat()
            }
        };
        let of = size.map_or(String::new(), |n| format!(" / {}", wide(n, 6)));
        let ratio = written as f64 / read.max(1) as f64 * 100.0;
        let text = format!("Read:{}{of} ==> {ratio:2.0}%", wide(read, 6));
        let _ = io::stderr().write_all(&[&head, text.as_bytes()].concat());
    }
    pub fn clear(&self) {
        if self.on {
            let _ = io::stderr().write_all(format!("\r{:79}\r", "").as_bytes());
        }
    }
}

/// --list, and with `details` -lv. The status is 1 if a file was refused.
pub fn list(files: &[&OsStr], details: bool) -> io::Result<u8> {
    let mut out = io::stdout().lock();
    let mut status = 0;
    if !details {
        writeln!(
            out,
            "Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename"
        )?;
    }
    let mut sum = Listing {
        size: Some(0),
        checked: true,
        ..Listing::default()
    };
    let mut good = 0;
    for file in files {
        let name = file.as_bytes();
        if !std::fs::metadata(file).is_ok_and(|m| m.is_file()) {
            out.flush()?;
            io::stderr().write_all(&[b"Error : ", name, b" is not a file \n"].concat())?;
            status = 1;
            continue;
        }
        let l = File::open(file).and_then(|f| bu_zstd::list(&mut BufReader::new(f)))?;
        if let Some(fault) = l.fault {
            status = 1;
            if fault != Fault::Unsupported {
                let line = [b"zstd: ", name, format!(": {fault}\n").as_bytes()].concat();
                io::stderr().write_all(&line)?;
            } else {
                out.write_all(&[b"File \"", name, b"\" not compressed by zstd \n"].concat())?;
                if details {
                    writeln!(out)?;
                }
            }
            continue;
        }
        good += 1;
        if details {
            describe(&mut out, name, &l)?;
        } else {
            row(&mut out, &l, if l.checked { "XXH64" } else { "None" })?;
            out.write_all(&[name, b"\n"].concat())?;
        }
        sum.frames += l.frames;
        sum.skipped += l.skipped;
        sum.compressed += l.compressed;
        sum.size = sum.size.zip(l.size).map(|(a, b)| a + b);
        sum.checked &= l.checked;
    }
    if files.len() > 1 && !details {
        writeln!(out, "{:-<65} ", "").and_then(|()| {
            row(&mut out, &sum, if sum.checked { "XXH64" } else { "" })?;
            writeln!(out, "{good} files")
        })?;
    }
    Ok(status)
}
fn row(out: &mut impl Write, l: &Listing, check: &str) -> io::Result<()> {
    let plain = match l.size {
        Some(n) => {
            let ratio = n as f64 / l.compressed.max(1) as f64;
            format!("{}  {ratio:5.3}", wide(n, 8))
        }
        None => " ".repeat(19),
    };
    let frames = l.frames + l.skipped;
    let compressed = wide(l.compressed, 6);
    write!(
        out,
        "{frames:6}  {:5}  {compressed}  {plain}  {check:>5}  ",
        l.skipped
    )
}
fn describe(out: &mut impl Write, name: &[u8], l: &Listing) -> io::Result<()> {
    let both = |n| format!("{} ({n} B)", close(n, 0));
    out.write_all(&[name, b" \n"].concat())?;
    writeln!(out, "# Zstandard Frames: {}", l.frames)?;
    if l.skipped != 0 {
        writeln!(out, "# Skippable Frames: {}", l.skipped)?;
    }
    writeln!(out, "DictID: {}", l.dictionary)?;
    writeln!(out, "Window Size: {}", both(l.window))?;
    writeln!(out, "Compressed Size: {}", both(l.compressed))?;
    if let Some(n) = l.size {
        writeln!(out, "Decompressed Size: {}", both(n))?;
        writeln!(out, "Ratio: {:.4}", n as f64 / l.compressed as f64)?;
    }
    if l.checked {
        writeln!(out, "Check: XXH64 {:08x}", l.checksum)?;
    } else {
        writeln!(out, "Check: None")?;
    }
    writeln!(out)
}
