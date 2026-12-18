#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: expand [OPTION]... [FILE]...
Replace tabs with spaces.
  -i, --initial  Stop at the first nonblank
  -t, --tabs=LIST  Set spacing or ascending stops. End with /N for
                   multiples of N or +N to repeat from the last stop.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("tabs", Some('t'), Arg::Required),
    Spec::new("initial", Some('i'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
use std::io::BufRead;
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("expand");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let mut args: Vec<_> = argv.skip(1).collect();
    for arg in args.iter_mut().take_while(|a| *a != "--") {
        if let Some(t) = arg
            .to_str()
            .and_then(|s| s.strip_prefix('-'))
            .filter(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        {
            *arg = format!("-t{t}").into();
        }
    }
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

    let mut tabs = Vec::new();
    let mut initial = false;

    for o in parsed.options {
        match o.name {
            "tabs" => {
                let value = o.value.unwrap();
                let Some(text) = value.to_str() else {
                    return diag.error(
                        format!(
                            "tab size contains invalid character(s): ‘{}’",
                            bu_diag::option_value(value)
                        ),
                        1,
                    );
                };
                tabs.push(text);
            }
            "initial" => initial = true,
            _ => {}
        }
    }

    let stops = match bu_fmt::tabs::Stops::parse(&tabs.join(",")) {
        Ok(v) => v,
        Err(e) => {
            return diag.error(
                e.replacen(
                    "invalid tab size:",
                    "tab size contains invalid character(s):",
                    1,
                ),
                1,
            )
        }
    };
    let mut col = 0usize;
    let mut leading = true;
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for file in files {
            let Some(mut input) = diag.input_result(file, bu_io::input(file), &mut failed) else {
                continue;
            };

            let mut line = Vec::new();
            while let Some(1..) =
                diag.input_result(file, input.read_until(b'\n', &mut line), &mut failed)
            {
                for (c, bytes) in bu_locale::units(&line) {
                    if c == '\n' {
                        writeln!(out)?;
                        col = 0;
                        leading = true;
                        continue;
                    }
                    if initial && !leading {
                        out.write_all(bytes)?;
                        continue;
                    }
                    if c == '\t' {
                        let next = stops.next(col).unwrap_or(col + 1);
                        bu_io::pad(out, b' ', next - col)?;
                        col = next;
                        continue;
                    }
                    if c != ' ' {
                        leading = false
                    }
                    if c == '\x08' {
                        col = col.saturating_sub(1)
                    } else {
                        col += bu_locale::wcwidth(c).max(0) as usize
                    }
                    out.write_all(bytes)?
                }
                line.clear()
            }
        }

        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
