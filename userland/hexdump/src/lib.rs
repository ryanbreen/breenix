#![forbid(unsafe_code)]
mod format;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use format::Format;
use std::{
    fs,
    io::{self, Read, Write},
    process::ExitCode,
};

const OPT: &[Spec] = &[
    Spec::new("one-byte-octal", Some('b'), Arg::Flag),
    Spec::new("one-byte-hex", Some('X'), Arg::Flag),
    Spec::new("one-byte-char", Some('c'), Arg::Flag),
    Spec::new("canonical", Some('C'), Arg::Flag),
    Spec::new("two-bytes-decimal", Some('d'), Arg::Flag),
    Spec::new("two-bytes-octal", Some('o'), Arg::Flag),
    Spec::new("two-bytes-hex", Some('x'), Arg::Flag),
    Spec::new("format", Some('e'), Arg::Required),
    Spec::new("format-file", Some('f'), Arg::Required),
    Spec::new("length", Some('n'), Arg::Required),
    Spec::new("skip", Some('s'), Arg::Required),
    Spec::new("no-squeezing", Some('v'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

fn number(s: &str) -> io::Result<u64> {
    let mut text = s;
    let mut scale = 1;
    for (suffix, factor) in [
        ("KiB", 1024),
        ("MiB", 1 << 20),
        ("GiB", 1 << 30),
        ("K", 1024),
        ("M", 1 << 20),
        ("G", 1 << 30),
        ("b", 512),
    ] {
        if let Some(v) = s.strip_suffix(suffix) {
            text = v;
            scale = factor;
            break;
        }
    }
    let value = if let Some(hex) = text.strip_prefix("0x") {
        u64::from_str_radix(hex, 16)
    } else if text.starts_with('0') {
        u64::from_str_radix(text, 8)
    } else {
        text.parse()
    };
    value
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .ok_or_else(|| io::Error::other(format!("invalid number: {s}")))
}

fn canonical(out: &mut impl Write, offset: u64, data: &[u8]) -> io::Result<()> {
    write!(out, "{offset:08x}  ")?;
    for i in 0..16 {
        if i == 8 {
            write!(out, " ")?
        }
        if let Some(b) = data.get(i) {
            write!(out, "{b:02x} ")?
        } else {
            write!(out, "   ")?
        }
    }
    write!(out, " |")?;
    for &b in data {
        out.write_all(&[if (32..127).contains(&b) { b } else { b'.' }])?
    }
    writeln!(out, "|")
}

enum View {
    Canonical,
    Custom(Format),
}

fn dump(
    status: &std::cell::Cell<u8>,
    name: &str,
    p: bu_opt::Parsed<'_>,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut views = Vec::new();
    let mut length = u64::MAX;
    let mut skip = 0;
    let mut verbose = false;
    let mut end = 0;
    for o in p.options {
        let v = o.value.unwrap_or_default().to_str().unwrap_or_default();
        match o.name {
            "length" => length = number(v)?,
            "skip" => skip = number(v)?,
            "no-squeezing" => verbose = true,
            "format" => views.push(View::Custom(Format::parse(
                o.value.unwrap().as_encoded_bytes(),
            )?)),
            "format-file" => {
                for line in fs::read(o.value.unwrap())?
                    .split(|&b| b == b'\n')
                    .map(<[u8]>::trim_ascii)
                    .filter(|s| !s.is_empty() && !s.starts_with(b"#"))
                {
                    views.push(View::Custom(Format::parse(line)?))
                }
            }
            "canonical" => {
                views.push(View::Canonical);
                end = 8
            }
            kind => {
                end = 7;
                let units = match kind {
                    "one-byte-octal" => r#"16/1 "%03o ""#,
                    "one-byte-hex" => r#"16/1 "%02x ""#,
                    "one-byte-char" => r#"16/1 "%3_c ""#,
                    "two-bytes-decimal" => r#"8/2 "  %05u ""#,
                    "two-bytes-octal" => r#"8/2 " %06o ""#,
                    _ => r#"8/2 "   %04x ""#,
                };
                views.push(View::Custom(Format::parse(format!(
                    r#""%07_ax " {units} "\n""#
                ))?))
            }
        }
    }
    if views.is_empty() {
        if name == "hd" {
            views.push(View::Canonical);
            end = 8
        } else {
            views.push(View::Custom(Format::parse(
                r#""%07_ax " 8/2 "%04x " "\n""#,
            )?));
            end = 7
        }
    }
    let size = views
        .iter()
        .map(|v| match v {
            View::Canonical => 16,
            View::Custom(f) => f.size(),
        })
        .max()
        .unwrap();
    if size == 0 || size > 16 * 1024 * 1024 {
        return Err(io::Error::other("invalid block size"));
    }
    let mut offset = 0;
    let mut prev = Vec::new();
    let mut block = vec![0; size];
    let mut filled = 0;
    let mut repeated = false;
    let mut paths = p.operands;
    if paths.is_empty() {
        paths.push(std::ffi::OsStr::new("-"))
    }
    let mut opened = false;
    let mut emit = |data: &[u8], offset: &mut u64| -> io::Result<()> {
        if !verbose && prev == data {
            if !repeated {
                writeln!(out, "*")?
            }
            repeated = true
        } else {
            for view in &views {
                match view {
                    View::Canonical => canonical(out, *offset, data)?,
                    View::Custom(f) => f.print(out, *offset, data, size, false)?,
                }
            }
            prev.clear();
            prev.extend_from_slice(data);
            repeated = false
        }
        *offset += data.len() as u64;
        Ok(())
    };
    for path in paths {
        let report = |e: io::Error| -> io::Result<()> {
            status.set(1);
            let mut err = io::stderr().lock();
            write!(err, "{name}: ")?;
            err.write_all(path.as_encoded_bytes())?;
            writeln!(err, ": {}", bu_diag::file_error(&e))
        };
        let mut input: Box<dyn Read + '_> = if path == "-" {
            Box::new(io::stdin().lock())
        } else {
            match fs::File::open(path) {
                Ok(f) => Box::new(f),
                Err(e) => {
                    report(e)?;
                    continue;
                }
            }
        };
        opened = true;
        let skipped = match io::copy(&mut input.by_ref().take(skip), &mut io::sink()) {
            Ok(n) => n,
            Err(e) => {
                report(e)?;
                continue;
            }
        };
        offset += skipped;
        skip -= skipped;
        loop {
            let want = length.min((size - filled) as u64) as usize;
            let n = if want == 0 {
                0
            } else {
                match input.read(&mut block[filled..filled + want]) {
                    Ok(n) => n,
                    Err(e) => {
                        report(e)?;
                        break;
                    }
                }
            };
            length -= n as u64;
            filled += n;
            if filled == size {
                emit(&block, &mut offset)?;
                filled = 0;
            }
            if n == 0 || length == 0 {
                break;
            }
        }
        if length == 0 {
            break;
        }
    }
    if !opened {
        return Err(io::Error::other("all input file arguments failed"));
    }
    if filled > 0 {
        emit(&block[..filled], &mut offset)?;
    }
    if offset > 0 {
        if end != 0 {
            writeln!(out, "{offset:0end$x}")?
        }
        for view in &views {
            if let View::Custom(f) = view {
                f.print(out, offset, &[], size, true)?
            }
        }
    }
    Ok(())
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("hexdump", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let d = Diagnostics(name);
    let args = argv.skip(1).collect::<Vec<_>>();
    let p = match bu_opt::getopt_long(OPT, &args) {
        Ok(p) => p,
        Err(e) => return d.usage(e, 1),
    };
    let help = format!(
        "Usage: {name} [-bXcCdoxv] [-s SKIP] [-n LENGTH] [-e FORMAT] [-f FILE] [INPUT]...
Show byte or word values. -C pairs hex with text. -v keeps repeated rows.
Formats consist of repeated [count/size] quoted printf fields.
"
    );
    for o in &p.options {
        match o.name {
            "help" => return d.help(&help, 0),
            "version" => return d.version(version, 0),
            _ => (),
        }
    }
    let status = std::cell::Cell::new(0);
    d.finish(
        bu_sys::default_sigpipe().and_then(|()| bu_io::stdout(|out| dump(&status, name, p, out))),
        status.get(),
    )
}
