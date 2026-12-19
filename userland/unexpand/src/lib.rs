#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: unexpand [OPTION]... [FILE]...
  -LIST sets comma-separated stops without enabling interior conversion.
Compress leading blanks into tabs.
  -a, --all  Include interior blanks
  --first-only  Restrict conversion to indentation
  -t, --tabs=LIST  Set spacing or ascending stops. End with /N for
                   multiples of N or +N to repeat from the last stop.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("tabs", Some('t'), Arg::Required),
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("first-only", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
use std::io::BufRead;
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("unexpand");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let mut args: Vec<_> = argv.skip(1).collect();
    let mut implicit_all = false;
    let mut value = false;
    for arg in &mut args {
        if value {
            value = false;
            continue;
        }
        if arg == "--" {
            break;
        }
        let Some(s) = arg.to_str() else { continue };
        if let Some(t) = s
            .strip_prefix('-')
            .filter(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        {
            *arg = format!("-t{t}").into();
        } else if s
            .strip_prefix("--")
            .is_some_and(|w| matches!(bu_opt::long_option(OPTIONS, w.as_bytes()), Ok(("tabs", _))))
            || s.strip_prefix('-')
                .is_some_and(|w| w.trim_start_matches('a').starts_with('t'))
        {
            implicit_all = true;
            value = s.ends_with('t') || (s.starts_with("--") && !s.contains('='));
        }
    }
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

    let mut tabs = Vec::new();
    let mut first_only = false;
    let mut all = implicit_all;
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
            "all" => all = true,
            "first-only" => first_only = true,
            _ => {}
        }
    }
    let initial = !all || first_only;
    let stops = match bu_fmt::tabs::Stops::parse(&tabs.join(",")) {
        Ok(v) => v,
        Err(e) => return diag.error(e, 1),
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
            loop {
                line.clear();
                let Some(1..) =
                    diag.input_result(file, input.read_until(b'\n', &mut line), &mut failed)
                else {
                    break;
                };
                let mut chars = bu_locale::units(&line).peekable();
                while let Some((c, bytes)) = chars.next() {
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
                    if matches!(c, ' ' | '\t') {
                        if stops.next(col).is_none() {
                            out.write_all(bytes)?;
                            col += 1;
                            continue;
                        }
                        let start = col;
                        let mut blank = c;
                        let mut count = 0;
                        loop {
                            count += 1;
                            col = if blank == '\t' {
                                stops.next(col).unwrap_or(col + 1)
                            } else {
                                col + 1
                            };
                            if stops.next(col).is_none()
                                || !matches!(chars.peek(), Some((' ' | '\t', _)))
                            {
                                break;
                            }
                            blank = chars.next().unwrap().0
                        }
                        let mut pos = start;
                        if leading || count > 1 || c == '\t' {
                            while let Some(next) = stops.next(pos).filter(|&n| n <= col) {
                                out.write_all(b"\t")?;
                                pos = next
                            }
                        }
                        bu_io::pad(out, b' ', col - pos)?;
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
            }
        }

        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
