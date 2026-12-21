#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: uuidparse [OPTION]... [UUID]...
Inspect UUID variants, generation methods, and timestamps.
  -n, --noheadings          Omit column titles.
  -o, --output LIST         Select UUID, VARIANT, TYPE, or TIME in comma-separated order.
  -r, --raw                 Separate fields with a single space and escape whitespace.
  --help                    Show this summary.
  --version                 Print the release.
";

const OPTIONS: &[Spec] = &[
    Spec::new("noheadings", Some('n'), Arg::Flag),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("raw", Some('r'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("uuidparse");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => ExitCode::from(status),
        Err(e) => match e.get_ref().and_then(|e| e.downcast_ref::<UnknownColumn>()) {
            Some(UnknownColumn(name)) => {
                let mut err = io::stderr().lock();
                let _ = err
                    .write_all(b"uuidparse: unknown column: ")
                    .and_then(|_| err.write_all(name))
                    .and_then(|_| err.write_all(b"\n"));
                ExitCode::from(1)
            }
            None => diag.error(e, 1),
        },
    }
}

/// An --output name that no column has, kept as its exact bytes.
#[derive(Debug)]
struct UnknownColumn(Vec<u8>);
impl std::fmt::Display for UnknownColumn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown column: {}", self.0.escape_ascii())
    }
}
impl std::error::Error for UnknownColumn {}

use bu_time::{Timestamp, Zone};
use bu_uuid::{Uuid, Variant};
use std::{io::BufRead, os::unix::ffi::OsStrExt};

fn time(id: Uuid, zone: &Zone) -> Option<String> {
    let high = u64::from_be_bytes(id.0[..8].try_into().ok()?);
    let micros = match id.version() {
        7 => ((high >> 16) * 1000) as i64,
        1 | 6 => {
            // Reassemble the 60-bit Gregorian clock, skipping the version nibble.
            let ticks = if id.version() == 1 {
                ((high & 0xfff) << 48) | ((high & 0xffff0000) << 16) | (high >> 32)
            } else {
                ((high >> 16) << 12) | (high & 0xfff)
            };
            (ticks / 10) as i64 - 12_219_292_800_000_000
        }
        _ => return None,
    };
    let t = Timestamp::new(
        micros.div_euclid(1_000_000),
        micros.rem_euclid(1_000_000) as u32 * 1000,
    )
    .ok()?;
    zone.format(t, "%F %T,%6N%:z").ok()
}

fn fields(text: &[u8], zone: &Zone) -> [Vec<u8>; 4] {
    let (variant, kind, when) = match Uuid::parse(text) {
        None => ("invalid", "invalid", "invalid".to_owned()),
        Some(id) => match id.variant() {
            Variant::Ncs => ("NCS", "", String::new()),
            Variant::Microsoft => ("Microsoft", "", String::new()),
            Variant::Future => ("other", "", String::new()),
            Variant::Rfc => (
                "DCE",
                match id.version() {
                    1 => "time-based",
                    2 => "DCE",
                    3 => "name-based",
                    4 => "random",
                    5 => "sha1-based",
                    6 => "time-v6",
                    7 => "time-v7",
                    8 => "vendor",
                    _ => "unknown",
                },
                time(id, zone).unwrap_or_default(),
            ),
        },
    };
    [
        text.to_vec(),
        variant.as_bytes().to_vec(),
        kind.as_bytes().to_vec(),
        when.into_bytes(),
    ]
}

fn run(p: Parsed) -> io::Result<u8> {
    let header = [
        b"UUID".to_vec(),
        b"VARIANT".to_vec(),
        b"TYPE".to_vec(),
        b"TIME".to_vec(),
    ];
    let mut columns = vec![0, 1, 2, 3];
    let mut headings = true;
    let mut raw = false;
    for o in p.options {
        match o.name {
            "noheadings" => headings = false,
            "raw" => raw = true,
            "output" => {
                columns.clear();
                for col in o.value.unwrap().as_bytes().split(|&b| b == b',') {
                    columns.push(
                        header
                            .iter()
                            .position(|name| name.eq_ignore_ascii_case(col))
                            .ok_or_else(|| io::Error::other(UnknownColumn(col.to_vec())))?,
                    )
                }
            }
            _ => unreachable!(),
        }
    }
    let zone = Zone::load(std::env::var_os("TZ").as_deref().and_then(|v| v.to_str()))
        .map_err(|_| io::Error::other("invalid time zone"))?;
    let mut rows = Vec::new();
    if p.operands.is_empty() {
        for line in bu_sys::stdin()?.split(b'\n') {
            for word in line?
                .split(u8::is_ascii_whitespace)
                .filter(|s| !s.is_empty())
            {
                rows.push(fields(word, &zone))
            }
        }
    } else {
        rows.extend(p.operands.iter().map(|v| fields(v.as_bytes(), &zone)))
    }
    if rows.is_empty() {
        return Ok(0);
    }
    let mut width = [37, 7, 4, 4];
    for row in &rows {
        width[0] = width[0].max(row[0].len());
        if row[1].len() > 3 {
            width[1] = 9
        }
        if row[2].len() > 4 {
            width[2] = 10
        }
    }
    let mut out = io::stdout().lock();
    for row in headings.then_some(&header).into_iter().chain(&rows) {
        for (i, &c) in columns.iter().enumerate() {
            if raw {
                for &b in &row[c] {
                    if b.is_ascii_whitespace() || b == b'\\' || b.is_ascii_control() {
                        write!(out, "\\x{b:02x}")?
                    } else {
                        out.write_all(&[b])?
                    }
                }
            } else {
                out.write_all(&row[c])?
            }
            if i + 1 < columns.len() {
                let n = if raw {
                    1
                } else {
                    width[c].saturating_sub(row[c].len()) + 1
                };
                out.write_all(&vec![b' '; n])?
            }
        }
        writeln!(out)?
    }
    Ok(0)
}
