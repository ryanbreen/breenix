#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use std::io::Write;
use std::process::ExitCode;

const HELP: &str = "Usage: nproc [OPTION]...
Print the processor count available to this process.
      --all        Count installed processors regardless of process limits
      --ignore=N   Subtract N, keeping at least one processor
      --help       Show usage
      --version    Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("all", None, Arg::Flag),
    Spec::new("ignore", None, Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("nproc");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage(e, 1),
    };
    for option in &parsed.options {
        match option.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let operands = parsed.operands;
    if let Some(arg) = operands.first() {
        return diag.usage(
            format!(
                "extra operand {}",
                String::from_utf8(Style::Locale.quote_bytes(arg.as_encoded_bytes()))
                    .expect("locale quoting escapes invalid bytes")
            ),
            1,
        );
    }
    let mut all = false;
    let mut ignore = 0;
    for option in parsed.options {
        if let Some(value) = option.value {
            let text = value.as_encoded_bytes().trim_ascii_start();
            let digits = text.strip_prefix(b"+").unwrap_or(text);
            if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
                return diag.error(
                    format!(
                        "invalid number: {}",
                        String::from_utf8(Style::Locale.quote_bytes(value.as_encoded_bytes()))
                            .expect("locale quoting escapes invalid bytes")
                    ),
                    1,
                );
            }
            ignore = digits.iter().fold(0usize, |n, b| {
                n.saturating_mul(10).saturating_add(usize::from(b - b'0'))
            });
        } else {
            all = true;
        }
    }
    let mut count = bu_sys::processor_count(all);
    if !all {
        let limit = |key| {
            std::env::var(key)
                .ok()?
                .split(',')
                .next()?
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&n| n > 0)
        };
        if let Some(n) = limit("OMP_NUM_THREADS") {
            count = n;
        }
        if let Some(n) = limit("OMP_THREAD_LIMIT") {
            count = count.min(n);
        }
    }
    diag.finish(
        bu_io::stdout(|out| writeln!(out, "{}", count.saturating_sub(ignore).max(1))),
        0,
    )
}
