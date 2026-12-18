use super::*;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_sys::terminal::{set_window_size, window_size};
use std::{env, process::ExitCode};

const HELP: &str = "Usage: tset [OPTIONS] [TERM]
Set up the controlling terminal.
  -q, -     Only print the selected terminal type
  -I        Leave the terminal display alone
  -Q        Suppress control key reports
  -c, -w    Set modes or window dimensions (default both)
  -e KEY    Set erase, -i KEY sets interrupt, -k KEY sets line kill
  -m MAP    Map [TYPE:]TERM (serial speed tests unavailable)
  -r        Report type on standard error
  -s        Emit a shell assignment for TERM
  -V, --version  Print the release
  --help    Print usage
";
// terminfo(5), is2, then the margin reset. ncurses 6.5 tset sends these bytes
// for xterm types. See the hosts' bare case in tset's suite.
const XTERM_INIT: &[u8] = b"\x1b[!p\x1b[?3;4l\x1b[4l\x1b>\x1b[?69l\r";

const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
    Spec::new("query", Some('q'), Arg::Flag),
    Spec::new("quiet", Some('Q'), Arg::Flag),
    Spec::new("modes", Some('c'), Arg::Flag),
    Spec::new("window", Some('w'), Arg::Flag),
    Spec::new("no-init", Some('I'), Arg::Flag),
    Spec::new("report", Some('r'), Arg::Flag),
    Spec::new("shell", Some('s'), Arg::Flag),
    Spec::new("erase", Some('e'), Arg::Required),
    Spec::new("interrupt", Some('i'), Arg::Required),
    Spec::new("kill", Some('k'), Arg::Required),
    Spec::new("map", Some('m'), Arg::Required),
];

fn key(s: &[u8]) -> Option<u8> {
    match s {
        [b'^', b'?'] => Some(127),
        [b'^', c] => Some(c & 31),
        [c] => Some(*c),
        _ => None,
    }
}
pub fn tset_with_args(version: &str, argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("tset");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    let has = |name| parsed.options.iter().any(|o| o.name == name);
    if has("help") {
        return diag.report_help(HELP, 0);
    }
    if has("version") {
        return diag.report_version(version, 0);
    }
    let mut query = has("query");
    let mut explicit = None;
    for operand in parsed.operands {
        if operand == "-" {
            query = true
        } else if explicit.replace(operand.to_owned()).is_some() {
            return diag.usage("too many terminal names", 1);
        }
    }
    let mut mapped = explicit.is_some();
    let mut term = explicit
        .or_else(|| env::var_os("TERM"))
        .unwrap_or_else(|| "breenix".into());
    let mut keys = Vec::new();
    for o in &parsed.options {
        let Some(value) = o.value else { continue };
        if o.name == "map"
            || (!cfg!(any(target_os = "linux", target_os = "macos")) && value.to_str().is_none())
        {
            let Some(v) = value.to_str() else {
                let _ = std::io::stderr().lock().write_all(
                    &[
                        b"tset: invalid option value: ".as_slice(),
                        value.as_encoded_bytes(),
                        b"\n",
                    ]
                    .concat(),
                );
                return 1.into();
            };
            let (from, to) = v.split_once(':').unwrap_or(("", v));
            if from.contains(['<', '>', '=', '!', '@']) || to.is_empty() {
                return diag.error(format!("invalid mapping: {v}"), 1);
            }
            if !mapped && (from.is_empty() || from == term) {
                term = to.into();
                mapped = true
            }
        } else {
            let Some(value) = key(value.as_encoded_bytes()) else {
                return diag.usage(
                    format!(
                        "invalid control character: {}",
                        bu_diag::option_value(value)
                    ),
                    1,
                );
            };
            let index = match o.name {
                "erase" => cc::VERASE,
                "interrupt" => cc::VINTR,
                _ => cc::VKILL,
            };
            keys.push((index, value, o.name));
        }
    }
    let mut tty = match controlling_terminal() {
        Ok(tty) => tty,
        Err(e) => {
            let (status, reason) = terminal_error(e);
            return diag.error(reason, status);
        }
    };
    let fd = tty.as_fd();
    let mut attrs = match terminal_attributes(fd) {
        Ok(t) => t,
        Err(e) => return diag.error(format!("terminal attributes: {}", attribute_error(&e)), 1),
    };
    let Some(term) = term.to_str() else {
        let _ = std::io::stderr().lock().write_all(
            &[
                b"tset: unknown terminal type ".as_slice(),
                term.as_encoded_bytes(),
                b"\n",
            ]
            .concat(),
        );
        return 1.into();
    };
    let Some(entry) = entry(term) else {
        return diag.error(format!("unknown terminal type {term}"), 1);
    };
    if query {
        return diag.finish(bu_io::stdout(|out| writeln!(out, "{term}")), 0);
    }
    if !keys.is_empty() && (has("modes") || !has("window")) {
        for (index, value, name) in keys {
            if !has("quiet") && attrs.c_cc[index] != value {
                let name = match name {
                    "erase" => "Erase",
                    "interrupt" => "Interrupt",
                    _ => "Kill",
                };
                if value < 32 {
                    let ch = char::from(value + 64);
                    eprintln!("{name} set to control-{ch} (^{ch}).");
                } else {
                    eprintln!("{name} set to {}.", value.escape_ascii());
                }
            }
            attrs.c_cc[index] = value;
        }
        if let Err(e) = set_terminal_attributes(fd, TCSANOW, &attrs) {
            return diag.error(attribute_error(&e), 1);
        }
    }
    if has("window") || !has("modes") {
        let mut ws = window_size(fd).unwrap_or_default();
        if ws.ws_col == 0 || ws.ws_row == 0 {
            if ws.ws_col == 0 {
                ws.ws_col = 80
            }
            if ws.ws_row == 0 {
                ws.ws_row = entry.rows
            }
            if let Err(e) = set_window_size(fd, &ws) {
                return diag.error(attribute_error(&e), 1);
            }
        }
    }
    if !has("no-init") {
        let sent = if !cfg!(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "freebsd"
        )) {
            tty.write_all(entry.init)
        } else {
            // tset(1) sends the initialization strings to standard error.
            std::io::stderr()
                .lock()
                .write_all(if term.starts_with("xterm") {
                    XTERM_INIT
                } else {
                    entry.init
                })
        };
        if let Err(e) = sent {
            return diag.error(e, 1);
        }
    }
    if has("report") {
        eprintln!("Terminal type is {term}.")
    }
    diag.finish(
        bu_io::stdout(|out| {
            if has("shell") {
                if env::var_os("SHELL").is_some_and(|s| s.as_encoded_bytes().ends_with(b"csh")) {
                    writeln!(out, "set noglob;\nsetenv TERM {term};\nunset noglob;")?
                } else {
                    writeln!(out, "TERM={term};\nexport TERM;")?
                }
            }
            Ok(())
        }),
        0,
    )
}
