#![forbid(unsafe_code)]
use bu_bytes::ByteSlice;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: paste [OPTION]... [FILE]...
Combine successive records from each input into a row.
  -d, --delimiters=LIST  Cycle separators (\0 omits one)
  -s, --serial  Make one row per file
  -z, --zero-terminated  Use NUL instead of newline
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("delimiters", Some('d'), Arg::Required),
    Spec::new("serial", Some('s'), Arg::Flag),
    Spec::new("zero-terminated", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
use std::io::BufRead;
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("paste");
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

    let mut serial = false;
    let mut term = b'\n';
    let mut separators: Vec<&[u8]> = vec![b"\t"];
    for opt in parsed.options {
        match opt.name {
            "serial" => serial = true,
            "zero-terminated" => term = 0,
            "delimiters" => {
                separators.clear();
                let bytes = opt.value.unwrap().as_encoded_bytes();
                let mut chars = bytes.unit_indices().map(|(i, u)| &bytes[i..i + u.width()]);
                while let Some(ch) = chars.next() {
                    separators.push(if ch != b"\\" {
                        ch
                    } else {
                        match chars.next() {
                            Some(b"0") => b"",
                            Some(b"t") => b"\t",
                            Some(b"n") => b"\n",
                            Some(b"b") => b"\x08",
                            Some(b"r") => b"\r",
                            Some(b"f") => b"\x0c",
                            Some(b"v") => b"\x0b",
                            Some(c) => c,
                            None => {
                                return diag
                                    .error("delimiter list ends with an unescaped backslash", 1)
                            }
                        }
                    })
                }
                if separators.is_empty() {
                    separators.push(b"")
                }
            }
            _ => {}
        }
    }
    let mut failed = false;
    let mut inputs = Vec::new();
    let mut stdin = None;
    let mut slots = Vec::new();
    for file in files.iter().copied().filter(|_| !serial) {
        let index = inputs.len();
        if file == "-" {
            if let Some(slot) = stdin {
                slots.push(slot);
                continue;
            }
            stdin = Some(index);
        }
        match bu_io::input(file) {
            Ok(f) => {
                inputs.push(f);
                slots.push(index);
            }
            Err(e) => {
                return diag.error(
                    format!("{}: {}", bu_diag::input_name(file), bu_diag::file_error(&e)),
                    1,
                )
            }
        }
    }
    let result = bu_io::stdout(|out| {
        let mut line = Vec::new();
        let mut row = Vec::new();
        let sep =
            |row: &mut Vec<u8>, i: usize| row.extend_from_slice(separators[i % separators.len()]);
        if serial {
            'files: for file in files {
                let Some(input) = diag.input_result(file, bu_io::input(file), &mut failed) else {
                    continue;
                };
                for (i, line) in input.split(term).enumerate() {
                    let Some(line) = diag.input_result(file, line, &mut failed) else {
                        if i > 0 {
                            out.write_all(&[term])?;
                        }
                        continue 'files;
                    };
                    row.clear();
                    if i > 0 {
                        sep(&mut row, i - 1)
                    }
                    out.write_all(&row)?;
                    out.write_all(&line)?
                }
                out.write_all(&[term])?
            }
        } else {
            loop {
                row.clear();
                let mut any = false;
                for (i, &index) in slots.iter().enumerate() {
                    let input = &mut inputs[index];
                    if i > 0 {
                        sep(&mut row, i - 1)
                    }
                    line.clear();
                    if input.read_until(term, &mut line)? != 0 {
                        any = true;
                        row.extend_from_slice(line.strip_suffix(&[term]).unwrap_or(&line))
                    }
                }
                if !any {
                    break;
                }
                row.push(term);
                out.write_all(&row)?
            }
        }
        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
