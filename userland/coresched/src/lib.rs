//! coresched(1): read, create, and copy core scheduling cookies through
//! prctl(2)'s PR_SCHED_CORE. Tasks share a physical core's threads only with
//! tasks that have the same cookie.
//!
//! Breenix never runs two tasks on one core's threads and answers EINVAL
//! (Breenix PR #4413), as a kernel without CONFIG_SCHED_CORE does, so there
//! every request that reaches the kernel reports that core scheduling is not
//! supported.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_sys::sched::{self, Scope};
use std::{
    ffi::{OsStr, OsString},
    fmt::Display,
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "coresched";
const HELP: &str = "Usage: coresched [get] [-s PID]
       coresched new [-t TYPE] {-d PID | [--] COMMAND [ARGUMENT]...}
       coresched copy [-s PID] [-t TYPE] {-d PID | [--] COMMAND [ARGUMENT]...}
Show or change the core scheduling cookie of tasks.

  get   show the cookie of a task
  new   give a task, or a new command, a new cookie
  copy  give a task, or a new command, the cookie of another task

  -s, --source PID      the task whose cookie to read (coresched itself)
  -d, --dest PID        the task whose cookie to change
  -t, --dest-type TYPE  what --dest names: pid, tgid (the default), or pgid
  -v, --verbose         report each cookie set, on standard error
  -h, --help            show this help and exit
  -V, --version         show the version and exit

Put -- before a command that has options of its own.
";
const UNSUPPORTED: &str = "Core scheduling is not supported on this system. Either SMT is unavailable or your kernel does not support CONFIG_SCHED_CORE.";

/// PR_SCHED_CORE's operations.
pub trait Cookies {
    fn get(&mut self, pid: u32) -> io::Result<u64>;
    fn create(&mut self, pid: u32, scope: Scope) -> io::Result<()>;
    fn pull(&mut self, pid: u32) -> io::Result<()>;
    fn push(&mut self, pid: u32, scope: Scope) -> io::Result<()>;
}

struct Kernel;
impl Cookies for Kernel {
    fn get(&mut self, pid: u32) -> io::Result<u64> {
        sched::core_cookie(pid)
    }
    fn create(&mut self, pid: u32, scope: Scope) -> io::Result<()> {
        sched::core_create(pid, scope)
    }
    fn pull(&mut self, pid: u32) -> io::Result<()> {
        sched::core_share_from(pid)
    }
    fn push(&mut self, pid: u32, scope: Scope) -> io::Result<()> {
        sched::core_share_to(pid, scope)
    }
}

/// How a run ends: a status, or the command to run in this process's place.
#[derive(Debug, PartialEq, Eq)]
pub enum End<'a> {
    Exit(u8),
    Run(Vec<&'a OsStr>),
}

fn fail<'a>(err: &mut dyn Write, reason: impl Display) -> End<'a> {
    let _ = writeln!(err, "{NAME}: {reason}");
    End::Exit(1)
}

fn usage<'a>(err: &mut dyn Write, reason: impl Display) -> End<'a> {
    let _ = writeln!(err, "{NAME}: {reason}\nTry '{NAME} --help' for more information.");
    End::Exit(1)
}

fn pid(value: &OsStr, option: &str) -> Result<u32, String> {
    bu_intarg::decimal(value, 1, i32::MAX.into())
        .map(|n| n as u32)
        .map_err(|bad| bu_intarg::message(&format!("Failed to parse PID for {option}"), value, bad))
}

/// Run with this process's own ID, `me`, the source when none is given.
pub fn run<'a>(args: &'a [OsString], me: u32, kernel: &mut dyn Cookies, out: &mut dyn Write, err: &mut dyn Write) -> End<'a> {
    let table = [
        Spec::new("source", Some('s'), Required),
        Spec::new("dest", Some('d'), Required),
        Spec::new("dest-type", Some('t'), Required),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("version", Some('V'), Flag),
        Spec::new("help", Some('h'), Flag),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    let (mut source, mut dest, mut scope, mut verbose) = (None, None, Scope::ThreadGroup, false);
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "source" => match pid(value, "-s/--source") {
                Ok(n) => source = Some(n),
                Err(reason) => return fail(err, reason),
            },
            "dest" => match pid(value, "-d/--dest") {
                Ok(n) => dest = Some(n),
                Err(reason) => return fail(err, reason),
            },
            "dest-type" => {
                scope = match value.to_str() {
                    Some("pid") => Scope::Thread,
                    Some("tgid") => Scope::ThreadGroup,
                    Some("pgid") => Scope::ProcessGroup,
                    _ => {
                        let value = value.to_string_lossy();
                        return usage(err, format_args!("'{value}' is an invalid option. Must be one of pid/tgid/pgid"));
                    }
                }
            }
            "verbose" => verbose = true,
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return End::Exit(0);
            }
            _ => {
                let _ = out.write_all(HELP.as_bytes());
                return End::Exit(0);
            }
        }
    }
    if let Err(reason) = result {
        return usage(err, reason.to_string_lossy());
    }
    let (function, command) = match parsed.operands.split_first() {
        None => ("get", &[][..]),
        Some((word, rest)) => match word.to_str() {
            Some(function @ ("get" | "new" | "copy")) => (function, rest),
            _ => return usage(err, "Unknown function"),
        },
    };
    match function {
        "get" if dest.is_some() => return usage(err, "get does not accept the --dest option"),
        "get" if !command.is_empty() => return usage(err, "bad usage of the get function"),
        "new" if source.is_some() => return usage(err, "new does not accept the --source option"),
        "new" | "copy" if dest.is_some() != command.is_empty() => {
            return usage(err, format_args!("{function} requires either a -d/--dest or a command"));
        }
        _ => {}
    }
    // The kernel's answer about this process tells whether it has cookies at
    // all, before any other process is named.
    if kernel.get(me).is_err() {
        return fail(err, UNSUPPORTED);
    }
    let failed = |what: &str, pid: u32, e: io::Error| format!("Failed to {what} PID {pid}: {}", bu_diag::file_error(&e));
    let source = source.unwrap_or(me);
    let target = dest.unwrap_or(me);
    match function {
        "get" => {
            return match kernel.get(source) {
                Ok(cookie) => {
                    let _ = writeln!(out, "cookie of pid {source} is {cookie:#x}");
                    End::Exit(0)
                }
                Err(e) => fail(err, failed("get cookie from", source, e)),
            }
        }
        "new" => {
            if let Err(e) = kernel.create(target, scope) {
                return fail(err, failed("create cookie for", target, e));
            }
        }
        _ => {
            if let Err(e) = kernel.pull(source) {
                return fail(err, failed("pull cookie from", source, e));
            }
            if let Some(target) = dest {
                if let Err(e) = kernel.push(target, scope) {
                    return fail(err, failed("push cookie to", target, e));
                }
            }
        }
    }
    if verbose {
        // A copy for a command names the source, whose cookie it now has.
        let shown = if function == "new" { target } else { source };
        let cookie = match kernel.get(shown) {
            Ok(cookie) => cookie,
            Err(e) => return fail(err, failed("get cookie from", shown, e)),
        };
        let _ = match dest {
            Some(target) if function == "copy" => {
                writeln!(err, "{NAME}: copied cookie {cookie:#x} from PID {source} to PID {target}")
            }
            _ => writeln!(err, "{NAME}: set cookie of PID {shown} to {cookie:#x}"),
        };
    }
    if dest.is_some() {
        End::Exit(0)
    } else {
        End::Run(command.to_vec())
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut out = bu_sys::Stdout;
    match run(&args, std::process::id(), &mut Kernel, &mut out, &mut io::stderr().lock()) {
        End::Exit(status) => status.into(),
        End::Run(words) => bu_sched::launch(NAME, words[0], &words[1..]).into(),
    }
}

#[cfg(test)]
mod tests;
