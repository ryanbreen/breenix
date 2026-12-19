#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    io::{self, Write},
    process::ExitCode,
};
const HELP: &str = r#"Usage: nl [OPTION]... [FILE]...
Number lines by page section. Styles are a (all), t (nonempty),
n (none) and pBRE (matching a basic regular expression).
  -b, --body-numbering=STYLE    -h, --header-numbering=STYLE
  -f, --footer-numbering=STYLE  -d, --section-delimiter=TEXT
  -i, --line-increment=N        -l, --join-blank-lines=N
  -n, --number-format=ln|rn|rz  -p, --no-renumber
  -s, --number-separator=TEXT   -v, --starting-line-number=N
  -w, --number-width=N
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("body-numbering", Some('b'), Arg::Required),
    Spec::new("section-delimiter", Some('d'), Arg::Required),
    Spec::new("footer-numbering", Some('f'), Arg::Required),
    Spec::new("header-numbering", Some('h'), Arg::Required),
    Spec::new("line-increment", Some('i'), Arg::Required),
    Spec::new("join-blank-lines", Some('l'), Arg::Required),
    Spec::new("number-format", Some('n'), Arg::Required),
    Spec::new("no-renumber", Some('p'), Arg::Flag),
    Spec::new("number-separator", Some('s'), Arg::Required),
    Spec::new("starting-line-number", Some('v'), Arg::Required),
    Spec::new("number-width", Some('w'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
use std::io::BufRead;
enum Style {
    None,
    All,
    Text,
    Pattern(bu_regex::Regex),
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("nl");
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
    let mut files = parsed.operands;
    if files.is_empty() {
        files.push(std::ffi::OsStr::new("-"))
    }

    let mut styles = [Style::None, Style::Text, Style::None];
    let (mut width, mut group, mut step, mut first) = (6usize, 1usize, 1i64, 1i64);
    let (mut format, mut sep, mut delim, mut reset) =
        ("rn", b"\t".as_slice(), b"\\:".to_vec(), true);
    for o in parsed.options {
        let value = o.value.unwrap_or_default();
        let rendered = bu_diag::option_value(value);
        let s = value.to_str().unwrap_or_default();
        let invalid = || {
            diag.error(
                format!("invalid {}: ‘{rendered}’", o.name.replace('-', " ")),
                1,
            )
        };
        match o.name {
            "body-numbering" | "header-numbering" | "footer-numbering" => {
                let i = match o.name {
                    "body-numbering" => 1,
                    "header-numbering" => 2,
                    _ => 0,
                };
                styles[i] = match s {
                    "a" => Style::All,
                    "n" => Style::None,
                    "t" => Style::Text,
                    _ => {
                        if let Some(p) = o.value.unwrap().as_encoded_bytes().strip_prefix(b"p") {
                            match bu_regex::Regex::new_bytes(
                                p,
                                bu_regex::Options {
                                    extended: false,
                                    ..Default::default()
                                },
                            ) {
                                Ok(re) => Style::Pattern(re),
                                Err(e) => return diag.error(e, 1),
                            }
                        } else {
                            return diag.usage(
                                format!("invalid {} style: ‘{rendered}’", o.name.replace('-', " ")),
                                1,
                            );
                        }
                    }
                }
            }
            "section-delimiter" => {
                delim = o.value.unwrap().as_encoded_bytes().to_vec();
                if delim.len() == 1 || s.chars().count() == 1 {
                    delim.push(b':')
                }
            }
            "number-format" => {
                if matches!(s, "ln" | "rn" | "rz") {
                    format = s
                } else {
                    return invalid();
                }
            }
            "number-separator" => sep = o.value.unwrap().as_encoded_bytes(),
            "no-renumber" => reset = false,
            "line-increment" => {
                step = match s.parse() {
                    Ok(n) => n,
                    _ => return invalid(),
                }
            }
            "starting-line-number" => {
                first = match s.parse() {
                    Ok(n) => n,
                    _ => return invalid(),
                }
            }
            "number-width" => {
                width = match s.parse() {
                    Ok(n) if n > 0 => n,
                    _ => return invalid(),
                }
            }
            "join-blank-lines" => {
                group = match s.parse() {
                    Ok(n) => n,
                    _ => return invalid(),
                }
            }
            _ => {}
        }
    }
    let sections = [delim.clone(), delim.repeat(2), delim.repeat(3)];
    let (mut section, mut number, mut blanks) = (1, Some(first), 0);
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for file in files {
            let Some(input) = diag.input_result(file, bu_io::input(file), &mut failed) else {
                continue;
            };
            for line in input.split(b'\n') {
                let Some(line) = diag.input_result(file, line, &mut failed) else {
                    break;
                };
                if !delim.is_empty() {
                    if let Some(i) = sections.iter().position(|s| *s == line) {
                        section = i;
                        if reset {
                            number = Some(first)
                        }
                        blanks = 0;
                        writeln!(out)?;
                        continue;
                    }
                }
                blanks = if line.is_empty() { blanks + 1 } else { 0 };
                let print = match &styles[section] {
                    Style::None => false,
                    Style::Text => !line.is_empty(),
                    Style::All => blanks == 0 || group != 0 && blanks % group == 0,
                    Style::Pattern(re) => re.is_match_bytes(&line).map_err(io::Error::other)?,
                };
                if print {
                    let n = number.ok_or_else(|| io::Error::other("line number overflow"))?;
                    let digits = n.unsigned_abs();
                    let len =
                        digits.checked_ilog10().unwrap_or(0) as usize + 1 + usize::from(n < 0);
                    let pad = width.saturating_sub(len);
                    match format {
                        "ln" => {
                            write!(out, "{n}")?;
                            bu_io::pad(out, b' ', pad)?;
                        }
                        "rz" => {
                            if n < 0 {
                                out.write_all(b"-")?;
                            }
                            bu_io::pad(out, b'0', pad)?;
                            write!(out, "{digits}")?;
                        }
                        _ => {
                            bu_io::pad(out, b' ', pad)?;
                            write!(out, "{n}")?;
                        }
                    }
                    out.write_all(sep)?;
                    number = n.checked_add(step)
                } else {
                    bu_io::pad(out, b' ', width.saturating_add(sep.len()))?
                }
                out.write_all(&line)?;
                writeln!(out)?
            }
        }

        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
