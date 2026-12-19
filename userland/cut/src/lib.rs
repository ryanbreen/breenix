#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: cut [OPTION]... [FILE]...
Select positions in input order. LIST accepts N, N-M, -M and N-.
  -b, --bytes=LIST       -c, --characters=LIST   -f, --fields=LIST
  -d, --delimiter=CHAR   -O, --output-delimiter=TEXT
  -s, --only-delimited   Skip rows without a separator
  -n, --no-partial       Include whole characters ending in selected bytes
  -w, --whitespace-delimited[=trimmed]  Split runs of blanks
  -F LIST  Split blanks and join with a space
  --complement  Invert LIST    -z, --zero-terminated  Read NUL records
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("bytes", Some('b'), Arg::Required),
    Spec::new("characters", Some('c'), Arg::Required),
    Spec::new("fields", Some('f'), Arg::Required),
    Spec::new("blank-fields", Some('F'), Arg::Required),
    Spec::new("delimiter", Some('d'), Arg::Required),
    Spec::new("complement", None, Arg::Flag),
    Spec::new("no-partial", Some('n'), Arg::Flag),
    Spec::new("output-delimiter", Some('O'), Arg::Required),
    Spec::new("only-delimited", Some('s'), Arg::Flag),
    Spec::new("whitespace-delimited", Some('w'), Arg::Optional),
    Spec::new("zero-terminated", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
use std::io::{BufRead, Read};
fn parse_ranges(list: &str, mode: &str) -> Result<Vec<(usize, usize)>, String> {
    if list.is_empty() && mode == "fields" {
        return Err("fields are numbered from 1".into());
    }
    let number = |s: &str| match s.parse::<usize>() {
        Ok(0) => Err(if mode == "fields" {
            "fields are numbered from 1"
        } else {
            "byte/character positions are numbered from 1"
        }
        .to_owned()),
        Ok(n) => Ok(n),
        Err(_) if mode == "fields" => Err(format!("invalid field value ‘{s}’")),
        Err(_) => Err(format!("invalid range: ‘{s}’")),
    };
    let mut ranges = Vec::new();
    for part in list.split([',', ' ', '\t']) {
        let (lo, hi) = match part.split_once('-') {
            Some(("", "")) => return Err("invalid range with no endpoint: -".into()),
            Some((a, b)) => (
                if a.is_empty() { 1 } else { number(a)? },
                if b.is_empty() { usize::MAX } else { number(b)? },
            ),
            None => {
                let n = number(part)?;
                (n, n)
            }
        };
        if hi < lo {
            return Err("invalid decreasing range".into());
        }
        ranges.push((lo, hi))
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (lo, hi) in ranges {
        if let Some(last) = merged.last_mut().filter(|last| lo <= last.1) {
            last.1 = last.1.max(hi)
        } else {
            merged.push((lo, hi))
        }
    }
    Ok(merged)
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("cut");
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

    let (mut mode, mut delim, mut outsep, mut term) = ("", None, None, b'\n');
    let (mut invert, mut only, mut whole, mut blanks, mut trim) =
        (false, false, false, false, false);
    let mut ranges = Vec::new();
    for o in parsed.options {
        let s = o.value.and_then(|v| v.to_str()).unwrap_or("");
        match o.name {
            "fields" | "characters" | "bytes" | "blank-fields" => {
                if !mode.is_empty() {
                    return diag.usage("only one list may be specified", 1);
                }
                mode = if o.name == "blank-fields" {
                    blanks = true;
                    outsep = Some(b" ".as_slice());
                    "fields"
                } else {
                    o.name
                };
                ranges = match parse_ranges(s, mode) {
                    Ok(v) => v,
                    Err(e) => return diag.usage(e, 1),
                }
            }
            "delimiter" => {
                if s.chars().count() > 1 || s.is_empty() && o.value.unwrap().len() > 1 {
                    return diag.usage("the delimiter must be a single character", 1);
                }
                delim = Some(if o.value.unwrap().is_empty() {
                    b"\0"
                } else {
                    o.value.unwrap().as_encoded_bytes()
                })
            }
            "output-delimiter" => {
                outsep = Some(if o.value.unwrap().is_empty() {
                    b"\0"
                } else {
                    o.value.unwrap().as_encoded_bytes()
                })
            }
            "complement" => invert = true,
            "only-delimited" => only = true,
            "no-partial" => whole = true,
            "whitespace-delimited" => {
                blanks = true;
                trim = s == "trimmed";
                if o.value.is_some() && !trim {
                    return diag.usage("invalid whitespace mode", 1);
                }
            }
            "zero-terminated" => term = 0,
            _ => {}
        }
    }
    if mode.is_empty() {
        return diag.usage("you must specify a list of bytes, characters, or fields", 1);
    }
    if mode != "fields" && (delim.is_some() || blanks || only) {
        return diag.usage(
            "an input delimiter makes sense\n\tonly when operating on fields",
            1,
        );
    }
    if blanks && delim.is_some() {
        return diag.usage("only one delimiter may be specified", 1);
    }
    let delim = delim.unwrap_or(b"\t");
    let sep = outsep.unwrap_or(if mode == "fields" { delim } else { b"" });
    // A complemented list covering every field selects nothing on any row.
    let empty_selection = invert
        && ranges.first().is_some_and(|r| r.0 == 1)
        && ranges.last().is_some_and(|r| r.1 == usize::MAX)
        && ranges.windows(2).all(|w| w[0].1 + 1 == w[1].0);
    let selected = |n: usize| {
        let i = ranges.partition_point(|&(_, end)| end < n);
        (ranges.get(i).is_some_and(|&(start, _)| start <= n)) ^ invert
    };
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for file in files {
            let Some(mut input) = diag.input_result(file, bu_io::input(file), &mut failed) else {
                continue;
            };

            let combined = mode == "fields" && delim == [term];
            let mut row = Vec::new();
            loop {
                row.clear();
                let read = if combined {
                    input.read_to_end(&mut row)
                } else {
                    input.read_until(term, &mut row)
                };
                if !matches!(diag.input_result(file, read, &mut failed), Some(1..)) {
                    break;
                }
                if row.last() == Some(&term) {
                    row.pop();
                }
                let mut printed = false;
                if mode == "fields" {
                    let mut text = row.as_slice();
                    let mut fields = Vec::new();
                    if blanks {
                        let blank = |c: &u8| matches!(c, b' ' | b'\t');
                        if trim {
                            while text.first().is_some_and(blank) {
                                text = &text[1..]
                            }
                            while text.last().is_some_and(blank) {
                                text = &text[..text.len() - 1]
                            }
                        }
                        while let Some(i) = text.iter().position(blank) {
                            fields.push(&text[..i]);
                            text = &text[i..];
                            while text.first().is_some_and(blank) {
                                text = &text[1..]
                            }
                        }
                    } else {
                        while let Some(i) = text.windows(delim.len()).position(|w| w == delim) {
                            fields.push(&text[..i]);
                            text = &text[i + delim.len()..]
                        }
                    }
                    if fields.is_empty() {
                        if only {
                            continue;
                        }
                        out.write_all(text)?
                    } else {
                        fields.push(text);
                        for (i, field) in fields.iter().enumerate() {
                            if selected(i + 1) {
                                if printed {
                                    out.write_all(sep)?
                                }
                                out.write_all(field)?;
                                printed = true
                            }
                        }
                    }
                    if only && empty_selection {
                        continue;
                    }
                } else {
                    let mut pos = 0;
                    let mut index = 0;
                    let mut previous = false;
                    while pos < row.len() {
                        let size = if mode == "characters" || whole {
                            let n = match row[pos] {
                                0xc2..=0xdf => 2,
                                0xe0..=0xef => 3,
                                0xf0..=0xf4 => 4,
                                _ => 1,
                            };
                            if row
                                .get(pos..pos + n)
                                .is_some_and(|b| std::str::from_utf8(b).is_ok())
                            {
                                n
                            } else {
                                1
                            }
                        } else {
                            1
                        };
                        index += if mode == "characters" { 1 } else { size };
                        let take = selected(index);
                        if take {
                            if printed
                                && (!previous
                                    || (!invert
                                        && ranges
                                            .binary_search_by_key(&index, |&(start, _)| start)
                                            .is_ok()))
                            {
                                out.write_all(sep)?
                            }
                            out.write_all(&row[pos..pos + size])?;
                            printed = true
                        }
                        previous = take;
                        pos += size
                    }
                }
                out.write_all(&[term])?
            }
        }

        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
