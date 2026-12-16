use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: unexpand [OPTION]... [FILE]...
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
fn main() -> ExitCode {
    let diag = Diagnostics("unexpand");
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
            args.insert(0, "--first-only".into());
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
    let mut first_only = false;
    let mut all = false;
    for o in parsed.options {
        match o.name {
            "tabs" => {
                tabs.push(o.value.unwrap().to_string_lossy());
                all = true;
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
                let mut chars = line.chars().peekable();
                while let Some(c) = chars.next() {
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
                    if matches!(c, ' ' | '\t') {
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
                            if !matches!(chars.peek(), Some(' ' | '\t')) {
                                break;
                            }
                            blank = chars.next().unwrap()
                        }
                        let mut pos = start;
                        if leading || count > 1 || c == '\t' {
                            while let Some(next) = stops.next(pos).filter(|&n| n <= col) {
                                out.write_all(b"\t")?;
                                pos = next
                            }
                        }
                        write!(out, "{:width$}", "", width = col - pos)?;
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
