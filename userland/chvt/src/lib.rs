//! chvt(1) and fgconsole(1). Both address the console independently of stdio.
#![forbid(unsafe_code)]
use bu_diag::{file_error, Diagnostics};
use bu_opt::{Arg, Spec};
use bu_sys::console;
use bu_vt as vt;
use std::{
    ffi::OsStr,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("next-available", Some('n'), Arg::Flag),
    Spec::new("console", Some('C'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

const SWITCH: &str = "Usage: chvt [OPTION]... N
Switch to virtual terminal N and wait until it is active.
";
const QUERY: &str = "Usage: fgconsole [OPTION]...
Print the foreground virtual terminal number.
  -n, --next-available  Print the first free number instead
";
const COMMON: &str = "  -C, --console=DEV     Send requests to DEV
  -h, --help            Show this usage summary
  -V, --version         Show the release
";

fn error(name: &str, prefix: &[u8], value: &OsStr, suffix: &[u8]) -> ExitCode {
    let mut err = io::stderr().lock();
    let _ = err.write_all(
        &[
            name.as_bytes(),
            b": ",
            prefix,
            value.as_bytes(),
            suffix,
            b"\n",
        ]
        .concat(),
    );
    ExitCode::FAILURE
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("chvt", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let query = name == "fgconsole";
    let args: Vec<_> = argv.skip(1).collect();
    let options = if query { OPTIONS } else { &OPTIONS[1..] };
    let parsed = match bu_opt::getopt_native(options, &args) {
        Ok(parsed) => parsed,
        // The reference fgconsole follows the diagnostic with its usage on
        // stderr and exits 64 (fgconsole case bad-option).
        Err(e) if query => {
            let usage = [QUERY, COMMON].concat();
            let text = [name.as_bytes(), b": ", e.as_bytes(), b"\n", usage.as_bytes()];
            let _ = io::stderr().lock().write_all(&text.concat());
            return ExitCode::from(64);
        }
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut device = None;
    let mut next = false;
    for option in parsed.options {
        match option.name {
            "console" => device = option.value,
            "next-available" => next = true,
            "help" => {
                return diag.report_help(&[if query { QUERY } else { SWITCH }, COMMON].concat(), 0)
            }
            "version" => return diag.report_version(version, 0),
            _ => unreachable!(),
        }
    }
    let number = match (query, parsed.operands.as_slice()) {
        (true, []) => None,
        (true, [word, ..]) => return error(name, b"unexpected operand: ", word, b""),
        (false, [word]) => match word.to_str().and_then(|s| s.parse::<u64>().ok()) {
            Some(n) if n > 0 => Some(n),
            _ => return error(name, b"invalid terminal number: ", word, b""),
        },
        _ => return diag.usage("expected one terminal number", 1),
    };

    // Select the console once, before VT_ACTIVATE, so an interrupted wait
    // cannot switch twice.
    let (path, fd) = match vt::locate(device, false) {
        Ok(found) => found,
        Err(missing) => missing.exit(),
    };
    let failure = |e: io::Error| {
        let reason = if e.raw_os_error() == Some(bu_sys::errno::ENOTTY) {
            "Not a terminal".to_owned()
        } else {
            file_error(&e)
        };
        error(name, b"", path, format!(": {reason}").as_bytes())
    };
    if let Some(n) = number {
        let switched = console::activate(&fd, n).and_then(|()| console::wait_active(&fd, n));
        return switched.map_or_else(failure, |()| ExitCode::SUCCESS);
    }
    let result = if next {
        console::free(&fd).map(|n| (n > 0).then_some(n))
    } else {
        console::state(&fd).map(|s| Some(i32::from(s.active)))
    };
    match result {
        Ok(Some(n)) => diag.finish(bu_diag::stdout(|out| writeln!(out, "{n}")), 0),
        Ok(None) => diag.error("no free virtual terminal", 1),
        Err(e) => failure(e),
    }
}
