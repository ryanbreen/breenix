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
    // bcapture --linux: "b" denotes a 512-byte block. A trailing
    // hexadecimal b is part of the number.
    let (text, scale) = match text.strip_suffix('b') {
        Some("") => ("1", 512),
        Some(n) if !n.starts_with("0x") && !n.starts_with("0X") => (n, 512),
        _ => (text, 1),
    };
    let (digits, radix) =
        if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            (hex, 16)
        } else if text.starts_with('0') {
            (text, 8)
        } else {
            (text, 10)
        };
    let parsed = u64::from_str_radix(digits, radix).map(|n| n.saturating_mul(scale));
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
        [b'^', b'?', ..] => 127,
        [b'^', c, ..] => c & 31,
        [c] => *c,
        _ => number(value, 255)? as u8,
    })
}

#[derive(Default)]
struct Options<'a> {
    all: bool,
    save: bool,
    no_drain: bool,
    message: Option<&'static str>,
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
            // Long names have distinct initials. Stop scanning a short
            // cluster at F: the rest is a native path, not option bytes.
            let mut file = None;
            if let Some(long) = bytes.strip_prefix(b"--") {
                let mut parts = long.splitn(2, |&b| b == b'=');
                let name = parts.next().unwrap();
                let value = parts.next();
                if name.is_empty() {
                    return Err(invalid(arg));
                }
                if b"file".starts_with(name) {
                    file = Some(value);
                } else if value.is_none() && b"all".starts_with(name) {
                    o.all = true;
                    continue;
                } else if value.is_none() && b"save".starts_with(name) {
                    o.save = true;
                    continue;
                } else if value.is_none() && b"help".starts_with(name) {
                    o.message = Some(HELP);
                    return Ok(o);
                } else if value.is_none() && b"version".starts_with(name) {
                    o.message = Some(concat!(
                        "stty (Breenix userland) ",
                        env!("CARGO_PKG_VERSION"),
                        "\n"
                    ));
                    return Ok(o);
                }
            } else if let Some(short) = bytes.strip_prefix(b"-").filter(|s| !s.is_empty()) {
                let n = short
                    .iter()
                    .take_while(|b| matches!(b, b'a' | b'g'))
                    .count();
                let (flags, rest) = short.split_at(n);
                if rest.is_empty() || rest.starts_with(b"F") {
                    o.all |= flags.contains(&b'a');
                    o.save |= flags.contains(&b'g');
                    if rest.is_empty() {
                        continue;
                    }
                    file = Some((rest.len() > 1).then_some(&rest[1..]));
                }
            }
            if let Some(value) = file {
                let path = value
                    .map(OsStr::from_bytes)
                    .or_else(|| iter.next())
                    .ok_or_else(|| invalid(arg))?;
                if o.device.replace(path).is_some() {
                    return Err(error("only one device may be specified"));
                }
                continue;
            }
        }
        if matches!(bytes, b"drain" | b"-drain") {
            o.no_drain = bytes == b"-drain";
            continue;
        }
        let takes_value = matches!(
            bytes,
            b"rows" | b"cols" | b"columns" | b"line" | b"ispeed" | b"ospeed" | b"flush"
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

fn run(o: Options<'_>) -> Result<()> {
    if let Some(text) = o.message {
        return write_output(text);
    }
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
    let original = t;
    if o.settings.is_empty() {
        attributes.map_err(problem)?;
        if o.save {
            return write_output(&format!("{}\n", modes::save(&t)));
        }
        let w = get_winsize(fd).map_err(problem)?;
        // bcapture --linux: stdout determines wrapping independently
        // of the queried device. COLUMNS and then 80 are fallbacks.
        let width = get_winsize(Fd::STDOUT)
            .ok()
            .map(|size| size.ws_col)
            .filter(|&n| n != 0)
            .or_else(|| {
                std::env::var("COLUMNS")
                    .ok()?
                    .parse::<u16>()
                    .ok()
                    .filter(|&n| n != 0)
            })
            .unwrap_or(80);
        return write_output(&modes::report(
            &t,
            o.all,
            w.ws_row,
            w.ws_col,
            width as usize,
        ));
    }
    // Breenix fill_pty_slave_stat and make_dev encode major 136 above
    // the low eight minor bits. A previous TCSETS may have left stale
    // format bits that settings such as raw and sane would inherit.
    let pty = libbreenix::fs::fstat(fd).is_ok_and(|st| st.st_rdev >> 8 == 136);
    if pty {
        t = modes::pty_settings(t);
    }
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
                    let name = if name == "flush" { "discard" } else { name };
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
    // bcapture --linux tty-order: the terminal still uses its old ONLCR.
    // Redirected queries flush after the set, even if the write then fails
    // (query-write). Keep the values collected at each operand above.
    if !changed || (!output.is_empty() && bu_sys::isatty_fd(1)) {
        write_output(&output)?;
        output.clear();
    }
    if changed {
        // Keep explicit unsupported settings in t for readback diagnostics.
        let request = if pty { modes::pty_settings(t) } else { t };
        let applied = tcsetattr(fd, if o.no_drain { TCSANOW } else { TCSADRAIN }, &request);
        write_output(&output)?;
        applied.map_err(problem)?;
        let mut actual = Termios::default();
        tcgetattr(fd, &mut actual).map_err(problem)?;
        // tcsetattr(3) can succeed after applying only a subset.
        if modes::invalid_format(&t, &actual) && modes::save(&actual) == modes::save(&original) {
            return Err(problem(Error::Os(Errno::EINVAL)));
        }
        // The reference reports a readback failure for B0 and ispeed 0
        // after applying the change. See the izero and ozero captures.
        if rates[0] == Some(0)
            || modes::save(&actual) != modes::save(&t)
            || t.c_line != actual.c_line
        {
            return Err(error(format!(
                "{label}: unable to perform all requested operations"
            )));
        }
    }
    Ok(())
}
fn write_output(output: &str) -> Result<()> {
    if output.is_empty() {
        return Ok(());
    }
    bu_diag::stdout(|out| out.write_all(output.as_bytes())).map_err(|e| {
        if bu_diag::is_write_error(&e) {
            error(e.to_string())
        } else {
            error(format!("write error: {}", file_error(&e)))
        }
    })
}
fn main() -> ExitCode {
    let diag = Diagnostics("stty");
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match parse(&args).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure(msg, true)) => diag.usage(msg, 1),
        Err(Failure(msg, false)) => diag.error(msg, 1),
    }
}
