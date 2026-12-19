#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, process::ExitCode};
const HELP: &str = r#"Usage: fold [OPTION]... [FILE]...
Wrap lines at 80 screen columns.
  -b, --bytes  Count bytes    -c, --characters  Count characters
  -w, --width=N  Set the limit    -s, --spaces  Prefer breaks after blanks
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("bytes", Some('b'), Arg::Flag),
    Spec::new("characters", Some('c'), Arg::Flag),
    Spec::new("spaces", Some('s'), Arg::Flag),
    Spec::new("width", Some('w'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
use std::io::BufRead;
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("fold");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let mut args: Vec<_> = argv.skip(1).collect();
    for arg in args.iter_mut().take_while(|a| *a != "--") {
        if let Some(s) = arg.to_str().and_then(|s| s.strip_prefix('-')) {
            let flags = s.trim_end_matches(|c: char| c.is_ascii_digit());
            if !flags.is_empty() && flags.len() < s.len() && flags.chars().all(|c| "bs".contains(c))
            {
                *arg = format!("-{flags}w{}", &s[flags.len()..]).into();
                continue;
            }
        }
        if let Some(t) = arg
            .to_str()
            .and_then(|s| s.strip_prefix('-'))
            .filter(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        {
            *arg = format!("-w{t}").into()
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

    let mut width = 80;
    let mut mode = "columns";
    let mut spaces = false;
    for o in parsed.options {
        match o.name {
            "bytes" | "characters" => mode = o.name,
            "spaces" => spaces = true,
            "width" => {
                let s = o.value.unwrap().to_str().unwrap_or_default();
                width = match s.parse::<usize>() {
                    Ok(n) if n > 0 => n,
                    _ => {
                        return diag.error(
                            format!(
                                "invalid number of columns: ‘{}’",
                                bu_diag::option_value(o.value.unwrap())
                            ),
                            1,
                        )
                    }
                }
            }
            _ => {}
        }
    }
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for file in files {
            let Some(mut input) = diag.input_result(file, bu_io::input(file), &mut failed) else {
                continue;
            };
            let mut buf = Vec::new();
            while let Some(1..) =
                diag.input_result(file, input.read_until(b'\n', &mut buf), &mut failed)
            {
                let mut rest = buf.as_slice();
                while !rest.is_empty() {
                    let (mut pos, mut col, mut blank) = (0, 0usize, 0);
                    while pos < rest.len() {
                        let (ch, n) = {
                            let n = match rest[pos] {
                                0xc2..=0xdf => 2,
                                0xe0..=0xef => 3,
                                0xf0..=0xf4 => 4,
                                _ => 1,
                            };
                            rest.get(pos..pos + n)
                                .and_then(|b| std::str::from_utf8(b).ok())
                                .and_then(|s| s.chars().next())
                                .map_or(('\u{fffd}', 1), |c| (c, n))
                        };
                        if ch == '\n' {
                            pos += 1;
                            break;
                        }
                        col = if mode == "bytes" {
                            col + n
                        } else {
                            match ch {
                                '\t' => col + 8 - col % 8,
                                '\r' => 0,
                                '\x08' => col.saturating_sub(1),
                                _ if mode == "characters" => col + 1,
                                _ => col + bu_locale::wcwidth(ch).max(0) as usize,
                            }
                        };
                        if col > width && pos > 0 {
                            if spaces && blank > 0 {
                                pos = blank
                            }
                            break;
                        }
                        pos += n;
                        if matches!(ch, ' ' | '\t') {
                            blank = pos
                        }
                    }
                    out.write_all(&rest[..pos])?;
                    rest = &rest[pos..];
                    if !rest.is_empty() {
                        writeln!(out)?
                    }
                }
                buf.clear()
            }
        }

        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
