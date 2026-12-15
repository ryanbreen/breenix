use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use std::process::ExitCode;

const HELP: &str = "Usage: link FILE NAME
Create NAME as another hard link to FILE.
      --help       Show usage
      --version    Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn main() -> ExitCode {
    let diag = Diagnostics("link");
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
    if operands.is_empty() {
        return diag.usage("missing operand", 1);
    }
    if operands.len() == 1 {
        return diag.usage(
            format!(
                "missing operand after {}",
                Style::Locale.quote(&operands[0].to_string_lossy())
            ),
            1,
        );
    }
    if let Some(arg) = operands.get(2) {
        return diag.usage(
            format!(
                "extra operand {}",
                Style::Locale.quote(&arg.to_string_lossy())
            ),
            1,
        );
    }
    match std::fs::hard_link(operands[0], operands[1]) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let quote = |i: usize| Style::ShellAlways.quote(&operands[i].to_string_lossy());
            let message = e.to_string();
            let reason = message.split(" (os error").next().unwrap();
            diag.error(
                format!("cannot create link {} to {}: {reason}", quote(1), quote(0)),
                1,
            )
        }
    }
}
