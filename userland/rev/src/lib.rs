#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: rev [OPTION]... [FILE]...
Reverse the characters on each line. Use - for standard input.
  -h  Show usage    -V  Show release
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
use std::{
    io::{self, BufRead},
    os::unix::ffi::OsStrExt,
};
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("rev");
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
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for file in files {
            // rev prints the native name verbatim, including spaces.
            let mut report = |action: &str, error: &io::Error| {
                failed = true;
                let mut err = io::stderr().lock();
                let _ = write!(err, "rev: {action} ")
                    .and_then(|()| err.write_all(file.as_bytes()))
                    .and_then(|()| writeln!(err, ": {}", bu_diag::file_error(error)));
            };
            let Ok(mut input) = bu_io::input(file).inspect_err(|e| report("cannot open", e)) else {
                continue;
            };
            let mut line = Vec::new();
            let mut number = 0;
            while let Ok(1..) = input
                .read_until(b'\n', &mut line)
                .inspect_err(|e| report("cannot read", e))
            {
                let Ok(record) = std::str::from_utf8(&line) else {
                    failed = true;
                    let mut err = io::stderr().lock();
                    err.write_all(b"rev: ")?;
                    err.write_all(if file == "-" {
                        b"stdin"
                    } else {
                        file.as_bytes()
                    })?;
                    writeln!(
                        err,
                        ": {number}: Invalid or incomplete multibyte or wide character"
                    )?;
                    break;
                };
                number += 1;
                let text = record.strip_suffix('\n').unwrap_or(record);
                for ch in text.chars().rev() {
                    write!(out, "{ch}")?
                }
                if text.len() != line.len() {
                    writeln!(out)?
                }
                line.clear()
            }
        }

        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
