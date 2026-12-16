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
use std::io::BufRead;
fn main() -> ExitCode {
    let diag = Diagnostics("rev");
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
                let text = line.strip_suffix('\n').unwrap_or(&line);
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
