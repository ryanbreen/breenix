#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use std::io::Write;
use std::process::ExitCode;

const HELP: &str = "Usage: tty [OPTION]...
Identify the terminal attached to standard input.
  -s, --silent, --quiet   Return only the status
      --help       Show usage
      --version    Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("silent", Some('s'), Arg::Flag),
    Spec::new("quiet", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("tty");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage(e, 2),
    };
    for option in &parsed.options {
        match option.name {
            "help" => return diag.report_help(HELP, 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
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
            2,
        );
    }
    let terminal = bu_sys::isatty_fd(0);
    let status = u8::from(!terminal);
    if !parsed.options.is_empty() {
        return status.into();
    }
    let line = if terminal {
        match bu_sys::identity::session::terminal_name(0) {
            Some(name) => [
                b"/dev/".as_slice(),
                std::ffi::OsStr::new(&name).as_encoded_bytes(),
            ]
            .concat(),
            None => return diag.error("cannot determine terminal name", 4),
        }
    } else {
        b"not a tty".to_vec()
    };
    match bu_io::stdout(|out| out.write_all(&line).and_then(|()| writeln!(out))) {
        Ok(()) => status.into(),
        Err(e) => diag.error(format!("write error: {e}"), 3),
    }
}
