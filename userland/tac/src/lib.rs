#![forbid(unsafe_code)]
mod regex;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: tac [OPTION]... [FILE]...
Write records in reverse order within each input.
  -b, --before  Keep the separator with the following text
  -s, --separator=TEXT  Split on TEXT (empty means NUL)
  -r, --regex  Interpret TEXT as a regular expression
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("before", Some('b'), Arg::Flag),
    Spec::new("regex", Some('r'), Arg::Flag),
    Spec::new("separator", Some('s'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
use std::io::Read;
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("tac");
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
            "help" => return diag.report_help(HELP, 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let mut files = parsed.operands;
    if files.is_empty() {
        files.push(std::ffi::OsStr::new("-"))
    }

    let mut before = false;
    let mut regex = false;
    let mut sep = b"\n".as_slice();
    for o in parsed.options {
        match o.name {
            "before" => before = true,
            "regex" => regex = true,
            "separator" => sep = o.value.unwrap().as_encoded_bytes(),
            _ => {}
        }
    }
    let mut pattern = if regex {
        if sep.is_empty() {
            return diag.error("separator cannot be empty", 1);
        }
        match bu_regex::Separator::new(sep) {
            Ok(p) => Some(p),
            Err(e) => return diag.error(e, 1),
        }
    } else {
        None
    };
    let delimiter = if sep.is_empty() {
        b"\0".as_slice()
    } else {
        sep
    };
    let mut failed = false;
    let result = bu_diag::stdout(|out| {
        for file in files {
            let open_error = |e: &std::io::Error| {
                failed = true;
                diag.error(
                    format_args!(
                        "failed to open {} for reading: {}",
                        bu_quote::diagnostic(file),
                        bu_diag::file_error(e)
                    ),
                    1,
                );
            };
            if let Some(pattern) = &mut pattern {
                let Ok(input) = regex::open(file).inspect_err(open_error) else {
                    continue;
                };
                let result = regex::run(input, file == "-", pattern, before, out);
                if result.as_ref().is_err_and(bu_diag::is_write_error) {
                    return result;
                }
                diag.input_result(file, result, &mut failed);
                continue;
            }
            let Ok(mut input) = bu_io::input(file).inspect_err(open_error) else {
                continue;
            };
            let mut data = Vec::new();
            if diag
                .input_result(file, input.read_to_end(&mut data), &mut failed)
                .is_none()
            {
                continue;
            }
            let mut end = data.len();
            let mut limit = end;
            while let Some(pos) = data[..limit]
                .windows(delimiter.len())
                .rposition(|w| w == delimiter)
            {
                let start = if before { pos } else { pos + delimiter.len() };
                out.write_all(&data[start..end])?;
                end = start;
                limit = pos
            }
            out.write_all(&data[..end])?
        }

        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
