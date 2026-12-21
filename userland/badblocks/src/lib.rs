//! Scan in runs of adjacent unknown blocks. Only regular images may be modified.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use bu_sys::{Signal, SignalSet};
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Error, Read, Result, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt},
    },
    path::Path,
    process::ExitCode,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const HELP: &str = "Usage: badblocks [OPTIONS] FILE [LAST [FIRST]]
Read blocks numbered from zero. The two endpoints are included.
  -b BYTES  block size (1024)       -c COUNT   batch size (64)
  -s        progress                 -v         error totals
  -i LIST   skip listed blocks       -o LIST    save new bad block numbers
  -e LIMIT  stop after LIMIT errors  -p PASSES  consecutive clean scans
  -t VALUE  verify a pattern         -S SEED    seed random patterns
  -n        write, verify, and restore regular image blocks
  -w        DESTROY selected image data with test patterns
Use -t random only with -n or -w. Back up images before write tests.";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(&argv.skip(1).collect::<Vec<_>>(), &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "badblocks: {e}");
            ExitCode::FAILURE
        }
    }
}

fn number(b: &[u8]) -> Result<u64> {
    let s = std::str::from_utf8(b).map_err(|_| Error::other("invalid number"))?;
    let parsed = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => s.parse(),
    };
    parsed.map_err(|_| Error::other("invalid number"))
}

#[derive(Clone, Copy)]
enum Pattern {
    Read,
    Number(u64),
    Random,
}

impl Pattern {
    fn fill(self, buf: &mut [u8], seed: &mut u64) {
        match self {
            Self::Read => (),
            Self::Number(n) => {
                let bytes = n.to_be_bytes();
                let value = &bytes[(n.leading_zeros() as usize / 8).min(7)..];
                for chunk in buf.chunks_mut(value.len()) {
                    chunk.copy_from_slice(&value[..chunk.len()]);
                }
            }
            Self::Random => {
                // Reproducible test data. Each step yields eight more bytes.
                for chunk in buf.chunks_mut(8) {
                    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    chunk.copy_from_slice(&seed.to_le_bytes()[..chunk.len()]);
                }
            }
        }
    }
}

#[derive(PartialEq)]
enum Mode {
    Read,
    Restore,
    Erase,
}

struct Scan {
    disk: File,
    mode: Mode,
    size: usize,
    first: u64,
    last: u64,
    seed: u64,
    known: BTreeSet<u64>,
    limit: usize,
    counts: [usize; 3],
}

impl Scan {
    fn pass(
        &mut self,
        pattern: Pattern,
        batch: usize,
        out: &mut dyn Write,
        progress: bool,
    ) -> Result<bool> {
        let started = Instant::now();
        let mut update = 0;
        let mut data = vec![0; batch * self.size];
        let mut expected = vec![0; data.len()];
        let mut original = vec![
            0;
            if self.mode == Mode::Restore {
                data.len()
            } else {
                0
            }
        ];
        let mut start = self.first;
        while start <= self.last {
            let elapsed = started.elapsed().as_secs();
            if progress && elapsed >= update {
                let pct = (start - self.first) as f64 * 100.0 / (self.last - self.first + 1) as f64;
                let [r, w, c] = self.counts;
                let line = format!(
                    "{pct:6.2}% done, {}:{:02} elapsed. ({r}/{w}/{c} errors)",
                    elapsed / 60,
                    elapsed % 60
                );
                write!(io::stderr(), "{line}{}", "\x08".repeat(line.len()))?;
                update = elapsed + 1;
            }
            if self.known.contains(&start) {
                start += 1;
                continue;
            }
            let end = (start + batch as u64).min(self.last + 1);
            let end = self.known.range(start..end).next().copied().unwrap_or(end);
            let offset = start * self.size as u64;
            let len = (end - start) as usize * self.size;
            let buf = &mut data[..len];
            let want = &mut expected[..len];
            for block in want.chunks_exact_mut(self.size) {
                pattern.fill(block, &mut self.seed);
            }
            let mut errors = vec![None; (end - start) as usize];
            if self.mode == Mode::Read {
                self.verify(offset, buf, want, pattern, &mut errors);
            } else {
                let mut signals = SignalSet::default();
                for sig in [Signal::HUP, Signal::INT, Signal::TERM, Signal::QUIT] {
                    signals.insert(sig);
                }
                let mut restore = None;
                if self.mode == Mode::Restore {
                    // Save every byte before the first write. A failed original
                    // read is never followed by a write to the affected block.
                    for (i, saved) in original[..len].chunks_exact_mut(self.size).enumerate() {
                        if self
                            .disk
                            .read_exact_at(saved, offset + (i * self.size) as u64)
                            .is_err()
                        {
                            errors[i] = Some(0);
                        }
                    }
                    let saved_blocks = errors.iter().map(Option::is_none).collect::<Vec<_>>();
                    restore = Some((signals.block()?, saved_blocks));
                }
                for (i, block) in want.chunks_exact(self.size).enumerate() {
                    if errors[i].is_none()
                        && self
                            .disk
                            .write_all_at(block, offset + (i * self.size) as u64)
                            .is_err()
                    {
                        errors[i] = Some(1);
                    }
                }
                // No early returns until restoration, even if a test write
                // completed only partially, or flushing the test pattern failed.
                let flushed = self.disk.sync_data();
                self.verify(offset, buf, want, pattern, &mut errors);
                if let Some((previous, saved_blocks)) = restore {
                    let mut restored = Ok(());
                    for (i, saved) in original[..len].chunks_exact(self.size).enumerate() {
                        if saved_blocks[i] {
                            restored = restored.and(
                                self.disk
                                    .write_all_at(saved, offset + (i * self.size) as u64),
                            );
                        }
                    }
                    let restored = restored.and(self.disk.sync_data());
                    previous.restore()?;
                    restored.map_err(|e| Error::other(format!("image restoration failed: {e}")))?;
                }
                flushed?;
            }
            for (i, error) in errors.into_iter().enumerate() {
                if let Some(kind) = error {
                    self.counts[kind] += 1;
                    let bad = start + i as u64;
                    self.known.insert(bad);
                    writeln!(out, "{bad}")?;
                    if self.limit != 0 && self.counts.iter().sum::<usize>() >= self.limit {
                        return Ok(false);
                    }
                }
            }
            start = end;
        }
        Ok(true)
    }

    fn verify(
        &self,
        offset: u64,
        data: &mut [u8],
        want: &[u8],
        pattern: Pattern,
        errors: &mut [Option<usize>],
    ) {
        for (i, chunk) in data.chunks_exact_mut(self.size).enumerate() {
            if errors[i].is_some() {
                continue;
            }
            let pos = i * self.size;
            if self.disk.read_exact_at(chunk, offset + pos as u64).is_err() {
                errors[i] = Some(0);
            } else if !matches!(pattern, Pattern::Read) && chunk != &want[pos..pos + self.size] {
                errors[i] = Some(2);
            }
        }
    }
}

fn output(path: &OsStr, disk: &File) -> Result<File> {
    let f = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => File::create_new(path)?,
        Err(e) => return Err(e),
        Ok(_) => bu_probe::image(Path::new(path), true)?,
    };
    let a = f.metadata()?;
    let b = disk.metadata()?;
    if a.dev() == b.dev() && a.ino() == b.ino() {
        return Err(Error::other("output aliases the image"));
    }
    f.set_len(0)?;
    Ok(f)
}

fn run(args: &[OsString], stdout: &mut impl Write) -> Result<()> {
    if args.first().is_some_and(|arg| arg == "--help") {
        return writeln!(stdout, "{HELP}");
    }
    if args.first().is_some_and(|arg| arg == "--version") {
        return writeln!(
            stdout,
            "{}",
            bu_diag::version_line("badblocks", env!("CARGO_PKG_VERSION"))
        );
    }
    // Do not let long-option abbreviation turn a typo into a write test.
    let flags = "svnwfBX";
    let values = "bcdeiopSt";
    let table: Vec<_> = flags
        .char_indices()
        .map(|(i, ch)| Spec::short_only(&flags[i..i + 1], ch))
        .chain(
            values
                .char_indices()
                .map(|(i, ch)| Spec::new(&values[i..i + 1], Some(ch), Arg::Required)),
        )
        .collect();
    let p = bu_opt::getopt_native(&table, args).map_err(|_| Error::other("invalid option"))?;
    let has = |key| p.options.iter().any(|o| o.name == key);
    let value = |key| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };
    let num = |key, default| {
        value(key)
            .map(|s| number(s.as_bytes()))
            .unwrap_or(Ok(default))
    };
    let mode = match (has("n"), has("w")) {
        (true, true) => return Err(Error::other("-n and -w are mutually exclusive")),
        (true, false) => Mode::Restore,
        (false, true) => Mode::Erase,
        _ => Mode::Read,
    };
    if num("d", 0)? != 0 {
        return Err(Error::other("read delay is unavailable"));
    }
    let size = num("b", 1024)? as usize;
    let batch = num("c", 64)? as usize;
    if !matches!(size.checked_mul(batch), Some(1..=16_777_216)) || !size.is_multiple_of(512) {
        return Err(Error::other("invalid block size or block count"));
    }
    let mut patterns = Vec::new();
    for o in p.options.iter().filter(|o| o.name == "t") {
        let arg = o.value.ok_or_else(|| Error::other("missing pattern"))?;
        patterns.push(if arg == "random" {
            Pattern::Random
        } else {
            Pattern::Number(number(arg.as_bytes())?)
        });
    }
    if mode == Mode::Read
        && (patterns.len() > 1 || matches!(patterns.first(), Some(Pattern::Random)))
    {
        return Err(Error::other("read mode accepts one numeric pattern"));
    }
    if patterns.is_empty() {
        match mode {
            Mode::Read => patterns.push(Pattern::Read),
            Mode::Restore => patterns.push(Pattern::Random),
            Mode::Erase => patterns.extend([0xaa, 0x55, 0xff, 0].map(Pattern::Number)),
        }
    }
    if !(1..=3).contains(&p.operands.len()) {
        return Err(Error::other(
            "expected a file and optional last and first blocks",
        ));
    }
    let path = p.operands[0];
    let mut disk = if mode == Mode::Read {
        File::open(path)?
    } else {
        bu_probe::image(Path::new(path), true)?
    };
    let available = disk.seek(SeekFrom::End(0))? / size as u64;
    let first = p
        .operands
        .get(2)
        .map(|s| number(s.as_bytes()))
        .transpose()?
        .unwrap_or(0);
    let last = p
        .operands
        .get(1)
        .map(|s| number(s.as_bytes()))
        .transpose()?
        .unwrap_or(available.saturating_sub(1));
    if first > last || last >= available {
        return Err(Error::other("invalid block range"));
    }
    let mut known = BTreeSet::new();
    if let Some(path) = value("i") {
        let input: Box<dyn Read> = if path == "-" {
            Box::new(io::stdin().lock())
        } else {
            Box::new(File::open(path)?)
        };
        let mut word = Vec::new();
        // Treat EOF as a delimiter even if the last number has no newline.
        for byte in io::BufReader::new(input).bytes().chain([Ok(b' ')]) {
            let byte = byte?;
            if !byte.is_ascii_whitespace() {
                word.push(byte);
            } else if !word.is_empty() {
                known.insert(number(&word)?);
                word.clear();
            }
        }
    }
    let passes = num("p", 0)?;
    let seed = num(
        "S",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )?;
    let mut scan = Scan {
        disk,
        mode,
        size,
        first,
        last,
        seed,
        known,
        limit: num("e", 0)? as usize,
        counts: [0; 3],
    };
    let mut list = value("o")
        .map(|name| output(name, &scan.disk))
        .transpose()?;
    let out: &mut dyn Write = match &mut list {
        Some(f) => f,
        None => stdout,
    };
    let mut clean = 0;
    let mut err = io::stderr();
    if has("v") || has("s") {
        writeln!(err, "Checking blocks {first} to {last}")?;
    } else if scan.mode == Mode::Read && has("t") {
        writeln!(err, "Checking for bad blocks in read-only mode")?;
    }
    'scans: loop {
        let before = scan.known.len();
        for &pattern in &patterns {
            if has("v") || has("s") {
                let kind = match scan.mode {
                    Mode::Read => "read-only",
                    Mode::Restore => "non-destructive read-write",
                    Mode::Erase => "read-write",
                };
                write!(err, "Checking for bad blocks ({kind} test): ")?;
            }
            if !scan.pass(pattern, batch, out, has("s"))? {
                break 'scans;
            }
            if has("s") {
                writeln!(err, "{:<53}", "done")?;
            } else if has("v") {
                writeln!(err, "done")?;
            }
        }
        clean = if scan.known.len() == before {
            clean + 1
        } else {
            0
        };
        if clean >= passes {
            break;
        }
    }
    if has("v") {
        let [r, w, c] = scan.counts;
        writeln!(
            err,
            "Pass completed, {} bad blocks found. ({r}/{w}/{c} errors)",
            r + w + c
        )?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn image_restoration_and_inclusive_range() -> io::Result<()> {
        let name = format!("scan-{}.img", std::process::id());
        let mut file = fs::File::create_new(&name)?;
        let bytes = (0..4096).map(|n| (n % 251) as u8).collect::<Vec<_>>();
        file.write_all(&bytes)?;
        let scan = |args: &[&str]| {
            let mut out = Vec::new();
            run(
                &args.iter().map(OsString::from).collect::<Vec<_>>(),
                &mut out,
            )?;
            Ok::<_, io::Error>(out)
        };
        let result = (|| {
            scan(&["-n", "-t", "0xff", "-t", "0x33", &name])?;
            assert!(scan(&["--w", &name]).is_err());
            assert_eq!(fs::read(&name)?, bytes);
            scan(&["-w", "-t", "0xaa", &name, "2", "1"])?;
            let mut expected = bytes;
            expected[1024..3072].fill(0xaa);
            assert_eq!(fs::read(&name)?, expected);
            assert_eq!(scan(&["-t", "0xaa", &name])?, b"0\n3\n");
            assert!(scan(&["-o", &name, &name]).is_err());
            assert_eq!(fs::read(&name)?, expected);
            Ok(())
        })();
        fs::remove_file(name)?;
        result
    }
}
