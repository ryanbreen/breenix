mod modes;

use bu_diag::{file_error, Diagnostics};
use bu_quote::locale;
use libbreenix::{error::Error, termios::*, Errno, Fd};
use std::{
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    process::ExitCode,
};

const HELP: &str = "Usage: stty [-F DEVICE] [-a | -g | SETTING ...]
Inspect or update a terminal. With no settings, show deviations from sane.
  -a, --all          List flags, characters, speeds and geometry
  -g, --save         Print a setting that restores the current modes
  -F, --file DEVICE  Use this terminal in place of standard input
      --help         Show this guide
      --version      Show the release
Use size or speed to query, rows N or cols N to resize, or a numeric
baud rate. Prefix a flag with - to clear it. Character settings take
a byte, ^ notation, a number, or undef. Common groups include sane,
raw, cooked, cbreak, crt, dec, ek, parity, pass8, litout, nl and tabs.
";

struct Failure(String, bool);
fn usage(msg: String) -> Failure {
    Failure(msg, true)
}
fn error(msg: impl Into<String>) -> Failure {
    Failure(msg.into(), false)
}
fn invalid(value: &OsStr) -> Failure {
    usage(format!("invalid argument {}", locale(value)))
}
type Result<T> = std::result::Result<T, Failure>;

fn number(arg: &OsStr, max: u32) -> Result<u32> {
    let text = arg.to_str().unwrap_or("");
    let (digits, radix) =
        if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            (hex, 16)
        } else if text.starts_with('0') {
            (text, 8)
        } else {
            (text, 10)
        };
    let parsed = u64::from_str_radix(digits, radix);
    match parsed {
        Ok(n) if n <= u64::from(max) => Ok(n as u32),
        other => {
            let overflow = other.is_ok()
                || other.is_err_and(|e| *e.kind() == std::num::IntErrorKind::PosOverflow);
            let suffix = if overflow {
                ": Value too large for defined data type"
            } else {
                ""
            };
            Err(error(format!(
                "invalid integer argument: {}{suffix}",
                locale(arg)
            )))
        }
    }
}
fn character(value: &OsStr) -> Result<u8> {
    Ok(match value.as_bytes() {
        b"undef" | b"^-" => 0,
        b"^?" => 127,
        [b'^', c] => c & 31,
        [c] => *c,
        _ => number(value, 255)? as u8,
    })
}

#[derive(Default)]
struct Options<'a> {
    all: bool,
    save: bool,
    device: Option<&'a OsStr>,
    settings: Vec<(&'a OsStr, Option<&'a OsStr>)>,
}
fn parse(args: &[OsString]) -> Result<Options<'_>> {
    let mut o = Options::default();
    let mut iter = args.iter().map(OsString::as_os_str);
    let mut options = true;
    while let Some(arg) = iter.next() {
        let bytes = arg.as_bytes();
        if options {
            if bytes == b"--" {
                options = false;
                continue;
            }
            if bytes == b"--all" {
                o.all = true;
                continue;
            }
            if bytes == b"--save" {
                o.save = true;
                continue;
            }
            if let Some(flags) = bytes
                .strip_prefix(b"-")
                .filter(|f| !f.is_empty() && f.iter().all(|b| matches!(b, b'a' | b'g')))
            {
                o.all |= flags.contains(&b'a');
                o.save |= flags.contains(&b'g');
                continue;
            }
            let path = if matches!(bytes, b"-F" | b"--file") {
                Some(iter.next().ok_or_else(|| invalid(arg))?)
            } else {
                bytes
                    .strip_prefix(b"-F")
                    .or_else(|| bytes.strip_prefix(b"--file="))
                    .map(OsStr::from_bytes)
            };
            if let Some(path) = path {
                if o.device.replace(path).is_some() {
                    return Err(error("only one device may be specified"));
                }
                continue;
            }
        }
        let takes_value = matches!(
            bytes,
            b"rows" | b"cols" | b"columns" | b"line" | b"ispeed" | b"ospeed"
        ) || modes::CHARS.iter().any(|&(name, _, _)| arg == name);
        let value = if takes_value {
            Some(
                iter.next()
                    .ok_or_else(|| usage(format!("missing argument to {}", locale(arg))))?,
            )
        } else {
            None
        };
        o.settings.push((arg, value));
    }
    if o.all && o.save {
        return Err(error(
            "the options for verbose and stty-readable output styles are\nmutually exclusive",
        ));
    }
    if (o.all || o.save) && !o.settings.is_empty() {
        return Err(error(
            "when specifying an output style, modes may not be set",
        ));
    }
    Ok(o)
}

fn run(o: Options<'_>) -> Result<String> {
    let device = o
        .device
        .map(|path| {
            OpenOptions::new()
                .read(true)
                .custom_flags(libbreenix::pty::O_NOCTTY | bu_sys::O_NONBLOCK as i32)
                .open(path)
                .map_err(|e| error(format!("{}: {}", bu_diag::input_name(path), file_error(&e))))
        })
        .transpose()?;
    let fd = device
        .as_ref()
        .map_or(Fd::STDIN, |f| Fd::from_raw(f.as_raw_fd() as u64));
    let label = o
        .device
        .map(bu_diag::input_name)
        .unwrap_or_else(|| "'standard input'".into());
    let problem = |Error::Os(e): Error| {
        let reason = if e == Errno::ENOTTY {
            "Inappropriate ioctl for device".to_owned()
        } else {
            file_error(&io::Error::from_raw_os_error(e as i32))
        };
        error(format!("{label}: {reason}"))
    };
    let mut t = Termios::default();
    // GNU diagnoses malformed settings even on a pipe. Validate them
    // before reporting the read error, without publishing any changes.
    let attributes = tcgetattr(fd, &mut t);
    if o.settings.is_empty() {
        attributes.map_err(problem)?;
        if o.save {
            return Ok(format!("{}\n", modes::save(&t)));
        }
        let w = get_winsize(fd).map_err(problem)?;
        let width = std::env::var("COLUMNS")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&n| n != 0)
            .unwrap_or(if w.ws_col == 0 { 80 } else { w.ws_col });
        return Ok(modes::report(&t, o.all, w.ws_row, w.ws_col, width as usize));
    }
    let mut drain = true;
    let window = get_winsize(fd);
    let mut w = window.as_ref().copied().unwrap_or_default();
    let mut queried_size = false;
    let mut changed = false;
    let mut resized = false;
    let mut output = String::new();
    let mut rates = [None; 2];
    for (arg, value) in o.settings {
        let name = arg.to_str().ok_or_else(|| invalid(arg))?;
        if let Some(v) = value {
            match name {
                "cols" | "columns" | "rows" => {
                    let n = number(v, u16::MAX.into())? as u16;
                    if name == "rows" {
                        w.ws_row = n;
                    } else {
                        w.ws_col = n;
                    }
                    resized = true;
                    continue;
                }
                "line" => t.c_line = number(v, 255)? as u8,
                "ispeed" | "ospeed" => {
                    let n = v
                        .to_str()
                        .and_then(modes::rate)
                        .ok_or_else(|| usage(format!("invalid {name} {}", locale(v))))?;
                    rates[usize::from(name == "ospeed")] = Some(n);
                    if name != "ispeed" || n != 0 {
                        modes::set_rate(&mut t, n);
                    }
                }
                _ => {
                    let &(_, slot, _) = modes::CHARS
                        .iter()
                        .find(|&&(key, _, _)| name == key)
                        .ok_or_else(|| invalid(arg))?;
                    t.c_cc[slot] = if matches!(slot, cc::VMIN | cc::VTIME) {
                        number(v, 255)? as u8
                    } else {
                        character(v)?
                    };
                }
            }
        } else {
            match name {
                "drain" | "-drain" => {
                    drain = name == "drain";
                    continue;
                }
                "size" => {
                    queried_size = true;
                    output.push_str(&format!("{} {}\n", w.ws_row, w.ws_col));
                    continue;
                }
                "speed" => {
                    output.push_str(&modes::speed(&t, false));
                    output.push('\n');
                    continue;
                }
                _ if name.contains(':') => {
                    modes::restore(&mut t, name).ok_or_else(|| invalid(arg))?
                }
                _ if modes::apply(&mut t, name) => (),
                _ => {
                    let n = modes::rate(name).ok_or_else(|| invalid(arg))?;
                    rates = [Some(n); 2];
                    modes::set_rate(&mut t, n);
                }
            }
        }
        changed = true;
    }
    if let [Some(i), Some(o)] = rates {
        if i != 0 && i != o {
            return Err(error(format!(
                "asymmetric input ({i}), output ({o}) speeds not supported"
            )));
        }
    }
    attributes.map_err(problem)?;
    if resized || queried_size {
        window.map_err(problem)?;
    }
    if resized {
        set_winsize(fd, &w).map_err(problem)?;
    }
    if changed {
        tcsetattr(fd, if drain { TCSADRAIN } else { TCSANOW }, &t).map_err(problem)?;
        let mut actual = Termios::default();
        tcgetattr(fd, &mut actual).map_err(problem)?;
        // tcsetattr(3) can succeed after applying only a subset.
        if modes::save(&actual) != modes::save(&t) || t.c_line != actual.c_line {
            return Err(error(format!(
                "{label}: unable to perform all requested operations"
            )));
        }
    }
    Ok(output)
}
fn main() -> ExitCode {
    let diag = Diagnostics("stty");
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "--help") {
        return diag.help(HELP, 0);
    }
    if args.first().is_some_and(|a| a == "--version") {
        return diag.version(env!("CARGO_PKG_VERSION"), 0);
    }
    match parse(&args).and_then(run) {
        Ok(output) => diag.finish(io::stdout().lock().write_all(output.as_bytes()), 0),
        Err(Failure(msg, true)) => diag.usage(msg, 1),
        Err(Failure(msg, false)) => diag.error(msg, 1),
    }
}
