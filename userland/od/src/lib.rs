#![forbid(unsafe_code)]
const HELP: &str = "Usage: od [OPTION]... [FILE]...
A final +OFFSET skips octal bytes. Append . for decimal or b for blocks.
Show input in blocks. -A d|o|x|n selects offsets. -t acdfoux accepts numeric sizes and z adds text.
-j N skips bytes, -N N limits bytes, -w[N] sets row size, -v keeps duplicates.
-c shows escapes, -x hex words, -S N or --strings[=N] terminated strings. --endian=big|little sets byte order.
";

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    io::{self, Read, Write},
    process::ExitCode,
};

const OPT: &[Spec] = &[
    Spec::new("traditional", None, Arg::Flag),
    Spec::new("address-radix", Some('A'), Arg::Required),
    Spec::new("format", Some('t'), Arg::Required),
    Spec::new("skip-bytes", Some('j'), Arg::Required),
    Spec::new("read-bytes", Some('N'), Arg::Required),
    Spec::new("width", Some('w'), Arg::Optional),
    Spec::new("output-duplicates", Some('v'), Arg::Flag),
    Spec::new("endian", None, Arg::Required),
    Spec::new("strings", None, Arg::Optional),
    Spec::new("S", Some('S'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
    Spec::new("a", Some('a'), Arg::Flag),
    Spec::new("o1", Some('b'), Arg::Flag),
    Spec::new("c", Some('c'), Arg::Flag),
    Spec::new("u2", Some('d'), Arg::Flag),
    Spec::new("u4", Some('D'), Arg::Flag),
    Spec::new("f4", Some('f'), Arg::Flag),
    Spec::new("f8", Some('F'), Arg::Flag),
    Spec::new("f8", Some('e'), Arg::Flag),
    Spec::new("x2", Some('h'), Arg::Flag),
    Spec::new("x2", Some('x'), Arg::Flag),
    Spec::new("x4", Some('H'), Arg::Flag),
    Spec::new("x4", Some('X'), Arg::Flag),
    Spec::new("d2", Some('s'), Arg::Flag),
    Spec::new("d4", Some('i'), Arg::Flag),
    Spec::new("d8", Some('l'), Arg::Flag),
    Spec::new("d8", Some('I'), Arg::Flag),
    Spec::new("d8", Some('L'), Arg::Flag),
    Spec::new("o2", Some('B'), Arg::Flag),
    Spec::new("o2", Some('o'), Arg::Flag),
    Spec::new("o4", Some('O'), Arg::Flag),
];

fn number(s: &str) -> io::Result<u64> {
    let (s, scale) = if let Some(n) = s.strip_suffix("KiB") {
        (n, 1024)
    } else if let Some(n) = s.strip_suffix("kB") {
        (n, 1000)
    } else {
        match s.as_bytes().last() {
            Some(b'b') if !s.starts_with("0x") => (&s[..s.len() - 1], 512),
            Some(b'k' | b'K') => (&s[..s.len() - 1], 1024),
            Some(b'm' | b'M') => (&s[..s.len() - 1], 1048576),
            Some(b'G') => (&s[..s.len() - 1], 1073741824),
            _ => (s, 1),
        }
    };
    let n = if let Some(hex) = s.strip_prefix("0x") {
        u64::from_str_radix(hex, 16)
    } else if s.starts_with('0') {
        u64::from_str_radix(s, 8)
    } else {
        s.parse()
    };
    n.ok()
        .and_then(|v| v.checked_mul(scale))
        .ok_or_else(|| io::Error::other(format!("invalid number: '{s}'")))
}

const NAMES: &str = "nul soh stx etx eot enq ack bel bs ht nl vt ff cr so si \
    dle dc1 dc2 dc3 dc4 nak syn etb can em sub esc fs gs rs us sp";

struct Field {
    kind: char,
    size: usize,
    z: bool,
}

fn fields(mut s: &str, formats: &mut Vec<Field>) -> io::Result<()> {
    if s.is_empty() {
        return Err(io::Error::other("empty type string"));
    }
    while let Some(kind) = s.chars().next() {
        if !"acdfoux".contains(kind) {
            return Err(io::Error::other(format!("invalid type string '{s}'")));
        }
        s = &s[1..];
        let mut size = 1;
        if !matches!(kind, 'a' | 'c') {
            let suffix = s.trim_start_matches(|c: char| c.is_ascii_digit());
            size = if suffix.len() != s.len() {
                let n = s[..s.len() - suffix.len()].parse().unwrap_or(0);
                s = suffix;
                n
            } else {
                match (kind, s.as_bytes().first()) {
                    ('f', Some(b'F')) => {
                        s = &s[1..];
                        4
                    }
                    ('f', Some(b'D')) => {
                        s = &s[1..];
                        8
                    }
                    ('f', _) => 8,
                    (_, Some(b'C')) => {
                        s = &s[1..];
                        1
                    }
                    (_, Some(b'S')) => {
                        s = &s[1..];
                        2
                    }
                    (_, Some(b'I')) => {
                        s = &s[1..];
                        4
                    }
                    (_, Some(b'L')) => {
                        s = &s[1..];
                        8
                    }
                    _ => 4,
                }
            };
            if !matches!(size, 1 | 2 | 4 | 8) || (kind == 'f' && size < 4) {
                return Err(io::Error::other(format!("invalid type size {size}")));
            }
        }
        let z = s.starts_with('z');
        if z {
            s = &s[1..]
        }
        formats.push(Field { kind, size, z });
    }
    Ok(())
}

fn printable(b: u8) -> bool {
    (b' '..=b'~').contains(&b)
}

// Use the shortest round-trippable digits with %g's fixed-point range.
// Start at FLT_DIG or DBL_DIG and widen for values needing more digits.
fn float(
    value: impl std::fmt::Display + std::fmt::LowerExp + Copy + Into<f64>,
    precision: i32,
) -> Vec<u8> {
    let exact: f64 = value.into();
    if exact.is_nan() && exact.is_sign_negative() {
        return b"-nan".to_vec();
    }
    let scientific = format!("{value:e}");
    let Some((digits, exponent)) = scientific.split_once('e') else {
        return scientific.to_ascii_lowercase().into_bytes();
    };
    let exponent: i32 = exponent.parse().unwrap();
    let significant = digits.bytes().filter(u8::is_ascii_digit).count() as i32;
    if (-4..precision.max(significant)).contains(&exponent) {
        let places = (significant - 1 - exponent).max(0) as usize;
        format!("{value:.places$}").into_bytes()
    } else {
        let places = (significant - 1) as usize;
        let rounded = format!("{value:.places$e}");
        let mantissa = rounded.split_once('e').unwrap().0;
        format!("{mantissa}e{exponent:+03}").into_bytes()
    }
}

impl Field {
    fn width(&self) -> usize {
        let bits = self.size * 8;
        match self.kind {
            'a' | 'c' => 3,
            'x' => bits / 4,
            'o' => bits.div_ceil(3),
            'u' => [3, 5, 10, 20][self.size.ilog2() as usize],
            'd' => [4, 6, 11, 20][self.size.ilog2() as usize],
            'f' if bits == 32 => 15,
            _ => 24,
        }
    }
    fn render(&self, bytes: &[u8], big: bool) -> Vec<u8> {
        let mut a = [0; 8];
        a[..bytes.len()].copy_from_slice(bytes);
        if big {
            a[..self.size].reverse()
        }
        let n = u64::from_le_bytes(a);
        let b = a[0];
        let w = self.width();
        match self.kind {
            'a' => match b & 127 {
                0..=32 => NAMES
                    .split_whitespace()
                    .nth((b & 127) as usize)
                    .unwrap()
                    .into(),
                127 => b"del".to_vec(),
                c => vec![c],
            },
            'c' => match b {
                0 => b"\\0".to_vec(),
                7 => b"\\a".to_vec(),
                8 => b"\\b".to_vec(),
                9 => b"\\t".to_vec(),
                10 => b"\\n".to_vec(),
                11 => b"\\v".to_vec(),
                12 => b"\\f".to_vec(),
                13 => b"\\r".to_vec(),
                _ if printable(b) => vec![b],
                _ => format!("{b:03o}").into_bytes(),
            },
            'x' => format!("{n:0w$x}").into_bytes(),
            'o' => format!("{n:0w$o}").into_bytes(),
            'd' => {
                let shift = 64 - 8 * self.size;
                (((n << shift) as i64) >> shift).to_string().into_bytes()
            }
            'f' if self.size == 4 => float(f32::from_bits(n as u32), 6),
            'f' => float(f64::from_bits(n), 15),
            _ => n.to_string().into_bytes(),
        }
    }
}

fn address(radix: &str, n: u64) -> String {
    match radix {
        "x" => format!("{n:06x}"),
        "d" => format!("{n:07}"),
        "o" => format!("{n:07o}"),
        _ => String::new(),
    }
}

fn offset(word: &std::ffi::OsStr) -> Option<u64> {
    let text = word.to_str()?;
    let body = text.strip_prefix('+').unwrap_or(text);
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok();
    }
    let digits = body.strip_suffix('b').unwrap_or(body);
    let value = if let Some(decimal) = digits.strip_suffix('.') {
        decimal.parse::<u64>().ok()?
    } else {
        u64::from_str_radix(digits, 8).ok()?
    };
    value.checked_mul(if digits == body { 1 } else { 512 })
}

fn dump(
    status: &std::cell::Cell<u8>,
    p: bu_opt::Parsed<'_>,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut radix = "o".to_string();
    let mut width = None;
    let (mut skip, mut limit, mut verbose, mut big) = (0, u64::MAX, false, false);
    let mut strings = None;
    let mut formats = Vec::new();
    let mut traditional = false;
    let short_form = p.options.iter().all(|o| {
        matches!(
            o.name,
            "a" | "o1" | "c" | "u2" | "f4" | "d4" | "d8" | "o2" | "d2" | "x2"
        )
    });
    let mut operands = p.operands;
    for o in p.options {
        let v = o.value.unwrap_or_default().to_str().unwrap_or_default();
        match o.name {
            "traditional" => traditional = true,
            "address-radix" => {
                if !matches!(v, "d" | "o" | "x" | "n") {
                    return Err(io::Error::other("invalid address radix"));
                }
                radix = v.to_owned()
            }
            "format" => fields(v, &mut formats)?,
            "skip-bytes" => skip = number(v)?,
            "read-bytes" => limit = number(v)?,
            "endian" => {
                big = match v {
                    s if !s.is_empty() && "big".starts_with(s) => true,
                    s if !s.is_empty() && "little".starts_with(s) => false,
                    _ => return Err(io::Error::other("invalid byte order")),
                }
            }
            "strings" | "S" => strings = Some(if v.is_empty() { 3 } else { number(v)? as usize }),
            "width" => {
                width = Some(if o.value.is_none() {
                    32
                } else {
                    let Ok(n) = number(v) else {
                        let mut err = io::stderr().lock();
                        err.write_all(b"od: invalid -w argument '")?;
                        err.write_all(o.value.unwrap().as_encoded_bytes())?;
                        writeln!(err, "'")?;
                        status.set(1);
                        return Ok(());
                    };
                    n as usize
                })
            }
            "output-duplicates" => verbose = true,
            kind => fields(kind, &mut formats)?,
        }
    }
    if strings.is_some() && !formats.is_empty() {
        return Err(io::Error::other(
            "cannot combine string and numeric formats",
        ));
    }
    if formats.is_empty() {
        fields("o2", &mut formats)?
    }
    let unit = formats.iter().map(|f| f.size).max().unwrap();
    let mut width = width.unwrap_or(16);
    if width == 0 {
        return Err(io::Error::other("invalid -w argument ‘0’"));
    }
    if width % unit != 0 {
        eprintln!("od: warning: invalid width {width}; using {unit} instead");
        width = unit
    }
    if width > 16 * 1024 * 1024 {
        return Err(io::Error::other("width too large"));
    }
    let line = formats
        .iter()
        .map(|f| (f.width() + 1) * unit / f.size)
        .max()
        .unwrap();
    let diag = Diagnostics("od");
    let mut input: Box<dyn Read + '_> = Box::new(io::empty());
    let mut label = None;
    if traditional {
        if operands.len() > 3 {
            return Err(io::Error::other("too many operands"));
        }
        if operands.len() >= 2 && offset(operands[operands.len() - 2]).is_some() {
            label = offset(operands.last().unwrap());
            if label.is_some() {
                operands.pop();
            }
        }
        if let Some(n) = operands.last().and_then(|s| offset(s)) {
            skip = n;
            operands.pop();
        }
        if operands.len() > 1 {
            return Err(io::Error::other("invalid offset"));
        }
    } else if short_form && operands.len() <= 2 {
        if let Some(n) = operands
            .last()
            .filter(|s| operands.len() == 2 || s.as_encoded_bytes().starts_with(b"+"))
            .and_then(|s| offset(s))
        {
            skip = n;
            operands.pop();
        }
    }
    let display = |pos: u64| {
        let mut addr = address(&radix, pos);
        if let Some(base) = label {
            if !addr.is_empty() {
                addr.push(' ');
            }
            let n = base.wrapping_add(pos - skip);
            addr.push_str(&format!(
                "({})",
                address(if radix == "n" { "o" } else { &radix }, n)
            ));
        }
        addr
    };
    if operands.is_empty() {
        input = Box::new(io::stdin().lock())
    }
    for path in operands {
        let next: Box<dyn Read + '_> = if path == "-" {
            Box::new(io::stdin())
        } else {
            Box::new(diag.input(path, status))
        };
        input = Box::new(input.chain(next))
    }
    if io::copy(&mut input.by_ref().take(skip), &mut io::sink())? != skip {
        return Err(io::Error::other("cannot skip past end of combined input"));
    }
    let mut input = input.take(limit);
    let mut pos = skip;
    if let Some(min) = strings {
        let mut run = Vec::new();
        let mut buf = [0; 8192];
        loop {
            let n = input.read(&mut buf)?;
            for &b in &buf[..n] {
                if printable(b) {
                    run.push(b)
                } else {
                    if b == 0 && run.len() >= min {
                        if radix != "n" {
                            write!(out, "{} ", display(pos - run.len() as u64))?
                        }
                        out.write_all(&run)?;
                        writeln!(out)?
                    }
                    run.clear()
                }
                pos += 1
            }
            if n == 0 {
                if input.limit() == 0 && run.len() >= min && !run.is_empty() {
                    if radix != "n" {
                        write!(out, "{} ", display(pos - run.len() as u64))?
                    }
                    out.write_all(&run)?;
                    writeln!(out)?
                }
                break;
            }
        }
        return Ok(());
    }
    let mut block = vec![0; width];
    let mut prev = Vec::new();
    let mut repeat = false;
    loop {
        let mut n = 0;
        while n < width {
            let got = input.read(&mut block[n..])?;
            if got == 0 {
                break;
            }
            n += got
        }
        if n == 0 {
            break;
        }
        let data = &block[..n];
        if !verbose && prev == data {
            if !repeat {
                writeln!(out, "*")?
            }
            repeat = true
        } else {
            let addr = display(pos);
            for (i, f) in formats.iter().enumerate() {
                if i == 0 {
                    write!(out, "{addr}")?
                } else {
                    write!(out, "{:width$}", "", width = addr.len())?
                }
                let fields = unit / f.size;
                for (j, chunk) in data.chunks(f.size).enumerate() {
                    let col = (j % fields + 1) * line / fields - (j % fields) * line / fields;
                    let value = f.render(chunk, big);
                    write!(out, "{:pad$}", "", pad = col.saturating_sub(value.len()))?;
                    out.write_all(&value)?
                }
                if f.z {
                    let pad = (width - n.div_ceil(f.size) * f.size) * line / unit + 2;
                    write!(out, "{:pad$}>", "")?;
                    for &b in data {
                        out.write_all(&[if printable(b) { b } else { b'.' }])?
                    }
                    write!(out, "<")?
                }
                writeln!(out)?
            }
            repeat = false;
            prev.clear();
            prev.extend_from_slice(data)
        }
        pos += n as u64;
    }
    if (radix != "n" || label.is_some()) && (status.get() == 0 || pos > skip) {
        writeln!(out, "{}", display(pos))?
    }
    Ok(())
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let d = Diagnostics("od");
    let args = argv.skip(1).collect::<Vec<_>>();
    let p = match bu_opt::getopt_long(OPT, &args) {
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
    let status = std::cell::Cell::new(0);
    d.finish(
        bu_sys::default_sigpipe().and_then(|()| bu_io::stdout(|out| dump(&status, p, out))),
        status.get(),
    )
}
