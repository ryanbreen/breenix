use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: tac [OPTION]... [FILE]...
Write records in reverse order within each input.
  -b, --before  Keep the separator with the following text
  -s, --separator=TEXT  Split on TEXT (empty means NUL)
  -r, --regex  Interpret TEXT as a basic regular expression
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
fn main() -> ExitCode {
    let diag = Diagnostics("tac");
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

    let mut before = false;
    let mut regex = false;
    let mut sep = "\n";
    for o in parsed.options {
        match o.name {
            "before" => before = true,
            "regex" => regex = true,
            "separator" => sep = o.value.unwrap().to_str().unwrap_or_default(),
            _ => {}
        }
    }
    let pattern = if regex && !sep.is_empty() {
        match bu_sys::BasicPattern::compile(sep) {
            Ok(p) => Some(p),
            Err(e) => return diag.error(e, 1),
        }
    } else {
        None
    };
    let delimiter = if sep.is_empty() {
        b"\0".as_slice()
    } else {
        sep.as_bytes()
    };
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for file in files {
            let mut input = match bu_io::input(file) {
                Ok(f) => f,
                Err(e) => {
                    diag.error(
                        format!("{}: {}", file.to_string_lossy(), bu_diag::file_error(&e)),
                        1,
                    );
                    failed = true;
                    continue;
                }
            };
            let mut data = Vec::new();
            input.read_to_end(&mut data)?;
            let mut end = data.len();
            if let Some(pattern) = &pattern {
                // Record overlapping matches so the rightmost separator wins.
                let mut matches = Vec::new();
                let mut from = 0;
                while let Some(m) = pattern.find(&data, from)? {
                    from = m.start + 1;
                    if !m.is_empty() {
                        matches.push(m)
                    }
                }
                let mut limit = end;
                for m in matches.into_iter().rev() {
                    if m.end > limit {
                        continue;
                    }
                    limit = m.start;
                    let start = if before { m.start } else { m.end };
                    out.write_all(&data[start..end])?;
                    end = start
                }
            } else {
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
            }
            out.write_all(&data[..end])?
        }

        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
