//! ionice(1), ioprio_set(2). Breenix stores the priority without
//! weighting block requests yet.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        process::CommandExt,
    },
    process::{Command, ExitCode},
};

// Selector numbers and packed layout observed in tools/bcapture/ioprio.txt.
const PROCESS: u32 = 1;
const GROUP: u32 = 2;
const USER: u32 = 3;
const SHIFT: u32 = 13;

// Class numbers, names and default priority from ionice(1).
const CLASSES: [&str; 4] = ["none", "realtime", "best-effort", "idle"];
const BEST_EFFORT: u32 = 2;
const IDLE: u32 = 3;
const DEFAULT_LEVEL: u32 = 4;
const HELP: &str = "Usage: ionice [OPTIONS] [-p PID ... | -P PGID ... | -u UID ...]
       ionice [OPTIONS] COMMAND [ARG ...]
Read priorities, set them on selected tasks, or run a program.
  -c, --class      0 none, 1 realtime, 2 best-effort, 3 idle
  -n, --classdata  level 0 (highest) through 7 (lowest), default 4
  -p, --pid        select processes
  -P, --pgid       select process groups
  -u, --uid        select numeric user IDs
  -t, --ignore     continue if setting the priority fails
  -h, --help       show this guide
  -V, --version    show the version
Breenix records priorities but does not yet weight block requests.";

fn quoted(why: &str, arg: &OsStr) -> OsString {
    let mut msg = OsString::from(why);
    msg.push(": '");
    msg.push(arg);
    msg.push("'");
    msg
}

fn number(arg: &OsStr, what: &str) -> Result<u32, OsString> {
    arg.to_str()
        .and_then(|s| s.parse::<i32>().ok())
        .map(|n| n as u32)
        .ok_or_else(|| quoted(&format!("invalid {what} argument"), arg))
}

fn usage(mut reason: OsString) -> OsString {
    reason.push("\nTry 'ionice --help' for more information.");
    reason
}

fn report(out: &mut dyn Write, value: u32) -> io::Result<()> {
    let class = value >> SHIFT;
    let name = CLASSES.get(class as usize).copied().unwrap_or("unknown");
    if class == IDLE {
        writeln!(out, "{name}")
    } else {
        writeln!(out, "{name}: prio {}", value & ((1 << SHIFT) - 1))
    }
}

fn run<'a>(
    args: &'a [OsString],
    mut call: impl FnMut(u32, u32, Option<u32>) -> io::Result<u32>,
    out: &mut dyn Write,
) -> Result<Vec<&'a OsStr>, OsString> {
    let parsed = bu_opt::parse_native(
        &[
            Spec::new("class", Some('c'), Required),
            Spec::new("classdata", Some('n'), Required),
            Spec::new("pid", Some('p'), Required),
            Spec::new("pgid", Some('P'), Required),
            Spec::new("uid", Some('u'), Required),
            Spec::new("ignore", Some('t'), Flag),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        args,
        true,
        |_| false,
    )
    .map_err(usage)?;
    let mut target = None;
    let mut class = None;
    let mut level = None;
    let mut ignore = false;
    for opt in parsed.options {
        let arg = opt.value.unwrap_or_default();
        match opt.name {
            "help" | "version" => {
                bu_diag::stdout(|out| {
                    if opt.name == "help" {
                        writeln!(out, "{HELP}")
                    } else {
                        writeln!(
                            out,
                            "{}",
                            bu_diag::version_line("ionice", env!("CARGO_PKG_VERSION"))
                        )
                    }
                })
                .map_err(|e| e.to_string())?;
                return Ok(Vec::new());
            }
            "ignore" => ignore = true,
            "classdata" => level = Some(number(arg, "class data")?),
            "class" => {
                class = Some(
                    CLASSES
                        .iter()
                        .position(|name| arg.as_bytes().eq_ignore_ascii_case(name.as_bytes()))
                        .map(|i| i as u32)
                        .or_else(|| arg.to_str()?.parse().ok())
                        .ok_or_else(|| quoted("unknown scheduling class", arg))?,
                );
            }
            name => {
                if target.is_some() {
                    return Err("can handle only one of pid, pgid or uid at once".into());
                }
                let (which, label) = match name {
                    "pid" => (PROCESS, "PID"),
                    "pgid" => (GROUP, "PGID"),
                    _ => (USER, "UID"),
                };
                target = Some((which, label, number(arg, label)?));
            }
        }
    }
    let command = target.is_none() && !parsed.operands.is_empty();
    let setting = class.is_some() || level.is_some();
    if setting && !command && target.is_none() {
        return Err(usage("bad usage".into()));
    }
    let priority = (setting || command).then(|| {
        let class = class.unwrap_or(BEST_EFFORT);
        if !ignore {
            if class > IDLE {
                eprintln!("ionice: unknown prio class {class}");
            } else if matches!(class, 0 | IDLE) && level.is_some() {
                eprintln!(
                    "ionice: ignoring given class data for {} class",
                    CLASSES[class as usize]
                );
            }
        }
        // ioprio_set(2) resets with 0. Stock ionice -c 3 sends
        // level 7 by default (idle readback 24583 in #3881).
        match class {
            0 => 0,
            IDLE => (IDLE << SHIFT) | level.unwrap_or(7),
            _ => (class << SHIFT) | level.unwrap_or(DEFAULT_LEVEL),
        }
    });
    let (which, label, first) = target.unwrap_or((PROCESS, "PID", 0));
    let mut apply = |id| {
        match call(which, id, priority) {
            Ok(value) if priority.is_none() => {
                report(out, value).map_err(|e| OsString::from(bu_diag::file_error(&e)))
            }
            Ok(_) => Ok(()),
            Err(_) if ignore && priority.is_some() => Ok(()),
            Err(e) => {
                let op = if priority.is_some() { "set" } else { "get" };
                // ESRCH, ioprio_set(2) and the Linux reference diagnostic.
                let why = if e.raw_os_error() == Some(bu_sys::errno::ESRCH) {
                    "No such process".into()
                } else {
                    bu_diag::file_error(&e)
                };
                Err(format!("ioprio_{op} failed: {why}").into())
            }
        }
    };
    apply(first)?;
    if command {
        return Ok(parsed.operands);
    }
    for arg in parsed.operands {
        apply(number(arg, label)?)?;
    }
    Ok(Vec::new())
}

fn exec_error(cmd: &OsStr, e: io::Error) -> (OsString, u8) {
    let mut msg = OsString::from("failed to execute ");
    msg.push(cmd);
    msg.push(format!(": {}", bu_diag::file_error(&e)));
    let status = if e.kind() == io::ErrorKind::NotFound {
        bu_diag::NOT_FOUND
    } else {
        bu_diag::CANNOT_EXECUTE
    };
    (msg, status)
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let (error, status) = match run(&args, bu_sys::klog::ioprio, &mut io::stdout().lock()) {
        Ok(words) => {
            let Some((cmd, rest)) = words.split_first() else {
                return ExitCode::SUCCESS;
            };
            exec_error(
                cmd,
                bu_sys::preserve_sigpipe(&mut Command::new(cmd))
                    .args(rest)
                    .exec(),
            )
        }
        Err(error) => (error, bu_diag::FAILURE),
    };
    let _ = io::stderr()
        .lock()
        .write_all(&[b"ionice: ".as_slice(), &error.into_vec(), b"\n"].concat());
    status.into()
}

#[cfg(test)]
mod tests;
