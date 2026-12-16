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
fn main() -> ExitCode {
    let diag = Diagnostics("expand");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(arg) = args.first_mut() {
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
                tabs.push(o.value.unwrap().to_string_lossy());
            }
            "initial" => initial = true,
            _ => {}
        }
    }

    let stops = match bu_fmt::tabs::Stops::parse(&tabs.join(",")) {
        Ok(v) => v,
        Err(e) => return diag.error(e, 1),
    };
    let mut col = 0usize;
    let mut leading = true;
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

            let mut line = String::new();
            while input.read_line(&mut line)? != 0 {
                for c in line.chars() {
                    if c == '\n' {
                        writeln!(out)?;
                        col = 0;
                        leading = true;
                        continue;
                    }
                    if initial && !leading {
                        write!(out, "{c}")?;
                        continue;
                    }
                    if c == '\t' {
                        let next = stops.next(col).unwrap_or(col + 1);
                        write!(out, "{:width$}", "", width = next - col)?;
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
                    write!(out, "{c}")?
                }
                line.clear()
            }
        }

        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
