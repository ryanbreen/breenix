#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = "Usage: tee [OPTION]... [FILE]...
Copy input to stdout and each named file.
  -a --append  Keep existing bytes   -i --ignore-interrupts  Ignore SIGINT
  -p  Continue after broken pipes
  --output-error[=MODE]  warn, warn-nopipe, exit or exit-nopipe
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("append", Some('a'), Arg::Flag),
    Spec::new("ignore-interrupts", Some('i'), Arg::Flag),
    Spec::new("", Some('p'), Arg::Flag),
    Spec::new("output-error", None, Arg::Optional),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let name = "tee";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();

    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.report_help(HELP, 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let files = parsed.operands;

    use bu_sys::signal::{sigaction, Sigaction, SIGINT, SIGPIPE};
    use std::io::{self, Read, Write};
    let mut append = false;
    let mut mode = "";
    for o in parsed.options {
        match o.name {
            "append" => append = true,
            "ignore-interrupts" => {
                if let Err(e) = sigaction(SIGINT, Some(&Sigaction::ignore()), None) {
                    return diag.error(e, 1);
                }
            }
            "" | "output-error" => {
                mode = o.value.map_or("warn-nopipe", |v| v.to_str().unwrap_or(""));
                if !matches!(mode, "warn" | "warn-nopipe" | "exit" | "exit-nopipe") {
                    return diag
                        .usage(format!("invalid argument ‘{}’ for ‘--output-error’\nValid arguments are:\n  - ‘warn’\n  - ‘warn-nopipe’\n  - ‘exit’\n  - ‘exit-nopipe’",bu_diag::option_value(o.value.unwrap())), 1);
                }
                if let Err(e) = sigaction(SIGPIPE, Some(&Sigaction::ignore()), None) {
                    return diag.error(e, 1);
                }
            }
            _ => {}
        }
    }
    let mut outputs: Vec<(String, Box<dyn Write>)> =
        vec![("standard output".into(), Box::new(bu_sys::Stdout))];
    let mut status = ExitCode::SUCCESS;
    for file in files {
        let label = bu_diag::input_name(file);
        match std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(file)
        {
            Ok(f) => outputs.push((label, Box::new(f))),
            Err(e) => {
                status = diag.error(format!("{label}: {}", bu_diag::file_error(&e)), 1);
                if mode.starts_with("exit") {
                    return status;
                }
            }
        }
    }
    let mut input = io::stdin().lock();
    let mut buf = [0; 32768];
    while !outputs.is_empty() {
        let n = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return diag.error(e, 1),
        };
        let mut i = 0;
        while i < outputs.len() {
            if let Err(e) = outputs[i].1.write_all(&buf[..n]) {
                let (label, _) = outputs.remove(i);
                if e.kind() != io::ErrorKind::BrokenPipe || !mode.ends_with("nopipe") {
                    status = diag.error(format!("{label}: {}", bu_diag::file_error(&e)), 1);
                    if mode.starts_with("exit") {
                        return status;
                    }
                }
            } else {
                i += 1
            }
        }
    }
    status
}
