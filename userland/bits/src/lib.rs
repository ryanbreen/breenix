//! bits(1).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    collections::BTreeSet,
    io::{self, BufRead, Write},
};
use std::{ffi::OsString, process::ExitCode};
const NAME: &str = "bits";
fn fail(msg: impl AsRef<std::ffi::OsStr>) -> ! {
    bu_run::fail(NAME, msg, 1)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = bu_opt::parse_native(
        &[
            Spec::new("binary", Some('b'), Flag),
            Spec::new("grouped-mask", Some('g'), Flag),
            Spec::new("list", Some('l'), Flag),
            Spec::new("mask", Some('m'), Flag),
            Spec::new("width", Some('w'), Required),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    )
    .unwrap_or_else(|mut e| {
        e.push(format!("\nTry '{NAME} --help' for more information."));
        fail(e)
    });
    for o in &p.options {
        match o.name {
            "help" => {
                println!("Usage: bits [-blgm] [-w WIDTH] [SET]...\nWrite the union of decimal ranges and hexadecimal masks.\nPrefix a set with &, ^, or ~ to intersect, toggle, or clear its bits.\nWith no sets, read one per input line.\nSelect binary (-b), grouped hex (-g), ranges (-l), or hex (-m).\nThe width defaults to 8192 and cannot exceed 131072.\nThe reference release rejects -e and -f.\n-b,--binary\n-g,--grouped-mask\n-l,--list\n-m,--mask\n-w ARG,--width ARG\n-h,--help\n-V,--version");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
    }

    let mut mode = None;
    let mut width = 8192;
    for o in p.options {
        match o.name {
            "width" => {
                width = o
                    .value
                    .and_then(|v| v.to_str()?.parse::<usize>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or_else(|| fail("invalid width"));
                if width > 131072 {
                    fail(format!(
                        "invalid --width: '{width}': Numerical result out of range"
                    ))
                }
            }
            _ => {
                if mode.replace(o.name).is_some() {
                    fail("mutually exclusive conversion modes")
                }
            }
        }
    }
    let mut result = BTreeSet::new();
    let mut apply = |word: &[u8]| {
        let s = std::str::from_utf8(word).unwrap_or_else(|_| fail("invalid mask"));
        let op = word.first().copied();
        let input = if matches!(op, Some(b'&' | b'^' | b'~')) {
            &s[1..]
        } else {
            s
        };
        let group = parse(input, width).unwrap_or_else(|| fail("invalid mask or list"));
        match op {
            Some(b'&') => result.retain(|n| group.contains(n)),
            Some(b'~') => result.retain(|n| !group.contains(n)),
            Some(b'^') => result = &result ^ &group,
            _ => result.extend(group),
        }
    };
    if p.operands.is_empty() {
        for line in io::stdin().lock().split(b'\n') {
            let line = line.unwrap_or_else(|e| fail(e.to_string()));
            if !line.is_empty() {
                apply(&line)
            }
        }
    } else {
        for word in p.operands {
            apply(word.as_encoded_bytes())
        }
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    if render(&mut out, &result, mode.unwrap_or("mask"))
        .and_then(|_| out.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
fn parse(input: &str, width: usize) -> Option<BTreeSet<usize>> {
    let mut bits = BTreeSet::new();
    if let Some(hex) = input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
        .or_else(|| input.strip_prefix(','))
    {
        let groups = input.starts_with(',');
        for (i, chunk) in hex.rsplit(',').enumerate() {
            if chunk.is_empty() || (groups && chunk.len() > 8) || (!groups && i > 0) {
                return None;
            }
            for (j, digit) in chunk.chars().rev().enumerate() {
                let value = digit.to_digit(16)?;
                for b in 0..4 {
                    let pos = i * 32 + j * 4 + b;
                    if pos < width && value & (1 << b) != 0 {
                        bits.insert(pos);
                    }
                }
            }
        }
    } else {
        for range in input.split(',') {
            let (a, b) = range.split_once('-').unwrap_or((range, range));
            let (a, b) = (a.parse::<usize>().ok()?, b.parse::<usize>().ok()?);
            if b < a {
                return None;
            }
            bits.extend(a..=b.min(width - 1))
        }
    }
    Some(bits)
}
fn render(out: &mut impl Write, set: &BTreeSet<usize>, mode: &str) -> io::Result<()> {
    if mode == "list" {
        let mut it = set.iter().copied().peekable();
        let mut sep = "";
        while let Some(a) = it.next() {
            let mut b = a;
            while it.peek() == Some(&(b + 1)) {
                b = it.next().unwrap()
            }
            write!(out, "{sep}{a}")?;
            if b == a + 1 {
                write!(out, ",{b}")?
            } else if b > a {
                write!(out, "-{b}")?
            }
            sep = ",";
        }
    } else {
        let (prefix, step, group, sep) = match mode {
            "binary" => ("0b", 1, 4, "_"),
            "grouped-mask" => ("", 4, 8, ","),
            _ => ("0x", 4, 0, ""),
        };
        write!(out, "{prefix}")?;
        let high = set.last().copied().unwrap_or(0) / step;
        for i in (0..=high).rev() {
            let mut d = 0;
            for b in 0..step {
                if set.contains(&(i * step + b)) {
                    d |= 1 << b
                }
            }
            write!(out, "{d:x}")?;
            if group != 0 && i > 0 && i % group == 0 {
                write!(out, "{sep}")?
            }
        }
    }
    writeln!(out)
}
