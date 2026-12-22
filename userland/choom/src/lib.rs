//! choom(1): show or change how the out-of-memory killer weighs a process,
//! through /proc/PID/oom_score (proc_pid_oom_score(5)) and
//! /proc/PID/oom_score_adj (proc_pid_oom_score_adj(5)).
//!
//! Breenix keeps oom_score_adj (K44) but has no OOM killer, so it has no
//! oom_score file. Showing a process (`-p` alone) needs that file and fails
//! there, as it would on any kernel without it; setting a value and running a
//! command with one work.
#![forbid(unsafe_code)]
use bu_intarg::Bad;
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::process::CommandExt,
    process::{Command, ExitCode},
};

const NAME: &str = "choom";
const HELP: &str = "Usage: choom [OPTION]... -p PID
       choom [OPTION]... -n NUMBER -p PID
       choom [OPTION]... -n NUMBER [--] COMMAND [ARGUMENT]...
Show or change how the out-of-memory killer weighs a process.

  -n, --adjust NUMBER  the adjustment, from -1000 (never) to 1000 (first)
  -p, --pid PID        the process to show or change
  -h, --help           show this help and exit
  -V, --version        show the version and exit

With -p alone, show the process's score and adjustment. With -n and -p,
change the adjustment. With -n and a command, run the command with it.
";

/// The kernel files choom reads and writes.
pub trait Oom {
    fn score(&mut self, pid: i32) -> io::Result<i64>;
    fn adjustment(&mut self, pid: i32) -> io::Result<i64>;
    fn adjust(&mut self, pid: i32, value: i32) -> io::Result<()>;
}

struct Kernel;
impl Oom for Kernel {
    fn score(&mut self, pid: i32) -> io::Result<i64> {
        bu_sys::procctl::oom_score(pid)
    }
    fn adjustment(&mut self, pid: i32) -> io::Result<i64> {
        bu_sys::procctl::oom_score_adj(pid)
    }
    fn adjust(&mut self, pid: i32, value: i32) -> io::Result<()> {
        bu_sys::procctl::set_oom_score_adj(pid, value)
    }
}

/// How a run ends.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// Exit with this status, after any diagnostic was written.
    Exit(u8),
    /// Run this command with the adjustment set.
    Run(Vec<OsString>),
}

fn usage(err: &mut dyn Write, reason: impl std::fmt::Display) -> End {
    let _ = writeln!(err, "{NAME}: {reason}\nTry '{NAME} --help' for more information.");
    End::Exit(1)
}

fn fail(err: &mut dyn Write, reason: impl std::fmt::Display) -> End {
    let _ = writeln!(err, "{NAME}: {reason}");
    End::Exit(1)
}

fn number(arg: &OsStr, what: &str) -> Result<i32, String> {
    bu_intarg::int32(arg).map_err(|bad: Bad| bu_intarg::message(what, arg, bad))
}

pub fn run(args: &[OsString], oom: &mut dyn Oom, out: &mut dyn Write, err: &mut dyn Write) -> End {
    let table = [
        Spec::new("adjust", Some('n'), Required),
        Spec::new("pid", Some('p'), Required),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    // getopt(3) acts on each option as it reads it, so an information option
    // before a bad one still answers.
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    let mut pid = 0;
    let mut adjust = None;
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return End::Exit(0);
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return End::Exit(0);
            }
            "pid" => match number(value, "invalid PID argument") {
                Ok(n) => pid = n,
                Err(message) => return fail(err, message),
            },
            _ => match number(value, "invalid adjust argument") {
                Ok(n) => adjust = Some(n),
                Err(message) => return fail(err, message),
            },
        }
    }
    if let Err(reason) = result {
        return usage(err, reason.to_string_lossy());
    }
    let command = &parsed.operands;
    // A PID of 0 selects no process.
    if pid == 0 && command.is_empty() {
        return usage(err, "no PID or COMMAND specified");
    }
    if pid != 0 && !command.is_empty() {
        return usage(err, format_args!("invalid argument: {}", command[0].to_string_lossy()));
    }
    let Some(value) = adjust else {
        if pid == 0 {
            return usage(err, "no OOM score adjust value specified");
        }
        let score = match oom.score(pid) {
            Ok(n) => n,
            Err(e) => return fail(err, format_args!("failed to read OOM score value: {}", bu_diag::file_error(&e))),
        };
        let current = match oom.adjustment(pid) {
            Ok(n) => n,
            Err(e) => return fail(err, format_args!("failed to read OOM score adjust value: {}", bu_diag::file_error(&e))),
        };
        let _ = write!(
            out,
            "pid {pid}'s current OOM score: {score}\npid {pid}'s current OOM score adjust value: {current}\n"
        );
        return End::Exit(0);
    };
    let target = if pid == 0 { std::process::id() as i32 } else { pid };
    let before = if pid == 0 {
        None
    } else {
        match oom.adjustment(target) {
            Ok(n) => Some(n),
            Err(e) => return fail(err, format_args!("failed to read OOM score adjust value: {}", bu_diag::file_error(&e))),
        }
    };
    if let Err(e) = oom.adjust(target, value) {
        return fail(err, format_args!("failed to set score adjust value: {}", bu_diag::file_error(&e)));
    }
    match before {
        Some(old) => {
            let _ = writeln!(out, "pid {pid}'s OOM score adjust value changed from {old} to {value}");
            End::Exit(0)
        }
        None => End::Run(command.iter().map(|s| s.to_os_string()).collect()),
    }
}

/// `failed to execute CMD: REASON`, with 127 for a missing program and 126
/// for one that cannot run, as the shell uses them.
fn exec_error(program: &OsStr, error: &io::Error) -> (String, u8) {
    let status = if error.kind() == io::ErrorKind::NotFound {
        bu_diag::NOT_FOUND
    } else {
        bu_diag::CANNOT_EXECUTE
    };
    (
        format!("failed to execute {}: {}", program.to_string_lossy(), bu_diag::file_error(error)),
        status,
    )
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let end = run(&args, &mut Kernel, &mut io::stdout().lock(), &mut io::stderr().lock());
    match end {
        End::Exit(status) => {
            if io::stdout().flush().is_err() {
                return ExitCode::FAILURE;
            }
            status.into()
        }
        End::Run(words) => {
            let error = bu_sys::preserve_sigpipe(Command::new(&words[0]).args(&words[1..])).exec();
            let (message, status) = exec_error(&words[0], &error);
            let _ = writeln!(io::stderr(), "{NAME}: {message}");
            status.into()
        }
    }
}

#[cfg(test)]
mod tests;
