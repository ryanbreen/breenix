#![forbid(unsafe_code)]
const HELP: &str =
    "Usage: strings [-afow] [-n COUNT] [-t d|o|x] [-e s|S|b|l|B|L] [-s END] [FILE]...
Find runs of printable bytes. Select 7/8-bit or big/little-endian 16/32-bit input.
-a scans entire files, -f prefixes names, -w includes whitespace, -o uses octal offsets.
";

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    io::{self, BufReader, Read, Write},
    process::ExitCode,
};

const OPT: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("bytes", Some('n'), Arg::Required),
    Spec::new("radix", Some('t'), Arg::Required),
    Spec::new("encoding", Some('e'), Arg::Required),
    Spec::new("print-file-name", Some('f'), Arg::Flag),
    Spec::new("include-all-whitespace", Some('w'), Arg::Flag),
    Spec::new("output-separator", Some('s'), Arg::Required),
    Spec::new("octal", Some('o'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];

struct Search {
    min: usize,
    radix: String,
    encoding: String,
    filename: bool,
    space: bool,
    sep: Vec<u8>,
}

impl Search {
    fn scan(&self, reader: impl Read, name: &[u8], out: &mut impl Write) -> io::Result<()> {
        let width = match self.encoding.as_str() {
            "l" | "b" => 2,
            "L" | "B" => 4,
            _ => 1,
        };
        let little = matches!(self.encoding.as_str(), "l" | "L");
        let mut bytes = BufReader::new(reader).bytes();
        let mut off = 0usize;
        let mut pending = Vec::new();
        let mut unit = [0; 4];
        let mut retained = 0;
        loop {
            let mut end = false;
            for b in &mut unit[retained..width] {
                match bytes.next().transpose()? {
                    Some(v) => *b = v,
                    None => {
                        end = true;
                        break;
                    }
                }
            }
            let n = if little {
                u32::from_le_bytes(unit)
            } else {
                u32::from_be_bytes(unit) >> ((4 - width) * 8)
            };
            if !end
                && (n == 9
                    || (n < 128 && bu_locale::Class::Print.matches(n as u8 as char))
                    || (self.space && (10..=13).contains(&n))
                    || (self.encoding == "S" && (128..256).contains(&n)))
            {
                retained = 0;
                if pending.len() < self.min {
                    pending.push(n as u8);
                    if pending.len() == self.min {
                        if self.filename {
                            out.write_all(name)?;
                            out.write_all(b": ")?
                        }
                        let start = off - (self.min - 1) * width;
                        match self.radix.as_str() {
                            "o" => write!(out, "{start:7o} ")?,
                            "x" => write!(out, "{start:7x} ")?,
                            "d" => write!(out, "{start:7} ")?,
                            _ => (),
                        }
                        out.write_all(&pending)?;
                    }
                } else {
                    out.write_all(&[n as u8])?
                }
            } else {
                if pending.len() == self.min {
                    out.write_all(&self.sep)?
                }
                pending.clear();
                if end {
                    break;
                }
                // A rejected unit can overlap the next string's first character.
                unit.copy_within(1..width, 0);
                retained = width - 1;
            }
            off += width - retained;
        }
        Ok(())
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let d = Diagnostics("strings");
    let mut args = argv.skip(1).collect::<Vec<_>>();
    for a in &mut args {
        if a == "--" {
            break;
        }
        let Some(s) = a.to_str() else { continue };
        if let Some(n) = s
            .strip_prefix('-')
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            *a = format!("-n{n}").into()
        }
    }
    let parsed = match bu_opt::getopt_long(OPT, &args) {
        Ok(p) => p,
        Err(e) => return d.usage(e, 1),
    };
    let mut s = Search {
        min: 4,
        radix: String::new(),
        encoding: "s".into(),
        filename: false,
        space: false,
        sep: b"\n".to_vec(),
    };
    for o in parsed.options {
        let v = o
            .value
            .unwrap_or_default()
            .to_str()
            .unwrap_or_default()
            .to_owned();
        match o.name {
            "help" => return d.report_help(HELP, 0),
            "version" => return d.report_version(env!("CARGO_PKG_VERSION"), 0),
            "all" => (),
            "print-file-name" => s.filename = true,
            "include-all-whitespace" => s.space = true,
            "output-separator" => s.sep = o.value.unwrap().as_encoded_bytes().to_vec(),
            "octal" => s.radix = "o".into(),
            "radix" if matches!(v.as_str(), "x" | "o" | "d") => s.radix = v,
            "encoding" if matches!(v.as_str(), "s" | "S" | "b" | "B" | "l" | "L") => s.encoding = v,
            "bytes" => {
                let Some(m) = v.parse().ok().filter(|&m| m > 0) else {
                    return d.error(format!("invalid minimum string length {v}"), 1);
                };
                s.min = m
            }
            _ => return d.usage("invalid argument", 1),
        }
    }
    let status = std::cell::Cell::new(0);
    d.finish(
        bu_sys::default_sigpipe().and_then(|()| {
            bu_diag::stdout(|out| {
                if parsed.operands.is_empty() {
                    return s.scan(io::stdin().lock(), b"{standard input}", out);
                }
                for f in parsed.operands {
                    if f == "-" {
                        continue;
                    }
                    match std::fs::File::open(f) {
                        Ok(file) => {
                            if let Err(e) = s.scan(file, f.as_encoded_bytes(), out) {
                                if bu_diag::is_write_error(&e) {
                                    return Err(e);
                                }
                                d.operand(f, bu_diag::file_error(&e));
                                status.set(1);
                            }
                        }
                        Err(e) => {
                            status.set(1);
                            let mut err = io::stderr().lock();
                            err.write_all(b"strings: '")?;
                            err.write_all(f.as_encoded_bytes())?;
                            let reason = if e.kind() == io::ErrorKind::NotFound {
                                "No such file".to_owned()
                            } else {
                                bu_diag::file_error(&e)
                            };
                            writeln!(err, "': {reason}")?;
                        }
                    }
                }
                Ok(())
            })
        }),
        status.get(),
    )
}
