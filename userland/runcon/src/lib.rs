//! runcon(1): run a command in another SELinux security context, or show
//! the current one.
//!
//! Breenix has no SELinux, so this runcon behaves as the reference does on
//! a kernel without it: showing the context fails as getcon(3) fails there,
//! with EINVAL, and any request to run a command is refused. Every failure
//! of runcon itself exits with status 125. It never runs the command.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "runcon";
const HELP: &str = "Usage: runcon CONTEXT COMMAND [ARG]...
  or:  runcon [-c] [-u USER] [-r ROLE] [-t TYPE] [-l RANGE] COMMAND [ARG]...
Run COMMAND in the SELinux security context CONTEXT, or in the current
context with the parts that -u, -r, -t, and -l name changed. With neither a
context nor a command, show the current context.

  -c, --compute     compute the context the transition would give
  -u, --user=USER   the user part of the context
  -r, --role=ROLE   the role part
  -t, --type=TYPE   the type part
  -l, --range=RANGE the range part
      --help        show this help and exit
      --version     show the version and exit

Options end at the first operand. This build runs on kernels without
SELinux, where it can only report that; it exits with status 125.
";
const FAILURE: u8 = 125;

/// What the command learns about the kernel's security module.
pub trait Kernel {
    /// The calling process's context, when the kernel keeps one.
    fn current(&mut self) -> Option<Vec<u8>>;
    /// Whether the kernel runs SELinux.
    fn selinux(&mut self) -> bool;
}

struct System;
impl Kernel for System {
    fn current(&mut self) -> Option<Vec<u8>> {
        // proc(5): a kernel without a security module refuses this read.
        let mut context = std::fs::read("/proc/self/attr/current").ok()?;
        while context.last().is_some_and(|&b| b == 0 || b == b'\n') {
            context.pop();
        }
        (!context.is_empty()).then_some(context)
    }
    fn selinux(&mut self) -> bool {
        std::path::Path::new("/sys/fs/selinux/enforce").exists()
    }
}

fn usage(err: &mut dyn Write, reason: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {reason}\nTry '{NAME} --help' for more information.");
    FAILURE
}

/// `argv[0]` is the name the command was invoked by, which the refusal names.
pub fn run(argv0: &str, args: &[OsString], kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("compute", Some('c'), Flag),
        Spec::new("user", Some('u'), Required),
        Spec::new("role", Some('r'), Required),
        Spec::new("type", Some('t'), Required),
        Spec::new("range", Some('l'), Required),
        Spec::new("help", None, Flag),
        Spec::new("version", None, Flag),
    ];
    // The command's own options follow it, so parsing stops at an operand.
    let parsed = match bu_opt::parse_native(&table, args, true, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => return usage(err, reason.to_string_lossy()),
    };
    let (mut compute, mut parts) = (false, false);
    for option in &parsed.options {
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "compute" => compute = true,
            _ => parts = true,
        }
    }
    let operands = parsed.operands.len();
    // With no operand there is nothing to run: show the current context.
    // The reference reads it first even after -c or a component option.
    if operands == 0 {
        return match kernel.current() {
            Some(context) if !parts && !compute => {
                let _ = out.write_all(&context);
                let _ = out.write_all(b"\n");
                0
            }
            _ => {
                let _ = writeln!(err, "{NAME}: failed to get current context: Invalid argument");
                FAILURE
            }
        };
    }
    if !parts && !compute && operands < 2 {
        return usage(err, "no command specified");
    }
    if kernel.selinux() {
        let _ = writeln!(err, "{NAME}: this build cannot run a command in another security context");
    } else {
        let _ = writeln!(err, "{NAME}: {argv0} may be used only on a SELinux kernel");
    }
    FAILURE
}

pub fn main(mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let argv0 = argv.next().map_or_else(|| NAME.to_owned(), |a| a.to_string_lossy().into_owned());
    let args: Vec<_> = argv.collect();
    let status = run(&argv0, &args, &mut System, &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
