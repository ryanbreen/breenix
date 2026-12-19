#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: comm [OPTION]... FILE1 FILE2
Compare two sorted inputs, one record at a time.
  -1  Hide left-only rows    -2  Hide right-only rows    -3  Hide matches
  --check-order  Stop at disorder    --nocheck-order  Trust input
  --output-delimiter=TEXT  Separate columns    --total  Append counts
  -z, --zero-terminated  Use NUL records
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("left", Some('1'), Arg::Flag),
    Spec::new("right", Some('2'), Arg::Flag),
    Spec::new("common", Some('3'), Arg::Flag),
    Spec::new("check-order", None, Arg::Flag),
    Spec::new("nocheck-order", None, Arg::Flag),
    Spec::new("output-delimiter", None, Arg::Required),
    Spec::new("total", None, Arg::Flag),
    Spec::new("zero-terminated", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
use std::{cmp::Ordering, io::BufRead};
fn compare(a: &[u8], b: &[u8]) -> Ordering {
    match (std::str::from_utf8(a), std::str::from_utf8(b)) {
        (Ok(a), Ok(b)) => bu_locale::collate(a, b),
        _ => a.cmp(b),
    }
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("comm");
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
    let [left, right] = parsed.operands.as_slice() else {
        return diag.usage(
            match parsed.operands.as_slice() {
                [] => "missing operand".to_owned(),
                [a] => format!(
                    "missing operand after ‘{}’",
                    a.to_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| bu_quote::diagnostic(a))
                ),
                [_, _, extra, ..] => format!(
                    "extra operand ‘{}’",
                    extra
                        .to_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| bu_quote::diagnostic(extra))
                ),
                _ => unreachable!(),
            },
            1,
        );
    };

    let mut show = [true; 3];
    let (mut total, mut term, mut check, mut delim) = (false, b'\n', None, None);
    for o in parsed.options {
        match o.name {
            "left" => show[0] = false,
            "right" => show[1] = false,
            "common" => show[2] = false,
            "total" => total = true,
            "zero-terminated" => term = 0,
            "check-order" | "nocheck-order" => check = Some(o.name == "check-order"),
            "output-delimiter" => {
                let s = o.value.unwrap().as_encoded_bytes();
                if delim.is_some_and(|d| d != s) {
                    return diag.error("multiple output delimiters specified", 1);
                }
                delim = Some(s)
            }
            _ => {}
        }
    }
    let sep = match delim {
        Some([]) => b"\0",
        Some(s) => s,
        None => b"\t",
    };
    let mut inputs = Vec::new();
    let second = usize::from(*left != "-" || *right != "-");
    for f in [left, right].into_iter().take(second + 1) {
        match bu_io::input(f) {
            Ok(reader) => inputs.push(reader.split(term)),
            Err(e) => {
                return diag.error(
                    format!("{}: {}", bu_diag::input_name(f), bu_diag::file_error(&e)),
                    1,
                )
            }
        }
    }
    let mut warned = [false; 2];
    let result = bu_io::stdout(|out| {
        let mut counts = [0usize; 3];
        let mut rows = [
            inputs[0].next().transpose()?,
            inputs[second].next().transpose()?,
        ];
        let mut unpaired = false;
        loop {
            let (column, row) = match (&rows[0], &rows[1]) {
                (None, None) => break,
                (Some(a), None) => (0, a),
                (None, Some(b)) => (1, b),
                (Some(a), Some(b)) => match compare(a, b) {
                    Ordering::Less => (0, a),
                    Ordering::Greater => (1, b),
                    Ordering::Equal => (2, a),
                },
            };
            counts[column] += 1;
            unpaired |= column != 2;
            if show[column] {
                for _ in show[..column].iter().filter(|&&enabled| enabled) {
                    out.write_all(sep)?
                }
                out.write_all(row)?;
                out.write_all(&[term])?
            }
            let mut next_rows = [None, None];
            for (i, slot) in next_rows.iter_mut().enumerate() {
                if column != 2 && column != i {
                    continue;
                }
                *slot = inputs[i * second].next().transpose()?;
            }
            unpaired |= column == 2 && next_rows[0].is_some() != next_rows[1].is_some();
            for (i, next) in next_rows.into_iter().enumerate() {
                if column != 2 && column != i {
                    continue;
                }
                if check.unwrap_or(unpaired)
                    && !warned[i]
                    && rows[i]
                        .as_ref()
                        .zip(next.as_ref())
                        .is_some_and(|(a, b)| compare(a, b).is_gt())
                {
                    diag.error(format!("file {} is not in sorted order", i + 1), 1);
                    warned[i] = true;
                    if check == Some(true) {
                        return Ok(());
                    }
                }
                rows[i] = next
            }
        }
        if total {
            for count in counts {
                write!(out, "{count}")?;
                out.write_all(sep)?
            }
            out.write_all(b"total")?;
            out.write_all(&[term])?
        }
        Ok(())
    });
    let failed = warned.contains(&true);
    if failed && check.is_none() {
        diag.error("input is not in sorted order", 1);
    }
    diag.finish(result, u8::from(failed))
}
