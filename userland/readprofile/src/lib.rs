//! readprofile(8): read the kernel's profiling buffer, /proc/profile, and
//! print how many samples fell in each function of the System.map.
//!
//! The buffer is an array of 32-bit counters in the kernel's byte order. The
//! first word is the sampling step in bytes; counter N (from 1) counts the
//! samples at addresses from `_stext + (N - 1) * step`, and the last counter
//! counts the samples outside the kernel text. A kernel provides the buffer
//! only when it is booted with `profile=`. Breenix provides none, so there
//! the command reports a missing /proc/profile, as on such a kernel.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "readprofile";
const HELP: &str = "Usage: readprofile [options]
Display the kernel's profiling information.

  -m, --mapfile FILE     the symbol map (default /boot/System.map, then
                         /boot/System.map-RELEASE)
  -p, --profile FILE     the profiling buffer (default /proc/profile)
  -M, --multiplier N     set the profiling multiplier to N
  -i, --info             print the sampling step only
  -v, --verbose          print addresses, and totals with no samples
  -a, --all              print functions and counters with no samples
  -b, --histbin          print each counter of each function
  -s, --counters         print each counter after its function
  -r, --reset            reset all the counters
  -n, --no-auto          read the buffer in native byte order
  -h, --help             show this help and exit
  -V, --version          show the version and exit
";

/// The files the command reads and writes.
pub struct Paths {
    /// The buffer that -M and -r write, and the default buffer to read.
    pub profile: PathBuf,
    /// The maps tried in turn when -m is not given; the last one is named
    /// when none opens.
    pub maps: Vec<PathBuf>,
}

impl Paths {
    fn system() -> Self {
        let mut maps = vec![PathBuf::from("/boot/System.map")];
        let release = bu_sys::system_fields().map(|f| f[2].clone()).unwrap_or_default();
        let mut versioned = OsString::from("/boot/System.map-");
        versioned.push(release);
        maps.push(versioned.into());
        Self { profile: "/proc/profile".into(), maps }
    }
}

#[derive(Default)]
struct Options {
    all: bool,
    histbin: bool,
    info: bool,
    native: bool,
    counters: bool,
    verbose: bool,
    reset: bool,
    multiplier: Option<i32>,
    profile: Option<PathBuf>,
    map: Option<PathBuf>,
}

/// Report a problem and give the exit status 1.
macro_rules! fail {
    ($err:expr, $($arg:tt)*) => {{
        let _ = writeln!($err, "{NAME}: {}", format_args!($($arg)*));
        return 1;
    }};
}

pub fn run(args: &[OsString], paths: &Paths, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("mapfile", Some('m'), Required),
        Spec::new("profile", Some('p'), Required),
        Spec::new("multiplier", Some('M'), Required),
        Spec::new("info", Some('i'), Flag),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("all", Some('a'), Flag),
        Spec::new("histbin", Some('b'), Flag),
        Spec::new("counters", Some('s'), Flag),
        Spec::new("reset", Some('r'), Flag),
        Spec::new("no-auto", Some('n'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    let mut o = Options::default();
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "mapfile" => o.map = Some(value.into()),
            "profile" => o.profile = Some(value.into()),
            "multiplier" => match bu_intarg::int32(value) {
                Ok(n) => o.multiplier = Some(n),
                Err(bad) => fail!(err, "{}", bu_intarg::message("failed to parse multiplier", value, bad)),
            },
            "info" => o.info = true,
            "verbose" => o.verbose = true,
            "all" => o.all = true,
            "histbin" => o.histbin = true,
            "counters" => o.counters = true,
            "reset" => o.reset = true,
            _ => o.native = true,
        }
    }
    if let Err(reason) = result {
        let _ = writeln!(err, "{NAME}: {}\nTry '{NAME} --help' for more information.", reason.to_string_lossy());
        return 1;
    }
    // Operands are ignored, as the reference ignores them.
    if o.reset || o.multiplier.is_some() {
        // The kernel reads a written word as the new multiplier, and any
        // other write as a reset. This always goes to the kernel's buffer.
        let word = o.multiplier.map(i32::to_ne_bytes);
        let bytes: &[u8] = word.as_ref().map_or(&[0], |w| w);
        let written = OpenOptions::new().write(true).open(&paths.profile).and_then(|mut f| f.write_all(bytes));
        if let Err(e) = written {
            fail!(err, "{}: {}", paths.profile.display(), bu_diag::file_error(&e));
        }
        return 0;
    }
    let profile = o.profile.clone().unwrap_or_else(|| paths.profile.clone());
    let mut words = match read_profile(&profile) {
        Ok(words) if words.is_empty() => fail!(err, "{}: input file is empty", profile.display()),
        Ok(words) => words,
        Err(e) => fail!(err, "{}: {}", profile.display(), bu_diag::file_error(&e)),
    };
    if !o.native && reversed(&words) {
        for w in &mut words {
            *w = w.swap_bytes();
        }
        let _ = writeln!(err, "{NAME}: Assuming reversed byte order. Use -n to force native byte order.");
    }
    if o.info {
        let _ = writeln!(out, "Sampling_step: {}", words[0]);
        return 0;
    }
    let (map, shown) = match open_map(o.map.as_deref(), &paths.maps) {
        Ok(found) => found,
        Err((path, e)) => fail!(err, "{}: {}", path.display(), bu_diag::file_error(&e)),
    };
    match report(&o, &words, map, &shown, out) {
        Ok(()) => 0,
        Err(Problem::Map(text)) => fail!(err, "{text}"),
        Err(Problem::Write) => 1,
    }
}

/// Read the buffer as native-order words; a trailing partial word is dropped.
fn read_profile(path: &Path) -> io::Result<Vec<u32>> {
    if fs::metadata(path)?.is_dir() {
        // The reference reports EINVAL for a directory.
        return Err(io::Error::from_raw_os_error(22)); // EINVAL on Linux, macOS, FreeBSD, and Breenix
    }
    let bytes = fs::read(path)?;
    Ok(bytes.chunks_exact(4).map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]])).collect())
}

/// Whether the counters read better swapped: more of them shrink than grow
/// when their bytes are reversed. The step in the first word is not counted.
fn reversed(words: &[u32]) -> bool {
    let (mut shrink, mut grow) = (0, 0);
    for &w in &words[1..] {
        let swapped = w.swap_bytes();
        if swapped < w {
            shrink += 1;
        } else if swapped > w {
            grow += 1;
        }
    }
    shrink > grow
}

fn open_map(chosen: Option<&Path>, defaults: &[PathBuf]) -> Result<(BufReader<File>, String), (PathBuf, io::Error)> {
    let candidates: Vec<&Path> = match chosen {
        Some(path) => vec![path],
        None => defaults.iter().map(PathBuf::as_path).collect(),
    };
    let mut last = None;
    for path in candidates {
        match File::open(path) {
            Ok(file) => return Ok((BufReader::new(file), path.display().to_string())),
            Err(e) => last = Some((path.to_path_buf(), e)),
        }
    }
    Err(last.unwrap_or_else(|| (PathBuf::new(), io::ErrorKind::NotFound.into())))
}

enum Problem {
    Map(String),
    Write,
}

impl From<io::Error> for Problem {
    fn from(_: io::Error) -> Self {
        Self::Write
    }
}

/// One map line: the address, the symbol's type letter, and its name, read
/// as `%llx %c %s` reads them.
fn map_line(line: &[u8]) -> Option<(u64, u8, &[u8])> {
    let text = line.trim_ascii_start();
    let text = text.strip_prefix(b"0x").or_else(|| text.strip_prefix(b"0X")).unwrap_or(text);
    let digits = text.iter().take_while(|b| b.is_ascii_hexdigit()).count();
    if digits == 0 {
        return None;
    }
    let address = text[..digits]
        .iter()
        .try_fold(0u64, |a, &b| a.checked_mul(16)?.checked_add((b as char).to_digit(16)? as u64))
        .unwrap_or(u64::MAX);
    let rest = text[digits..].trim_ascii_start();
    let (&kind, rest) = rest.split_first()?;
    let rest = rest.trim_ascii_start();
    let end = rest.iter().position(u8::is_ascii_whitespace).unwrap_or(rest.len());
    (end > 0).then_some((address, kind, &rest[..end]))
}

/// The load column: samples per byte of the function, to four places,
/// with ties to even as printf(3) rounds them.
fn load(samples: u64, bytes: u64) -> String {
    if bytes == 0 {
        return "0.0000".into();
    }
    format!("{:.4}", samples as f64 / bytes as f64)
}

fn summary(out: &mut dyn Write, verbose: bool, address: u64, name: &[u8], samples: u64, bytes: u64) -> io::Result<()> {
    let name = String::from_utf8_lossy(name);
    let load = load(samples, bytes);
    if verbose {
        writeln!(out, "{address:016x} {name:<40} {samples:>6} {load:>8}")
    } else {
        writeln!(out, "{samples:>6} {name:<40} {load:>8}")
    }
}

fn report(o: &Options, words: &[u32], mut map: impl BufRead, shown: &str, out: &mut dyn Write) -> Result<(), Problem> {
    let step = u64::from(words[0]);
    let len = words.len();
    let wrong = |line: usize| Problem::Map(format!("{shown}({line}): wrong map line"));
    let mut line_number = 1;
    let mut buf = Vec::new();
    let mut next = |buf: &mut Vec<u8>| -> bool {
        buf.clear();
        matches!(map.read_until(b'\n', buf), Ok(n) if n > 0)
    };
    // The text starts at _stext; lines before it are skipped.
    let start = loop {
        if !next(&mut buf) {
            return Err(Problem::Map(format!("can't find \"_stext\" in {shown}")));
        }
        let (address, _, name) = map_line(&buf).ok_or_else(|| wrong(line_number))?;
        if name == b"_stext" {
            break address;
        }
        line_number += 1;
    };
    let (mut last_address, mut last_name) = (start, b"_stext".to_vec());
    let mut index = 1usize;
    let mut total: u64 = 0;
    while next(&mut buf) {
        let (address, kind, name) = map_line(&buf).ok_or_else(|| wrong(line_number))?;
        if !matches!(kind, b'T' | b't' | b'W' | b'w') {
            break;
        }
        let out_of_range = || Problem::Map("profile address out of range. Wrong map file?".into());
        if index >= len {
            return Err(out_of_range());
        }
        let target = if step == 0 { 0 } else { address.wrapping_sub(start) / step };
        let first = index;
        let mut this: u64 = 0;
        let mut header = false;
        while (index as u64) < target {
            if index >= len {
                return Err(out_of_range());
            }
            let bin = start.wrapping_add((index as u64 - 1).wrapping_mul(step));
            if o.histbin && (words[index] != 0 || o.all) {
                if !header {
                    out.write_all(&last_name)?;
                    out.write_all(b":\n")?;
                    header = true;
                }
                writeln!(out, "\t{bin:x}\t{}", words[index])?;
            }
            this += u64::from(words[index]);
            index += 1;
        }
        total += this;
        let length = address.wrapping_sub(last_address);
        if o.histbin {
            if this > 0 || o.verbose {
                writeln!(out, "  total\t\t\t\t{this}")?;
            }
        } else if (this > 0 || o.all) && length > 0 {
            summary(out, o.verbose, last_address, &last_name, this, length)?;
            if o.counters {
                for (i, &count) in words.iter().enumerate().take(index).skip(first) {
                    let bin = start.wrapping_add((i as u64 - 1).wrapping_mul(step));
                    if bin.wrapping_add(step) <= last_address || (count == 0 && !o.all) {
                        continue;
                    }
                    let offset = bin.wrapping_sub(last_address);
                    let offset = if offset == 0 { "0".to_owned() } else { format!("{offset:#x}") };
                    writeln!(
                        out,
                        "\t{bin:#x}\t{}+{offset}\t{}",
                        String::from_utf8_lossy(&last_name),
                        count
                    )?;
                }
            }
        }
        last_address = address;
        last_name = name.to_vec();
        line_number += 1;
        if name == b"_etext" {
            break;
        }
    }
    writeln!(out, "{:>6} *unknown*", words[len - 1])?;
    summary(out, o.verbose, 0, b"total", total, last_address.wrapping_sub(start))?;
    Ok(())
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, &Paths::system(), &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
