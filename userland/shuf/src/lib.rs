#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::{self, Write};
use std::process::ExitCode;

const HELP: &str = r#"Usage: shuf [OPTION]... [FILE]
Choose records without replacement, in random order.
  -e use operands as records   -i LO-HI sample an inclusive integer range
  -n N limit output   -r sample with replacement   -z use NUL records
  -o FILE write to FILE   --random-source=FILE draw bytes from FILE
  --help  Show usage     --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("echo", Some('e'), Arg::Flag),
    Spec::new("input-range", Some('i'), Arg::Required),
    Spec::new("head-count", Some('n'), Arg::Required),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("random-source", None, Arg::Required),
    Spec::new("repeat", Some('r'), Arg::Flag),
    Spec::new("zero-terminated", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("shuf");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();

    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => status.into(),
        Err(e) => diag.error(e, 1),
    }
}

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::ffi::OsStrExt;

struct LazySource(std::ffi::OsString, Option<File>);
impl Read for LazySource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.is_none() {
            self.1 = Some(File::open(&self.0).map_err(|e| {
                io::Error::other(format!(
                    "{}: {}",
                    bu_quote::diagnostic(&self.0),
                    bu_diag::file_error(&e)
                ))
            })?);
        }
        self.1.as_mut().unwrap().read(buf)
    }
}
struct Pool;
impl Read for Pool {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        bu_sys::random_bytes(b).map_err(|_| io::Error::other("cannot obtain random bytes"))
    }
}

struct Draw {
    source: BufReader<Box<dyn Read>>,
    value: u128,
    span: u128,
}
impl Draw {
    // Keep the unused quotient and recycle even the incomplete last interval.
    fn below(&mut self, n: usize) -> io::Result<usize> {
        let n = n as u128;
        loop {
            while self.span < n {
                let mut b = [0];
                self.source.read_exact(&mut b)?;
                // Append the new byte below the retained high digits.
                self.value = self.value * 256 + u128::from(b[0]);
                self.span *= 256;
            }
            let limit = self.span - self.span % n;
            if self.value < limit {
                let pick = self.value % n;
                self.value /= n;
                self.span = limit / n;
                return Ok(pick as usize);
            }
            self.span -= limit;
            self.value -= limit;
        }
    }
}
fn run(p: bu_opt::Parsed) -> io::Result<u8> {
    let mut range = None;
    let mut echo = false;
    let mut repeat = false;
    let mut limit = None;
    let mut output = None;
    let mut random_path = None;
    let mut end = b'\n';
    for o in p.options {
        let arg = || o.value.unwrap().to_str().unwrap_or_default();
        match o.name {
            "echo" => echo = true,
            "repeat" => repeat = true,
            "zero-terminated" => end = 0,
            "output" => output = o.value,
            "head-count" => {
                let n = arg().parse::<usize>().map_err(|_| {
                    io::Error::other(format!(
                        "invalid line count: ‘{}’",
                        bu_diag::option_value(o.value.unwrap())
                    ))
                })?;
                limit = Some(limit.unwrap_or(n).min(n))
            }
            "input-range" => {
                let bad = || {
                    io::Error::other(format!(
                        "invalid input range: ‘{}’",
                        bu_diag::option_value(o.value.unwrap())
                    ))
                };
                let text = arg();
                let (lo, hi) = text.split_once('-').ok_or_else(bad)?;
                let lo = lo.parse::<usize>().map_err(|_| bad())?;
                let hi = hi.parse::<usize>().map_err(|_| bad())?;
                let size =
                    usize::try_from((hi as u128 + 1).checked_sub(lo as u128).ok_or_else(bad)?)
                        .map_err(|_| bad())?;
                range = Some((lo, size))
            }
            "random-source" => random_path = o.value,
            _ => {}
        }
    }
    if echo && range.is_some() {
        return Err(io::Error::other("cannot combine -e and -i options"));
    }
    if !echo && p.operands.len() > usize::from(range.is_none()) {
        return Err(io::Error::other("extra operand"));
    }
    let source: Box<dyn Read> = if let Some(path) = random_path {
        Box::new(LazySource(path.to_os_string(), None))
    } else {
        Box::new(Pool)
    };
    let mut draw = Draw {
        source: BufReader::new(source),
        value: 0,
        span: 1,
    };
    let mut lines = Vec::new();
    let mut population = 0;
    if echo {
        lines.extend(p.operands.iter().map(|s| s.as_bytes().to_vec()))
    } else if range.is_none() && limit != Some(0) {
        let mut capacity = limit.unwrap_or(usize::MAX);
        let input: Box<dyn BufRead> = match p.operands.first() {
            Some(&path) if path != "-" => {
                let file = File::open(path).map_err(|e| {
                    io::Error::other(format!(
                        "{}: {}",
                        bu_quote::diagnostic(path),
                        bu_diag::file_error(&e)
                    ))
                })?;
                // Small files can use the partial shuffle below. A short seed
                // then pays for K draws instead of one per remaining record.
                if file
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() <= 8 * 1024 * 1024)
                {
                    capacity = usize::MAX;
                }
                Box::new(BufReader::new(file))
            }
            _ => Box::new(io::stdin().lock()),
        };
        for record in input.split(end) {
            let record = record?;
            population += 1;
            if lines.len() < capacity {
                lines.push(record);
            } else {
                // Each of the first N records survives with probability K/N.
                let slot = draw.below(population)?;
                if slot < capacity {
                    lines[slot] = record;
                }
            }
        }
        // The reservoir is a uniform subset, but its order is not random.
        if population > lines.len() {
            for i in 0..lines.len() {
                let j = i + draw.below(lines.len() - i)?;
                lines.swap(i, j);
            }
        }
    }
    let size = range.map_or(lines.len(), |r| r.1);
    if repeat && size == 0 && limit != Some(0) {
        return Err(io::Error::other("no lines to repeat"));
    }
    let mut emit = |out: &mut dyn Write| -> io::Result<()> {
        // Sparse partial Fisher-Yates keeps huge ranges cheap for small -n.
        let mut moved = HashMap::<usize, usize>::new();
        let mut i = 0;
        while limit.is_none_or(|n| i < n) && (repeat || i < size) {
            let index = if repeat && population > size {
                // Assign distinct draws to successive shuffled samples. At
                // most K distinct indices occur in K draws with replacement.
                let next = moved.len();
                *moved.entry(draw.below(population)?).or_insert(next)
            } else if repeat {
                draw.below(size)?
            } else if population > size {
                i
            } else {
                let j = i + draw.below(size - i)?;
                let here = moved.remove(&i).unwrap_or(i);
                if j == i {
                    here
                } else {
                    moved.insert(j, here).unwrap_or(j)
                }
            };
            if let Some((lo, _)) = range {
                write!(out, "{}", lo + index)?
            } else {
                out.write_all(&lines[index])?
            }
            out.write_all(&[end])?;
            if !repeat || limit.is_some() {
                i += 1
            }
        }
        Ok(())
    };
    if let Some(path) = output {
        if repeat && limit.is_none() {
            bu_io::buffered(File::create(path)?, |w| emit(w))?
        } else {
            // A failed draw must leave an existing output (possibly the input) intact.
            let mut data = Vec::new();
            emit(&mut data)?;
            std::fs::write(path, data)?
        }
    } else {
        bu_io::stdout(|w| emit(w))?
    }
    Ok(0)
}
