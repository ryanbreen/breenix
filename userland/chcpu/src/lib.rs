//! chcpu(8): enable, disable, configure, and deconfigure CPUs through sysfs's
//! `devices/system/cpu` (the kernel's CPU hotplug guide, as Breenix PR #4412
//! lays it out): `cpuN/online`, and on machines that have them
//! `cpuN/configure`, `dispatching`, and `rescan`.
//!
//! Breenix has no CPU hotplug and refuses a write to `online` with
//! EOPNOTSUPP, and it has none of the other files.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    fmt::Display,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "chcpu";
const CPU: &str = "sys/devices/system/cpu";
const HELP: &str = "Usage: chcpu {-e | -d | -c | -g} CPU-LIST
       chcpu -p MODE
       chcpu -r
Change the state of the machine's CPUs.

  -e, --enable CPU-LIST       set these CPUs online
  -d, --disable CPU-LIST      set these CPUs offline
  -c, --configure CPU-LIST    configure these CPUs
  -g, --deconfigure CPU-LIST  deconfigure these CPUs
  -p, --dispatch MODE         set the dispatching mode: horizontal or vertical
  -r, --rescan                look for CPUs that were added or removed
  -h, --help                  show this help and exit
  -V, --version               show the version and exit

A CPU-LIST is numbers and ranges such as 1,3-5 or 0-6:2. Configuring,
dispatching, and rescanning need a machine that has them.

Exit status: 0 for success, 1 for failure, and 64 when some CPU did not
change.
";
/// The exit status when a CPU in the list did not change.
const PARTIAL: u8 = 64;
const EXCLUSIVE: &str = "mutually exclusive arguments: --configure --disable --enable --deconfigure --dispatch";

/// Which of a CPU's files to set, and to what.
#[derive(Clone, Copy)]
struct Change {
    file: &'static str,
    on: bool,
    /// The verb, whose past tense adds a `d`.
    verb: &'static str,
    /// What a CPU without the file is not.
    lacks: &'static str,
}

enum Action {
    Cpus(Change, u64),
    Dispatch(bool),
    Rescan,
}

fn change(option: &str) -> Change {
    match option {
        "enable" => Change { file: "online", on: true, verb: "enable", lacks: "hot pluggable" },
        "disable" => Change { file: "online", on: false, verb: "disable", lacks: "hot pluggable" },
        "configure" => Change { file: "configure", on: true, verb: "configure", lacks: "configurable" },
        _ => Change { file: "configure", on: false, verb: "deconfigure", lacks: "configurable" },
    }
}

/// The number in a sysfs file, or None for anything else.
fn number(path: &Path) -> Option<u64> {
    let mut text = fs::read(path).ok()?;
    lsmem::trim(&mut text);
    lsmem::decimal(&text)
}

fn put(path: PathBuf, on: bool) -> io::Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.write_all(if on { b"1" } else { b"0" })
}

fn fail(err: &mut dyn Write, message: impl Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}");
    1
}

fn usage(err: &mut dyn Write, message: impl Display) -> u8 {
    fail(err, format_args!("{message}\nTry '{NAME} --help' for more information."))
}

fn change_cpus(cpus: &Path, change: Change, mask: u64, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let mut status = 0;
    for n in (0..bu_sched::CPUS).filter(|n| mask & (1 << n) != 0) {
        let dir = cpus.join(format!("cpu{n}"));
        let file = dir.join(change.file);
        let verb = change.verb;
        let problem = if !dir.exists() {
            format!("CPU {n} does not exist")
        } else if !file.exists() {
            format!("CPU {n} is not {}", change.lacks)
        } else if number(&file) == Some(change.on.into()) {
            writeln!(out, "CPU {n} is already {verb}d")?;
            continue;
        } else {
            match put(file, change.on) {
                Ok(()) => {
                    writeln!(out, "CPU {n} {verb}d")?;
                    continue;
                }
                Err(e) => {
                    let deconfigured = verb == "enable" && number(&dir.join("configure")) == Some(0);
                    let why = if deconfigured { " (CPU is deconfigured)" } else { "" };
                    format!("CPU {n} {verb} failed{why}: {}", bu_diag::file_error(&e))
                }
            }
        };
        let _ = fail(err, problem);
        status = PARTIAL;
    }
    Ok(status)
}

/// Run over the sysfs tree under `root`, `/` but for tests.
pub fn run(args: &[OsString], root: &Path, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("configure", Some('c'), Required),
        Spec::new("deconfigure", Some('g'), Required),
        Spec::new("disable", Some('d'), Required),
        Spec::new("dispatch", Some('p'), Required),
        Spec::new("enable", Some('e'), Required),
        Spec::new("help", Some('h'), Flag),
        Spec::new("rescan", Some('r'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    let mut action = None;
    // --rescan is outside the exclusive set: the last action given wins.
    let mut exclusive: Option<&str> = None;
    for option in &parsed.options {
        let value = option.value.unwrap_or(OsStr::new(""));
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "rescan" => {
                action = Some(Action::Rescan);
                continue;
            }
            name => {
                if exclusive.is_some_and(|other| other != name) {
                    return fail(err, EXCLUSIVE);
                }
                exclusive = Some(name);
            }
        }
        action = Some(if option.name == "dispatch" {
            match value.to_str() {
                Some("horizontal") => Action::Dispatch(false),
                Some("vertical") => Action::Dispatch(true),
                _ => return fail(err, format_args!("unsupported argument: {}", value.to_string_lossy())),
            }
        } else {
            match bu_sched::cpu_list(value, true) {
                None => return fail(err, format_args!("failed to parse CPU list: {}", value.to_string_lossy())),
                Some(list) if list.beyond => {
                    return fail(err, format_args!("invalid CPU number in CPU list: {}", value.to_string_lossy()))
                }
                Some(list) => Action::Cpus(change(option.name), list.mask),
            }
        });
    }
    if let Err(reason) = result {
        return usage(err, reason.to_string_lossy());
    }
    let Some(action) = action.filter(|_| parsed.operands.is_empty()) else {
        return usage(err, "bad usage");
    };
    let cpus = root.join(CPU);
    let result = match action {
        Action::Cpus(change, mask) => change_cpus(&cpus, change, mask, out, err),
        Action::Dispatch(vertical) => {
            let file = cpus.join("dispatching");
            let mode = if vertical { "vertical" } else { "horizontal" };
            if !file.exists() {
                return fail(err, "This system does not support setting the dispatching mode of CPUs");
            }
            if let Err(e) = put(file, vertical) {
                return fail(err, format_args!("Failed to set {mode} dispatch mode: {}", bu_diag::file_error(&e)));
            }
            writeln!(out, "Successfully set {mode} dispatching mode").map(|()| 0)
        }
        Action::Rescan => {
            let file = cpus.join("rescan");
            if !file.exists() {
                return fail(err, "This system does not support rescanning of CPUs");
            }
            if let Err(e) = put(file, true) {
                return fail(err, format_args!("Failed to trigger rescan of CPUs: {}", bu_diag::file_error(&e)));
            }
            writeln!(out, "Triggered rescan of CPUs").map(|()| 0)
        }
    };
    match result.and_then(|status| out.flush().map(|()| status)) {
        Ok(status) => status,
        Err(e) => fail(err, format_args!("write error: {}", bu_diag::file_error(&e))),
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, Path::new("/"), &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
