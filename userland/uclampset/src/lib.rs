//! uclampset(1): show or change the utilization clamps of a task, through
//! sched_setattr(2), or of the system, through the sched_util_clamp files of
//! /proc/sys/kernel.
//!
//! A kernel without clamps answers EOPNOTSUPP to a change and has no such
//! files. Breenix runs each CPU at one speed, so it is one of them (Breenix
//! PR #4413): it reports the whole range, 0 to 1024, for every task.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_sys::sched::{self, SchedAttr, RESET_ON_FORK, UTIL_CLAMP_MAX, UTIL_CLAMP_MIN};
use std::{
    ffi::{OsStr, OsString},
    fmt::Display,
    fs,
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "uclampset";
const HELP: &str = "Usage: uclampset [OPTION]... -p PID
       uclampset [OPTION]... -s
       uclampset {-m VALUE | -M VALUE} [OPTION]... COMMAND [ARGUMENT]...
Show or change the utilization clamps of a task, the system, or a command.

  -m VALUE             the lowest utilization the task is taken to have
  -M VALUE             the highest
  -a, --all-tasks      with -p, act on every thread of the process
  -p, --pid PID        act on this task (0 for uclampset itself)
  -s, --system         act on the system's limits
  -R, --reset-on-fork  give the task's children the default clamps
  -v, --verbose        show the clamps after a change
  -h, --help           show this help and exit
  -V, --version        show the version and exit

A value is from 0 to 1024, or -1 for the system's default. With -p or -s
and no value, the clamps are shown.
";
const SYSTEM_MIN: &str = "/proc/sys/kernel/sched_util_clamp_min";
const SYSTEM_MAX: &str = "/proc/sys/kernel/sched_util_clamp_max";

/// What uclampset asks of the kernel.
pub trait Clamps {
    fn get(&mut self, pid: u32) -> io::Result<SchedAttr>;
    fn set(&mut self, pid: u32, attr: &SchedAttr) -> io::Result<()>;
    /// The threads of a process.
    fn tasks(&mut self, pid: u32) -> io::Result<Vec<u32>>;
    /// The command name of a task.
    fn name(&mut self, pid: u32) -> io::Result<Vec<u8>>;
    fn read(&mut self, path: &str) -> io::Result<String>;
    fn write(&mut self, path: &str, value: u32) -> io::Result<()>;
}

struct Kernel;
impl Clamps for Kernel {
    fn get(&mut self, pid: u32) -> io::Result<SchedAttr> {
        sched::getattr(pid)
    }
    fn set(&mut self, pid: u32, attr: &SchedAttr) -> io::Result<()> {
        sched::setattr(pid, attr)
    }
    fn tasks(&mut self, pid: u32) -> io::Result<Vec<u32>> {
        bu_proc::Proc::new("/").tasks(pid)
    }
    fn name(&mut self, pid: u32) -> io::Result<Vec<u8>> {
        fs::read(format!("/proc/{pid}/comm"))
    }
    fn read(&mut self, path: &str) -> io::Result<String> {
        fs::read_to_string(path)
    }
    fn write(&mut self, path: &str, value: u32) -> io::Result<()> {
        fs::OpenOptions::new().write(true).open(path)?.write_all(value.to_string().as_bytes())
    }
}

/// How a run ends: a status, or the command to run in this process's place.
#[derive(Debug, PartialEq, Eq)]
pub enum End<'a> {
    Exit(u8),
    Run(Vec<&'a OsStr>),
}

/// The clamps asked for. The kernel takes -1 as the default.
#[derive(Clone, Copy, Default)]
struct Change {
    min: Option<u32>,
    max: Option<u32>,
    reset_on_fork: bool,
}

fn value(text: &OsStr, what: &str) -> Result<u32, String> {
    bu_intarg::int32(text)
        .map(|n| n as u32)
        .map_err(|bad| bu_intarg::message(&format!("invalid {what} argument"), text, bad))
}

fn show(pid: u32, me: u32, kernel: &mut dyn Clamps, out: &mut dyn Write) -> Result<(), String> {
    let attr = kernel
        .get(pid)
        .map_err(|e| format!("failed to get pid {}'s uclamp values: {}", pid as i32, bu_diag::file_error(&e)))?;
    let pid = if pid == 0 { me } else { pid };
    let mut name = kernel.name(pid).unwrap_or_else(|_| b"unknown".to_vec());
    if name.last() == Some(&b'\n') {
        name.pop();
    }
    let _ = out.write_all(&name);
    let _ = writeln!(out, " ({pid}) util_clamp: min: {} max: {}", attr.util_min, attr.util_max);
    Ok(())
}

/// Set the clamps given, leaving the task's policy and other clamp as they
/// are. `kind` names the target in a message: a pid, or a tid of --all-tasks.
fn change(pid: u32, kind: &str, change: Change, kernel: &mut dyn Clamps) -> Result<(), String> {
    let mut attr = kernel
        .get(pid)
        .map_err(|e| format!("failed to get {kind} {}'s uclamp values: {}", pid as i32, bu_diag::file_error(&e)))?;
    if change.reset_on_fork {
        attr.flags |= RESET_ON_FORK;
    }
    if let Some(min) = change.min {
        attr.flags |= UTIL_CLAMP_MIN;
        attr.util_min = min;
    }
    if let Some(max) = change.max {
        attr.flags |= UTIL_CLAMP_MAX;
        attr.util_max = max;
    }
    kernel
        .set(pid, &attr)
        .map_err(|e| format!("failed to set {kind} {}'s uclamp values: {}", pid as i32, bu_diag::file_error(&e)))
}

/// Show or change the system's limits. The minimum is written first, and only
/// a pair in order is written at all.
fn system(change: Change, verbose: bool, kernel: &mut dyn Clamps, out: &mut dyn Write) -> Result<(), String> {
    fn read(path: &str, kernel: &mut dyn Clamps) -> Result<u32, String> {
        let text = kernel.read(path).map_err(|e| format!("cannot read {path}: {}", bu_diag::file_error(&e)))?;
        text.trim().parse().map_err(|_| format!("cannot read {path}: Invalid argument"))
    }
    if change.min.is_some() || change.max.is_some() {
        let min = change.min.map_or_else(|| read(SYSTEM_MIN, kernel), Ok)?;
        let max = change.max.map_or_else(|| read(SYSTEM_MAX, kernel), Ok)?;
        if min > max {
            return Err("util_min must be <= util_max: Invalid argument".into());
        }
        for (path, value) in [(SYSTEM_MIN, min), (SYSTEM_MAX, max)] {
            kernel.write(path, value).map_err(|e| format!("cannot write {path}: {}", bu_diag::file_error(&e)))?;
        }
        if !verbose {
            return Ok(());
        }
    }
    let (min, max) = (read(SYSTEM_MIN, kernel)?, read(SYSTEM_MAX, kernel)?);
    let _ = writeln!(out, "System util_clamp: min: {min} max: {max}");
    Ok(())
}

/// Run with this process's own ID, `me`, which a PID of 0 is shown as.
pub fn run<'a>(args: &'a [OsString], me: u32, kernel: &mut dyn Clamps, out: &mut dyn Write, err: &mut dyn Write) -> End<'a> {
    let table = [
        Spec::new("all-tasks", Some('a'), Flag),
        Spec::new("pid", Some('p'), Required),
        Spec::new("system", Some('s'), Flag),
        Spec::new("reset-on-fork", Some('R'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("version", Some('V'), Flag),
        Spec::short_value("min", 'm'),
        Spec::short_value("max", 'M'),
    ];
    fn fail<'a>(err: &mut dyn Write, reason: impl Display) -> End<'a> {
        let _ = writeln!(err, "{NAME}: {reason}");
        End::Exit(1)
    }
    // Options end at the command, whose own options follow it.
    let (parsed, result) = bu_opt::getopt_leading(&table, args);
    let (mut all, mut on_system, mut verbose, mut pid) = (false, false, false, None);
    let mut wanted = Change::default();
    for option in &parsed.options {
        let text = option.value.unwrap_or_default();
        match option.name {
            "all-tasks" => all = true,
            "system" => on_system = true,
            "reset-on-fork" => wanted.reset_on_fork = true,
            "verbose" => verbose = true,
            "pid" => match value(text, "PID") {
                // -1 names no task.
                Ok(n) => pid = (n != u32::MAX).then_some(n),
                Err(reason) => return fail(err, reason),
            },
            "min" => match value(text, "util_min") {
                Ok(n) => wanted.min = Some(n),
                Err(reason) => return fail(err, reason),
            },
            "max" => match value(text, "util_max") {
                Ok(n) => wanted.max = Some(n),
                Err(reason) => return fail(err, reason),
            },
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
        let _ = writeln!(err, "{NAME}: {}\nTry '{NAME} --help' for more information.", reason.to_string_lossy());
        return End::Exit(1);
    }
    if all && pid.is_none() {
        return fail(err, "missing -p option: Invalid argument");
    }
    if on_system {
        return match system(wanted, verbose, kernel, out) {
            Ok(()) => End::Exit(0),
            Err(reason) => fail(err, reason),
        };
    }
    let changing = wanted.min.is_some() || wanted.max.is_some();
    let Some(pid) = pid else {
        if !changing {
            let _ = out.write_all(HELP.as_bytes());
            return End::Exit(0);
        }
        if parsed.operands.is_empty() {
            return fail(err, "no cmd to execute: Invalid argument");
        }
        return match change(0, "pid", wanted, kernel) {
            Ok(()) => End::Run(parsed.operands),
            Err(reason) => fail(err, reason),
        };
    };
    let (kind, tasks) = if all {
        // /proc has no process 0, which stands for this one.
        match kernel.tasks(if pid == 0 { me } else { pid }) {
            Ok(tasks) => ("tid", tasks),
            Err(e) => return fail(err, format_args!("cannot obtain the list of tasks: {}", bu_diag::file_error(&e))),
        }
    } else {
        ("pid", vec![pid])
    };
    for task in tasks {
        let mut result = Ok(());
        if changing {
            result = change(task, kind, wanted, kernel);
        }
        if result.is_ok() && (verbose || !changing) {
            result = show(task, me, kernel, out);
        }
        if let Err(reason) = result {
            return fail(err, reason);
        }
    }
    End::Exit(0)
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
