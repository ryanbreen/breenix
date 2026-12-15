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

fn main() -> ExitCode {
    let diag = Diagnostics("nproc");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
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
                Style::Locale.quote(&arg.to_string_lossy())
            ),
            1,
        );
    }
    let mut all = false;
    let mut ignore = 0;
    for option in parsed.options {
        if let Some(value) = option.value {
            let value = value.to_string_lossy();
            let Ok(n) = value.parse::<usize>() else {
                return diag.error(
                    format!("invalid number: {}", Style::Locale.quote(&value)),
                    1,
                );
            };
            ignore = n;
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
