#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: fincore [OPTION]... FILE...
Report how many pages of each file are in memory.
  -b, --bytes               Print exact byte counts.
  -n, --noheadings          Leave out column names.
  -o, --output LIST         Select RES, PAGES, SIZE, or FILE in comma-separated order.
  -r, --raw                 Separate values with one space.
  --help                    Show this summary.
  --version                 Print the release.
";

const OPTIONS: &[Spec] = &[
    Spec::new("bytes", Some('b'), Arg::Flag),
    Spec::new("noheadings", Some('n'), Arg::Flag),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("raw", Some('r'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("fincore");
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
        Err(e) => diag.error(e, 1),
    }
}

use std::{fs::File, os::unix::ffi::OsStrExt};

fn human(n: u64, bytes: bool) -> Vec<u8> {
    if bytes {
        return n.to_string().into_bytes();
    }
    let mut value = n as f64;
    let mut suffix = 'B';
    for unit in "KMGTPE".chars() {
        if value < 1024. {
            break;
        }
        value /= 1024.;
        suffix = unit
    }
    let number = format!("{value:.1}");
    format!("{}{suffix}", number.trim_end_matches(".0")).into_bytes()
}

fn run(p: Parsed) -> io::Result<u8> {
    if p.operands.is_empty() {
        return Err(io::Error::other("no file specified"));
    }
    let header = [
        b"RES".to_vec(),
        b"PAGES".to_vec(),
        b"SIZE".to_vec(),
        b"FILE".to_vec(),
    ];
    let mut cols = vec![0, 1, 2, 3];
    let (mut raw, mut bytes, mut headings) = (false, false, true);
    for o in p.options {
        match o.name {
            "noheadings" => headings = false,
            "raw" => raw = true,
            "bytes" => bytes = true,
            "output" => {
                cols.clear();
                for part in o.value.unwrap().as_bytes().split(|&c| c == b',') {
                    cols.push(
                        header
                            .iter()
                            .position(|s| s.eq_ignore_ascii_case(part))
                            .ok_or_else(|| io::Error::other("unknown column"))?,
                    )
                }
            }
            _ => unreachable!(),
        }
    }
    let mut rows = Vec::new();
    let mut status = 0;
    for name in p.operands {
        let file = match File::open(name) {
            Ok(f) => f,
            Err(e) => {
                let mut err = io::stderr().lock();
                err.write_all(b"fincore: failed to open: ")?;
                err.write_all(name.as_bytes())?;
                writeln!(err, ": {}", bu_diag::file_error(&e))?;
                status = 1;
                continue;
            }
        };
        let len = file.metadata()?.len();
        let (pages, page) = match bu_sys::resident_pages(&file, len) {
            Ok(v) => v,
            Err(e) => {
                bu_diag::Diagnostics("fincore").operand(name, bu_diag::file_error(&e));
                status = 1;
                continue;
            }
        };
        rows.push([
            human(pages * page, bytes),
            pages.to_string().into_bytes(),
            human(len, bytes),
            name.as_bytes().to_vec(),
        ]);
    }
    if rows.is_empty() {
        return Ok(status);
    }
    let mut width = [0; 4];
    for row in headings.then_some(&header).into_iter().chain(&rows) {
        for &c in &cols {
            width[c] = width[c].max(row[c].len())
        }
    }
    let mut out = io::stdout().lock();
    for row in headings.then_some(&header).into_iter().chain(&rows) {
        for (i, &c) in cols.iter().enumerate() {
            if i > 0 {
                out.write_all(b" ")?
            }
            let pad = if raw { 0 } else { width[c] - row[c].len() };
            if c != 3 {
                out.write_all(&vec![b' '; pad])?
            }
            if raw && c == 3 {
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
            if c == 3 && i + 1 < cols.len() {
                out.write_all(&vec![b' '; pad])?
            }
        }
        writeln!(out)?
    }
    Ok(status)
}
