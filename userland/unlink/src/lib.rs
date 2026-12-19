#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;

const HELP: &str = "Usage: unlink NAME
Remove the directory entry NAME.
      --help       Show usage
      --version    Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("unlink");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage_os(&e, 1),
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
    if let Some(arg) = operands.get(1) {
        return diag.usage(format!("extra operand {}", bu_quote::locale(arg)), 1);
    }
    match std::fs::remove_file(operands[0]) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let quote = |i: usize| bu_quote::diagnostic(operands[i]);
            let reason = bu_diag::file_error(&e);
            diag.error(format!("cannot unlink {}: {reason}", quote(0)), 1)
        }
    }
}
