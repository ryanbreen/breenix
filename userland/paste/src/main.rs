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
fn main() -> ExitCode {
    let diag = Diagnostics("paste");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();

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
    let mut separators = vec![Some('\t')];
    for opt in parsed.options {
        match opt.name {
            "serial" => serial = true,
            "zero-terminated" => term = 0,
            "delimiters" => {
                separators.clear();
                let s = opt.value.unwrap().to_string_lossy();
                let mut chars = s.chars();
                while let Some(ch) = chars.next() {
                    separators.push(if ch != '\\' {
                        Some(ch)
                    } else {
                        match chars.next() {
                            Some('0') => None,
                            Some('t') => Some('\t'),
                            Some('n') => Some('\n'),
                            Some('b') => Some('\x08'),
                            Some('r') => Some('\r'),
                            Some('f') => Some('\x0c'),
                            Some('v') => Some('\x0b'),
                            Some(c) => Some(c),
                            None => {
                                return diag
                                    .error("delimiter list ends with an unescaped backslash", 1)
                            }
                        }
                    })
                }
                if separators.is_empty() {
                    separators.push(None)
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
                    format!("{}: {}", file.to_string_lossy(), bu_diag::file_error(&e)),
                    1,
                )
            }
        }
    }
    let result = bu_io::stdout(|out| {
        let mut line = Vec::new();
        let mut row = Vec::new();
        let sep = |row: &mut Vec<u8>, i: usize| {
            if let Some(ch) = separators[i % separators.len()] {
                row.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes())
            }
        };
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
